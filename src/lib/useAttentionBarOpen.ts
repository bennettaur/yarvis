import { useCallback, useState } from "react";

const BAR_OPEN_KEY = "yarvis.attention.barOpen";

/** Whether the attention bar is open. Kept between sessions; collapsed until the user opens it. */
export function useAttentionBarOpen(): [boolean, (open: boolean) => void] {
  const [open, setOpen] = useState(() => localStorage.getItem(BAR_OPEN_KEY) === "1");
  const set = useCallback((next: boolean) => {
    setOpen(next);
    localStorage.setItem(BAR_OPEN_KEY, next ? "1" : "0");
  }, []);
  return [open, set];
}
