import { useCallback, useState } from "react";

const BAR_OPEN_KEY = "yarvis.attention.barOpen";

/** Below this the bar covers the page instead of sitting beside it (`max-md` in AttentionPanel). */
const NARROW_WINDOW = "(max-width: 767px)";

/** Whether the attention bar is open. Kept between sessions; collapsed until the user opens it. */
export function useAttentionBarOpen() {
  const [open, setOpenState] = useState(() => localStorage.getItem(BAR_OPEN_KEY) === "1");
  const setOpen = useCallback((next: boolean) => {
    setOpenState(next);
    localStorage.setItem(BAR_OPEN_KEY, next ? "1" : "0");
  }, []);
  /** For when the user goes to a page the bar would hide. */
  const collapseIfCoveringPage = useCallback(() => {
    if (window.matchMedia(NARROW_WINDOW).matches) setOpen(false);
  }, [setOpen]);
  return { open, setOpen, collapseIfCoveringPage };
}
