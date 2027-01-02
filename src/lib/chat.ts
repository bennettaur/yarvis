import { ensureOk, sidecarFetch, streamSSE } from "./api";
import type { DecisionReview } from "./decisionModel";
import type { ReasoningEffort } from "./effort";

/**
 * Built-in providers use their bare name; user-configured proxies are
 * namespaced as `custom:<provider-id>`. The frontend treats the id as opaque.
 */
export type ProviderId = string;

/** What a model can be asked to do; mirrors the server's `ModelCapability`. */
export type ModelCapability =
  "chat" | "stt" | "tts" | "vision" | "embed" | "decision" | "reasoning";

export interface ModelInfo {
  id: string;
  capabilities: ModelCapability[];
  /** Estimated tokens past which a chat on this model is summarized; absent uses the global setting. */
  compactAtTokens?: number;
}

export interface ProviderInfo {
  id: ProviderId;
  label: string;
  /**
   * Narrowed to the capability that was asked for. A provider can serve models
   * that are no use to the caller — a TTS model has no completion to give — so
   * a picker never sees the whole catalogue.
   */
  models: ModelInfo[];
  available: boolean;
  /** Present (and true) when the entry was contributed by a custom provider. */
  custom?: boolean;
}

export interface ChatSession {
  id: string;
  title: string | null;
  createdAt: string;
  updatedAt: string;
}

/**
 * Provenance for a message, mirrored from the server's `ChatMessageMetadata`.
 * Null/absent for messages composed in the app; set by the Telegram bot to mark
 * Telegram-originated messages and record the sender.
 */
export interface ChatMessageMetadata {
  source?: "telegram" | "voice" | "browser" | "meeting" | "scheduled-task";
  telegramUserId?: number;
  telegramUsername?: string;
  telegramFirstName?: string;
}

/**
 * One tool the assistant ran during a turn, mirrored from the server's
 * `ToolActivity`. Persisted on the assistant message that concluded the turn,
 * so a reloaded thread still shows what it did rather than only what it said.
 */
export interface ToolActivity {
  id: string;
  name: string;
  server?: string;
  args?: unknown;
  status: "pending" | "ok" | "error" | "denied";
  result?: string;
  durationMs?: number;
}

export interface ChatMessage {
  id: string;
  sessionId: string;
  role: string;
  content: string;
  metadata?: ChatMessageMetadata | null;
  toolCalls?: ToolActivity[] | null;
  createdAt: string;
}

/** A message as rendered in a thread: its persisted role, text and provenance. */
export interface ThreadMessage {
  /** The persisted message id. Absent until the thread has re-read the transcript. */
  id?: string;
  role: string;
  content: string;
  metadata?: ChatMessageMetadata | null;
  /** What the assistant ran while producing this reply, in order. */
  activity?: ToolActivity[];
  /** The model's reasoning for this turn, when it returned any. Not persisted. */
  reasoning?: string;
}

/**
 * The label shown above a message. Telegram-originated messages are marked as
 * such and identified by the sender's @username, name, or id, so they're
 * distinguishable from messages composed in the app.
 */
export function messageLabel(role: string, metadata?: ChatMessageMetadata | null): string {
  // A spoken turn is worth marking in the transcript: it was transcribed rather
  // than typed, so a word that looks wrong probably was misheard.
  if (metadata?.source === "voice") return `${role} · spoken`;
  if (metadata?.source === "browser") return `${role} · Chrome`;
  // Captured from a tab: anyone in the meeting may have said it.
  if (metadata?.source === "meeting") return "Meeting";
  // Stored with the user role, but the assistant wrote it for itself.
  if (metadata?.source === "scheduled-task") return "Yarvis · scheduled task";
  if (metadata?.source === "telegram") {
    const who =
      (metadata.telegramUsername && `@${metadata.telegramUsername}`) ||
      metadata.telegramFirstName ||
      (metadata.telegramUserId != null ? String(metadata.telegramUserId) : "");
    return who ? `Telegram · ${who}` : "Telegram";
  }
  return role;
}

export interface ChatEvent {
  type:
    | "delta"
    | "reasoning"
    | "tool_call"
    | "tool_result"
    | "done"
    | "error"
    | "attention"
    | "tool_approval_request"
    // Sent on a quiet stream so the connection isn't closed as idle; carries nothing.
    | "ping";
  text?: string;
  message?: string;
  /** `error`: the full redacted diagnosis (status, endpoint, provider body). */
  detail?: string;
  /** `done`: why the model stopped, and how many steps the turn took. */
  finishReason?: string;
  steps?: number;
  /**
   * `attention`: why the agent needs the user. `tool_approval_request`: why the
   * assistant says it is making the call, null when it gave no reason.
   */
  reason?: string | null;
  /** `tool_approval_request`: the id to approve or deny with. Not the `tool_call` event's id. */
  id?: string;
  /** `tool_approval_request`: the tool's registry id, for a standing "always allow". */
  toolId?: string;
  /** `tool_approval_request`: the MCP tool's content hash when the call was made. */
  contentHash?: string;
  /** `tool_approval_request`: the decision model's verdict, when it was asked. */
  decisionReview?: DecisionReview;
  /** `tool_approval_request`: the title of the workspace a send goes to, or the id when the server finds no title. */
  workspace?: string;
  /** `tool_approval_request` and `tool_call`: the tool, its server, its arguments. */
  name?: string;
  server?: string;
  args?: unknown;
  /** `tool_result`: how the call ended, a short rendering of it, and how long it took. */
  status?: ToolActivity["status"];
  result?: string;
  durationMs?: number;
}

/** A pending MCP tool call awaiting the user's approve/deny decision. */
export interface PendingApproval {
  /** The id to answer with. */
  id: string;
  /** The tool's registry id (`mcp:<serverId>:<tool>`), for "always allow". */
  toolId?: string;
  /** The MCP tool's content hash, so nothing is saved for a definition not shown here. */
  contentHash?: string;
  name: string;
  server: string;
  args: unknown;
  /** Why the assistant says it is making the call: its own account, not the user's request. */
  reason: string | null;
  decisionReview?: DecisionReview;
  /** The workspace a send goes to, named by the server rather than by the call. */
  workspace?: string;
}

/**
 * Providers and the models they serve. Defaults to chat-capable models, which
 * is what every caller of this function is picking between.
 */
export async function listProviders(capability: ModelCapability = "chat"): Promise<ProviderInfo[]> {
  const res = await sidecarFetch(`/api/chat/providers?capability=${capability}`);
  await ensureOk(res, "providers");
  return res.json();
}

export async function listSessions(): Promise<ChatSession[]> {
  const res = await sidecarFetch("/api/chat/sessions");
  await ensureOk(res, "sessions");
  return res.json();
}

export async function createSession(title?: string): Promise<ChatSession> {
  const res = await sidecarFetch("/api/chat/sessions", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ title: title ?? null }),
  });
  await ensureOk(res, "create session");
  return res.json();
}

const SESSION_DELETED_EVENT = "yarvis:chat-session-deleted";

/** Deletes a chat for good, then tells every surface that may be showing it. */
export async function deleteSession(sessionId: string): Promise<void> {
  const res = await sidecarFetch(`/api/chat/sessions/${sessionId}`, { method: "DELETE" });
  // Already deleted from another client, which is what the user wants.
  if (res.status !== 404) await ensureOk(res, "delete chat");
  window.dispatchEvent(new CustomEvent(SESSION_DELETED_EVENT, { detail: sessionId }));
}

/** Calls `cb` with the id of each chat deleted in this window. Returns the unsubscribe. */
export function onSessionDeleted(cb: (sessionId: string) => void): () => void {
  const listener = (e: Event) => cb((e as CustomEvent<string>).detail);
  window.addEventListener(SESSION_DELETED_EVENT, listener);
  return () => window.removeEventListener(SESSION_DELETED_EVENT, listener);
}

export async function getMessages(sessionId: string): Promise<ChatMessage[]> {
  const res = await sidecarFetch(`/api/chat/sessions/${sessionId}/messages`);
  await ensureOk(res, "messages");
  return res.json();
}

export interface ChatRequest {
  sessionId: string;
  message: string;
  provider: ProviderId;
  model: string;
  /** Optional snapshot of the screen the user summoned the chat from. */
  context?: string;
  /**
   * Set by the Voice tab to mark a turn the user spoke rather than typed. The
   * server puts the irreversible tools behind a confirmation for those, since
   * a transcript was never proof-read.
   */
  source?: "voice";
  /** Ask the provider to stream the model's reasoning, where it supports it. */
  reasoning?: boolean;
  /** How hard the model should think, for a model tagged `reasoning`. */
  effort?: ReasoningEffort;
  /** Restart from this persisted user message: it and everything after it are dropped first. */
  rewindTo?: string;
}

/**
 * Responds to a pending MCP tool-call approval mid-stream. False when the call
 * was no longer waiting, because it was already answered or timed out.
 */
export async function respondToToolApproval(id: string, approved: boolean): Promise<boolean> {
  const res = await sidecarFetch(`/api/chat/approvals/${encodeURIComponent(id)}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ approved }),
  });
  await ensureOk(res, "approval");
  return (await res.json()).delivered;
}

/**
 * Streams one agent turn. Passing a `signal` lets the caller end it early —
 * aborting the fetch disconnects the SSE stream, which the server treats as
 * the client going away and uses to cancel the upstream model call, so a
 * stopped turn stops costing tokens instead of running to completion unseen.
 */
export async function* streamChat(
  req: ChatRequest,
  options: { signal?: AbortSignal } = {},
): AsyncGenerator<ChatEvent> {
  for await (const data of streamSSE("/api/chat", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(req),
    signal: options.signal,
  })) {
    yield JSON.parse(data) as ChatEvent;
  }
}

/** How much room one chat turn gets, as Settings edits it. */
export interface ChatConfig {
  maxSteps: number;
  /** Null leaves the provider's own output limit in place. */
  maxOutputTokens: number | null;
  /** How much of each tool result the chat keeps to show; the model sees all of it. */
  toolResultChars: number;
  /** Estimated history size, in tokens, past which older messages are summarized. */
  compactAtTokens: number;
}

export async function getChatConfig(): Promise<ChatConfig> {
  const res = await sidecarFetch("/api/chat/config");
  await ensureOk(res, "load chat settings");
  return (await res.json()).config;
}

export async function saveChatConfig(input: ChatConfig): Promise<ChatConfig> {
  const res = await sidecarFetch("/api/chat/config", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  await ensureOk(res, "save chat settings");
  return (await res.json()).config;
}
