import { ensureOk, sidecarFetch, streamSSE } from "./api";
import type { QuestionItem } from "./questions";

/**
 * Client for the server's attention stream (`/api/attention`). The store in
 * `attentionStore.ts` drives this — hydrating the pending list, opening the live
 * SSE stream, and patching an item's status as the user reads / dismisses it.
 */

export type AttentionSource = "claude-hook" | "chat-agent" | "system";
export type AttentionKind =
  | "permission"
  | "idle"
  | "completed"
  | "error"
  | "info"
  | "question"
  | "action"
  | "message";

/**
 * The kind of work an item is about, mirroring the server. Listed in the order
 * the stream shows them: review work comes first.
 */
export const ATTENTION_CATEGORIES = ["review", "build", "slack", "general"] as const;
export type AttentionCategory = (typeof ATTENTION_CATEGORIES)[number];
export type AttentionStatus = "pending" | "read" | "resolved" | "dismissed";

/** A verification report's risk level, mirroring the server's `RiskLevel`. */
export type RiskLevel = "low" | "medium" | "high";

/** Where clicking an item should take the user; mirrors the server union. */
export type AttentionNavTarget =
  | { type: "workspace-claude"; workspaceId: string }
  | { type: "workspace"; workspaceId: string }
  /** A specific terminal tab/pane, addressed by its PTY session id. */
  | { type: "terminal"; sessionKey: string; workspaceId?: string }
  /** A specific chat in the Chat tab, or Omni Chat when there is no session. */
  | { type: "chat"; sessionId?: string }
  | { type: "pr"; owner: string; repo: string; number: number }
  | { type: "azure-pr"; org: string; project: string; repo: string; prId: number }
  | { type: "issue"; provider: string; sourceKey: string; externalId: string }
  | { type: "task"; taskId: string }
  | { type: "heads-down" }
  /** An artifact, opened beside the Chat tab. */
  | { type: "artifact"; id: string }
  /** A PR in a review workspace, opened on one of its tabs. */
  | {
      type: "review-workspace";
      workspaceId: string;
      prId: string;
      tab?: "verification" | "since-review";
    }
  /** A factory run, on the Factory page. */
  | { type: "factory"; runId: string }
  /** A verification report, on the Reflect page. */
  | { type: "verification-report"; reportId: string };

export interface AttentionItem {
  id: string;
  seq: number;
  source: AttentionSource;
  sessionKey: string | null;
  workspaceId: string | null;
  kind: AttentionKind;
  category: AttentionCategory;
  title: string;
  body: string | null;
  status: AttentionStatus;
  navTarget: AttentionNavTarget | null;
  /** A prepared PR's verification risk level; null for every other item. */
  risk?: RiskLevel | null;
  /** What the producer attached; a `question` item carries `{ questionId }`. */
  payload?: unknown;
  /** The decision model judged it not worth a notification. */
  quiet?: boolean;
  /** The decision model is still being asked, so the next frame says whether to notify. */
  deciding?: boolean;
  createdAt: string;
  updatedAt: string;
}

/** A frame on the live stream: a changed item, or a keep-alive ping. */
export type AttentionStreamEvent = { type: "item"; item: AttentionItem } | { type: "ping" };

/**
 * Session key prefix of the bell items heads-down mode raises for its questions
 * and approvals (`session_key_for` in the server's `heads_down/attention.rs`).
 */
const HEADS_DOWN_QUESTION_PREFIX = "heads-down:";

/**
 * The heads-down question an item stands for, or null for any other item.
 * A coding agent's `ask_user` can pick its own session key, so its `question`
 * items never count, however their key reads.
 */
export function headsDownQuestionId(item: AttentionItem): string | null {
  if (
    item.source !== "system" ||
    item.kind === "question" ||
    !item.sessionKey?.startsWith(HEADS_DOWN_QUESTION_PREFIX)
  ) {
    return null;
  }
  return item.sessionKey.slice(HEADS_DOWN_QUESTION_PREFIX.length) || null;
}

/**
 * Whether the item is answered in a dialog over the current page rather than by
 * navigating to it: a Claude Code permission prompt for a known session, a
 * coding agent's question, or a heads-down question or approval.
 */
export function hasAnswerDialog(item: AttentionItem): boolean {
  if (item.kind === "question") return true;
  if (headsDownQuestionId(item)) return true;
  return item.kind === "permission" && item.source === "claude-hook" && Boolean(item.sessionKey);
}

/** Lists attention items, optionally filtered by status. Newest-first. */
export async function getAttention(status?: AttentionStatus): Promise<AttentionItem[]> {
  const query = status ? `?status=${status}` : "";
  const res = await sidecarFetch(`/api/attention${query}`);
  await ensureOk(res, "list attention");
  return res.json();
}

/** Moves an item through its lifecycle (read / resolved / dismissed). */
export async function patchAttention(
  id: string,
  status: Exclude<AttentionStatus, "pending">,
): Promise<AttentionItem> {
  const res = await sidecarFetch(`/api/attention/${id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ status }),
  });
  await ensureOk(res, "update attention");
  return res.json();
}

/** Everything a scoped clear covers: one terminal session, or a whole workspace. */
export interface AttentionScope {
  sessionKey?: string;
  workspaceId?: string;
}

/**
 * Moves every pending item in a scope at once — one request for "I'm looking at
 * this workspace now" instead of one per item. Returns the updated items.
 */
export async function clearAttention(
  scope: AttentionScope,
  status: Exclude<AttentionStatus, "pending">,
): Promise<AttentionItem[]> {
  const res = await sidecarFetch("/api/attention/clear", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ ...scope, status }),
  });
  await ensureOk(res, "clear attention");
  return res.json();
}

/**
 * Opens the live SSE stream and yields each parsed frame. `signal` aborts the
 * underlying fetch so the store can tear the stream down on unsubscribe. The
 * stream is forward-only; a client recovers missed events by re-hydrating from
 * `getAttention` on reconnect.
 */
export async function* streamAttention(signal: AbortSignal): AsyncGenerator<AttentionStreamEvent> {
  for await (const data of streamSSE("/api/attention/stream", { signal })) {
    try {
      yield JSON.parse(data) as AttentionStreamEvent;
    } catch (e) {
      // Ignore an unparseable frame rather than killing the stream, but log it.
      console.warn("[attention] dropped unparseable stream frame:", e);
    }
  }
}

/**
 * A Claude Code permission prompt waiting on the user, mirroring the server's
 * `PermissionRequestInfo`. Only answerable while the session's hook is still
 * connected, so it is listed live rather than kept in the attention table.
 */
export interface PermissionRequest {
  id: string;
  sessionKey: string;
  workspaceId: string | null;
  workspaceName: string | null;
  toolName: string;
  toolInput: Record<string, unknown>;
  cwd: string | null;
  permissionMode: string | null;
  lastReply: string | null;
  lastPrompt: string | null;
  /** Why the agent says it is calling one of Yarvis's own MCP tools: its claim, not the user's. */
  purpose: string | null;
  createdAt: string;
}

/**
 * `terminal` leaves the prompt to Claude Code's own dialog in the session.
 * `answer` replies to an AskUserQuestion prompt, keyed by each question's text.
 */
export type PermissionDecision =
  | { behavior: "allow" }
  | { behavior: "answer"; answers: Record<string, string> }
  | { behavior: "deny"; message?: string }
  | { behavior: "terminal" };

/**
 * The questions in a Claude Code AskUserQuestion prompt, or null for any other
 * tool, or an input not shaped the way the question view expects.
 */
export function askedQuestions(request: PermissionRequest): QuestionItem[] | null {
  if (request.toolName !== "AskUserQuestion") return null;
  const { questions } = request.toolInput;
  if (!Array.isArray(questions) || questions.length === 0) return null;
  const isOption = (o: unknown) =>
    typeof o === "object" && o !== null && typeof (o as { label?: unknown }).label === "string";
  const valid = questions.every(
    (q) =>
      typeof q?.question === "string" &&
      (q.options === undefined || (Array.isArray(q.options) && q.options.every(isOption))),
  );
  return valid ? (questions as QuestionItem[]) : null;
}

/** The permission prompts still waiting, oldest first, optionally for one session. */
export async function getPermissionRequests(sessionKey?: string): Promise<PermissionRequest[]> {
  const query = sessionKey ? `?sessionKey=${encodeURIComponent(sessionKey)}` : "";
  const res = await sidecarFetch(`/api/attention/permissions${query}`);
  await ensureOk(res, "list permission requests");
  return res.json();
}

/**
 * Answers a waiting prompt. Resolves false when it was no longer waiting —
 * answered in the terminal, or the session moved on.
 */
export async function decidePermission(id: string, decision: PermissionDecision): Promise<boolean> {
  const res = await sidecarFetch(`/api/attention/permissions/${encodeURIComponent(id)}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(decision),
  });
  if (res.status === 410) return false;
  await ensureOk(res, "answer permission request");
  return true;
}
