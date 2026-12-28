import { describe, expect, it } from "bun:test";
import type {
  ChecklistItem,
  ReportSection,
  VerificationFinding,
  VerificationReport,
} from "../../src/lib/reviewWorkspaces/verification.ts";
import { compareText, factsOf, type ReplayedPr, type ReplaySide, serverArgs } from "./replay.ts";

const HEAD = "a".repeat(40);

function item(section: ReportSection, answered = true): ChecklistItem {
  const run = {
    id: section,
    status: answered ? "succeeded" : "failed",
    live: false,
    headSha: HEAD,
    current: true,
    error: null,
    costUsd: 0.5,
    startedAt: "2026-03-01T09:00:00Z",
    finishedAt: "2026-03-01T09:10:00Z",
  } as ChecklistItem["latest"];
  return {
    section,
    theme: "correctness",
    label: section,
    description: "",
    latest: run,
    result: answered ? run : null,
  };
}

const finding = (title: string, severity: VerificationFinding["severity"]) =>
  ({ title, detail: "It breaks.", severity, path: "src/a.ts", line: 10 }) as VerificationFinding;

function side(findings: VerificationFinding[], over: Partial<ReplaySide> = {}): ReplaySide {
  const bugs = { status: findings.length ? "issues" : "pass", findings };
  return {
    report: { bugs } as unknown as VerificationReport,
    items: [item("bugs")],
    costUsd: 0.5,
    runSeconds: 600,
    models: { bugs: "claude-code opus high" },
    setups: [{ sections: ["bugs"], secondOpinion: false, playbook: null }],
    reported: [],
    folded: [],
    unjudged: 0,
    ...over,
  };
}

const pr = (over: Partial<ReplayedPr>): ReplayedPr => ({
  refKey: "gh:acme/web/12",
  headSha: HEAD,
  known: [],
  leftOut: 0,
  sides: [],
  ...over,
});

describe("factsOf", () => {
  it("counts what the review page would show", () => {
    const before = side([finding("Retry drops an item", "high"), finding("Slow loop", "low")]);
    const facts = factsOf(before, pr({}));
    expect(facts.verdicts).toEqual({ changes_needed: 1 });
    expect(facts.severities).toEqual({ high: 1, medium: 0, low: 1 });
    expect(facts.wordsInView).toBeGreaterThan(facts.wordsFolded);
    expect(facts.wordsFolded).toBeGreaterThan(0);
  });

  it("counts old claims and the claim ledger alike, and what no claim covers on its own", () => {
    const gap = finding("Retry isn't finished", "medium");
    const claim = { claim: "Retries", source: "title", evidence: "Not on 500" };
    const claims = (ledger: object, items: object[]) =>
      side([], {
        items: [item("claims")],
        report: { claims: { items, gaps: [gap], ...ledger } } as unknown as VerificationReport,
      });
    const old = claims({}, [{ ...claim, status: "contradicted" }]);
    const ledger = claims({ unclaimed: [{ behaviour: "Logs every retry", path: "src/a.ts" }] }, [
      { ...claim, status: "contradicted", support: "argued" },
    ]);
    const [before, after] = [factsOf(old, pr({})), factsOf(ledger, pr({}))];
    expect(before.severities).toEqual({ high: 1, medium: 1, low: 0 });
    expect(after.severities).toEqual(before.severities);
    expect(after.verdicts).toEqual(before.verdicts);
    expect([before.unclaimed, after.unclaimed]).toEqual([null, 1]);
    expect(after.wordsFolded).toBe(before.wordsFolded + 3);

    const both = pr({ sides: [old, ledger] });
    const text = compareText({ labels: ["before", "after"], prs: [both, both] });
    expect(text).toMatch(/Not covered by a claim +- +1$/m);
    expect(text.slice(text.indexOf("All 2 PRs"))).toMatch(/Not covered by a claim +- +2$/m);
  });

  it("splits known problems into those agreed with and those rejected", () => {
    const known = [true, true, false].map((agreed, i) => ({
      title: `Problem ${i}`,
      path: null,
      line: null,
      agreed,
    }));
    const facts = factsOf(side([], { reported: [true, false, true] }), pr({ known }));
    expect(facts.agreed).toEqual([1, 2]);
    expect(facts.rejected).toEqual([1, 1]);
  });

  it("counts a folded finding as found but not shown, and names one the user agreed with", () => {
    const known = [true, false].map((agreed, i) => ({
      title: `Problem ${i}`,
      path: null,
      line: null,
      agreed,
    }));
    const slow = finding("Slow loop", "medium");
    const shown = side([slow], { reported: [true, true], folded: [false, false] });
    const folding = side([{ ...slow, folded: true }], {
      reported: [true, true],
      folded: [true, true],
    });
    const [before, after] = [shown, folding].map((s) => factsOf(s, pr({ known })));
    expect(after.agreed).toEqual([1, 1]);
    expect(after.severities.medium).toBe(0);
    expect([before.disproved, after.disproved]).toEqual([0, 1]);
    expect([before.foldedWrongly, after.foldedWrongly]).toEqual([0, 1]);
    expect(after.wordsInView).toBeLessThan(before.wordsInView);
    expect(after.wordsFolded).toBeGreaterThan(before.wordsFolded);

    const both = pr({ known, sides: [shown, folding] });
    const text = compareText({ labels: ["before", "after"], prs: [both] });
    expect(text).toMatch(/You agreed, folded +0 +1$/m);
    expect(text).toContain("Folded wrongly in after: Problem 0");
    expect(text).not.toContain("Folded wrongly in after: Problem 1");
    expect(text).not.toContain("Missed in");
  });
});

describe("compareText", () => {
  const known = [
    { title: "Retry drops an item\x1b[2J", path: "src/a.ts", line: 10, agreed: true },
    { title: "Rename this", path: "src/a.ts", line: 3, agreed: false },
  ];
  const before = side([finding("Rename this", "medium")], { reported: [false, true] });
  const after = side([finding("Retry drops an item", "high")], { reported: [true, false] });

  it("puts both runs side by side and names what one missed", () => {
    const text = compareText({
      labels: ["before", "after"],
      prs: [pr({ known, sides: [before, after] })],
    });
    expect(text).toMatch(/^gh:acme\/web\/12 at a{12}$/m);
    expect(text).toMatch(/You agreed, found +0 of 1 +1 of 1/);
    expect(text).toMatch(/You rejected, raised +1 of 1 +0 of 1/);
    expect(text).toMatch(/Verdict +Can't tell yet +Changes needed/);
    expect(text).toContain("Missed in before: Retry drops an item [2J (src/a.ts:10)");
    expect(text).not.toContain("Missed in after");
    expect(text).not.toContain("All 1");
    expect(text).not.toContain("left out");
    expect(text).not.toContain("Also different");
  });

  it("totals only PRs run on both sides, and says which it left out", () => {
    const both = pr({ known, sides: [before, after] });
    const text = compareText({
      labels: ["before", "after"],
      prs: [both, both, pr({ refKey: "gh:acme/web/13", sides: [before, null] })],
    });
    const total = text.slice(text.indexOf("All 2 PRs"));
    expect(total).toMatch(/You agreed, found +0 of 2 +2 of 2/);
    expect(total).toMatch(/Verdict +2 can't tell yet +2 changes needed/);
    expect(total).toMatch(/Cost +\$1\.00 +\$1\.00/);
    expect(total).toContain("gh:acme/web/13 at aaaaaaaaaaaa: not run as after");
  });

  it("says when a check has no answer on one side", () => {
    const failed = side([], { items: [item("bugs", false)], report: null });
    const text = compareText({
      labels: ["before", "after"],
      prs: [pr({ sides: [side([]), failed] })],
    });
    expect(text).toContain("No answer in after: bugs");
    expect(text).not.toContain("No answer in before");
  });

  it("says when a check answered only in part, and how many PRs have gaps", () => {
    const partly = item("bugs");
    partly.result = { ...partly.latest, incomplete: "part of it failed" } as typeof partly.latest;
    const gap = pr({ sides: [side([], { items: [partly] }), side([])] });
    const whole = pr({ sides: [side([]), side([])] });
    const text = compareText({ labels: ["before", "after"], prs: [gap, whole, whole] });
    expect(text).toContain("Incomplete in before: bugs (part of it failed)");
    expect(text).not.toContain("Incomplete in after");
    expect(text).toContain("All 3 PRs, 1 with gaps\n");
    expect(compareText({ labels: ["before", "after"], prs: [whole, whole] })).toContain(
      "All 2 PRs\n",
    );
  });

  it("says how many answers were left out", () => {
    const text = compareText({
      labels: ["before", "after"],
      prs: [pr({ leftOut: 2, sides: [side([]), side([])] })],
    });
    expect(text).toContain("Your answers left out, as neither run could match them: 2");
  });

  it("names the settings that differed besides the label", () => {
    const setup = { sections: ["bugs" as const], secondOpinion: false, playbook: null };
    const changed = side([], {
      models: { bugs: "claude-code sonnet high", secondOpinion: "claude-code opus high" },
      setups: [
        {
          sections: ["bugs", "playbookVerify", "secondOpinion"],
          secondOpinion: true,
          playbook: "0123456789abcdef",
        },
        setup,
      ],
    });
    const text = compareText({
      labels: ["before", "after"],
      prs: [pr({ sides: [side([]), changed] })],
    });
    expect(text).toContain("Settings changed partway through after");
    expect(text).toContain("Also different, checks: bugs in before, bugs playbookVerify in after");
    expect(text).toContain("Also different, second opinion: off in before, on in after");
    expect(text).toContain("Also different, playbook: none in before, 01234567 in after");
    expect(text).toContain(
      "Also different, bugs model: claude-code opus high in before, claude-code sonnet high in after",
    );
    expect(text).not.toContain("secondOpinion model");
  });
});

describe("serverArgs", () => {
  const args = (line: string) => serverArgs(line.split(" ").filter(Boolean), () => "abc123");

  it("labels a run with the commit unless told otherwise", () => {
    expect(args("run")).toEqual(["run", "--label", "abc123"]);
    expect(args("run --label before")).toEqual(["run", "--label", "before"]);
    expect(args("compare a b")).toEqual(["results", "a", "b"]);
    expect(args("add gh:acme/web/12 3f9c2a1")).toEqual(["add", "gh:acme/web/12", "3f9c2a1"]);
  });

  it("knows no command for anything else, so the script prints its own usage", () => {
    for (const line of ["", "help", "results a b", "compare a", "run --yes", "list all"]) {
      expect(args(line)).toBeNull();
    }
  });
});
