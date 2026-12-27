import { useLivePass } from "../headsDown/useLivePass";

/**
 * Reads what a heads-down pass changes again whenever one does something. A
 * component of its own, so a pass streaming its text re-renders only this.
 */
export default function PassRefresh({ onChanged }: { onChanged: () => void }) {
  useLivePass(onChanged);
  return null;
}
