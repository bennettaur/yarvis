import { useCallback, useEffect, useRef, useState } from "react";
import { NO_SPEECH_MESSAGE, openMicrophone } from "./microphone";

/**
 * Microphone capture for push-to-talk: one utterance in, one audio blob out.
 *
 * Recording ends when the user stops it, or at the length cap. Loudness is
 * sampled from a WebAudio analyser rather than from the recorded bytes, which
 * stay opaque until the recorder finishes. Continuous mode doesn't use this;
 * see `useContinuousListening`.
 */

/** Sampling period for the level meter (ms). */
const LEVEL_INTERVAL_MS = 100;

/** RMS above which we consider the user to be speaking (0..1). */
const SPEECH_LEVEL = 0.04;

/** Hard cap on one utterance, bounding both the upload and a stuck recorder. */
export const MAX_UTTERANCE_MS = 60_000;

/** Recording containers in preference order; the first supported one wins. */
const CANDIDATE_MIME_TYPES = ["audio/webm;codecs=opus", "audio/webm", "audio/mp4", "audio/ogg"];

function pickMimeType(): string | undefined {
  if (typeof MediaRecorder === "undefined") return undefined;
  return CANDIDATE_MIME_TYPES.find((type) => MediaRecorder.isTypeSupported(type));
}

const releaseStream = (stream: MediaStream) => {
  for (const track of stream.getTracks()) track.stop();
};

export interface VoiceRecorder {
  /** Waiting for the microphone, usually on the browser's permission prompt. */
  starting: boolean;
  recording: boolean;
  /** Recent loudness, 0..1, for a mic meter. */
  level: number;
  /** Name of the microphone being recorded, when the browser gives one. */
  microphone: string | null;
  error: string | null;
  /**
   * Opens the mic. Resolves false when it could not start, was already open, or
   * was stopped first, without waiting for the permission prompt to be answered.
   */
  start: () => Promise<boolean>;
  /**
   * Ends the recording, or cancels a start still waiting for the microphone.
   * `discard` throws the audio away instead of sending it.
   */
  stop: (options?: { discard?: boolean }) => void;
}

export interface VoiceRecorderOptions {
  /** Receives the finished utterance. Not called for an empty recording. */
  onUtterance: (audio: Blob) => void;
  /** Runs after every recording ends, including one that was dropped or failed. */
  onEnd?: () => void;
  /**
   * Longest one recording may run. Callers use the default; it is settable so a
   * test can reach the cap without waiting a real minute.
   */
  maxUtteranceMs?: number;
}

/** Why a recording ended, which decides whether its audio is worth sending. */
type EndReason = "user" | "cap" | "discard";

export function useVoiceRecorder({
  onUtterance,
  onEnd,
  maxUtteranceMs = MAX_UTTERANCE_MS,
}: VoiceRecorderOptions): VoiceRecorder {
  const [starting, setStarting] = useState(false);
  const [recording, setRecording] = useState(false);
  const [level, setLevel] = useState(0);
  const [microphone, setMicrophone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const recorderRef = useRef<MediaRecorder | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const audioContextRef = useRef<AudioContext | null>(null);
  const timerRef = useRef<ReturnType<typeof setInterval> | null>(null);
  // Set before the `getUserMedia` await so a second `start` during that window
  // can't open a second stream onto the same microphone.
  const startingRef = useRef(false);
  /** Settles a `start` that is still waiting for the microphone. */
  const cancelStartRef = useRef<(() => void) | null>(null);
  /**
   * Bumped by every teardown. `start` captures it before awaiting permission
   * and re-checks after: a stop or an unmount during that await has nothing to
   * tear down yet, so without this the stream it was granted would stay open
   * with nothing left to stop it — a live microphone and no recording indicator.
   */
  const generationRef = useRef(0);
  /** How the current recording ended, read by `onstop`. */
  const endReasonRef = useRef<EndReason>("user");

  // Held in refs so the sampling loop, which is set up once per recording, always
  // sees the current handler and cap rather than the ones it started with.
  const onUtteranceRef = useRef(onUtterance);
  onUtteranceRef.current = onUtterance;
  const onEndRef = useRef(onEnd);
  onEndRef.current = onEnd;
  const maxUtteranceMsRef = useRef(maxUtteranceMs);
  maxUtteranceMsRef.current = maxUtteranceMs;

  const teardown = useCallback(() => {
    generationRef.current++;
    cancelStartRef.current?.();
    cancelStartRef.current = null;
    if (timerRef.current !== null) {
      clearInterval(timerRef.current);
      timerRef.current = null;
    }
    audioContextRef.current?.close().catch(() => {});
    audioContextRef.current = null;
    // Stopping the tracks below makes the browser end the recorder by itself,
    // which would deliver a recording this teardown is meant to drop.
    if (recorderRef.current) {
      recorderRef.current.ondataavailable = null;
      recorderRef.current.onstop = null;
      recorderRef.current.onerror = null;
    }
    for (const track of streamRef.current?.getTracks() ?? []) track.stop();
    streamRef.current = null;
    recorderRef.current = null;
    startingRef.current = false;
    setStarting(false);
    setLevel(0);
    setMicrophone(null);
    setRecording(false);
  }, []);

  const endRecording = useCallback((reason: EndReason) => {
    const recorder = recorderRef.current;
    if (!recorder) return;
    // Already ending: `onstop` runs a moment after `stop`, so its audio can
    // still be discarded.
    if (recorder.state === "inactive") {
      if (reason === "discard") endReasonRef.current = reason;
      return;
    }
    endReasonRef.current = reason;
    // `onstop` delivers the blob; teardown runs from there so the last data
    // event is not cut off.
    recorder.stop();
  }, []);

  const stop = useCallback(
    (options: { discard?: boolean } = {}) => {
      if (startingRef.current && !recorderRef.current) teardown();
      else endRecording(options.discard ? "discard" : "user");
    },
    [endRecording, teardown],
  );

  const start = useCallback(async (): Promise<boolean> => {
    if (recorderRef.current || startingRef.current) return false;
    setError(null);
    if (typeof MediaRecorder === "undefined" || !navigator.mediaDevices?.getUserMedia) {
      setError("this build has no microphone support");
      return false;
    }
    startingRef.current = true;
    setStarting(true);
    const generation = generationRef.current;

    const opening = openMicrophone();
    const cancelled = new Promise<null>((resolve) => {
      cancelStartRef.current = () => resolve(null);
    });
    let stream: MediaStream | null;
    try {
      stream = await Promise.race([opening, cancelled]);
    } catch (e) {
      if (generation !== generationRef.current) return false;
      startingRef.current = false;
      cancelStartRef.current = null;
      setStarting(false);
      setError(
        e instanceof Error ? `microphone unavailable: ${e.message}` : "microphone unavailable",
      );
      return false;
    }

    // Stopped or torn down while the permission prompt was up: release the
    // stream whenever it is granted. A refusal by then is no longer news.
    if (!stream || generation !== generationRef.current) {
      void opening.then(releaseStream, () => {});
      return false;
    }
    cancelStartRef.current = null;
    streamRef.current = stream;

    try {
      const mimeType = pickMimeType();
      const recorder = new MediaRecorder(stream, mimeType ? { mimeType } : undefined);
      recorderRef.current = recorder;
      endReasonRef.current = "user";

      // Declared before the handlers that read them, since `onstop` consults
      // `heardSpeech` to decide whether the recording is worth sending.
      let heardSpeech = false;
      let elapsedMs = 0;

      const parts: Blob[] = [];
      recorder.ondataavailable = (event) => {
        if (event.data.size > 0) parts.push(event.data);
      };
      recorder.onstop = () => {
        const blob = new Blob(parts, { type: recorder.mimeType || mimeType || "audio/webm" });
        const reason = endReasonRef.current;
        const heard = heardSpeech;
        teardown();
        // The cap can fire on a mic left open where nobody was talking to the
        // assistant. Sending that is a minute of ambient audio uploaded to a third
        // party for nothing, so an utterance with no speech in it is only
        // delivered when the user themselves ended it.
        if (reason === "cap" && !heard) setError(NO_SPEECH_MESSAGE);
        else if (reason !== "discard" && blob.size > 0) onUtteranceRef.current(blob);
        onEndRef.current?.();
      };
      recorder.onerror = () => {
        setError("recording failed");
        teardown();
        onEndRef.current?.();
      };

      const audioContext = new AudioContext();
      audioContextRef.current = audioContext;
      const analyser = audioContext.createAnalyser();
      analyser.fftSize = 1024;
      audioContext.createMediaStreamSource(stream).connect(analyser);
      const samples = new Uint8Array(analyser.fftSize);

      timerRef.current = setInterval(() => {
        analyser.getByteTimeDomainData(samples);
        let sumSquares = 0;
        for (const sample of samples) {
          const centered = (sample - 128) / 128;
          sumSquares += centered * centered;
        }
        const rms = Math.sqrt(sumSquares / samples.length);
        setLevel(rms);

        if (rms >= SPEECH_LEVEL) heardSpeech = true;

        elapsedMs += LEVEL_INTERVAL_MS;
        if (elapsedMs >= maxUtteranceMsRef.current) endRecording("cap");
      }, LEVEL_INTERVAL_MS);

      recorder.start(LEVEL_INTERVAL_MS);
      setMicrophone(stream.getTracks()[0]?.label || null);
    } catch (e) {
      teardown();
      setError(`could not start audio capture: ${e instanceof Error ? e.message : e}`);
      return false;
    }
    setStarting(false);
    setRecording(true);
    return true;
  }, [endRecording, teardown]);

  // Releasing the microphone matters more than delivering a half-utterance, so
  // an unmount mid-recording drops it rather than stopping cleanly.
  useEffect(() => teardown, [teardown]);

  return { starting, recording, level, microphone, error, start, stop };
}
