import { useEffect, useRef, useState } from "react";
import { acknowledgeAlarm, snoozeAlarm } from "../lib/alarmStore";
import type { Alarm } from "../lib/alarms";
import { openExternal } from "../lib/url";
import { AUTO_OPEN_ARMING_MS, useArmed, useFocusOnShow } from "../lib/useArmed";

/**
 * Full-screen takeover shown when an alarm fires. Only one alarm is shown at a
 * time; `remaining` counts the others still waiting behind it so dealing with
 * this one visibly hands over to the next rather than looking like a no-op.
 *
 * The actions go through the alarm store, which refreshes the list and drops
 * this alarm from the takeover queue — that is what unmounts the overlay, so
 * there is no "done" left for the parent to act on.
 */
export default function AlarmOverlay({
  alarm,
  remaining,
  armingMs = AUTO_OPEN_ARMING_MS,
}: {
  alarm: Alarm;
  remaining: number;
  /** How long the buttons stay disabled after the takeover appears. */
  armingMs?: number;
}) {
  // It covers whatever the user is doing, so a click or keypress already on its
  // way mustn't silence an alarm they haven't seen.
  const armed = useArmed(alarm.id, armingMs);
  const dialogRef = useRef<HTMLDivElement>(null);
  useFocusOnShow(dialogRef, alarm.id);

  const [secondsPast, setSecondsPast] = useState(
    Math.max(0, Math.floor((Date.now() - alarm.fireAtMs) / 1000)),
  );

  useEffect(() => {
    const t = setInterval(
      () => setSecondsPast(Math.max(0, Math.floor((Date.now() - alarm.fireAtMs) / 1000))),
      1000,
    );
    return () => clearInterval(t);
  }, [alarm.fireAtMs]);

  const escalated = secondsPast >= 60;
  // The ringing stops either way; this says the choice wasn't recorded, so a
  // snooze, say, won't ring again unless the user tries once more.
  const [error, setError] = useState<string | null>(null);
  const act = async (action: () => Promise<void>) => {
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(
        `Couldn't reach Yarvis to record that (${e instanceof Error ? e.message : String(e)}). Try again.`,
      );
    }
  };

  return (
    <div
      ref={dialogRef}
      tabIndex={-1}
      role="alertdialog"
      aria-modal="true"
      aria-label={`Alarm: ${alarm.label}`}
      // Above the z-[60] dialogs: armed underneath one, it would be live the
      // moment that one closed.
      className={`fixed inset-0 z-[70] flex flex-col items-center justify-center gap-8 outline-none ${
        escalated ? "animate-pulse bg-red-950" : "bg-zinc-950"
      }`}
    >
      <div className="text-sm uppercase tracking-[0.3em] text-zinc-400">Alarm</div>
      <div className="max-w-2xl px-8 text-center text-5xl font-semibold text-zinc-50">
        {alarm.label}
      </div>
      {escalated && (
        <div className="text-red-300">Overdue by {secondsPast}s — please acknowledge</div>
      )}
      {remaining > 0 && (
        <div className="text-zinc-400">
          {remaining} more {remaining === 1 ? "alarm" : "alarms"} waiting behind this one
        </div>
      )}
      {error && (
        <div role="alert" className="max-w-xl px-8 text-center text-sm text-red-300">
          {error}
        </div>
      )}
      <div className="flex gap-4">
        {alarm.meetLink && (
          <button
            type="button"
            disabled={!armed}
            onClick={() => {
              openExternal(alarm.meetLink);
              void act(() => acknowledgeAlarm(alarm.id));
            }}
            className="rounded-lg bg-emerald-600 px-8 py-3 text-lg font-medium hover:bg-emerald-700 disabled:opacity-50"
          >
            Join meeting
          </button>
        )}
        <button
          type="button"
          disabled={!armed}
          onClick={() => void act(() => acknowledgeAlarm(alarm.id))}
          className="rounded-lg bg-indigo-600 px-8 py-3 text-lg font-medium hover:bg-indigo-500 disabled:opacity-50"
        >
          Acknowledge
        </button>
        <button
          type="button"
          disabled={!armed}
          onClick={() => void act(() => snoozeAlarm(alarm.id, 5))}
          className="rounded-lg border border-zinc-600 px-8 py-3 text-lg text-zinc-200 hover:bg-zinc-800 disabled:opacity-50"
        >
          Snooze 5 min
        </button>
      </div>
    </div>
  );
}
