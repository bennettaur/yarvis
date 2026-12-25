import {
  currentTickets,
  type FactoryRequest,
  type FactoryRequestPurpose,
  type FactoryRun,
  type FactoryRunStatus,
  type FactoryStage,
  type FactoryTicket,
  hasManyTickets,
  isPaused,
  type SlowStay,
  type TimedStage,
} from "../../lib/factory";
import { SHIP_STAGE_LABEL } from "../../lib/headsDown";
import type { FactoryLine } from "../../lib/settings";

/** A stable empty list, so a run with no open requests doesn't re-render. */
export const NO_REQUESTS: FactoryRequest[] = [];
export const NO_SLOW: SlowStay[] = [];

/** The Factory board's columns, in the order a run moves through them. */
export const BOARD_COLUMNS = [
  { id: "queued", label: "Queued" },
  { id: "refine", label: "Refine" },
  { id: "criteria_review", label: "Criteria review" },
  { id: "gate_a", label: "Gate A" },
  { id: "breakdown", label: "Breakdown" },
  { id: "gate_b", label: "Gate B" },
  { id: "building", label: "Building" },
  { id: "pr_review", label: "PR review" },
  { id: "fixing", label: "Fix rounds" },
  { id: "shipping", label: "Shipping" },
  { id: "integration", label: "Final check" },
  { id: "gate_c", label: "Gate C" },
  { id: "finished", label: "Done or failed" },
] as const;

export type BoardColumn = (typeof BOARD_COLUMNS)[number]["id"];

export const STATUS_LABEL: Record<FactoryRunStatus, string> = {
  queued: "Queued",
  building: "Building",
  pr_open: "Shipping",
  merged: "Merged",
  closed: "PR closed",
  handed_off: "Handed to you",
  failed: "Failed",
  cancelled: "Cancelled",
};

export const STATUS_CLASS: Record<FactoryRunStatus, string> = {
  queued: "text-zinc-400",
  building: "text-amber-400",
  pr_open: "text-emerald-400",
  merged: "text-emerald-400",
  closed: "text-zinc-500",
  handed_off: "text-zinc-400",
  failed: "text-red-400",
  cancelled: "text-zinc-500",
};

/** A building run's label says where it is. */
export const STAGE_LABEL: Record<FactoryStage, string> = {
  refine: "Refining",
  criteria_review: "Checking criteria",
  gate_a: "Criteria to approve",
  breakdown: "Splitting into tickets",
  breakdown_review: "Checking tickets",
  gate_b: "Tickets to approve",
  build_queued: "Starting build",
  build: "Building",
  pr_review: "Reviewing the PR",
  integration: "Final check",
  gate_c: "Ready to sign off",
};

/** What an `app` run with an open PR is waiting on, from its open request. */
const APP_REQUEST_LABEL: Partial<Record<FactoryRequestPurpose, string>> = {
  approve_pr: "Waiting for your approval",
  pr_closed: "PR closed on GitHub",
  pr_head_changed: "PR changed after review",
  app_pr_unpublished: "PR has commits the factory didn't publish",
  app_checks_failed: "CI failed",
  app_head_moved: "PR moved after your approval",
  app_merge_refused: "GitHub refused the merge",
  app_merge_blocked: "Merge stuck",
};

/** An `app` run has no ship stream: Yarvis merges it once the user approves
 *  and CI passes, so its label says which of those it waits on. */
export function appPrLabel(run: FactoryRun): string {
  return appPrState(run.openRequestPurpose, run.approvalReviewId !== null, run.prReadyAt !== null);
}

function appPrState(
  open: FactoryRequestPurpose | null | undefined,
  approved: boolean,
  markedReady: boolean,
): string {
  const asked = open ? APP_REQUEST_LABEL[open] : undefined;
  if (asked) return asked;
  if (!approved) return "Waiting for your approval";
  return markedReady ? "Approved, merging once CI passes" : "Approved, marking ready";
}

/** False for a run in several repos, whose tickets may each wait on something
 *  else. */
function isAppPr(run: FactoryRun): boolean {
  return !hasManyTickets(run) && run.status === "pr_open" && run.githubIdentity === "app";
}

export function statusLabel(run: FactoryRun): string {
  if (run.status === "building" && run.stage) return STAGE_LABEL[run.stage];
  if (isAppPr(run)) return appPrLabel(run);
  if (run.status === "pr_open" && run.shipStage && !hasManyTickets(run)) {
    return `Shipping (${SHIP_STAGE_LABEL[run.shipStage]})`;
  }
  return STATUS_LABEL[run.status];
}

const TICKET_ENDED: FactoryTicket["status"][] = [
  "merged",
  "closed",
  "handed_off",
  "failed",
  "cancelled",
];

/** Numbers of the tickets a queued ticket still waits for. One that ended any
 *  way frees it: the server fails what waits for one that didn't merge, unless
 *  the user built it again since. */
function unmerged(ticket: FactoryTicket, tickets: FactoryTicket[]): number[] {
  const live = tickets.filter((t) => !t.replaced && !TICKET_ENDED.includes(t.status));
  return (ticket.dependsOn ?? []).filter((n) => live.some((t) => t.number === n));
}

/** Where one ticket of a run with several is, given its open requests and all
 *  the run's tickets. */
export function ticketLabel(
  ticket: FactoryTicket,
  open: FactoryRequest[] = NO_REQUESTS,
  tickets: FactoryTicket[] = [],
): string {
  if (ticket.replaced) return `${STATUS_LABEL[endedStatus(ticket)]}, replaced`;
  switch (ticket.status) {
    case "waiting":
      return "Waiting for the plan";
    case "build_queued": {
      const waits = unmerged(ticket, tickets);
      if (waits.length > 0) return `Waiting for ticket ${waits.join(", ")} to merge`;
      return ticket.number ? "Waiting to build" : STAGE_LABEL.build_queued;
    }
    case "build":
    case "pr_review":
      return STAGE_LABEL[ticket.status];
    case "pr_open":
      if (ticket.githubIdentity === "app") {
        return appPrState(open[0]?.purpose, ticket.approved, ticket.markedReady);
      }
      return ticket.shipStage
        ? `Shipping (${SHIP_STAGE_LABEL[ticket.shipStage]})`
        : STATUS_LABEL.pr_open;
    default:
      return STATUS_LABEL[ticket.status];
  }
}

function endedStatus(ticket: FactoryTicket): FactoryRunStatus {
  return ticket.status === "closed" ? "closed" : "failed";
}

export function ticketClass(ticket: FactoryTicket): string {
  switch (ticket.status) {
    case "waiting":
      return STATUS_CLASS.queued;
    case "build_queued":
    case "build":
    case "pr_review":
      return STATUS_CLASS.building;
    default:
      return STATUS_CLASS[ticket.status];
  }
}

/** The PR reviewer's latest round, once it has sent the PR back. A run in
 *  several repos has one only when every ticket still building is being fixed. */
function fixRound(run: FactoryRun): number | null {
  if (hasManyTickets(run)) {
    const building = currentTickets(run).filter((t) => t.status === "build");
    const rounds = building.map((t) =>
      Math.max(0, ...run.prReviews.filter((r) => r.ticketId === t.id).map((r) => r.round)),
    );
    return rounds.length > 0 && rounds.every((r) => r > 0) ? Math.max(...rounds) : null;
  }
  if (run.prReviews.length === 0) return null;
  return Math.max(...run.prReviews.map((r) => r.round));
}

export function columnOf(run: FactoryRun): BoardColumn {
  switch (run.status) {
    case "queued":
      return "queued";
    case "pr_open":
      return "shipping";
    case "building":
      switch (run.stage) {
        case "refine":
        case "criteria_review":
        case "gate_a":
        case "breakdown":
        case "gate_b":
        case "pr_review":
        case "integration":
        case "gate_c":
          return run.stage;
        case "breakdown_review":
          return "breakdown";
        // A build after a PR review is the builder fixing what it found.
        case "build":
          return fixRound(run) === null ? "building" : "fixing";
        default:
          return "building";
      }
    default:
      return "finished";
  }
}

/** How a request reads on a card, before ": you". */
const REQUEST_SHORT: Record<FactoryRequestPurpose, string> = {
  question: "Question",
  blocked: "Blocked",
  unreported: "No report",
  gate: "Gate A",
  gate_b: "Gate B",
  gate_c: "Gate C",
  vague_refine: "Vague ticket",
  review_failed: "Plan check failed",
  publish_failed: "Publish failed",
  pr_review_unresolved: "PR review",
  pr_review_failed: "PR review failed",
  ship_stalled: "Ship stream stalled",
  pr_closed: "PR closed",
  stream_dropped: "Ship stream gone",
  pr_head_changed: "PR changed",
  fed_confirm: "Start fed ticket",
  approve_pr: "Approve the PR",
  app_pr_unpublished: "PR has commits the factory didn't publish",
  app_checks_failed: "CI failed",
  app_head_moved: "PR moved after your approval",
  app_merge_refused: "GitHub refused the merge",
  app_merge_blocked: "Merge stuck",
};

/** What a run waits on, in one line: the user when it has an open request,
 *  else whoever has it now. */
export function waitingOn(run: FactoryRun, open: FactoryRequest[]): string {
  if (isPaused(run)) {
    return open.length > 0
      ? `Run paused · ${waitingOn({ ...run, pausedAt: null }, open)}`
      : "Run paused";
  }
  if (open.length > 0) {
    const first = `${REQUEST_SHORT[open[0].purpose]}: you`;
    return open.length > 1 ? `${first} (+${open.length - 1} more)` : first;
  }
  const round = fixRound(run);
  switch (columnOf(run)) {
    case "queued":
      // Read off the run, so it shows even before its Start request is filed.
      return run.awaitingConfirm ? "Waiting for you to start" : "Waiting for a slot";
    case "refine":
      return "Planner writing criteria";
    case "criteria_review":
      return "Checker reviewing criteria";
    case "gate_a":
      return "Gate A";
    case "breakdown":
      return run.stage === "breakdown_review"
        ? "Checker reviewing tickets"
        : "Planner splitting the work";
    case "gate_b":
      return "Gate B";
    case "building":
      if (run.stage !== "build_queued") return "Builder working";
      return currentTickets(run).some((t) => unmerged(t, run.tickets).length > 0)
        ? "Tickets waiting for others to merge"
        : "Starting the build";
    case "pr_review":
      return "Reviewer reading the PR";
    case "fixing":
      return `Builder fixing, round ${round}`;
    case "shipping":
      if (isAppPr(run)) return appPrLabel(run);
      return run.shipStage && !hasManyTickets(run)
        ? `Ship stream: ${SHIP_STAGE_LABEL[run.shipStage]}`
        : "Shipping";
    case "integration":
      return "Checker reading the merged code";
    case "gate_c":
      return "Gate C";
    case "finished":
      return STATUS_LABEL[run.status];
  }
}

/** One swimlane of the board: a line and its runs. */
export interface BoardLane {
  key: string;
  name: string;
  runs: FactoryRun[];
}

/** Runs grouped by line, in Settings' order. A run whose line was since
 *  deleted keeps a lane under the name it was queued with. */
export function boardLanes(runs: FactoryRun[], lines: FactoryLine[]): BoardLane[] {
  const lanes: BoardLane[] = lines.map((l) => ({ key: l.id, name: l.name, runs: [] }));
  const byKey = new Map(lanes.map((lane) => [lane.key, lane]));
  for (const run of runs) {
    const key = run.lineId ?? "";
    let lane = byKey.get(key);
    if (!lane) {
      lane = { key, name: run.lineName ?? "No line", runs: [] };
      byKey.set(key, lane);
      lanes.push(lane);
    }
    lane.runs.push(run);
  }
  return lanes.filter((lane) => lane.runs.length > 0);
}

export function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** A duration in short: "42s", "7m", "2h 5m". */
export function formatDuration(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

export const TIMED_STAGE_LABEL: Record<TimedStage, string> = {
  refine: "Refine",
  criteria_review: "Criteria review",
  gate_a: "Gate A",
  breakdown: "Breakdown",
  breakdown_review: "Ticket review",
  gate_b: "Gate B",
  build: "Building",
  pr_review: "PR review",
  shipping: "Shipping",
  integration: "Final check",
  gate_c: "Gate C",
  your_answer: "Waiting for your answer",
};

/** Why a stay is flagged: how long it has lasted, and the longest before it. */
export function slowNote(stay: SlowStay, now = Date.now()): string {
  const seconds = Math.round((now - Date.parse(stay.since)) / 1000);
  const longest = formatDuration(Math.round(stay.longestSeconds));
  return `${TIMED_STAGE_LABEL[stay.stage]} for ${formatDuration(seconds)}, longest before was ${longest}`;
}
