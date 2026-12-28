import { encodeWav, isSilent, SPEECH_SAMPLE_RATE } from "./audioEncoding";
import { NO_SPEECH_MESSAGE, openMicrophone } from "./microphone";
import { deviceToken, serverSocketUrl } from "./server";

/**
 * Streams the microphone to the server's turn detector for continuous voice
 * mode and auto-stop, and hands back each finished turn as 16 kHz WAV ready to transcribe.
 *
 * The detector does the listening: Silero VAD hears speech start and pause,
 * and smart-turn decides whether a pause ends the turn. This side only
 * captures, resamples to 16 kHz int16, and turns the replies into callbacks.
 */

export interface TurnStreamHandlers {
  /** The user started talking. Fires once per turn. */
  onSpeechStart: () => void;
  /** A finished turn, as 16 kHz WAV. */
  onTurn: (audio: Blob) => void;
  /** Microphone loudness, 0..1, about ten times a second. */
  onLevel: (level: number) => void;
  /** The microphone's sound as it is sent to the detector, at 16 kHz. */
  onAudio?: (samples: Int16Array) => void;
  /** The stream failed and has closed itself. */
  onError: (message: string) => void;
}

export interface TurnStream {
  close: () => void;
}

const LEVEL_INTERVAL_MS = 100;

/** A resampler that carries its position across chunks, so a stream has no seams. */
export function createResampler(from: number, to: number): (input: Float32Array) => Float32Array {
  const step = from / to;
  // Position of the next output sample, relative to the start of `input`.
  // Negative means it falls between the previous chunk's last sample and this
  // chunk's first one.
  let position = 0;
  let previous = 0;
  return (input) => {
    const out: number[] = [];
    while (position < input.length - 1) {
      const index = Math.floor(position);
      const weight = position - index;
      const left = index < 0 ? previous : input[index]!;
      const right = input[index + 1]!;
      out.push(left * (1 - weight) + right * weight);
      position += step;
    }
    if (input.length > 0) previous = input[input.length - 1]!;
    position -= input.length;
    return Float32Array.from(out);
  };
}

export function toInt16(samples: Float32Array): Int16Array<ArrayBuffer> {
  const out = new Int16Array(samples.length);
  for (let i = 0; i < samples.length; i++) {
    const clamped = Math.max(-1, Math.min(1, samples[i]!));
    out[i] = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
  }
  return out;
}

function toFloats(samples: Int16Array): Float32Array {
  const floats = new Float32Array(samples.length);
  for (let i = 0; i < samples.length; i++) floats[i] = samples[i]! / 0x8000;
  return floats;
}

function int16ToWav(pcm: ArrayBuffer): Blob {
  return encodeWav(toFloats(new Int16Array(pcm)), SPEECH_SAMPLE_RATE);
}

/** Joins what `onAudio` reported into one WAV. Throws for a silent recording, as `recordingToSpeechWav` does. */
export function streamedSpeechWav(chunks: Int16Array[]): Blob {
  const samples = new Float32Array(chunks.reduce((total, chunk) => total + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) {
    samples.set(toFloats(chunk), offset);
    offset += chunk.length;
  }
  if (isSilent(samples, SPEECH_SAMPLE_RATE)) throw new Error(NO_SPEECH_MESSAGE);
  return encodeWav(samples, SPEECH_SAMPLE_RATE);
}

/**
 * Turns the detector's messages into handler calls. A `turn` event is always
 * followed by one binary message holding that turn's audio.
 */
export function createTurnMessageHandler(
  handlers: Pick<TurnStreamHandlers, "onSpeechStart" | "onTurn">,
): (data: string | ArrayBuffer) => void {
  let turnAnnounced = false;
  return (data) => {
    if (typeof data !== "string") {
      if (turnAnnounced) handlers.onTurn(int16ToWav(data));
      turnAnnounced = false;
      return;
    }
    let event: { type?: string };
    try {
      event = JSON.parse(data);
    } catch {
      return;
    }
    if (event.type === "speech_start") handlers.onSpeechStart();
    else if (event.type === "turn") turnAnnounced = true;
  };
}

/**
 * Opens the microphone and the detector's websocket at the server's `path`,
 * which authenticates with the device token as its first message. Rejects when
 * either can't start, or when `signal` aborts first: a stop while the socket
 * connects must not go on to ask for the microphone.
 */
export async function openTurnStream(
  path: string,
  handlers: TurnStreamHandlers,
  signal?: AbortSignal,
): Promise<TurnStream> {
  if (!navigator.mediaDevices?.getUserMedia) {
    throw new Error("this build has no microphone support");
  }
  const stoppedError = () => new Error("stopped before the microphone opened");
  if (signal?.aborted) throw stoppedError();

  const url = serverSocketUrl(path);
  const token = await deviceToken();
  if (!url || !token) throw new Error("sign in to the server to use turn detection");
  const socket = new WebSocket(url);
  socket.binaryType = "arraybuffer";
  try {
    await new Promise<void>((resolve, reject) => {
      socket.onopen = () => {
        socket.send(JSON.stringify({ type: "auth", token }));
        resolve();
      };
      socket.onerror = () => reject(new Error("could not reach the turn detector"));
      signal?.addEventListener("abort", () => reject(stoppedError()), { once: true });
    });
  } catch (e) {
    socket.onclose = null;
    socket.close();
    throw e;
  }

  // Watched from here on: the detector can drop the socket while the
  // permission prompt is still up, and that must not look like listening.
  let closed = false;
  let release = () => {};
  const close = () => {
    if (closed) return;
    closed = true;
    // A close we asked for isn't a lost connection.
    socket.onclose = null;
    socket.close();
    release();
  };
  socket.onclose = () => {
    close();
    handlers.onError("lost the connection to the turn detector");
  };
  signal?.addEventListener("abort", close, { once: true });
  const closedError = () =>
    signal?.aborted ? stoppedError() : new Error("lost the connection to the turn detector");
  if (signal?.aborted) {
    close();
    throw stoppedError();
  }

  let stream: MediaStream;
  try {
    // `openMicrophone`'s echo cancellation matters more here than for
    // push-to-talk: the mic stays open while replies play, and without it the
    // reply hears itself.
    stream = await openMicrophone();
  } catch (e) {
    close();
    throw new Error(
      e instanceof Error ? `microphone unavailable: ${e.message}` : "microphone unavailable",
    );
  }
  if (closed) {
    for (const track of stream.getTracks()) track.stop();
    throw closedError();
  }
  // An unplugged mic or a revoked permission ends the track without an error,
  // which would leave the surface showing "Listening…" while hearing nothing.
  for (const track of stream.getTracks()) {
    track.addEventListener(
      "ended",
      () => {
        if (closed) return;
        close();
        handlers.onError("the microphone stopped");
      },
      { once: true },
    );
  }

  let context: AudioContext | null = null;
  let capture: AudioWorkletNode | null = null;
  release = () => {
    if (capture) capture.port.onmessage = null;
    for (const track of stream.getTracks()) track.stop();
    context?.close().catch(() => {});
  };

  try {
    context = new AudioContext();
    // Created after several awaits, so outside the click that started this;
    // a context that starts suspended would capture nothing.
    await context.resume();
    // Served from public/ as a file: Vite would inline a module this small as a
    // data: URL, which the app's CSP (script-src 'self') refuses to load.
    await context.audioWorklet.addModule("/pcm-capture-worklet.js");
    const source = context.createMediaStreamSource(stream);
    capture = new AudioWorkletNode(context, "pcm-capture");
    // A node with no path to the output may never be processed, so route it
    // through a muted gain rather than leaving it dangling.
    const mute = context.createGain();
    mute.gain.value = 0;
    source.connect(capture).connect(mute).connect(context.destination);
  } catch (e) {
    close();
    // A stop closes the context under a pending await, which then rejects.
    if (signal?.aborted) throw stoppedError();
    throw new Error(`could not start audio capture: ${e instanceof Error ? e.message : e}`);
  }
  // The awaits above leave the same window as the permission prompt.
  if (closed) throw closedError();

  const resample = createResampler(context.sampleRate, SPEECH_SAMPLE_RATE);
  let levelSum = 0;
  let levelCount = 0;
  // -Infinity so the first batch reports a level, however soon after page load.
  let lastLevelAt = Number.NEGATIVE_INFINITY;
  capture.port.onmessage = (event: MessageEvent<Float32Array>) => {
    const samples = event.data;
    for (const sample of samples) levelSum += sample * sample;
    levelCount += samples.length;
    const now = performance.now();
    if (now - lastLevelAt >= LEVEL_INTERVAL_MS) {
      handlers.onLevel(Math.sqrt(levelSum / Math.max(1, levelCount)));
      levelSum = 0;
      levelCount = 0;
      lastLevelAt = now;
    }
    if (socket.readyState !== WebSocket.OPEN) return;
    const pcm = toInt16(resample(samples));
    socket.send(pcm);
    handlers.onAudio?.(pcm);
  };

  const onMessage = createTurnMessageHandler(handlers);
  socket.onmessage = (event: MessageEvent<string | ArrayBuffer>) => onMessage(event.data);

  return { close };
}
