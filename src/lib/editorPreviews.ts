import { useCallback, useSyncExternalStore } from "react";

/**
 * Which markdown files the editor shows rendered rather than as source.
 *
 * Held app-wide for the same reason `fileDrafts` is: a tab switch unmounts the
 * editor, and whatever opens a file can ask for the preview before its tab
 * exists. Keyed by `draftKey`. Like an `editorPlaces` place, the choice outlives
 * the tab. Memory only.
 */

let previews: ReadonlySet<string> = new Set();
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function setEditorPreview(key: string, preview: boolean): void {
  if (previews.has(key) === preview) return;
  const next = new Set(previews);
  if (preview) next.add(key);
  else next.delete(key);
  previews = next;
  for (const listener of listeners) listener();
}

export function useEditorPreview(key: string): boolean {
  const read = useCallback(() => previews.has(key), [key]);
  return useSyncExternalStore(subscribe, read);
}

/** Puts every file back to its source. For tests. */
export function resetEditorPreviews(): void {
  previews = new Set();
  for (const listener of listeners) listener();
}
