import { useEffect } from "react";
import { useAlarmTakeoverQueue } from "../lib/alarmStore";
import { primeAlarmAudio, ringsNatively, syncBrowserAlarms } from "../lib/browserAlarmRinger";
import AlarmOverlay from "./AlarmOverlay";

/**
 * Drives the full-screen takeover from the alarm store's queue. Several alarms
 * set for the same time all fire in one scheduler tick, so they are shown one
 * at a time, oldest first — the store drops each as it's acknowledged, snoozed,
 * or cancelled, and the next one takes the screen.
 *
 * Reads the takeover queue rather than the ringing list: an alarm left unhandled
 * by a previous run is still worth listing on the alarms page, but must not
 * hijack the screen at launch.
 */
export default function AlarmTakeover({ armingMs }: { armingMs?: number }) {
  const queue = useAlarmTakeoverQueue();
  // The desktop apps ring natively when an alarm fires; a browser tab has to
  // ring itself.
  const mustRingItself = !ringsNatively();
  useEffect(() => {
    if (mustRingItself) primeAlarmAudio();
  }, [mustRingItself]);
  useEffect(() => {
    if (mustRingItself) syncBrowserAlarms(queue);
  }, [mustRingItself, queue]);
  // Stops ringing on unmount only. A cleanup on the sync effect would run on
  // every queue change and send the notifications again.
  useEffect(() => () => syncBrowserAlarms([]), []);

  const active = queue[0];
  if (!active) return null;

  // Keyed so advancing to the next alarm remounts the overlay and its
  // "overdue by" timer restarts against that alarm's own fire time.
  return (
    <AlarmOverlay key={active.id} alarm={active} remaining={queue.length - 1} armingMs={armingMs} />
  );
}
