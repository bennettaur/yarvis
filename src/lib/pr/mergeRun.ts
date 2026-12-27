import { useSyncExternalStore } from "react";

/**
 * The "Merge all" run and its last result. A module-level store, because the
 * run goes on when the user leaves the My PRs tab or opens a PR, and a second
 * one mustn't start when they come back.
 */
export interface MergeRun {
  merging: boolean;
  message: string | null;
  error: string | null;
}

const IDLE: MergeRun = { merging: false, message: null, error: null };
let run = IDLE;
const listeners = new Set<() => void>();

function set(next: MergeRun): void {
  run = next;
  for (const listener of listeners) listener();
}

/** Claims the run. False while another one is going. */
export function startMergeRun(): boolean {
  if (run.merging) return false;
  set({ ...IDLE, merging: true });
  return true;
}

export function finishMergeRun(result: { message: string } | { error: string }): void {
  set({ ...IDLE, ...result });
}

/** For tests, which share this module's state. */
export function resetMergeRun(): void {
  set(IDLE);
}

export function getMergeRun(): MergeRun {
  return run;
}

/**
 * A result is dropped once nothing shows it any more. A run still going keeps
 * its state, so it can report when it ends.
 */
function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    // Waits a moment because StrictMode unsubscribes and subscribes again on mount.
    queueMicrotask(() => {
      if (listeners.size === 0 && !run.merging) run = IDLE;
    });
  };
}

export function useMergeRun(): MergeRun {
  return useSyncExternalStore(subscribe, getMergeRun);
}
