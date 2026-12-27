import { useSyncExternalStore } from "react";
import type { ReviewDraft } from "./drafts";

export interface DraftEdit {
  /** The review workspace's PR the draft is on. */
  prId: string;
  text: string;
  /**
   * The draft as it was when the edit began, or when the user last chose
   * **Keep my edit**. Saving waits while the draft differs from it.
   */
  shown: ReviewDraft;
}

/**
 * Edits in progress, per draft comment id. Every diff tab can post every draft
 * of the PR, so each has to know what another has open.
 */
let edits: ReadonlyMap<string, DraftEdit> = new Map();
const listeners = new Set<() => void>();

function replace(next: ReadonlyMap<string, DraftEdit>): void {
  edits = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function setDraftEdit(draftId: string, edit: DraftEdit): void {
  replace(new Map(edits).set(draftId, edit));
}

export function clearDraftEdit(draftId: string): void {
  if (!edits.has(draftId)) return;
  const next = new Map(edits);
  next.delete(draftId);
  replace(next);
}

export function useDraftEdits(): ReadonlyMap<string, DraftEdit> {
  return useSyncExternalStore(subscribe, () => edits);
}

/** Drops every edit, so tests don't leak them into each other. */
export function resetDraftEdits(): void {
  replace(new Map());
}
