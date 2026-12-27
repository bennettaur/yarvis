import { ensureOk, sidecarFetch } from "./api";
import type { ShipStage } from "./headsDown";
import type { ApprovalSignature } from "./securityKeys";
import type { BuilderIsolation } from "./settings";

/**
 * Client for the factory (`/api/factory`): a queue of tickets, each built in
 * a workspace of its own until it has a draft PR, which a PR reviewer checks
 * and a ship stream carries. Types mirror the server's rows.
 */

/** `pr_open` is shipping: the PR passed review and rides a ship stream.
 *  `merged`, `closed` (the PR closed and the user accepted it) and
 *  `handed_off` (the user took the PR over) end a shipped run. */
export type FactoryRunStatus =
  | "queued"
  | "building"
  | "pr_open"
  | "merged"
  | "closed"
  | "handed_off"
  | "failed"
  | "cancelled";

export type FactoryStepStatus = "running" | "waiting" | "done" | "failed" | "cancelled";

export type FactoryStepKind =
  | "refine"
  | "criteria_review"
  | "breakdown"
  | "breakdown_review"
  | "build"
  | "pr_review"
  | "integration";

/** What a step's session reported with `factory_complete_step`. */
export type FactoryStepOutcome = "done" | "waiting_for_human" | "blocked" | "failed";

/** One agent session doing one job for a run: `refine` (the planner writes
 *  the acceptance criteria), `criteria_review` (the checker reviews them; no
 *  session, so it never reports), `breakdown` (the planner splits the work into
 *  tickets), `breakdown_review` (the checker reviews those), `build` (the builder opens the PR, or fixes
 *  what the PR reviewer found), `pr_review` (the PR reviewer; no session) or
 *  `integration` (the final check of the merged code; no session). */
export interface FactoryStep {
  id: string;
  runId: string;
  /** The ticket it builds or reviews; null for planning, which is the run's. */
  ticketId?: string | null;
  kind: FactoryStepKind;
  status: FactoryStepStatus;
  /** Null until the session reports, and on a step the app settled. */
  outcome: FactoryStepOutcome | null;
  /** The session's own words when `outcome` is set, else the app's. */
  summary: string | null;
  data: Record<string, unknown> | null;
  workspaceId: string | null;
  createdAt: string;
  finishedAt: string | null;
  updatedAt: string;
}

export type FactoryBodySource = "builder" | "planner" | "app";

/** Where a building run is: the planner writing criteria, the checker
 *  reviewing them, the criteria waiting at gate A, the planner splitting the
 *  work, the checker reviewing the tickets, the tickets waiting at gate B, the
 *  plan approved and about to build, building, or the PR reviewer reviewing.
 *  A run with several tickets goes on, once all have merged, to the final check
 *  (`integration`) and then gate C, where the user signs it off. */
export type FactoryStage =
  | "refine"
  | "criteria_review"
  | "gate_a"
  | "breakdown"
  | "breakdown_review"
  | "gate_b"
  | "build_queued"
  | "build"
  | "pr_review"
  | "integration"
  | "gate_c";

/** Whether a run's builds are done, so it no longer counts toward a limit. */
export function pastBuilds(run: Pick<FactoryRun, "stage">): boolean {
  return run.stage === "integration" || run.stage === "gate_c";
}

/** One thing the criteria checker found, in its words. */
export interface CriteriaProblem {
  kind: "missing" | "untestable" | "contradicts_ticket" | "beyond_ticket" | "other";
  /** The 1-based criterion it is about, or ticket on a review of the tickets;
   *  null for them all. */
  criterion: number | null;
  /** The `owner/name` to fix it in, on the final check only. */
  repo?: string;
  detail: string;
}

/** One attempt by the criteria checker at reviewing a run's criteria or its
 *  tickets. */
export interface CriteriaReview {
  id: string;
  runId: string;
  stepId: string;
  /** `breakdown` for a review of the run's tickets, `integration` for the
   *  final check of the merged code. */
  subject?: "criteria" | "breakdown" | "integration";
  round: number;
  agentRunId: string | null;
  /** Null while it runs and when it failed. */
  verdict: "pass" | "revise" | null;
  problems: CriteriaProblem[] | null;
  /** The criteria it reviewed, as they were then, or the tickets' titles. The
   *  final check adds the planner's checks. */
  criteria: string[];
  /** The checker asks for a person to look at the criteria. */
  needsHuman: boolean | null;
  needsHumanReason: string | null;
  /** The checker's verdict on each criterion, in its words. */
  evidence: { n: number; ok: boolean; evidence: string }[] | null;
  /** Whether the planner's checkout had uncommitted changes; null if unknown. */
  checkoutDirty: boolean | null;
  error: string | null;
  createdAt: string;
  finishedAt: string | null;
}

/** One thing the PR reviewer found, in its words. */
export interface PrFinding {
  kind: "unmet" | "bug" | "out_of_scope" | "safety" | "other";
  /** The 1-based criterion it is about; null for the change as a whole. */
  criterion: number | null;
  /** A file and line, as the reviewer wrote it. */
  location: string | null;
  detail: string;
}

/** Something a PR's code does, from an agent that hasn't seen its ticket. */
export interface SeenBehaviour {
  behaviour: string;
  path: string;
  line?: number;
  minor?: boolean;
}

/** One attempt by the PR reviewer at reviewing a run's PR. */
export interface PrReview {
  id: string;
  runId: string;
  ticketId?: string;
  stepId: string;
  /** Counts the reviews since the user last chose Fix again. */
  round: number;
  prNumber: number;
  /** The commit it reviewed, as pushed. */
  headSha: string | null;
  agentRunId: string | null;
  /** Null while it runs and when it failed. */
  verdict: "pass" | "fix" | null;
  findings: PrFinding[] | null;
  /** The reviewer's verdict on each criterion, in its words. */
  criteriaResults: { n: number; met: boolean; evidence: string }[] | null;
  /** The criteria it reviewed against. */
  criteria: string[];
  needsHuman: boolean | null;
  needsHumanReason: string | null;
  /** The diff the reviewer saw was cut short; null if unknown. */
  diffTruncated: boolean | null;
  /** App-written reason a person must look, e.g. a change to CI config. */
  appFlag: string | null;
  /** What the change does that nobody asked for. Any that isn't minor is a
   *  finding too. Missing or null on a review from before this was checked. */
  uncovered?: SeenBehaviour[] | null;
  /** The rest of what it does, each with the criteria it belongs to, or the
   *  user's sentence that asks for it. */
  covered?: (SeenBehaviour & { criteria: number[]; quote: string | null })[] | null;
  /** App-written notes on what that check left out. */
  ledgerNotes?: string[] | null;
  /** App-written: the files whose comments that check couldn't leave out. */
  commentsNote?: string | null;
  costUsd?: number | null;
  error: string | null;
  createdAt: string;
  finishedAt: string | null;
}

/** How complete refine judged the ticket. */
export type RefineVerdict = "complete" | "gaps" | "vague" | "too_big";

/** The options of gate A and of the escalation for a vague ticket that the
 *  server refuses without the user's words. They mean something only on a
 *  request whose `purpose` is `gate` or `vague_refine`: a session may offer a
 *  button of any name. */
export const SEND_BACK_OPTION = "Send back";
export const REFINE_AGAIN_OPTION = "Answer and refine again";
/** The PR review's option the server refuses without the user's words, on a
 *  `pr_review_unresolved` request. */
export const FIX_AGAIN_OPTION = "Fix again";
/** Approves the bot's PR on an `approve_pr` request. */
export const APPROVE_OPTION = "Approve";
/** The options that end a run, or one ticket of a run in several repos. */
export const FAIL_OPTION = "Fail the run";
export const STOP_RUN_OPTION = "Stop the run";
export const LEAVE_PR_OPTION = "Leave the PR to me";
/** The same words as `ENDS_ONE_TICKET` in factory/requests.rs. */
export const ENDS_ONE_TICKET =
  "Ending it here ends only this ticket. The run's other tickets carry on, unless they build on it.";

/** Why the app made a request. Set only by the app, never by a session, so
 *  it is what to key behaviour on, not an option's label. */
export type FactoryRequestPurpose =
  | "question"
  | "blocked"
  | "unreported"
  | "gate"
  | "gate_b"
  | "gate_c"
  | "vague_refine"
  | "review_failed"
  | "publish_failed"
  | "pr_review_unresolved"
  | "pr_review_failed"
  | "ship_stalled"
  | "pr_closed"
  | "stream_dropped"
  | "pr_head_changed"
  | "fed_confirm"
  | "approve_pr"
  | "app_pr_unpublished"
  | "app_checks_failed"
  | "app_head_moved"
  | "app_merge_refused"
  | "app_merge_blocked";

export interface FactoryRequestOption {
  label: string;
  recommended: boolean;
}

/** Something a run is waiting on the user for. */
export interface FactoryRequest {
  id: string;
  runId: string;
  /** The ticket it is about; null for one about the whole run. */
  ticketId?: string | null;
  stepId: string | null;
  /** `gate` is the user approving part of the run's plan, or a PR. */
  kind: "question" | "escalation" | "gate";
  status: "open" | "answered" | "cancelled";
  /** Written by the app. */
  title: string;
  /** Written by whoever `bodySource` names. */
  body: string | null;
  /** `builder` or `planner` when a session wrote the body, `app` when Yarvis
   *  wrote it. */
  bodySource: FactoryBodySource;
  /** Set by the app only. */
  purpose: FactoryRequestPurpose;
  /** The criteria checker's words on a gate, or the PR reviewer's on a
   *  `pr_review_unresolved` request, apart from the body. */
  checkerNotes: string | null;
  options: FactoryRequestOption[];
  answer: string | null;
  choice: string | null;
  createdAt: string;
  answeredAt: string | null;
  /** `factory-page` or `chat` (the assistant recorded the user's answer). */
  answeredVia?: string | null;
  repoOwner: string;
  repoName: string;
  /** Null for a description run, which has no issue. */
  sourceNumber: number | null;
  sourceTitle: string;
  /** How many tickets the run has. */
  runTickets?: number;
  /** How many unfinished tickets wait on the answer. The list comes with the
   *  request holding up the most first. */
  holdsUp?: number;
}

/** Where a run's ticket is: `waiting` until the run's plan is approved, then
 *  the build, the PR review and shipping, and last how it ended. */
export type FactoryTicketStatus =
  | "waiting"
  | "build_queued"
  | "build"
  | "pr_review"
  | "pr_open"
  | "merged"
  | "closed"
  | "handed_off"
  | "failed"
  | "cancelled";

/** One pull request's worth of a run's work. */
export interface FactoryTicket {
  id: string;
  repoId: string;
  repoOwner: string;
  repoName: string;
  /** Its number in the run's breakdown; null when the run wasn't split. */
  number?: number | null;
  /** The planner's name for it, and what it said the ticket covers. */
  title?: string | null;
  scope?: string | null;
  /** Numbers of the run's tickets that have to merge before it is built. */
  dependsOn?: number[];
  status: FactoryTicketStatus;
  /** The criteria this ticket's PR has to meet. */
  criteria: string[];
  workspaceId: string | null;
  prNumber: number | null;
  prUrl: string | null;
  /** The issue or work item it is filed as in its line's tracker. */
  trackerUrl?: string | null;
  shipStage: ShipStage | null;
  /** As `FactoryRun.builderIsolation`. */
  builderIsolation: BuilderIsolation | null;
  /** As `FactoryRun.githubIdentity`. */
  githubIdentity: "user" | "app" | null;
  /** As `FactoryRun.shippedHeadSha`. */
  shippedHeadSha: string | null;
  /** Yarvis holds the user's approval of an `app` ticket's PR. */
  approved: boolean;
  /** Yarvis took an approved `app` ticket's PR out of draft. */
  markedReady: boolean;
  /** Why it failed, or why it couldn't be queued again. */
  error: string | null;
  /** The user built it again, so a later ticket stands in for it. */
  replaced: boolean;
}

export interface FactoryRun {
  id: string;
  repoId: string;
  repoOwner: string;
  repoName: string;
  /** `description` for a ticket written in Yarvis, with no tracker issue. */
  sourceKind: "github_issue" | "description";
  /** The issue's number and URL; null for a description. */
  sourceNumber: number | null;
  sourceTitle: string;
  sourceUrl: string | null;
  /** Where a description came from, when its writer said. */
  sourceKey: string | null;
  /** The line it was queued on; null only for runs queued before lines. */
  lineId: string | null;
  /** The line's name when the run was queued, kept after a rename or delete. */
  lineName: string | null;
  status: FactoryRunStatus;
  /** Where a building run is; null outside `building`. */
  stage: FactoryStage | null;
  /** Where the planner reads the repo. It makes no PRs. */
  planningWorkspaceId: string | null;
  /** The acceptance criteria, the planner's words. */
  criteria: string[] | null;
  refineVerdict: RefineVerdict | null;
  /** The planner's notes beside its criteria. */
  refineNotes: string | null;
  /** Who let the criteria through gate A; null before it. */
  gateAPassedBy: "user" | "auto" | "auto_after_checker" | null;
  /** Who let the tickets through gate B; null on a run that wasn't split. */
  gateBPassedBy?: "user" | "auto" | "auto_after_checker" | null;
  /** The split into tickets the planner last proposed. */
  breakdown?: { checks: string[]; notes: string | null } | null;
  /** The criteria came with a shaped plan the user accepted. */
  criteriaAccepted?: boolean;
  /** Refine said the ticket is too big for one PR, so it is split into several. */
  tooBig: boolean;
  priority: number;
  position: number;
  /** The build's workspace, once the build starts. */
  workspaceId: string | null;
  prNumber: number | null;
  prUrl: string | null;
  /** The ship stream carrying the PR, once review passed it. */
  workStreamId: string | null;
  /** The ship stream's stage as the factory last saw it. */
  shipStage: ShipStage | null;
  /** The PR head the run ships: what its last review read, or what the user chose to ship after the PR changed. */
  shippedHeadSha: string | null;
  /** Who the build pushes as: `app` runs are published, approved and merged by Yarvis, with no ship stream. Null before the build starts. */
  githubIdentity: "user" | "app" | null;
  /** The GitHub approval Yarvis submitted for the user on an `app` run. */
  approvalReviewId: number | null;
  /** When Yarvis took an approved `app` run's PR out of draft; only checks after it count toward the merge. */
  prReadyAt: string | null;
  /** How the builder was isolated, fixed when the build started. Null before then. */
  builderIsolation: BuilderIsolation | null;
  /** The purpose of the run's open request, if it has one: what the run is waiting on. */
  openRequestPurpose: FactoryRequestPurpose | null;
  /** When the user paused the run; the engine starts nothing new for it meanwhile. */
  pausedAt: string | null;
  /** `feeder` for a ticket the line's feeder queued. */
  queuedBy: "user" | "feeder";
  /** A fed ticket waiting for the user to start it; the engine passes it over meanwhile. */
  awaitingConfirm: boolean;
  error: string | null;
  createdAt: string;
  startedAt: string | null;
  finishedAt: string | null;
  updatedAt: string;
  /** Oldest first. */
  steps: FactoryStep[];
  /** The criteria checker's attempts, oldest first. */
  criteriaReviews: CriteriaReview[];
  /** The PR reviewer's attempts, oldest first. */
  prReviews: PrReview[];
  /** One per repo of the run, or per ticket once it is split, and any that were built again. The run's own PR
   *  and build fields are its first ticket's. */
  tickets: FactoryTicket[];
}

/** What a ticket is called among its run's: its repo, and its number when the
 *  run was split. */
export function ticketName(ticket: FactoryTicket): string {
  const repo = `${ticket.repoOwner}/${ticket.repoName}`;
  return ticket.number ? `${repo} ticket ${ticket.number}` : repo;
}

/** The run's tickets, without those a later one stands in for. */
export function currentTickets(run: Pick<FactoryRun, "tickets">): FactoryTicket[] {
  return run.tickets.filter((t) => !t.replaced);
}

/** Whether the run builds in several repos, so what it shows is per ticket. */
export function hasManyTickets(run: Pick<FactoryRun, "tickets">): boolean {
  return currentTickets(run).length > 1;
}

/** Whether a run is paused. One paused while it built stays paused when it goes
 *  on to ship. Runs that ended under an older server may still have a
 *  `pausedAt`, and have nothing left to hold. */
export function isPaused(run: FactoryRun): boolean {
  return run.pausedAt !== null && ["queued", "building", "pr_open"].includes(run.status);
}

/** The server's limit on a note (`MAX_NOTE_CHARS` in factory/notes.rs). */
export const MAX_NOTE_CHARS = 2000;

/** What the user is told when a note isn't sent to a session straight away.
 *  The same words as `NOTE_SAVED` in factory/notes.rs. */
export const NOTE_SAVED =
  "Saved on the run. The next step that talks to the planner's or builder's session will read it. If no such step comes (say, the PR passes review and ships), the note is never delivered, and the run's page marks it undelivered.";

export interface FactoryEvent {
  id: string;
  runId: string;
  /** The ticket it is about; null for one about the whole run. */
  ticketId?: string | null;
  kind: string;
  detail: string | null;
  createdAt: string;
}

/** How many build at once is each line's own rule, in Settings. */
export interface FactoryConfig {
  paused: boolean;
  /** A build with no linked PR after this long fails. */
  buildTimeoutMinutes: number;
}

export const FACTORY_CACHE_KEYS = {
  runs: "factory:runs",
  requests: "factory:requests",
  config: "factory:config",
  repos: "factory:repos",
  /** The core settings, for the lines and the warning threshold. Settings'
   *  Factory lines section invalidates it on save. */
  settings: "factory:settings",
  timing: "factory:timing",
  /** What the lines' feeders last passed over. */
  feedSkips: "factory:feed-skips",
  /** One run's page. */
  run: (id: string) => `factory:run:${id}`,
};

async function request<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  const res = await sidecarFetch(path, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  await ensureOk(res, `${method} ${path}`);
  return res.json() as Promise<T>;
}

/** How long one line's work took in one stage, over the last 30 days. */
export interface StageTime {
  lineId: string;
  lineName: string | null;
  stage: TimedStage;
  /** How many times work left the stage. */
  stays: number;
  medianSeconds: number;
  longestSeconds: number;
}

/** `shipping` runs from the last PR review to the merge. `your_answer` is
 *  every request, from asking to the answer, so it overlaps the others. */
export type TimedStage =
  | "refine"
  | "criteria_review"
  | "gate_a"
  | "breakdown"
  | "breakdown_review"
  | "gate_b"
  | "build"
  | "pr_review"
  | "shipping"
  | "integration"
  | "gate_c"
  | "your_answer";

/** Live work that has been in its stage longer than any before it. */
export interface SlowStay {
  runId: string;
  ticketId: string | null;
  stage: TimedStage;
  since: string;
  longestSeconds: number;
}

export interface FactoryTiming {
  stages: StageTime[];
  slow: SlowStay[];
}

export async function getFactoryTiming(): Promise<FactoryTiming> {
  return request<FactoryTiming>("/api/factory/timing");
}

export async function listFactoryRuns(): Promise<FactoryRun[]> {
  const { runs } = await request<{ runs: FactoryRun[] }>("/api/factory/runs");
  return runs;
}

/**
 * A run's ticket in a few words: `widget#7`, or `widget description 1a2b3c4d`
 * (the run's short id, as bell items name it) when it has no issue. A run with
 * no issue in several repos names each.
 */
export function ticketRef(
  run: Pick<FactoryRun, "id" | "repoName" | "sourceKind" | "sourceNumber" | "tickets">,
): string {
  if (run.sourceKind !== "description") return `${run.repoName}#${run.sourceNumber}`;
  const repos = hasManyTickets(run)
    ? [...new Set(currentTickets(run).map((t) => t.repoName))]
    : [run.repoName];
  return `${repos.join(" + ")} description ${run.id.slice(0, 8)}`;
}

/** An open GitHub issue by number, or a description of work with no issue. */
export type EnqueueSource = { number: number } | { title: string; description: string };

export async function enqueueFactoryRun(
  input: { lineId: string; repoId: string; priority?: number } & EnqueueSource,
): Promise<FactoryRun> {
  const { run } = await request<{ run: FactoryRun }>("/api/factory/runs", "POST", input);
  return run;
}

export async function cancelFactoryRun(id: string): Promise<void> {
  await request(`/api/factory/runs/${encodeURIComponent(id)}/cancel`, "POST");
}

/** Builds a failed or closed ticket of a run with several repos again. */
export async function retryFactoryTicket(runId: string, ticketId: string): Promise<void> {
  await request(
    `/api/factory/runs/${encodeURIComponent(runId)}/tickets/${encodeURIComponent(ticketId)}/retry`,
    "POST",
  );
}

export async function moveFactoryRun(id: string, direction: "up" | "down"): Promise<boolean> {
  const { moved } = await request<{ moved: boolean }>(
    `/api/factory/runs/${encodeURIComponent(id)}/move`,
    "POST",
    { direction },
  );
  return moved;
}

/** Pauses a queued or building run, or resumes a paused one. */
export async function setFactoryRunPaused(id: string, paused: boolean): Promise<void> {
  const action = paused ? "pause" : "resume";
  await request(`/api/factory/runs/${encodeURIComponent(id)}/${action}`, "POST");
}

/** Leaves the user's note for a run. `delivered` when a running step's
 *  session got it now; otherwise the next step reads it. */
export async function tellFactoryRun(id: string, text: string): Promise<{ delivered: boolean }> {
  const { delivered } = await request<{ delivered: boolean }>(
    `/api/factory/runs/${encodeURIComponent(id)}/notes`,
    "POST",
    { text },
  );
  return { delivered };
}

/** Queues a run to fix a problem with the work of a ticket that merged. */
export async function reportFactoryProblem(
  runId: string,
  ticketId: string,
  input: { title: string; details: string },
): Promise<FactoryRun> {
  const { run } = await request<{ run: FactoryRun }>(
    `/api/factory/runs/${encodeURIComponent(runId)}/tickets/${encodeURIComponent(ticketId)}/problem`,
    "POST",
    input,
  );
  return run;
}

export async function getFactoryConfig(): Promise<FactoryConfig> {
  return request<FactoryConfig>("/api/factory/config");
}

export async function saveFactoryConfig(config: FactoryConfig): Promise<FactoryConfig> {
  return request<FactoryConfig>("/api/factory/config", "PUT", config);
}

export interface TextToScan {
  /** Named in the answer, such as "the CI playbook of acme/widget". */
  place: string;
  text: string;
}

/** The first thing in `texts` that looks like a credential, and where; null
 *  for nothing. */
export async function scanFactoryConfigFile(texts: TextToScan[]): Promise<string | null> {
  const { found } = await request<{ found: string | null }>(
    "/api/factory/config-file/scan",
    "POST",
    {
      texts,
    },
  );
  return found;
}

/** An issue a line's feeder last passed over, and why. */
export interface FactoryFeedSkip {
  lineId: string;
  repoId: string;
  number: number;
  title: string;
  reason: string;
  seenAt: string;
}

export async function listFactoryFeedSkips(): Promise<FactoryFeedSkip[]> {
  const { skips } = await request<{ skips: FactoryFeedSkip[] }>("/api/factory/feed-skips");
  return skips;
}

/** A GitHub login's numeric user id, for a feeder's author list. */
export async function lookupGithubUserId(login: string): Promise<number> {
  const { id } = await request<{ id: number }>(
    `/api/factory/github-user-id?login=${encodeURIComponent(login)}`,
  );
  return id;
}

export async function listFactoryRequests(): Promise<FactoryRequest[]> {
  const { requests } = await request<{ requests: FactoryRequest[] }>("/api/factory/requests");
  return requests;
}

/** What answering a request did. */
export interface FactoryAnswerResult {
  delivered?: boolean;
  failed?: boolean;
  shipped?: boolean;
  ended?: boolean;
  keptWaiting?: boolean;
  requeuedRunId?: string;
  /** The run ended as closed, but the queue refused the ticket, for this reason. */
  requeueRefused?: string;
  handedOff?: boolean;
  reviewingAgain?: boolean;
  /** The user started a fed ticket. */
  started?: boolean;
}

/** Answers a request with one of its options, the user's own words, or both. */
export async function answerFactoryRequest(
  id: string,
  answer: { choice?: string; answer?: string; signature?: ApprovalSignature },
): Promise<FactoryAnswerResult> {
  return request(`/api/factory/requests/${encodeURIComponent(id)}/answer`, "POST", answer);
}

/** One run as its page shows it: the run, its events oldest first, and
 *  every request it made, answered ones included. */
export interface FactoryRunDetail {
  run: FactoryRun;
  events: FactoryEvent[];
  requests: FactoryRequest[];
  /** The `user_note` events no session has been given yet. */
  unreadNoteIds: string[];
  /** Recorded by the engine shortly after the run ends; null until then.
   *  Absent from a server that predates them. */
  metrics?: FactoryRunMetrics | null;
}

/** An ended run's numbers, for comparing builder isolation modes. A count
 *  read from Claude Code transcripts is null when none was found. */
export interface FactoryRunMetrics {
  builderIsolation: BuilderIsolation | null;
  outcome: string;
  outcomeReason: string | null;
  reviewerFixRounds: number;
  /** Null on a run that builds as the user, whose CI the ship stream follows. */
  ciFixRounds: number | null;
  buildSeconds: number | null;
  firstCommitSeconds: number | null;
  mergeSeconds: number | null;
  inputTokens: number | null;
  outputTokens: number | null;
  cacheReadTokens: number | null;
  cacheWriteTokens: number | null;
  transcripts: number;
  sandboxDenials: number | null;
  missingToolCommands: number | null;
  bellItems: number;
}

export async function getFactoryRunDetail(id: string): Promise<FactoryRunDetail> {
  return request<FactoryRunDetail>(`/api/factory/runs/${encodeURIComponent(id)}`);
}
