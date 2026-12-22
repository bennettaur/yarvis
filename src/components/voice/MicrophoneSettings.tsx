import { useCallback, useEffect, useState } from "react";
import { recordingToSpeechWav } from "../../lib/audioEncoding";
import {
  listMicrophones,
  type Microphone,
  savedMicrophoneId,
  saveMicrophoneId,
} from "../../lib/microphone";
import { usePlayback } from "../../lib/usePlayback";
import { useVoiceRecorder } from "../../lib/useVoiceRecorder";
import LevelBar from "./LevelBar";
import { BUTTON, errorText, FIELD, Field } from "./voiceUi";

const MAX_TEST_MS = 15_000;

/** Picks the microphone this browser records from, and tests it by playing a recording back. */
export default function MicrophoneSettings() {
  const [microphones, setMicrophones] = useState<Microphone[]>([]);
  const [picked, setPicked] = useState(savedMicrophoneId);
  const [error, setError] = useState<string | null>(null);
  const playback = usePlayback();

  const recorder = useVoiceRecorder({
    onUtterance: (audio) => {
      playback.play("test", () => recordingToSpeechWav(audio)).catch((e) => setError(errorText(e)));
    },
    maxUtteranceMs: MAX_TEST_MS,
  });

  const refresh = useCallback(async () => {
    try {
      setMicrophones(await listMicrophones());
    } catch (e) {
      setError(errorText(e));
    }
  }, []);

  useEffect(() => {
    const onChange = () => void refresh();
    navigator.mediaDevices?.addEventListener?.("devicechange", onChange);
    return () => navigator.mediaDevices?.removeEventListener?.("devicechange", onChange);
  }, [refresh]);

  // Read again once a test has opened the mic: the browser hides the
  // microphones' names until the user allows it.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `recording` is the trigger.
  useEffect(() => {
    void refresh();
  }, [refresh, recorder.recording]);

  function pick(id: string): void {
    saveMicrophoneId(id);
    setPicked(id);
  }

  function toggleTest(): void {
    if (recorder.recording) recorder.stop();
    else if (playback.playing) playback.stop();
    else {
      setError(null);
      void recorder.start();
    }
  }

  const problem = error ?? recorder.error;
  const label = recorder.recording
    ? "Stop and play back"
    : playback.playing
      ? "Stop playback"
      : "Test microphone";

  return (
    <div className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/50 p-4">
      <div className="flex flex-wrap items-end gap-3">
        <div className="min-w-64 flex-1">
          <Field label="Microphone">
            <select
              value={picked}
              onChange={(e) => pick(e.target.value)}
              disabled={recorder.recording}
              className={FIELD}
            >
              <option value="">Browser default</option>
              {picked && !microphones.some((m) => m.id === picked) && (
                // An empty list means the browser is hiding the microphones, not that this one is gone.
                <option value={picked}>
                  {microphones.length ? "Saved microphone (not found)" : "Saved microphone"}
                </option>
              )}
              {microphones.map((m, i) => (
                <option key={m.id} value={m.id}>
                  {m.label || `Microphone ${i + 1}`}
                </option>
              ))}
            </select>
          </Field>
        </div>
        <button type="button" onClick={toggleTest} className={BUTTON}>
          {label}
        </button>
      </div>
      {recorder.recording ? (
        <div className="flex flex-wrap items-center gap-3 text-xs text-zinc-400">
          <LevelBar level={recorder.level} />
          <span>
            Listening{recorder.microphone ? ` to ${recorder.microphone}` : ""}. Say something: the
            bar should move.
          </span>
        </div>
      ) : (
        <p className="text-xs text-zinc-600">
          Saved for this browser only. The test records up to 15 seconds and plays it back; nothing
          is sent anywhere.
        </p>
      )}
      {problem && <p className="text-sm text-red-400">{problem}</p>}
    </div>
  );
}
