import { describe, expect, it } from "bun:test";
import type {
  FactoryRequest,
  FactoryRequestPurpose,
  FactoryRun,
  FactoryTicket,
  PrReview,
} from "../../lib/factory";
import { ticketRef } from "../../lib/factory";
import type { FactoryLine } from "../../lib/settings";
import {
  type BoardColumn,
  boardLanes,
  columnOf,
  statusLabel,
  ticketLabel,
  waitingOn,
} from "./board";

function run(over: Partial<FactoryRun>): FactoryRun {
  return {
    id: "f1",
    lineId: "main",
    lineName: "Main",
    status: "building",
    stage: null,
    prReviews: [],
    tickets: [],
    shipStage: null,
    pausedAt: null,
    ...over,
  } as FactoryRun;
}

const reviewed = (round: number) => [{ round, verdict: "fix" } as PrReview];
const PAUSED_AT = "2026-12-13T10:00:00Z";

describe("columnOf and waitingOn", () => {
  const cases: [string, Partial<FactoryRun>, BoardColumn, string][] = [
    ["queued", { status: "queued" }, "queued", "Waiting for a slot"],
    [
      "fed and waiting for Start",
      { status: "queued", awaitingConfirm: true },
      "queued",
      "Waiting for you to start",
    ],
    ["refining", { stage: "refine" }, "refine", "Planner writing criteria"],
    [
      "checking criteria",
      { stage: "criteria_review" },
      "criteria_review",
      "Checker reviewing criteria",
    ],
    ["at gate A", { stage: "gate_a" }, "gate_a", "Gate A"],
    ["being split", { stage: "breakdown" }, "breakdown", "Planner splitting the work"],
    [
      "having its split checked",
      { stage: "breakdown_review" },
      "breakdown",
      "Checker reviewing tickets",
    ],
    ["at gate B", { stage: "gate_b" }, "gate_b", "Gate B"],
    [
      "in its final check",
      { stage: "integration" },
      "integration",
      "Checker reading the merged code",
    ],
    ["at gate C", { stage: "gate_c" }, "gate_c", "Gate C"],
    ["starting a build", { stage: "build_queued" }, "building", "Starting the build"],
    ["building", { stage: "build" }, "building", "Builder working"],
    ["building with no stage", {}, "building", "Builder working"],
    [
      "fixing after a review",
      { stage: "build", prReviews: reviewed(2) },
      "fixing",
      "Builder fixing, round 2",
    ],
    ["in PR review", { stage: "pr_review" }, "pr_review", "Reviewer reading the PR"],
    [
      "in PR review again",
      { stage: "pr_review", prReviews: reviewed(1) },
      "pr_review",
      "Reviewer reading the PR",
    ],
    ["shipping", { status: "pr_open" }, "shipping", "Shipping"],
    ["shipping at CI", { status: "pr_open", shipStage: "ci" }, "shipping", "Ship stream: CI"],
    ["merged", { status: "merged" }, "finished", "Merged"],
    ["closed", { status: "closed" }, "finished", "PR closed"],
    ["handed off", { status: "handed_off" }, "finished", "Handed to you"],
    ["failed", { status: "failed" }, "finished", "Failed"],
    ["cancelled", { status: "cancelled" }, "finished", "Cancelled"],
    // A pause holds the PRs that ship too, until the user resumes the run.
    ["paused while shipping", { status: "pr_open", pausedAt: PAUSED_AT }, "shipping", "Run paused"],
    ["merged with a stale pause", { status: "merged", pausedAt: PAUSED_AT }, "finished", "Merged"],
  ];
  for (const [name, over, column, waiting] of cases) {
    it(`puts a run ${name} under ${column}, reading "${waiting}"`, () => {
      expect(columnOf(run(over))).toBe(column);
      expect(waitingOn(run(over), [])).toBe(waiting);
    });
  }
});

describe("ticketLabel", () => {
  const app = (over: Partial<FactoryTicket>) =>
    ({ status: "pr_open", githubIdentity: "app", replaced: false, ...over }) as FactoryTicket;

  it("says what the bot's PR waits on", () => {
    expect(ticketLabel(app({ approved: false, markedReady: false }))).toBe(
      "Waiting for your approval",
    );
    expect(ticketLabel(app({ approved: true, markedReady: false }))).toBe(
      "Approved, marking ready",
    );
    const merging = app({ approved: true, markedReady: true });
    expect(ticketLabel(merging)).toBe("Approved, merging once CI passes");
    expect(ticketLabel(merging, [{ purpose: "app_checks_failed" } as FactoryRequest])).toBe(
      "CI failed",
    );
  });

  it("names the tickets a queued one still waits for", () => {
    const queued = { number: 3, dependsOn: [1, 2], status: "build_queued" } as FactoryTicket;
    const others = [
      { number: 1, status: "merged" },
      { number: 2, status: "failed", replaced: true },
      { number: 2, status: "build" },
    ] as FactoryTicket[];
    expect(ticketLabel(queued, [], others)).toBe("Waiting for ticket 2 to merge");
    expect(ticketLabel({ ...queued, dependsOn: [1] }, [], others)).toBe("Waiting to build");
    const waiting = run({ stage: "build_queued", tickets: [others[2], queued] as FactoryTicket[] });
    expect(waitingOn(waiting, [])).toBe("Tickets waiting for others to merge");
  });

  it("names a split issue run by its issue, and a plan by its repos, each once", () => {
    const tickets = [
      { number: 1, repoName: "widget" },
      { number: 2, repoName: "widget" },
      { number: 3, repoName: "gadget" },
    ] as FactoryTicket[];
    const split = { id: "1a2b3c4d-x", repoName: "widget", tickets };
    expect(ticketRef({ ...split, sourceKind: "github_issue", sourceNumber: 7 })).toBe("widget#7");
    expect(ticketRef({ ...split, sourceKind: "description", sourceNumber: null })).toBe(
      "widget + gadget description 1a2b3c4d",
    );
  });

  it("says a replaced ticket was replaced, whatever became of its replacement", () => {
    expect(ticketLabel(app({ status: "failed", replaced: true }))).toBe("Failed, replaced");
    expect(ticketLabel(app({ status: "closed", replaced: true }))).toBe("PR closed, replaced");
  });
});

describe("waitingOn", () => {
  const purposes: [FactoryRequestPurpose, string][] = [
    ["question", "Question"],
    ["blocked", "Blocked"],
    ["unreported", "No report"],
    ["gate", "Gate A"],
    ["vague_refine", "Vague ticket"],
    ["review_failed", "Plan check failed"],
    ["publish_failed", "Publish failed"],
    ["pr_review_unresolved", "PR review"],
    ["pr_review_failed", "PR review failed"],
    ["ship_stalled", "Ship stream stalled"],
    ["pr_closed", "PR closed"],
    ["stream_dropped", "Ship stream gone"],
    ["pr_head_changed", "PR changed"],
    ["fed_confirm", "Start fed ticket"],
    ["approve_pr", "Approve the PR"],
    ["app_pr_unpublished", "PR has commits the factory didn't publish"],
    ["app_checks_failed", "CI failed"],
    ["app_head_moved", "PR moved after your approval"],
    ["app_merge_refused", "GitHub refused the merge"],
    ["app_merge_blocked", "Merge stuck"],
  ];
  for (const [purpose, label] of purposes) {
    it(`names the user first for a ${purpose} request`, () => {
      expect(waitingOn(run({ stage: "build" }), [{ purpose } as FactoryRequest])).toBe(
        `${label}: you`,
      );
    });
  }

  it("counts the other open requests", () => {
    const gate = { purpose: "gate" } as FactoryRequest;
    const question = { purpose: "question" } as FactoryRequest;
    expect(waitingOn(run({ stage: "build" }), [question, gate])).toBe("Question: you (+1 more)");
  });

  it("says a queued or building run is paused, keeping what waits on the user", () => {
    const gate = { purpose: "gate" } as FactoryRequest;
    expect(waitingOn(run({ stage: "build", pausedAt: PAUSED_AT }), [])).toBe("Run paused");
    expect(waitingOn(run({ status: "queued", pausedAt: PAUSED_AT }), [])).toBe("Run paused");
    expect(waitingOn(run({ stage: "gate_a", pausedAt: PAUSED_AT }), [gate])).toBe(
      "Run paused · Gate A: you",
    );
  });
});

describe("boardLanes", () => {
  it("keeps Settings' order, skips empty lines and keeps a deleted line's runs", () => {
    const lines = [
      { id: "a", name: "A" },
      { id: "b", name: "B" },
      { id: "main", name: "Main" },
    ] as FactoryLine[];
    const lanes = boardLanes(
      [
        run({ id: "1", lineId: "main" }),
        run({ id: "2", lineId: "gone", lineName: "Old line" }),
        run({ id: "3", lineId: "a" }),
      ],
      lines,
    );
    expect(lanes.map((l) => [l.name, l.runs.map((r) => r.id)])).toEqual([
      ["A", ["3"]],
      ["Main", ["1"]],
      ["Old line", ["2"]],
    ]);
  });
});

describe("an app run with an open PR", () => {
  const app = (over: Partial<FactoryRun>) =>
    run({
      status: "pr_open",
      githubIdentity: "app",
      approvalReviewId: null,
      prReadyAt: null,
      builderIsolation: null,
      openRequestPurpose: null,
      ...over,
    });
  const cases: [string, Partial<FactoryRun>, string][] = [
    ["before approval", {}, "Waiting for your approval"],
    ["asked to approve", { openRequestPurpose: "approve_pr" }, "Waiting for your approval"],
    ["approved, still a draft", { approvalReviewId: 9 }, "Approved, marking ready"],
    [
      "approved and ready",
      { approvalReviewId: 9, prReadyAt: "2026-01-01T00:00:00Z" },
      "Approved, merging once CI passes",
    ],
    ["closed on GitHub", { openRequestPurpose: "pr_closed" }, "PR closed on GitHub"],
    ["changed after review", { openRequestPurpose: "pr_head_changed" }, "PR changed after review"],
    [
      "with commits the factory didn't publish",
      { openRequestPurpose: "app_pr_unpublished" },
      "PR has commits the factory didn't publish",
    ],
    [
      "with failed CI",
      { approvalReviewId: 9, openRequestPurpose: "app_checks_failed" },
      "CI failed",
    ],
    [
      "moved after approval",
      { approvalReviewId: 9, openRequestPurpose: "app_head_moved" },
      "PR moved after your approval",
    ],
    [
      "whose merge GitHub refused",
      { approvalReviewId: 9, openRequestPurpose: "app_merge_refused" },
      "GitHub refused the merge",
    ],
    [
      "whose merge is stuck",
      { approvalReviewId: 9, openRequestPurpose: "app_merge_blocked" },
      "Merge stuck",
    ],
  ];
  for (const [name, over, label] of cases) {
    it(`labels a run ${name} "${label}", not as shipping`, () => {
      expect(statusLabel(app(over))).toBe(label);
      expect(columnOf(app(over))).toBe("shipping");
      expect(waitingOn(app(over), [])).toBe(label);
    });
  }

  it("names the open request first on the card", () => {
    const failed = { purpose: "app_checks_failed" } as FactoryRequest;
    expect(waitingOn(app({ approvalReviewId: 9 }), [failed])).toBe("CI failed: you");
  });
});
