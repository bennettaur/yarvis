import { sidecarFetch } from "./api";
import type { WorkKind } from "./liveSessions";
import { usePolledResource } from "./polledResource";
import type { Resource } from "./resourceCache";

/** An agent team's teammate in a tmux pane. A null field is one nothing has reported. */
export interface Teammate {
  /** Its terminal's session id. */
  id: string;
  name: string | null;
  leadSessionKey: string;
  claudeSessionId: string | null;
  cols: number;
  rows: number;
  /** Someone has it scrolled back in tmux, where typing here does nothing. */
  scrolledInTmux: boolean;
  work: WorkKind | null;
  lastAction: string | null;
  model: string | null;
}

export interface Teammates {
  teammates: Teammate[];
  /** A team is running, but the server has no tmux to show it with. */
  tmuxMissing: boolean;
}

export async function getTeammates(workspaceId: string): Promise<Teammates> {
  const res = await sidecarFetch(`/api/workspaces/${encodeURIComponent(workspaceId)}/teammates`);
  if (!res.ok) throw new Error(`read teammates failed: ${res.status}`);
  return res.json();
}

const TEAMMATES_POLL_MS = 3_000;

/** The workspace's running teammates, kept current. */
export function useTeammates(workspaceId: string): Resource<Teammates> {
  return usePolledResource(
    `workspaces:teammates:${workspaceId}`,
    () => getTeammates(workspaceId),
    TEAMMATES_POLL_MS,
  );
}
