import { ensureOk, sidecarFetch, streamSSE } from "./api";
import type { ToolActivity } from "./chat";
import type { DecisionReview } from "./decisionModel";

/**
 * Client for heads-down mode (`/api/heads-down`) and the work streams it
 * pushes (`/api/work-streams`). Types mirror the server's rows.
 */

export interface HeadsDownRun {
  id: string;
  focus: string | null;
  status: "active" | "stopped";
  startedAt: string;
  stoppedAt: string | null;
  /** Set while the user has paused it: no passes run until they resume. */
  pausedAt: string | null;
  /** When it stops on its own, if the user set a time. */
  stopAt: string | null;
}

/** What model calls used. Shown for information only: nothing acts on it. */
export interface TokenUsage {
  /** Includes `cacheReadTokens`. */
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  /** An estimate from list prices. Null when a model has no price in Yarvis. */
  costUsd: number | null;
  models: string[];
  steps: number;
  /** The slowest turn's. Null when no turn got an answer. */
  firstTokenMs: number | null;
  /** The most on any one step. */
  toolsOffered: number;
}

const compactNumber = new Intl.NumberFormat("en-US", {
  notation: "compact",
  maximumFractionDigits: 1,
});

export const formatTokens = (tokens: number) => `${compactNumber.format(tokens)} tokens`;

/** Such as "1.2M tokens · ~$0.84". */
export function describeUsage(usage: TokenUsage): string {
  const tokens = formatTokens(usage.inputTokens + usage.outputTokens);
  if (usage.costUsd === null) return tokens;
  return `${tokens} · ${usage.costUsd < 0.01 ? "under $0.01" : `~$${usage.costUsd.toFixed(2)}`}`;
}

export function usageDetail(usage: TokenUsage): string {
  const n = compactNumber.format;
  const firstToken =
    usage.firstTokenMs === null
      ? ""
      : `, first token within ${(usage.firstTokenMs / 1000).toFixed(1)}s`;
  return [
    `${n(usage.inputTokens)} in (${n(usage.cacheReadTokens)} from cache), ${n(usage.outputTokens)} out`,
    `${usage.models.join(", ")}: ${usage.steps} step${usage.steps === 1 ? "" : "s"}, up to ${usage.toolsOffered} tools offered${firstToken}`,
  ].join("\n");
}

export interface HeadsDownPass {
  id: string;
  runId: string;
  chatSessionId: string | null;
  startedAt: string;
  finishedAt: string | null;
  notes: string | null;
  sleepMinutes: number | null;
  sleepReason: string | null;
  error: string | null;
  /** How many tool calls the pass made. Only on the pass list. */
  callCount?: number;
  /**
   * The calls that failed, with the start of their error, and those whose
   * result never came back (`noResult`). Only on the pass list.
   */
  failedCalls?: { name: string; server: string | null; error: string | null; noResult?: boolean }[];
  /** Null when nothing was recorded. Only on the pass list. */
  usage?: TokenUsage | null;
}

export interface HeadsDownState {
  run: HeadsDownRun | null;
  lastPass: HeadsDownPass | null;
  nextPassAt: string | null;
  openQuestionCount: number;
  /** Passes started since local midnight, in any run. */
  passesToday: number;
  /** What those passes used. Null when nothing was recorded. */
  usageToday: TokenUsage | null;
  /** The daily pass limit; null for none. */
  maxPassesPerDay: number | null;
  /** The model passes run on: the one saved in settings, or the default chat model. Null when none is usable. */
  model: { provider: string; model: string; source: "saved" | "default" } | null;
}

export interface HeadsDownQuestion {
  id: string;
  kind: "question" | "approval";
  streamId: string | null;
  question: string;
  situation: string | null;
  options: string[];
  action: string | null;
  toolArgs: unknown;
  /** The definition of the MCP tool the approval is for. Null when there was none to record. */
  toolHash: string | null;
  /** The decision model's verdict on an approval's call, when it was asked. */
  decisionReview?: DecisionReview | null;
  status: "open" | "answered" | "dismissed";
  choice: string | null;
  answer: string | null;
  /** Null on questions not yet answered. */
  answeredBy: "user" | "decision-model" | null;
  createdAt: string;
  answeredAt: string | null;
}

export interface HeadsDownMessage {
  id: string;
  body: string;
  createdAt: string;
  seenAt: string | null;
  /** The work stream it was left on; null when it is for the whole run. */
  streamId: string | null;
}

export interface WorkingHours {
  days: number[];
  start: string;
  end: string;
}

export interface HeadsDownConfig {
  minSleepMinutes: number;
  maxSleepMinutes: number;
  idleSleepMinutes: number;
  workingHours: WorkingHours | null;
  userAwayAfterMinutes: number;
  /** How long one pass may run before it is stopped. */
  passTimeoutMinutes: number;
  provider: string | null;
  model: string | null;
  /** The user's standing rules for every pass on this machine. Null for none. */
  guidance: string | null;
  /** The most routines one pass takes on. 0 turns them off. */
  maxRoutinesPerPass: number;
  /** How long a ship stream watches production after its deploy, in minutes. */
  shipMonitorWindowMinutes: number;
  /** How often it looks while watching, in minutes. */
  shipCheckEveryMinutes: number;
  /** Start a run whenever none is going, including after a restart. Stopping turns it off. */
  alwaysOn: boolean;
  /** Hours every day when passes are rarer and routines can opt out. Null for none. */
  nightShift: NightShift | null;
  nightShiftMinSleepMinutes: number;
  /** The most passes in one day. Null for no limit. */
  maxPassesPerDay: number | null;
}

export interface NightShift {
  start: string;
  end: string;
}

export type MergeRisk = "low" | "medium" | "high" | "unknown";

const MERGE_RISKS: readonly MergeRisk[] = ["low", "medium", "high", "unknown"];

/** A merge a pass announced, carried on its attention item's payload. */
export interface MergeAnnouncement {
  /** "owner/repo", or empty when the merge call didn't name one. */
  repo: string;
  /** Null for an instruction to a workspace's session that mentions merging, where the PR isn't known. */
  number: number | null;
  workspaceId?: string | null;
  /** The PR's own title, as the pass read it. */
  title?: string | null;
  /** The pass's own judgment; "unknown" when it merged without announcing it first. */
  risk: MergeRisk;
  why: string;
}

/** The merge an attention item announces, if it is a heads-down merge alert. */
export function mergeAnnouncementOf(item: {
  source: string;
  sessionKey: string | null;
  payload?: unknown;
}): MergeAnnouncement | null {
  if (item.source !== "system" || !item.sessionKey?.startsWith("heads-down-merge:")) return null;
  const merge = (item.payload as { headsDownMerge?: MergeAnnouncement } | null)?.headsDownMerge;
  if (!merge || !MERGE_RISKS.includes(merge.risk)) return null;
  return typeof merge.number === "number" || merge.number === null ? merge : null;
}

/**
 * An unresolved review thread on a PR heads-down mode wants to merge, as
 * the server's `features/heads_down/merge_feedback.rs` sends it. Author and body are
 * third-party text.
 */
export interface FeedbackThread {
  path: string | null;
  line: number | null;
  /** True when the code the thread was left on has since changed. */
  outdated: boolean;
  author: string;
  body: string;
  /** How many replies follow the first comment. */
  replies: number;
}

export interface PrFeedback {
  repo: string;
  number: number;
  title: string | null;
  workspaceId: string | null;
  /** True once heads-down mode told the workspace's session to address the feedback. */
  handedOff: boolean;
  /** The first few unresolved threads; `threadCount` counts them all. */
  threads: FeedbackThread[];
  threadCount: number;
  /** True when the provider couldn't return every thread. */
  threadsTruncated: boolean;
  changesRequestedBy: string[];
  /** True when some of the feedback may be from outside the repo, so it wasn't handed to the workspace. */
  fromOutsiders: boolean;
}

/** A merge held back for open review feedback, waiting on the user's approval. */
export interface MergeReview {
  questionId: string;
  prs: PrFeedback[];
  /** Why the feedback couldn't be checked, when it couldn't. */
  unchecked: string | null;
  /**
   * The text the call would type into a workspace's session, when it types
   * any. An instruction that only mentions merging is held like one that
   * merges, so the modal shows it.
   */
  instruction?: string;
  decisionReview?: DecisionReview;
}

/** The held merge an attention item asks about, if it is one. */
export function mergeReviewOf(item: {
  source: string;
  sessionKey: string | null;
  kind: string;
  payload?: unknown;
}): MergeReview | null {
  if (item.source !== "system" || item.kind !== "permission") return null;
  if (!item.sessionKey?.startsWith("heads-down:")) return null;
  const review = (item.payload as { headsDownMergeReview?: MergeReview } | null)
    ?.headsDownMergeReview;
  if (!review || typeof review.questionId !== "string" || !Array.isArray(review.prs)) return null;
  const wellFormed = review.prs.every(
    (pr) =>
      typeof pr?.repo === "string" &&
      typeof pr.number === "number" &&
      Array.isArray(pr.threads) &&
      Array.isArray(pr.changesRequestedBy),
  );
  return wellFormed ? review : null;
}

export type WorkStreamStatus =
  | "active"
  | "waiting-on-user"
  | "waiting-on-others"
  | "done"
  | "dropped";

export type WorkStreamLinkRef =
  | { kind: "ticket"; provider: "github" | "jira" | "azure-boards"; key: string; url?: string }
  | { kind: "workspace"; workspaceId: string }
  | { kind: "pr"; provider: "github" | "azure"; url: string }
  | { kind: "message"; channel: string; conversation: string; messageRef: string; author?: string }
  | {
      kind: "review-request";
      channel: string;
      conversation: string;
      messageRef: string;
      sentAt: string;
      prUrl?: string;
      tagged?: string[];
    };

export interface WorkStreamLink {
  id: string;
  kind: WorkStreamLinkRef["kind"];
  ref: WorkStreamLinkRef;
  title: string | null;
  state: string | null;
  observedAt: string | null;
}

/** The stages a ship stream goes through, in order. Mirrors the server's `ShipStage`. */
export const SHIP_STAGES = [
  "ci",
  "reviewer",
  "feedback",
  "staging_test",
  "merge",
  "deploy",
  "monitor_deploy",
  "monitor_production",
  "test_production",
  "done",
] as const;

export type ShipStage = (typeof SHIP_STAGES)[number];

/** Mirrors `stage_label` in the server's `features/work_streams/ship.rs`, which titles its attention items. */
export const SHIP_STAGE_LABEL: Record<ShipStage, string> = {
  ci: "CI",
  reviewer: "Reviewer",
  feedback: "Review feedback",
  staging_test: "Staging test",
  merge: "Merge",
  deploy: "Deploy",
  monitor_deploy: "Watch deploy",
  monitor_production: "Watch production",
  test_production: "Production test",
  done: "Done",
};

export interface WorkStreamShip {
  repo: string;
  number: number;
  url: string;
  stage: ShipStage;
  stages: Partial<Record<ShipStage, { status: "done" | "skipped" | "failed"; at: string }>>;
  monitorUntil?: string;
  log: { at: string; stage: ShipStage; text: string }[];
  /** The last review check before the merge, for this head commit; a push needs a new one. */
  reviewGate?: { result: "met" | "overridden"; headSha: string; at: string; note: string };
  /** The user's go-ahead to ship the PR at this head commit; a push ends it. */
  safeToShip?: { headSha: string; at: string };
}

export interface WorkStream {
  id: string;
  /** A watch waits for a condition the user asked to hear about, rather than work to push. */
  kind: "work" | "watch";
  title: string;
  summary: string | null;
  status: WorkStreamStatus;
  priority: "urgent" | "high" | "medium" | "low";
  nextAction: string | null;
  waitingOn: string | null;
  wakeAt: string | null;
  /** Set while the user has paused it: heads-down mode leaves it alone. */
  pausedAt: string | null;
  /** A watch's condition, how often it is checked, and when it gives up; null on other streams. */
  watchCondition: string | null;
  watchEveryMinutes: number | null;
  expiresAt: string | null;
  /** Set when the stream ships one PR. */
  ship: WorkStreamShip | null;
  createdAt: string;
  updatedAt: string;
  links: WorkStreamLink[];
}

/** A stream as the page lists it, with what the user said about it, newest first. */
export interface ListedWorkStream extends WorkStream {
  comments: HeadsDownMessage[];
}

/** A pass's transcript row: the prompt it started from, or what it did and said. */
export interface PassMessage {
  id: string;
  role: "user" | "assistant" | "system";
  content: string;
  toolCalls: ToolActivity[] | null;
  createdAt: string;
}

/**
 * What Yarvis said in a pass. Its tool calls are only counted: `getPass` has
 * them, under the message with this id.
 */
export interface YarvisMessage {
  id: string;
  passId: string;
  /** Empty when the pass only called tools. */
  content: string;
  createdAt: string;
  callCount: number;
  failedCallCount: number;
  /** Calls whose result never came back, so they may have gone through. */
  noResultCallCount: number;
}

/** What the user said, with the title of the work stream a comment was left on. */
export interface ConversationUserMessage extends HeadsDownMessage {
  streamTitle: string | null;
}

export type ConversationEntry =
  | { type: "user-message"; message: ConversationUserMessage }
  | { type: "yarvis-message"; message: YarvisMessage }
  | { type: "question"; question: HeadsDownQuestion }
  | { type: "pass-end"; pass: HeadsDownPass };

/** What was said across a run's passes; mirrors the server's `heads_down/conversation.rs`. */
export interface HeadsDownConversation {
  /** The run going now, or the last one. Null before the first run. */
  run: HeadsDownRun | null;
  /** Oldest first. */
  entries: ConversationEntry[];
  /** The run has more passes than are listed, so its start is left out. */
  truncated: boolean;
}

/** One live update from a pass in flight; mirrors the chat stream's events. */
export type PassEvent =
  | { type: "delta"; text: string }
  | { type: "reasoning"; text: string }
  | { type: "tool_call"; id: string; name: string; server?: string; args?: unknown }
  | {
      type: "tool_result";
      id: string;
      status: ToolActivity["status"];
      result?: string;
      durationMs?: number;
    }
  | { type: "error"; message: string; transient?: boolean }
  | { type: "done"; text: string }
  | { type: "attention"; reason?: string };

export type HeadsDownStreamEvent =
  | { type: "pass-started"; passId: string }
  | { type: "pass-event"; passId: string; event: PassEvent }
  | { type: "pass-retrying"; passId: string; retryAt: string }
  | { type: "pass-finished"; passId: string; sleepMinutes: number; nextPassAt: string }
  | { type: "changed" }
  | { type: "ping" };

async function request<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  const res = await sidecarFetch(path, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  await ensureOk(res, `${method} ${path}`);
  return res.json() as Promise<T>;
}

/**
 * Cache keys for the Heads down page's lists. They share a prefix so a dialog
 * that answers a question can invalidate them all at once.
 */
export const HEADS_DOWN_CACHE_PREFIX = "heads-down:";
export const HEADS_DOWN_CACHE_KEYS = {
  state: `${HEADS_DOWN_CACHE_PREFIX}state`,
  questions: `${HEADS_DOWN_CACHE_PREFIX}questions`,
  streams: `${HEADS_DOWN_CACHE_PREFIX}streams`,
  passes: `${HEADS_DOWN_CACHE_PREFIX}passes`,
  conversation: `${HEADS_DOWN_CACHE_PREFIX}conversation`,
  messages: `${HEADS_DOWN_CACHE_PREFIX}messages`,
  config: `${HEADS_DOWN_CACHE_PREFIX}config`,
  allowedTools: `${HEADS_DOWN_CACHE_PREFIX}allowed-tools`,
  autoApprovals: `${HEADS_DOWN_CACHE_PREFIX}auto-approvals`,
  routines: `${HEADS_DOWN_CACHE_PREFIX}routines`,
  scorecard: `${HEADS_DOWN_CACHE_PREFIX}scorecard`,
};

export const getHeadsDownState = () => request<HeadsDownState>("/api/heads-down");

/**
 * The next time the clock reads `hhmm` ("19:00"), as an ISO timestamp: today,
 * or tomorrow once today's has passed. The server reads an "HH:MM" from the
 * chat the same way.
 */
export function nextOccurrence(hhmm: string, now = new Date()): string {
  const [hours, minutes] = hhmm.split(":").map(Number);
  const at = new Date(now);
  at.setHours(hours ?? 0, minutes ?? 0, 0, 0);
  if (at.getTime() <= now.getTime()) at.setDate(at.getDate() + 1);
  return at.toISOString();
}

/** Leaving `stopAt` out keeps the stop time of a run already going, rather than clearing it. */
export const startHeadsDown = (focus: string, stopAt?: string) =>
  request<HeadsDownRun>("/api/heads-down/start", "POST", stopAt ? { focus, stopAt } : { focus });

export const stopHeadsDown = () => request<{ stopped: boolean }>("/api/heads-down/stop", "POST");

/**
 * Drops every open work stream, deletes the user's messages and dismisses open
 * questions. The server refuses it while a run is going and not paused.
 */
export const clearHeadsDown = () =>
  request<{ droppedStreams: number; deletedMessages: number }>("/api/heads-down/clear", "POST");

export const pauseHeadsDown = () => request<HeadsDownRun>("/api/heads-down/pause", "POST");

export const resumeHeadsDown = () => request<HeadsDownRun>("/api/heads-down/resume", "POST");

/** Runs a pass now. The server refuses it when no pass could start. */
export const wakeHeadsDown = () => request<HeadsDownRun>("/api/heads-down/wake", "POST");

/** Sets when the run stops on its own, as an ISO timestamp, or clears it with null. */
export const setHeadsDownStopAt = (stopAt: string | null) =>
  request<HeadsDownRun>("/api/heads-down/stop-at", "PUT", { stopAt });

export const getHeadsDownConfig = () => request<HeadsDownConfig>("/api/heads-down/config");

/** `alwaysOn` left out keeps what is stored. */
export const saveHeadsDownConfig = (
  config: Omit<HeadsDownConfig, "alwaysOn"> & { alwaysOn?: boolean },
) => request<HeadsDownConfig>("/api/heads-down/config", "PUT", config);

/** What a routine does during night shift: keep its cadence, run less often, or wait for it to end. */
export type NightShiftMode = "run" | "slow" | "skip";

/** A recurring or one-off job a pass takes on beside the work streams, read from a markdown file. */
export interface Routine {
  name: string;
  description: string;
  everyMinutes: number;
  workingHoursOnly: boolean;
  /** What it does during night shift. */
  nightShift: NightShiftMode;
  /** Whether it runs: the user's switch, else `enabledByDefault`. */
  enabled: boolean;
  /** Its file's `enabled`. Shipped routines that need setup ship off. */
  enabledByDefault: boolean;
  /** The user's switch for it in the heads-down settings; null when the file's default decides. */
  switchedTo: boolean | null;
  /** A one-off: offered until a pass reports it done, then its file is removed. */
  once: boolean;
  /** `user` for a file in the user's own folder, including one that replaces a shipped routine. */
  source: "builtin" | "user";
  /** The user's file. Null for a shipped routine. */
  path: string | null;
  /** Tools the file names, mounted for the pass that runs it. */
  tools: string[];
  /** The file's `config:` settings. */
  config: Record<string, string | string[]>;
  /** What a pass is told to do. */
  body: string;
  /** ISO time of the last pass that reported it done. Null if none has. */
  lastDoneAt: string | null;
  /** The next pass would be given it, if it started now. */
  nextPass: boolean;
  /** Due, but more are due than a pass takes, so it waits for a later one. */
  queued: boolean;
  /** ISO time it next comes due (now or earlier when due). Null when off, or a one-off already done. */
  dueAt: string | null;
  /** Why it can't be given to a pass right now. */
  heldBy: "off" | "working-hours" | "night-shift" | "retry" | null;
}

export interface RoutinesResponse {
  routines: Routine[];
  /** Files that couldn't be read as a routine, with why. */
  problems: { path: string; message: string }[];
  /** Where the user's own routine files go. */
  userDir: string;
  /** The most routines one pass takes on. 0 turns them all off. */
  maxRoutinesPerPass: number;
}

/** A routine written from the page. `every` is required unless `once` is set. */
export interface NewRoutine {
  name: string;
  description: string;
  every?: string;
  once?: boolean;
  workingHours?: boolean;
  nightShift?: NightShiftMode;
  tools?: string[];
  body: string;
}

export const listRoutines = () => request<RoutinesResponse>("/api/heads-down/routines");

export const reloadRoutines = () =>
  request<RoutinesResponse>("/api/heads-down/routines/reload", "POST");

export const createRoutine = (routine: NewRoutine) =>
  request<RoutinesResponse>("/api/heads-down/routines", "POST", routine);

export const setRoutineEnabled = (name: string, enabled: boolean) =>
  request<RoutinesResponse>(`/api/heads-down/routines/${encodeURIComponent(name)}/enabled`, "PUT", {
    enabled,
  });

export const deleteRoutine = (name: string) =>
  request<RoutinesResponse>(`/api/heads-down/routines/${encodeURIComponent(name)}`, "DELETE");

/** An MCP tool heads-down mode may call without asking. */
export interface AllowedTool {
  /** Registry id, `mcp:<server>:<tool>`. */
  id: string;
  name: string;
}

export const listAllowedTools = () => request<AllowedTool[]>("/api/heads-down/allowed-tools");

export const setToolAllowed = (id: string, allowed: boolean) =>
  request<{ id: string; allowed: boolean }>(
    `/api/heads-down/allowed-tools/${encodeURIComponent(id)}`,
    "PUT",
    { allowed },
  );

/** Calls the decision model approved on the user's behalf, newest first. */
export const listAutoApprovals = () =>
  request<HeadsDownQuestion[]>("/api/heads-down/auto-approvals");

/** One week of heads-down mode; mirrors the server's `heads_down/scorecard.rs`. */
export interface WeekScore {
  /** The week's Monday where the server is, as YYYY-MM-DD. */
  start: string;
  passes: number;
  failedPasses: number;
  /** Passes that ran to their end and changed nothing. */
  idlePasses: number;
  calls: number;
  invalidCalls: number;
  questions: number;
  repeatQuestions: number;
  answers: number;
  medianAnswerSeconds: number | null;
  /** The decision model's verdicts on calls that asked the user: approve, or leave it to them. */
  modelApproved: number;
  modelAsked: number;
  /** Of the calls it approved, those the user has answered, and those they denied. */
  modelApprovedAnswered: number;
  modelApprovedDenied: number;
  streamsClosed: number;
  /** Null when it isn't known for every pass of the week. */
  tokens: number | null;
}

export interface Scorecard {
  /** Oldest first; the last is the week so far. */
  weeks: WeekScore[];
  /** The user's answers to each tool's approvals, one per week. Most denied first. */
  tools: { tool: string; weeks: { answered: number; denied: number }[] }[];
}

export const getScorecard = () => request<Scorecard>("/api/heads-down/scorecard");

export const listPasses = () => request<HeadsDownPass[]>("/api/heads-down/passes");

export const getPass = (id: string) =>
  request<{ pass: HeadsDownPass; messages: PassMessage[] }>(`/api/heads-down/passes/${id}`);

export const getHeadsDownConversation = () =>
  request<HeadsDownConversation>("/api/heads-down/conversation");

export const listHeadsDownMessages = () => request<HeadsDownMessage[]>("/api/heads-down/messages");

export const sendHeadsDownMessage = (body: string) =>
  request<HeadsDownMessage>("/api/heads-down/messages", "POST", { body });

/** Tells heads-down mode something about one work stream only. */
export const addStreamComment = (streamId: string, body: string) =>
  request<HeadsDownMessage>("/api/heads-down/messages", "POST", { body, streamId });

/** The server refuses it once a pass has read the comment. */
export const deleteStreamComment = (id: string) =>
  request<{ deleted: boolean }>(`/api/heads-down/messages/${id}`, "DELETE");

export const listOpenQuestions = () => request<HeadsDownQuestion[]>("/api/heads-down/questions");

/** Mirrors the answer limit in the server's heads-down `routes.rs`. */
export const MAX_ANSWER_CHARS = 4000;

/** A denial, carrying the user's directions for the next pass when they gave any. */
export function denialAnswer(directions: string): { choice: "deny"; answer?: string } {
  const answer = directions.trim();
  return answer ? { choice: "deny", answer } : { choice: "deny" };
}

export const answerQuestion = (id: string, input: { choice?: string; answer?: string }) =>
  request<HeadsDownQuestion>(`/api/heads-down/questions/${id}/answer`, "POST", input);

export const dismissQuestion = (id: string) =>
  request<{ dismissed: boolean }>(`/api/heads-down/questions/${id}/dismiss`, "POST");

export const listWorkStreams = () => request<ListedWorkStream[]>("/api/work-streams");

export type QuickTaskKind = "general" | "ship" | "watch";

/** What the server proposes for a one-line message; the user edits it before saving. */
export interface QuickTaskProposal {
  title: string;
  kind: QuickTaskKind;
  focus: string;
  priority: WorkStream["priority"];
  links: { ref: WorkStreamLinkRef; title?: string }[];
}

export const proposeQuickTask = (input: {
  message: string;
  workspaceId?: string;
  screen?: string;
  provider: string;
  model: string;
}) => request<QuickTaskProposal>("/api/work-streams/quick-task/propose", "POST", input);

export const createQuickTask = (proposal: QuickTaskProposal) =>
  request<WorkStream>("/api/work-streams/quick-task", "POST", proposal);

export interface WorkStreamPatch {
  status?: WorkStreamStatus;
  priority?: WorkStream["priority"];
  paused?: boolean;
}

export const updateWorkStream = (id: string, patch: WorkStreamPatch) =>
  request<WorkStream>(`/api/work-streams/${id}`, "PATCH", patch);

/** A ship stream's PR's head commit now, to show before marking it. */
export const getSafeToShipHead = (id: string) =>
  request<{ headSha: string }>(`/api/work-streams/${id}/safe-to-ship`);

/** Marks a ship stream's PR safe to ship at `headSha`. Refused when the PR has a newer commit. */
export const markSafeToShip = (id: string, headSha: string) =>
  request<WorkStream>(`/api/work-streams/${id}/safe-to-ship`, "POST", { headSha });

/** A PR commit's page, or null when `sha` isn't a commit's hash. */
export const prCommitUrl = (prUrl: string, sha: string): string | null => {
  if (!/^[0-9a-f]+$/i.test(sha)) return null;
  // Azure DevOps shows a commit under its repo, not under the PR.
  const azurePr = /\/pullrequest\/\d+$/;
  return azurePr.test(prUrl)
    ? `${prUrl.replace(azurePr, "/commit")}/${sha}`
    : `${prUrl}/commits/${sha}`;
};

export const unmarkSafeToShip = (id: string) =>
  request<WorkStream>(`/api/work-streams/${id}/safe-to-ship`, "DELETE");

/** Live updates for the page; forward only, so a reconnect re-reads the lists. */
export async function* streamHeadsDown(signal: AbortSignal): AsyncGenerator<HeadsDownStreamEvent> {
  for await (const data of streamSSE("/api/heads-down/stream", { signal })) {
    try {
      yield JSON.parse(data) as HeadsDownStreamEvent;
    } catch (e) {
      console.warn("[heads-down] dropped unparseable stream frame:", e);
    }
  }
}
