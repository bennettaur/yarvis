import { useSyncExternalStore } from "react";

/**
 * Text being edited, per draft comment id. Every diff tab can post every draft
 * of the PR, so each has to know what another has open.
 */
let edits: ReadonlyMap<string, string> = new Map();
const listeners = new Set<() => void>();

function replace(next: ReadonlyMap<string, string>): void {
  edits = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function setDraftEdit(draftId: string, text: string): void {
  replace(new Map(edits).set(draftId, text));
}

export function clearDraftEdit(draftId: string): void {
  if (!edits.has(draftId)) return;
  const next = new Map(edits);
  next.delete(draftId);
  replace(next);
}

export function useDraftEdits(): ReadonlyMap<string, string> {
  return useSyncExternalStore(subscribe, () => edits);
}

/** Drops every edit, so tests don't leak them into each other. */
export function resetDraftEdits(): void {
  replace(new Map());
}
