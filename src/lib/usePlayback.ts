import { useCallback, useEffect, useRef, useState } from "react";
import { playAudioBlob } from "./audioPlayback";

export interface Playback {
  /** The key of the clip loading or playing, so its button can offer Stop. */
  playing: string | null;
  /**
   * Loads a clip and plays it to the end, replacing any clip already playing.
   * Rejects when it can't be loaded or played; being stopped is not a failure.
   */
  play: (key: string, load: () => Promise<Blob>) => Promise<void>;
  stop: () => void;
}

/** Plays one clip at a time, and stops it when the component goes away. */
export function usePlayback(): Playback {
  const [playing, setPlaying] = useState<string | null>(null);
  const currentRef = useRef<AbortController | null>(null);

  const stop = useCallback(() => {
    currentRef.current?.abort();
    currentRef.current = null;
    setPlaying(null);
  }, []);

  const play = useCallback(
    async (key: string, load: () => Promise<Blob>) => {
      stop();
      const current = new AbortController();
      currentRef.current = current;
      setPlaying(key);
      try {
        await playAudioBlob(await load(), current.signal);
      } catch (e) {
        if (!current.signal.aborted) throw e;
      } finally {
        if (currentRef.current === current) stop();
      }
    },
    [stop],
  );

  useEffect(() => stop, [stop]);

  return { playing, play, stop };
}
