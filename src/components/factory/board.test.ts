import { describe, expect, it } from "bun:test";
import type { FactoryRequest, FactoryRun, PrReview } from "../../lib/factory";
import type { FactoryLine } from "../../lib/settings";
import { boardLanes, columnOf, waitingOn } from "./board";

function run(over: Partial<FactoryRun>): FactoryRun {
  return {
    id: "f1",
    lineId: "main",
    lineName: "Main",
    status: "building",
    stage: null,
    prReviews: [],
    shipStage: null,
    ...over,
  } as FactoryRun;
}

const reviewed = (round: number) => [{ round, verdict: "fix" } as PrReview];

describe("columnOf", () => {
  it("puts a build after a PR review under fix rounds", () => {
    expect(columnOf(run({ stage: "build" }))).toBe("building");
    expect(columnOf(run({ stage: "build", prReviews: reviewed(1) }))).toBe("fixing");
    expect(columnOf(run({ stage: "build_queued" }))).toBe("building");
    expect(columnOf(run({ stage: "gate_a" }))).toBe("gate_a");
  });

  it("puts every ended run in one column", () => {
    for (const status of ["merged", "closed", "handed_off", "failed", "cancelled"] as const) {
      expect(columnOf(run({ status }))).toBe("finished");
    }
    expect(columnOf(run({ status: "pr_open" }))).toBe("shipping");
    expect(columnOf(run({ status: "queued" }))).toBe("queued");
  });
});

describe("waitingOn", () => {
  it("names the user first when a request is open", () => {
    const gate = { purpose: "gate" } as FactoryRequest;
    const question = { purpose: "question" } as FactoryRequest;
    expect(waitingOn(run({ stage: "gate_a" }), [gate])).toBe("Gate A: you");
    expect(waitingOn(run({ stage: "build" }), [question, gate])).toBe("Question: you (+1 more)");
  });

  it("names who has the run otherwise", () => {
    expect(waitingOn(run({ stage: "build", prReviews: reviewed(2) }), [])).toBe(
      "Builder fixing, round 2",
    );
    expect(waitingOn(run({ status: "pr_open", shipStage: "ci" }), [])).toBe("Ship stream: CI");
    expect(waitingOn(run({ status: "failed" }), [])).toBe("Failed");
  });

  it("says a paused run is paused, keeping what waits on the user", () => {
    const gate = { purpose: "gate" } as FactoryRequest;
    const paused = "2026-12-13T10:00:00Z";
    expect(waitingOn(run({ stage: "build", pausedAt: paused }), [])).toBe("Paused");
    expect(waitingOn(run({ stage: "gate_a", pausedAt: paused }), [gate])).toBe(
      "Paused · Gate A: you",
    );
    expect(waitingOn(run({ status: "queued", pausedAt: paused }), [])).toBe("Paused");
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
