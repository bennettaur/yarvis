import type { CcSession } from "./cc";
import { searchMatches } from "./searchMatch";

/** The title, else the first 70 characters of the first prompt, else the id. */
export function ccSessionTitle(session: CcSession): string {
  return session.title ?? session.firstPrompt?.slice(0, 70) ?? session.id ?? "";
}

export interface CcSessionRow {
  key: string;
  session: CcSession;
}

/**
 * The rows the list shows, keeping the sessions whose title, prompts, branch or
 * directory hold every word of `query`. A session with no id, which can't open,
 * is keyed by its place in the list, as nothing else names it.
 */
export function ccSessionRows(sessions: readonly CcSession[], query = ""): CcSessionRow[] {
  return sessions
    .map((session, index) => ({ key: session.id ?? `no-id:${index}`, session }))
    .filter(({ session }) =>
      searchMatches(query, [
        ccSessionTitle(session),
        session.firstPrompt,
        session.lastPrompt,
        session.gitBranch,
        session.cwd,
      ]),
    );
}
