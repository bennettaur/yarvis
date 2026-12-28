import { agentSessionId } from "../components/workspaces/agentTab";
import { sidecarFetch } from "./api";
import { usePolledResource } from "./polledResource";
import type { Resource } from "./resourceCache";

export type WorkKind =
  | "research"
  | "coding"
  | "testing"
  | "shell"
  | "planning"
  | "reviewing"
  | "delegating"
  | "thinking"
  | "idle";

export interface LiveSubagent {
  id: string;
  agentType: string | null;
  work: WorkKind;
  lastAction: string | null;
  model: string | null;
}

/** A running Claude Code session. A null field is one Claude Code hasn't reported. */
export interface LiveSession {
  workspaceId: string;
  workspaceName: string;
  sessionKey: string;
  claudeSessionId: string;
  /** Waiting on a permission prompt. */
  blocked: boolean;
  work: WorkKind | null;
  lastAction: string | null;
  model: string | null;
  contextTokens: number | null;
  contextWindow: number | null;
  subagents: LiveSubagent[];
}

const WORK_ICONS: Record<WorkKind, string> = {
  research: "🔎",
  coding: "📝",
  testing: "🧪",
  shell: "💻",
  planning: "📋",
  reviewing: "👀",
  delegating: "🤝",
  thinking: "💭",
  idle: "💤",
};

export function workLabel(work: WorkKind): string {
  return `${WORK_ICONS[work]} ${work}`;
}

/** What a session is doing in a word or two. */
export function sessionStatus(session: LiveSession): string {
  if (session.blocked) return "✋ waiting for permission";
  return session.work ? workLabel(session.work) : "No activity reported yet";
}

export function runsInAgentTab(session: LiveSession): boolean {
  return session.sessionKey === agentSessionId(session.workspaceId);
}

/** How full the context is, 0 to 100, or null when either number is missing. */
export function contextPercent(session: LiveSession): number | null {
  if (session.contextTokens === null || !session.contextWindow) return null;
  return Math.min(100, Math.round((session.contextTokens / session.contextWindow) * 100));
}

const thousands = (tokens: number) =>
  tokens < 1000 ? String(tokens) : `${Math.round(tokens / 1000)}k`;

/** `84k of 200k tokens (42%)`, or only the tokens when the window isn't known. */
export function contextLabel(session: LiveSession): string | null {
  if (session.contextTokens === null) return null;
  const percent = contextPercent(session);
  const used = thousands(session.contextTokens);
  return percent === null || session.contextWindow === null
    ? `${used} tokens`
    : `${used} of ${thousands(session.contextWindow)} tokens (${percent}%)`;
}

/** Two terminals can run the same Claude session, so its id alone isn't unique. */
export function liveSessionId(session: LiveSession): string {
  return `${session.sessionKey}:${session.claudeSessionId}`;
}

/** The session in one line, for the folded workspace header. */
export function sessionSummary(session: LiveSession): string {
  const count = session.subagents.length;
  const percent = contextPercent(session);
  return [
    sessionStatus(session),
    count > 0 && `${count} subagent${count === 1 ? "" : "s"}`,
    session.model,
    percent !== null && `${percent}% context`,
  ]
    .filter(Boolean)
    .join(" · ");
}

export async function getLiveSessions(workspaceId?: string): Promise<LiveSession[]> {
  const query = workspaceId ? `?workspaceId=${encodeURIComponent(workspaceId)}` : "";
  const res = await sidecarFetch(`/api/workspaces/live-sessions${query}`);
  if (!res.ok) throw new Error(`read live sessions failed: ${res.status}`);
  return res.json();
}

export const LIVE_SESSIONS_POLL_MS = 5_000;

/** The live sessions of one workspace, or of all of them, kept current. */
export function useLiveSessions(workspaceId?: string): Resource<LiveSession[]> {
  return usePolledResource(
    `workspaces:live-sessions:${workspaceId ?? "all"}`,
    () => getLiveSessions(workspaceId),
    LIVE_SESSIONS_POLL_MS,
  );
}
