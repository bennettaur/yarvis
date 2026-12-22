import { type RefObject, useEffect, useState } from "react";

/**
 * The arming delay for a pop-up that opened by itself. A click already on its way
 * to whatever was under the pointer takes longer to stop than a double click.
 */
export const AUTO_OPEN_ARMING_MS = 1_200;

/**
 * Whether the prompt identified by `key` has been on screen for `ms`. It is
 * false on the first render of every new key, and again after `key` goes to
 * null and back, so a prompt that reappears waits again. `ms <= 0` arms at once.
 *
 * @param key Identifies what is shown, such as an attention item id; null when nothing is.
 * @param ms How long to wait after `key` appears.
 */
export function useArmed(key: string | null, ms: number): boolean {
  const [armedKey, setArmedKey] = useState<string | null>(null);
  useEffect(() => {
    if (key === null || ms <= 0) return;
    const timer = setTimeout(() => setArmedKey(key), ms);
    return () => {
      clearTimeout(timer);
      setArmedKey(null);
    };
  }, [key, ms]);
  if (key === null) return false;
  return ms <= 0 || armedKey === key;
}

/**
 * Moves keyboard focus to a pop-up each time `key` changes, so typing that was
 * under way stops reaching whatever it covers. Give it the dialog itself (with
 * `tabIndex={-1}`), never a button, or a Return or Space would press it.
 */
export function useFocusOnShow(ref: RefObject<HTMLElement | null>, key: string | null): void {
  useEffect(() => {
    if (key !== null) ref.current?.focus();
  }, [ref, key]);
}
