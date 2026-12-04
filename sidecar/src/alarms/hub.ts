/**
 * Changes to the alarm list made in this process. The app's stream and the
 * scheduler live in yarvis-server, which hears of a chat tool's change from
 * a trigger on the `alarms` table (`server/crates/yarvis-server/src/db_notify.rs`),
 * not from here.
 */
export type AlarmStreamEvent = { type: "changed" } | { type: "ping" };

type Listener = (event: AlarmStreamEvent) => void;

const listeners = new Set<Listener>();

/** Fans an event out to every listener. Never throws to the caller. */
export function publish(event: AlarmStreamEvent): void {
  for (const listener of listeners) {
    try {
      listener(event);
    } catch (e) {
      console.error("[alarms] stream listener failed:", e instanceof Error ? e.message : e);
    }
  }
}

export function subscribe(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
