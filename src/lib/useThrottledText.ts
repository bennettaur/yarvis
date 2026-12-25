import { useCallback, useEffect, useRef, useState } from "react";

const STREAM_PUBLISH_MS = 100;

/**
 * A growing string, passed on at most once per `STREAM_PUBLISH_MS`, for views
 * that parse all of it on each change. Text that doesn't continue what was last
 * passed on (cleared, or another reply's) goes through at once.
 */
export function useThrottledText(text: string): string {
  const [shown, setShown] = useState(text);
  const latest = useRef(text);
  latest.current = text;
  const published = useRef(text);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const cancelTimer = useCallback(() => {
    clearTimeout(timer.current);
    timer.current = undefined;
  }, []);

  const publish = useCallback(() => {
    published.current = latest.current;
    setShown(latest.current);
    timer.current = setTimeout(() => {
      timer.current = undefined;
      if (latest.current !== published.current) publish();
    }, STREAM_PUBLISH_MS);
  }, []);

  useEffect(() => {
    const continues = text !== "" && text.startsWith(published.current);
    if (!continues) {
      cancelTimer();
      // No timer for empty text, so the next reply's first words are published at once.
      if (!text) {
        setShown("");
        return;
      }
    }
    if (timer.current === undefined) publish();
  }, [text, cancelTimer, publish]);

  useEffect(() => cancelTimer, [cancelTimer]);

  // The effect runs after render, so don't show the old reply for that one frame.
  return shown && text.startsWith(shown) ? shown : text;
}
