import type { HeadsDownQuestion, HeadsDownState, ListedWorkStream } from "./headsDown";
import type { WorkspaceNames } from "./workspaceMentions";

/**
 * Keys for `useArmed`, covering what the Heads down page's cards say and where
 * they sit. A button counts only once its key has stayed the same for a moment.
 * Text the user is typing is left out, since that moves nothing under the pointer.
 */

/** How long cards ignore clicks after they change, so a double click can't answer the next one. */
export const CARD_ARMING_MS = 400;

export function questionCardsKey(shown: {
  questions: HeadsDownQuestion[];
  /** The header above the cards; its focus, pause and stop time set its height. */
  state: HeadsDownState | null;
  loadError: string | null;
  allowError: string | null;
  /** The errors shown in the header and on the cards, by what they are on. */
  cardErrors: Record<string, string | null>;
  workspaceNames: WorkspaceNames;
}): string {
  const { questions, state, loadError, allowError, cardErrors, workspaceNames } = shown;
  return JSON.stringify([
    questions,
    state && [state.run, state.model],
    loadError,
    allowError,
    cardErrors,
    [...workspaceNames].sort(([a], [b]) => a.localeCompare(b)),
  ]);
}

/** The same for the work streams, which sit under the question cards and the auto-approvals. */
export function streamCardsKey(
  questionCards: string,
  autoApprovals: HeadsDownQuestion[],
  streams: ListedWorkStream[],
): string {
  return JSON.stringify([
    questionCards,
    autoApprovals.map((a) => [a.id, a.action, a.answer]),
    // Neither time is on the card, and a pass moves both without changing what it says.
    streams.map(({ updatedAt: _updatedAt, links, ...stream }) => [
      stream,
      links.map(({ observedAt: _observedAt, ...link }) => link),
    ]),
  ]);
}
