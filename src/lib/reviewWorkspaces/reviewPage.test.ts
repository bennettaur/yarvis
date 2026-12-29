import { describe, expect, it } from "bun:test";
import { draftComments } from "./decision";
import type { FeedbackItem } from "./feedback";
import type { MutationRun } from "./mutation";
import {
  claimBadge,
  claimCounts,
  type ItemTarget,
  impactTarget,
  mutationTarget,
  type ReviewPageInput,
  reviewPage,
  themeTarget,
  unclaimedTarget,
  verdictTarget,
} from "./reviewPage";
import {
  CHECK_LABEL,
  type ChangeTheme,
  type ChecklistItem,
  type ChecklistRun,
  DEFAULT_SECTIONS,
  type EvidenceEntry,
  type EvidenceItem,
  type PreventionSuggestion,
  type ProofOutcome,
  type RepoCommand,
  type ReportSection,
  SECTION_LABEL,
  type VerificationChange,
  type VerificationClaim,
  type VerificationFinding,
  type VerificationReport,
} from "./verification";

const HEAD = "abc1234ffff";

const run = (over: Partial<ChecklistRun> = {}): ChecklistRun => ({
  id: "r",
  status: "succeeded",
  live: false,
  headSha: HEAD,
  current: true,
  error: null,
  costUsd: null,
  startedAt: "",
  finishedAt: null,
  ...over,
});
const stale = run({ headSha: "0ld5678eeee", current: false });

/** Every default check with a result at the head, but for those in `over`. */
const items = (
  over: Partial<Record<ReportSection, Partial<Pick<ChecklistItem, "latest" | "result">>>> = {},
): ChecklistItem[] =>
  DEFAULT_SECTIONS.map((section) => ({
    section,
    theme: "correctness",
    label: SECTION_LABEL[section],
    description: "",
    latest: run(),
    result: run(),
    ...over[section],
  }));

const entry = (over: Partial<EvidenceEntry> = {}): EvidenceEntry => ({
  source: "test",
  title: "test: failed",
  detail: "",
  severity: "high",
  path: null,
  line: null,
  url: null,
  ...over,
});
const evidence = (over: Partial<EvidenceItem> = {}): EvidenceItem => ({
  id: "ci-checks",
  theme: "correctness",
  label: "CI checks",
  description: "",
  summary: "All 4 passed",
  tone: "good",
  entries: [],
  hiddenEntries: 0,
  note: null,
  ...over,
});

const finding = (title: string, over: Partial<VerificationFinding> = {}): VerificationFinding => ({
  title,
  detail: "d",
  severity: "medium",
  ...over,
});
const check = (...findings: VerificationFinding[]) => ({ status: "issues" as const, findings });
const claim = (over: Partial<VerificationClaim> = {}): VerificationClaim => ({
  claim: "Works offline",
  source: "description",
  status: "missing",
  evidence: "e",
  ...over,
});
const change = (over: Partial<VerificationChange> = {}): VerificationChange => ({
  title: "c",
  kind: "logic",
  reach: "core",
  evidence: "unproven",
  sensitive: false,
  count: 1,
  check: "",
  band: 2,
  ...over,
});
const impact = (band: 2 | 4, changes: VerificationChange[]) => ({
  band,
  highestChangeBand: band,
  load: 1,
  raisedByVolume: 0,
  counts: { passive: 0, reorganization: 0, addition: 0, removal: 0, interface: 0, logic: 1 },
  changes,
});
const risk = (
  over: Partial<NonNullable<VerificationReport["risk"]>> = {},
): NonNullable<VerificationReport["risk"]> => ({
  level: "low",
  clientImpact: "Uploads fail",
  mitigations: [],
  concerns: [],
  ...over,
});
const outlier = {
  title: "Bump the timeout",
  description: "",
  risk: "low" as const,
  cohesion: "outlier" as const,
  question: "",
  files: [{ path: "http.ts" }],
};

const clean: VerificationReport = {
  mustRead: [],
  coverage: { examined: 3, total: 3, skimmed: [], notExamined: [], laneGaps: [] },
};

const page = (report: Partial<VerificationReport> = {}, input: Partial<ReviewPageInput> = {}) => {
  const shown = reviewPage({
    report: { ...clean, ...report },
    evidence: [evidence()],
    items: items(),
    defaultSections: DEFAULT_SECTIONS,
    headSha: HEAD,
    ...input,
  });
  // Checked on every page here, so a rule added to the verdict can't leave it unexplained.
  expect(shown.reasons.length > 0).toBe(shown.verdict !== "ready");
  return shown;
};
const titles = (list: readonly { title: string }[]) => list.map((i) => i.title);

describe("the verdict", () => {
  it("is ready only with every check clean at the head and CI passed", () => {
    const ready = page();
    expect(ready.verdict).toBe("ready");
    expect(ready.reasons).toEqual([]);
    expect(ready.ci).toEqual({ text: "CI: All 4 passed", tone: "good" });
    expect(ready.ranAt).toBe("Checks ran at abc1234");
    expect(ready.needsAnswer).toEqual([]);
    expect(ready.notCovered).toEqual([]);
  });

  it("finds no issues in a PR that is only high risk, and points to what to read", () => {
    for (const over of [{ level: "high" }, { impact: impact(4, []) }] as const) {
      const risky = page({ risk: risk(over) }, { verdictOn: () => "rejected" });
      expect(risky.verdict).toBe("read_first");
      expect(risky.needsAnswer).toHaveLength(1);
      expect(risky.reasons).toEqual([
        { kind: "found", text: "High risk or impact", listedIn: "needsAnswer" },
      ]);
    }
    const alsoWrong = page({ risk: risk({ level: "high" }), quality: check(finding("x")) });
    expect(alsoWrong.verdict).toBe("unknown");
    expect(alsoWrong.reasons.map((r) => r.text)).toEqual(["1 finding to answer"]);
  });

  const mutation = {
    status: "succeeded",
    isCurrentHead: true,
    summary: { verdict: "weak", survived: 5, valid: 8 },
  } as MutationRun;
  const mixed = { ...mutation, summary: { ...mutation.summary, verdict: "mixed" } } as MutationRun;
  /** Each thing that can keep the verdict from ready, alone. */
  const causes: [string, Partial<VerificationReport>, Partial<ReviewPageInput>][] = [
    ["a high finding", { bugs: check(finding("x", { severity: "high" })) }, {}],
    ["a medium finding", { quality: check(finding("x")) }, {}],
    ["a high risk concern", { risk: risk({ concerns: [finding("x", { severity: "high" })] }) }, {}],
    ["unfinished work", { claims: { items: [], gaps: [finding("x")] } }, {}],
    ["a missing claim", { claims: { items: [claim()], gaps: [] } }, {}],
    [
      "a missing claim on a low security finding",
      {
        security: check(finding("x", { severity: "low", path: "a.ts", line: 10 })),
        claims: { items: [claim({ coveredBy: "security", path: "a.ts", line: 11 })], gaps: [] },
      },
      {},
    ],
    ["a partial claim", { claims: { items: [claim({ status: "partial" })], gaps: [] } }, {}],
    [
      "an outlier with no question",
      { changeMap: { intent: "", unmapped: [], themes: [outlier] } },
      {},
    ],
    ["a simpler approach", { approach: { rating: "simpler", reason: "r", alternative: "a" } }, {}],
    ["weak mutation testing", {}, { mutation }],
    ["mixed mutation testing", {}, { mutation: mixed }],
    [
      "failing CI",
      {},
      { evidence: [evidence({ tone: "bad", summary: "1 failing", entries: [entry()] })] },
    ],
    ["failing CI with no entries", {}, { evidence: [evidence({ tone: "bad" })] }],
    [
      "a high code scanning alert",
      {},
      { evidence: [evidence(), evidence({ id: "code-scanning", entries: [entry()] })] },
    ],
    [
      "a security bot's comment",
      {},
      {
        evidence: [
          evidence(),
          evidence({ id: "security-bots", entries: [entry({ severity: "low" })] }),
        ],
      },
    ],
  ];
  for (const [name, report, input] of causes) {
    it(`keeps ${name} in view, whatever the reviewer or second opinion said`, () => {
      const shown = page(report, { ...input, verdictOn: () => "rejected" });
      expect(shown.verdict).not.toBe("ready");
      expect(shown.needsAnswer).toHaveLength(1);
      const ci = shown.ci.tone === "bad";
      expect(shown.reasons).toEqual([
        {
          kind: ci ? "ci" : "found",
          text: ci ? shown.ci.text : "1 finding to answer",
          listedIn: "needsAnswer",
        },
      ]);
    });
  }

  it("shows in the verdict line or under Not covered what no list item can say", () => {
    const pending = page({}, { evidence: [evidence({ tone: "warn", summary: "2 running" })] });
    expect(pending.verdict).toBe("unknown");
    expect(pending.ci).toEqual({ text: "CI: 2 running", tone: "warn" });

    const noCi = page({}, { evidence: null, evidenceNote: "CI results are for 0ld5678" });
    expect(noCi.verdict).toBe("unknown");
    expect(noCi.ci.tone).toBe("warn");
    expect(noCi.reasons).toEqual([
      { kind: "ci", text: "CI: no results for this commit", listedIn: "notCovered" },
    ]);
    expect(noCi.notCovered.map((n) => n.text)).toEqual(["CI results are for 0ld5678"]);

    for (const over of [
      { latest: null, result: null },
      { latest: run({ status: "failed", error: "boom" }), result: null },
      { latest: run({ status: "running" }), result: null },
      { latest: stale, result: stale },
      { result: run({ incomplete: "1 changed file not read" }) },
    ]) {
      const gap = page({}, { items: items({ security: over }) });
      expect(gap.verdict).toBe("unknown");
      expect(gap.notCovered.map((n) => n.text).join()).toContain("Security");
    }
  });

  it("says how each unfinished check is unfinished, apart from what was found", () => {
    const shown = page(
      { bugs: check(finding("x")), quality: check(finding("y", { severity: "high" })) },
      {
        items: items({
          security: { latest: run({ status: "running" }), result: stale },
          tests: { latest: stale, result: stale },
          performance: { latest: stale, result: stale },
          comments: { latest: run({ status: "failed" }), result: null },
          claims: { latest: null, result: null },
          rollout: { latest: run({ status: "cancelled" }), result: null },
          // A re-run doesn't undo the result it would replace.
          complexity: { latest: run({ status: "running" }) },
          observability: { latest: run({ status: "failed" }) },
          risk: { result: run({ incomplete: "1 changed file not read" }) },
          // Follow-ups never hold the verdict.
          improvements: { latest: null, result: null },
        }),
      },
    );
    expect(shown.reasons[0]?.text).toBe("2 findings to answer");
    expect(shown.reasons[1]?.kind).toBe("checks");
    expect(shown.reasons[1]?.listedIn).toBe("notCovered");
    expect(shown.reasons[1]?.text.replace("checks", "check").split(", ").sort()).toEqual([
      "1 cancelled",
      "1 check not run",
      "1 failed",
      "1 incomplete",
      "1 still running",
      "2 out of date",
    ]);
    expect(shown.reasons).toHaveLength(2);
  });

  it("gives CI as the reason until it finishes, pointing to Not covered when that says more", () => {
    const muted = (over: Partial<EvidenceItem> = {}) =>
      page({}, { evidence: [evidence({ tone: "muted", summary: "No checks", ...over })] }).reasons;
    expect(muted()).toEqual([{ kind: "ci", text: "CI: No checks" }]);
    const running = muted({
      summary: "1 running",
      entries: [entry({ title: "lint: running", severity: "info" })],
    });
    expect(running).toEqual([
      { kind: "ci", text: "CI: 1 check without a result", listedIn: "notCovered" },
    ]);
    // The summary says all passed when a check left only notices.
    const notice = entry({ severity: "info", path: "a.ts", line: 1 });
    expect(muted({ summary: "All 4 passed", entries: [notice] })).toEqual([
      { kind: "ci", text: "CI left notices", listedIn: "notCovered" },
    ]);
    expect(page({}, { evidence: null }).reasons).toEqual([
      { kind: "ci", text: "CI: no results for this commit" },
    ]);
  });

  it("keeps CI apart from the findings, and what it left from what it hasn't finished", () => {
    const pending = entry({ title: "lint: running", severity: "info" });
    const reasons = (over: Partial<EvidenceItem>) =>
      page({ bugs: check(finding("x")) }, { evidence: [evidence(over)] }).reasons.map((r) => [
        r.text,
        r.listedIn,
      ]);
    const warning = entry({ severity: "medium", path: "a.ts", line: 1 });
    expect(reasons({ tone: "warn", summary: "1 running", entries: [warning, pending] })).toEqual([
      ["1 finding to answer", "needsAnswer"],
      ["CI left warnings", "needsAnswer"],
      ["CI: 1 check without a result", "notCovered"],
    ]);
    expect(
      reasons({
        tone: "bad",
        summary: "2 of 8 failing",
        entries: [entry(), entry()],
        hiddenEntries: 7,
      }),
    ).toEqual([
      ["1 finding to answer", "needsAnswer"],
      ["CI: 2 of 8 failing", "needsAnswer"],
    ]);
    const error = entry({ path: "a.ts", line: 1 });
    expect(reasons({ tone: "bad", entries: [error] })[1]?.[0]).toBe("CI left errors");
  });

  it("doesn't give as a reason what is listed but doesn't hold the verdict", () => {
    const low = { severity: "low" as const };
    const shown = page(
      {
        security: check(finding("s", low)),
        improvements: check(finding("i", { alsoIn: ["security"] })),
        risk: risk({ concerns: [finding("r")] }),
      },
      {
        evidence: [
          evidence(),
          evidence({
            id: "code-scanning",
            entries: [entry(low), entry({ title: "m", severity: "medium" })],
          }),
        ],
      },
    );
    expect(shown.needsAnswer).toHaveLength(5);
    expect(shown.verdict).toBe("ready");
    expect(shown.reasons).toEqual([]);
  });

  it("counts a security bot's comments, not the note that more are hidden", () => {
    const bots = evidence({
      id: "security-bots",
      entries: [entry({ severity: "low" })],
      hiddenEntries: 3,
    });
    expect(page({}, { evidence: [evidence(), bots] }).reasons.map((r) => r.text)).toEqual([
      "1 finding to answer",
    ]);
  });

  it("names a mixed mutation result that missed no bug", () => {
    const run = { ...mixed, summary: { ...mixed.summary, survived: 0 } } as MutationRun;
    const [item] = page({}, { mutation: run }).needsAnswer;
    expect(item?.badge).toBe("tests: mixed");
    expect(item?.title).toBe("Too few deliberate bugs reached a test to call the tests strong");
  });
});

describe("feedback targets", () => {
  it("keeps the verdict's key while its reasons change, and records which verdict it was", () => {
    const one = verdictTarget(page({ bugs: check(finding("x")) }), "summary");
    const two = verdictTarget(page({ bugs: check(finding("x"), finding("y")) }), "summary");
    expect(one.item).toEqual({
      title: "Can't tell yet",
      detail: "Why: 1 finding to answer. Needs a closer look for: 1 medium finding.",
      rating: "unknown",
    });
    expect(two.item.detail).toContain("2 medium findings");
    expect(two.item.title).toBe(one.item.title);
    expect(verdictTarget(page(), "summary").item.title).toBe("Ready");
  });

  it("offers an impact score only the levels it isn't at", () => {
    const target = impactTarget(risk(), impact(4, []));
    expect(target.item.rating).toBe("4/5");
    expect(target.ratings).toEqual(["low", "medium"]);
  });

  it("files a mutation result under its own run, once it has one for this commit", () => {
    const done = {
      id: "m1",
      status: "succeeded",
      isCurrentHead: true,
      summary: { verdict: "weak", killed: 3, survived: 5, uncovered: 1, valid: 8 },
    } as MutationRun;
    const target = mutationTarget(done);
    expect(target?.runId).toBe("m1");
    expect(target?.item).toEqual({
      title: "Mutation testing",
      detail: "Of 8 mutants scored, 3 caught and 5 missed; 1 in code no test runs.",
      rating: "weak",
    });
    expect(mutationTarget({ ...done, isCurrentHead: false })).toBeNull();
    expect(mutationTarget({ ...done, status: "running" })).toBeNull();
  });

  it("offers to post a theme with no risk only for its question", () => {
    const theme: ChangeTheme = {
      title: "Retries",
      description: "Adds retries",
      risk: "none",
      cohesion: "core",
      question: "",
      files: [{ path: "http.ts" }],
      unmitigated: "a timeout",
    };
    expect(themeTarget(theme).canPost).toBe(false);
    expect(themeTarget({ ...theme, risk: "low" }).canPost).toBe(true);
    expect(themeTarget({ ...theme, question: "Why here?" }).canPost).toBe(true);
  });
});

describe("what folds", () => {
  const disagree = { verdict: "disagree" as const, reason: "no" };

  it("puts every item in one place", () => {
    const shown = page({
      bugs: check(finding("high", { severity: "high" }), finding("low", { severity: "low" })),
      improvements: check(finding("idea", { severity: "high" })),
      quality: check(finding("disproved", { secondOpinion: disagree, folded: true })),
      performance: check(finding("disputed", { secondOpinion: disagree })),
      risk: risk({ concerns: [{ title: "unrated", detail: "" }] }),
      claims: { items: [claim({ status: "verified" }), claim()], gaps: [] },
    });
    expect(titles(shown.needsAnswer)).toEqual(["high", "Works offline", "disputed", "unrated"]);
    expect(titles(shown.low)).toEqual(["low"]);
    expect(titles(shown.followUps)).toEqual(["idea"]);
    expect(titles(shown.disproved)).toEqual(["disproved"]);
    expect(shown.disproved[0]?.opinion).toEqual(disagree);
    expect(shown.claims.map((c) => c.status)).toEqual(["verified"]);
  });

  it("never folds a malicious-intent or security finding", () => {
    const low = (title: string, over: Partial<VerificationFinding> = {}) =>
      finding(title, { severity: "low", secondOpinion: disagree, folded: true, ...over });
    const shown = page(
      {
        malice: check(low("m")),
        security: check(low("s")),
        quality: check(low("q", { alsoIn: ["security"] })),
        improvements: check(low("i", { alsoIn: ["malice"] })),
        risk: risk({ concerns: [low("r", { alsoIn: ["security"] })] }),
      },
      { verdictOn: () => "rejected" },
    );
    expect(titles(shown.needsAnswer).sort()).toEqual(["i", "m", "q", "r", "s"]);
    const { low: lows, followUps, disproved, rejected } = shown;
    expect([...lows, ...followUps, ...disproved, ...rejected]).toEqual([]);
  });

  it("leaves a disproved finding out of the verdict and its reasons", () => {
    const report = (folded?: true) => ({ bugs: check(finding("b", { folded })) });
    expect(page(report()).verdict).toBe("unknown");
    expect(page(report()).reasons).toHaveLength(1);
    expect(page(report(true)).verdict).toBe("ready");
    expect(page(report(true)).reasons).toEqual([]);
  });

  it("puts what the server folded for a rejection with what the reviewer rejected, and leaves the rest in view", () => {
    const rejectedBefore = { reason: "Made up", answers: [] };
    const folding = {
      rejectedBefore: { ...rejectedBefore, folds: true as const },
      folded: true as const,
    };
    const shown = page({
      bugs: check(finding("again", folding)),
      quality: check(
        finding("both", { ...folding, secondOpinion: disagree }),
        finding("noted", { rejectedBefore, folded: true, secondOpinion: disagree }),
      ),
      tests: check(finding("worse", { rejectedBefore, severity: "high" })),
      security: check(finding("hole", { rejectedBefore })),
    });
    expect(titles(shown.rejected).sort()).toEqual(["again", "both"]);
    expect(titles(shown.disproved)).toEqual(["noted"]);
    expect(titles(shown.needsAnswer)).toEqual(["worse", "hole"]);
    expect(shown.needsAnswer.map((i) => i.rejectedBefore?.reason)).toEqual(["Made up", "Made up"]);
  });

  it("folds nothing for a rejection the server didn't fold it for", () => {
    const report = {
      bugs: check(finding("low", { severity: "low" }), finding("hole")),
      improvements: check(finding("idea")),
      risk: risk({ concerns: [finding("concern", { severity: "high", secondOpinion: disagree })] }),
    };
    const shown = page(report, { verdictOn: () => "rejected" });
    expect(shown.rejected).toEqual([]);
    expect(titles(shown.needsAnswer)).toEqual(["concern", "hole"]);
    expect(titles(shown.low)).toEqual(["low"]);
    expect(titles(shown.followUps)).toEqual(["idea"]);
  });
});

describe("the list", () => {
  it("puts the worst first, and safety first among equals", () => {
    const shown = page(
      {
        quality: check(finding("quality high", { severity: "high" }), finding("quality medium")),
        security: check(
          finding("security low", { severity: "low" }),
          finding("security high", { severity: "high" }),
        ),
        claims: { items: [claim({ status: "partial" })], gaps: [] },
      },
      { evidence: [evidence({ tone: "bad", entries: [entry()] })] },
    );
    expect(titles(shown.needsAnswer)).toEqual([
      "security high",
      "quality high",
      "test: failed",
      "quality medium",
      "Works offline",
      "security low",
    ]);
  });

  it("names every check that found a problem, and whether a test runs its lines", () => {
    const at = { path: "a.ts", line: 10 };
    const [item, far] = page({
      bugs: check(
        finding("near", { ...at, alsoIn: ["concerns", "tests"] }),
        finding("far", { path: "a.ts", line: 14 }),
      ),
      risk: risk({ impact: impact(2, [change({ path: "a.ts", line: 9 })]) }),
    }).needsAnswer;
    expect(item?.foundBy).toEqual(["Bugs", "Risk", "Test quality"]);
    expect(item?.tests).toBe("No test runs these lines.");
    expect(far?.tests).toBeUndefined();
  });

  it("says nothing about tests when the risk check read another commit", () => {
    const shown = page(
      {
        bugs: check(finding("near", { path: "a.ts", line: 10 })),
        risk: risk({ impact: impact(2, [change({ path: "a.ts", line: 10 })]) }),
      },
      { items: items({ risk: { result: stale } }) },
    );
    expect(shown.needsAnswer[0]?.tests).toBeUndefined();
  });

  it("lists an unmet claim on the finding about the same problem, and ranks it as a blocker", () => {
    const covered = claim({ coveredBy: "bugs", path: "a.ts", line: 11 });
    const shown = page({
      bugs: check(
        finding("elsewhere", { path: "a.ts", line: 90 }),
        finding("same", { path: "a.ts", line: 10 }),
      ),
      claims: { items: [covered], gaps: [] },
    });
    expect(titles(shown.needsAnswer)).toEqual(["same", "elsewhere"]);
    expect(shown.needsAnswer[0]?.claims).toEqual([covered]);
    expect(shown.claims).toEqual([covered]);
  });

  it("keeps what the PR doesn't mention out of the verdict and its list", () => {
    const unclaimed = [{ behaviour: "Deletes old rows", path: "a.ts", line: 3 }];
    const without = page({ claims: { items: [], gaps: [] } });
    const shown = page({ claims: { items: [], gaps: [], unclaimed } });
    expect(shown.unclaimed).toEqual(unclaimed);
    expect([shown.verdict, shown.reasons, shown.needsAnswer]).toEqual([
      without.verdict,
      without.reasons,
      without.needsAnswer,
    ]);
    expect(shown.needsAnswer).toEqual([]);
  });

  it("doesn't say the description leaves something out when a claim wasn't matched", () => {
    const u = { behaviour: "Deletes old rows", path: "a.ts", line: 3 };
    const of = (claimsNotMatched?: number) =>
      page({ claims: { items: [], gaps: [], unclaimed: [u], claimsNotMatched } }).unclaimedLabel;
    expect([of(), of(0), of(2)]).toEqual([
      "Not in the description",
      "Not in the description",
      "No listed claim covers this",
    ]);
    const target = unclaimedTarget(u, of(2));
    expect([target.sectionLabel, target.item.detail]).toEqual([
      "No listed claim covers this",
      "No listed claim covers this.",
    ]);
  });

  it("shows what a partial claim accounts for, and which check it came from", () => {
    const behaviours = [{ behaviour: "Retries twice", path: "a.ts", line: 3 }];
    const partial = claim({ status: "partial", support: "argued", evidence: "e", behaviours });
    const [item] = page({ claims: { items: [partial], gaps: [], unclaimed: [] } }).needsAnswer;
    expect(item?.details).toEqual([{ text: "e" }, { label: "Covers:", text: "Retries twice" }]);
    expect(item?.foundBy).toEqual([`Claim ledger, from ${partial.source}`]);
    expect(item?.target?.sectionLabel).toBe("Claim ledger: partial");
    const old = claim({ status: "partial" });
    const [before] = page({ claims: { items: [old], gaps: [] } }).needsAnswer;
    expect(before?.foundBy).toEqual([`Claims, from ${old.source}`]);
    expect(before?.target?.sectionLabel).toBe("Claims: partial");
  });

  it("says how well a claim that holds is backed, and what is wrong with one that doesn't", () => {
    const badges = (
      [
        ["verified", "tested"],
        ["verified", "argued"],
        ["partial", "argued"],
        ["unverifiable", "unverified"],
        ["missing", "unverified"],
        ["contradicted", "unverified"],
        ["contradicted", "argued"],
        // From before the ledger.
        ["verified", undefined],
        ["unverifiable", undefined],
      ] as const
    ).map(([status, support]) => claimBadge(claim({ status, support })));
    expect(badges).toEqual([
      "Tested",
      "Argued",
      "Partial, argued",
      "Unverified",
      "Missing",
      "Contradicted, unverified",
      "Contradicted",
      "Verified",
      "Can't tell",
    ]);
  });

  it("brings up only a claim its test ran for and didn't show", () => {
    const proved = (outcome: ProofOutcome, current = true) =>
      claim({
        claim: outcome,
        status: "verified",
        support: "tested",
        test: { path: "a.test.ts", line: 3 },
        path: "a.ts",
        line: 9,
        proof: { outcome, reason: `why ${outcome}`, current },
      });
    const outcomes = [
      "proved",
      "weak",
      "unchanged",
      "not-proved",
      "failed",
      "flaky",
      "couldnt-run",
      "not-run",
    ] as const;
    const shown = page({ claims: { items: outcomes.map((o) => proved(o)), gaps: [] } });
    expect(shown.needsAnswer.map((n) => [n.badge, n.path, n.details])).toEqual([
      ["claim not proved", "a.test.ts", [{ text: "why not-proved" }]],
      ["claim test fails", "a.test.ts", [{ text: "why failed" }]],
      ["claim flaky test", "a.test.ts", [{ text: "why flaky" }]],
    ]);
    expect(shown.verdict).toBe("unknown");
    expect(shown.assessment.concerns).toContain("3 claims their tests don't show");
    expect(shown.claims.map(claimBadge)).toEqual([
      "Proved",
      "Weaker proof",
      "Unchanged",
      "Tested",
      "Tested",
    ]);
    // Posted on the test, but still the claim's own feedback.
    const target = shown.needsAnswer[1]?.target;
    expect(target?.sectionLabel).toEndWith(": test fails");
    expect(target?.place).toEqual({ path: "a.test.ts", line: 3 });
    expect([target?.item.path, target?.item.line]).toEqual(["a.ts", 9]);

    const stale = page({ claims: { items: outcomes.map((o) => proved(o, false)), gaps: [] } });
    expect(stale.needsAnswer).toEqual([]);
    expect(claimCounts(stale.claims)).toBe("8 tested");
  });

  it("lists a covered claim by itself when its finding is folded or can't be told", () => {
    const covered = claim({ coveredBy: "bugs", path: "a.ts", line: 11 });
    const folded = page({
      bugs: check(finding("same", { path: "a.ts", line: 10, severity: "low" })),
      claims: { items: [covered], gaps: [] },
    });
    expect(titles(folded.needsAnswer)).toEqual(["Works offline"]);
    expect(folded.claims).toEqual([]);
    // Line numbers from two commits can't be compared.
    const older = page(
      {
        bugs: check(finding("same", { path: "a.ts", line: 10 })),
        claims: { items: [covered], gaps: [] },
      },
      { items: items({ bugs: { result: stale } }) },
    );
    expect(titles(older.needsAnswer)).toEqual(["Works offline", "same"]);
  });

  it("keeps scanner alerts of any severity, says how many are missing, and leaves out CI annotations", () => {
    const shown = page(
      {},
      {
        evidence: [
          evidence({
            tone: "bad",
            entries: [entry(), entry({ title: "expected 2", path: "a.test.ts", line: 3 })],
          }),
          evidence({
            id: "code-scanning",
            label: "Code scanning alerts",
            entries: [entry({ title: "weak hash", severity: "info" })],
            hiddenEntries: 7,
          }),
          evidence({ id: "coverage-bots", entries: [entry({ title: "82%" })] }),
        ],
      },
    );
    expect(titles(shown.needsAnswer)).toEqual([
      "test: failed",
      "Code scanning alerts: 7 more not shown here; read them on the PR.",
      "weak hash",
    ]);
  });

  it("says what in a passing CI holds the verdict", () => {
    const passed = (over: Partial<EvidenceItem>) => page({}, { evidence: [evidence(over)] });
    const lint = entry({ title: "lint warning", severity: "medium", path: "a.ts", line: 3 });
    const warned = passed({ tone: "warn", entries: [lint, lint] });
    expect(warned.verdict).toBe("unknown");
    expect(titles(warned.needsAnswer)).toEqual([
      "CI left 2 warnings, listed under Checks and scores",
    ]);
    const annotated = passed({ tone: "bad", entries: [{ ...lint, severity: "high" }] });
    expect(annotated.needsAnswer.map((n) => [n.title, n.path, n.line])).toEqual([
      ["lint warning", "a.ts", 3],
    ]);
    const cancelled = passed({
      tone: "muted",
      entries: [entry({ title: "deploy: cancelled", severity: "low" })],
    });
    expect(cancelled.verdict).toBe("unknown");
    expect(cancelled.notCovered.map((n) => n.text)).toEqual([
      "CI checks without a result: deploy: cancelled.",
    ]);
  });

  it("marks a finding whose quoted code wasn't found, and puts it last among equals", () => {
    const { needsAnswer } = reviewPage({
      report: {
        bugs: check(finding("No place", { noLine: true, fix: "Close it" }), finding("Placed")),
      } as VerificationReport,
      evidence: [evidence()],
      items: items(),
      headSha: HEAD,
    });
    expect(needsAnswer.map((n) => [n.title, n.noLine])).toEqual([
      ["Placed", undefined],
      ["No place", true],
    ]);
    expect(needsAnswer[1]?.target?.item.detail).toBe("d\nSuggested fix: Close it");

    const low = { severity: "low" as const };
    const shown = page({
      bugs: check(finding("No place", { ...low, noLine: true }), finding("Placed", low)),
    });
    expect(shown.low.map((n) => n.title)).toEqual(["Placed", "No place"]);
  });

  it("keeps two identical findings apart", () => {
    const shown = page({ bugs: check(finding("x"), finding("x")) });
    expect(new Set(shown.needsAnswer.map((n) => n.id)).size).toBe(2);
  });

  it("marks what a check said about an older commit", () => {
    const shown = page(
      { bugs: check(finding("old")), tests: check(finding("new")) },
      { items: items({ bugs: { result: stale } }) },
    );
    expect(shown.needsAnswer.map((n) => [n.title, n.current])).toEqual([
      ["old", false],
      ["new", true],
    ]);
    expect(shown.ranAt).toBe("Checks ran at abc1234");
  });

  it("says which commit reused results are from", () => {
    const kept = (reusedFrom: string) => ({ result: run({ headSha: reusedFrom, reusedFrom }) });
    const ranAt = (over: Parameters<typeof items>[0]) => page({}, { items: items(over) }).ranAt;
    const one = { bugs: kept("0ld5678eeee"), tests: kept("0ld5678eeee") };
    expect(ranAt(one)).toBe("Checks hold at abc1234, 2 reused from 0ld5678");
    expect(ranAt({ ...one, risk: kept("1111111eeee") })).toBe(
      "Checks hold at abc1234, 3 reused from earlier commits",
    );
  });

  it("says a result is out of date, not at an older commit, when only the description changed", () => {
    const story = { result: run({ current: false, storyOutdated: true }) };
    const one = page({}, { items: items({ claims: story }) });
    expect(one.ranAt).not.toContain("older commit");
    expect(one.storyOutdatedSections.has("claims")).toBe(true);
    const gaps = one.notCovered.map((n) => n.text);
    expect(gaps).toContain("Read an older description of the PR: Claim ledger.");
    expect(gaps.join()).not.toContain("Checked at");
  });

  it("keeps why the coding session disagreed with a finding or a claim", () => {
    const sessionAnswer = { answer: "disagree", reason: "Callers check it." } as const;
    const shown = page({ bugs: check({ ...finding("x"), sessionAnswer }) });
    expect(shown.needsAnswer[0]?.sessionAnswer).toEqual(sessionAnswer);
  });
});

describe("what to read", () => {
  const read = (path: string, lines?: { start: number; end: number }) => ({
    path,
    reason: `${path}?`,
    ...(lines && { lines }),
  });

  it("shows four, and keeps the rest with those a problem above is about", () => {
    const shown = page({
      mustRead: [
        read("raised.ts", { start: 1, end: 20 }),
        ...["a", "b", "c", "d", "e"].map((p) => read(p)),
      ],
      bugs: check(finding("x", { path: "raised.ts", line: 20 })),
    });
    expect(shown.reads.map((r) => r.path)).toEqual(["a", "b", "c", "d"]);
    expect(shown.moreReads.map((m) => [m.entry.path, m.raisedAbove])).toEqual([
      ["e", false],
      ["raised.ts", true],
    ]);
  });

  it("puts places that look off first, and never hides one behind a problem above", () => {
    const flags = [{ note: "Inverted?" }];
    const shown = page({
      mustRead: [
        ...["a", "b", "c", "d"].map((p) => read(p)),
        { ...read("off.ts", { start: 1, end: 9 }), flags },
      ],
      bugs: check(finding("x", { path: "off.ts", line: 5 })),
    });
    expect(shown.reads.map((r) => r.path)).toEqual(["off.ts", "a", "b", "c"]);
  });

  it("keeps a place whose question no shown problem answers", () => {
    const mustRead = [read("a.ts", { start: 1, end: 20 })];
    const line = (n: number, severity: "low" | "medium" = "medium") =>
      check(finding("x", { path: "a.ts", line: n, severity }));
    expect(page({ mustRead, bugs: line(21) }).reads).toHaveLength(1);
    expect(page({ mustRead, bugs: line(5, "low") }).reads).toHaveLength(1);
    expect(page({ mustRead: [read("a.ts")], bugs: line(5) }).reads).toHaveLength(1);
    // Line numbers from two commits can't be compared.
    const mixed = page({ mustRead, bugs: line(5) }, { items: items({ bugs: { result: stale } }) });
    expect(mixed.reads).toHaveLength(1);
  });
});

describe("what isn't covered", () => {
  const texts = (report: Partial<VerificationReport>, input: Partial<ReviewPageInput> = {}) =>
    page(report, input).notCovered.map((n) => n.text);

  it("says so when nothing has run, without naming every check", () => {
    const none = reviewPage({
      report: null,
      evidence: null,
      items: items().map((i) => ({ ...i, latest: null, result: null })),
      defaultSections: DEFAULT_SECTIONS,
      headSha: HEAD,
    });
    expect(none.verdict).toBe("unknown");
    expect(none.anyResult).toBe(false);
    // The reasons count the checks not run.
    expect(none.ranAt).toBe("");
    expect(none.notCovered.map((n) => n.text)).toEqual(["No check has run on this PR yet."]);
  });

  it("names a check the verdict waits on that the repo didn't pick", () => {
    const shown = page(
      {},
      { items: items({ security: { latest: null, result: null } }), defaultSections: ["bugs"] },
    );
    expect(shown.verdict).toBe("unknown");
    expect(shown.notCovered.map((n) => n.text)).toEqual(["Never run: Security."]);
  });

  it("says what CI and the scanners couldn't read, even when the rest is ready", () => {
    const scanning = (note: string) =>
      evidence({ id: "code-scanning", label: "Code scanning alerts", tone: "muted", note });
    const shown = page(
      {},
      { evidence: [evidence({ note: "Some checks are hidden." }), scanning("No access.")] },
    );
    expect(shown.notCovered.map((n) => n.text)).toEqual([
      "CI checks: Some checks are hidden.",
      "Code scanning alerts: No access.",
    ]);
    const azure = page(
      {},
      { evidence: [evidence(), scanning("This provider has no code scanning alerts.")] },
    );
    expect(azure.notCovered).toEqual([]);
  });

  it("groups failed, cancelled, running and older checks by why", () => {
    const failed = { latest: run({ status: "failed" as const, error: "no key" }) };
    expect(
      texts(
        {},
        {
          items: items({
            bugs: failed,
            tests: failed,
            quality: { latest: run({ status: "cancelled" }) },
            risk: { latest: run({ status: "running" }), result: null },
            security: { result: stale },
          }),
        },
      ),
    ).toEqual([
      "Still running: Risk.",
      "Last run failed (no key): Bugs, Test quality.",
      "Last run cancelled: Code quality.",
      "Checked at 0ld5678, but the PR is now at abc1234: Security.",
    ]);
  });

  it("lists unread files, and a check's own gaps once", () => {
    const { notCovered } = page(
      {
        coverage: {
          examined: 1,
          total: 2,
          skimmed: [],
          notExamined: [{ path: "big.ts", reason: "too large" }],
          laneGaps: [
            { check: CHECK_LABEL.bugs, paths: ["a.ts"] },
            { check: CHECK_LABEL.tests, paths: ["b.ts"] },
          ],
        },
      },
      { items: items({ bugs: { result: run({ incomplete: "1 changed file not read" }) } }) },
    );
    expect(notCovered.map((n) => [n.text, n.files?.map((f) => f.path)])).toEqual([
      ["Bugs is incomplete: 1 changed file not read.", ["a.ts"]],
      ["No check read 1 of the 2 changed files. Review it yourself.", ["big.ts"]],
      ["Not examined by Test quality: 1 file.", ["b.ts"]],
    ]);
  });

  it("moves a check's own failure note here, out of the low findings", () => {
    const shown = page({
      malice: check(finding("Check did not complete", { severity: "low" })),
      risk: risk({ concerns: [{ title: "Check did not complete", detail: "" }] }),
    });
    expect(shown.notCovered.map((n) => n.text)).toEqual([
      "Risk is incomplete: part of it failed.",
      "Malicious intent is incomplete: part of it failed.",
    ]);
    expect([...shown.needsAnswer, ...shown.low]).toEqual([]);
  });

  it("covers old reports, a failed map or rating, unread tickets and steps left", () => {
    expect(texts({ coverage: undefined })[0]).toContain("doesn't record which files");
    expect(texts({ coverage: { unknown: true } })[0]).toContain("couldn't count which files");
    expect(texts({ changeMap: { intent: "", themes: [], unmapped: ["a"] } })[0]).toContain(
      "The change map grouped no files",
    );
    expect(texts({ approach: { rating: "unrated", reason: "r", alternative: "" } })).toEqual([
      "Simpler approach not rated: r",
    ]);
    expect(texts({ claims: { items: [], gaps: [], ticketNotes: ["No access to X-1"] } })).toEqual([
      "No access to X-1",
    ]);
    expect(
      texts({ claims: { items: [], gaps: [], unclaimed: [], blindNotes: ["Not read: a.ts"] } }),
    ).toEqual(["Not read: a.ts"]);
    const skipped = [{ step: "s", reason: "r" }];
    expect(texts({ playbookVerify: { status: "pass", findings: [], skipped } })).toEqual([
      "Playbook verification: 1 step left for you, listed under Checks and scores.",
    ]);
    const mutation = { status: "failed", isCurrentHead: true, summary: null } as MutationRun;
    expect(texts({}, { mutation })).toEqual(["Mutation testing: the last pass failed."]);
  });

  it("lists an incomplete check with the commands that gave no result, whatever else it found", () => {
    const command = (status: RepoCommand["status"], ...argv: string[]): RepoCommand => ({
      argv,
      why: "",
      status,
      exitCode: null,
      reason: null,
      output: "",
    });
    const commands = [
      command("passed", "bun", "test"),
      command("couldnt-run", "bun", "run", "lint"),
      command("not-run", "make", "e2e"),
    ];
    const gap =
      "Repo verification is incomplete. Couldn't run: bun run lint. Not run: make e2e. See why under Checks and scores.";
    for (const repoVerify of [
      { status: "incomplete" as const, findings: [], commands },
      { ...check(finding("A command failed")), commands },
    ]) {
      const p = page({ repoVerify });
      expect(p.verdict).toBe("unknown");
      expect(p.notCovered.map((g) => g.text)).toEqual([gap]);
      expect(p.reasons).toContainEqual({
        kind: "checks",
        text: "2 repo commands without a result",
        listedIn: "notCovered",
      });
    }
    const both = page(
      { repoVerify: { status: "incomplete", findings: [], commands } },
      {
        items: [
          {
            ...items()[0],
            section: "repoVerify",
            label: SECTION_LABEL.repoVerify,
            result: run({ incomplete: "1 file not read" }),
          } as ChecklistItem,
        ],
      },
    );
    expect(both.notCovered.map((g) => g.text)).toEqual([
      "Repo verification is incomplete: 1 file not read. Couldn't run: bun run lint. Not run: make e2e. See why under Checks and scores.",
    ]);
    // The failed command's finding is listed under the check that reported it first.
    const failed = page({
      repoVerify: {
        status: "incomplete",
        findings: [],
        commands: [command("failed", "bun", "test")],
      },
    });
    expect(failed.verdict).toBe("unknown");
    expect(failed.reasons.map((r) => r.text)).toEqual(["Repo verification is incomplete"]);
    expect(failed.notCovered.map((g) => g.text)).toEqual([
      "Repo verification is incomplete. Not every command passed; see Checks and scores.",
    ]);
  });
});

describe("what a drafted comment is about", () => {
  it("is the same item the report's own buttons save feedback on", () => {
    const report: VerificationReport = {
      mustRead: [],
      changeMap: { intent: "", unmapped: [], themes: [{ ...outlier, question: "Why?" }] },
      claims: {
        items: [claim({ path: "offline.ts", line: 3 })],
        gaps: [finding("TODO left", { fix: "Finish it", path: "todo.ts", line: 8 })],
      },
      tests: check(finding("No eviction test", { fix: "Add one", path: "cache.ts", line: 12 })),
      risk: risk({ concerns: [{ title: "Stale reads", detail: "d", fix: "Clear it" }] }),
    };
    const drafted = draftComments(report, null, new Set()).map((d) => d.about);
    const { needsAnswer, low, followUps } = page(report);
    const shown = [...needsAnswer, ...low, ...followUps].map((i) => i.target as ItemTarget);
    const parts = (t: Pick<ItemTarget, "section" | "kind" | "item"> | undefined) =>
      [
        t?.section,
        t?.kind,
        t?.item.title,
        t?.item.detail,
        t?.item.rating,
        t?.item.path,
        t?.item.line,
      ]
        .map((v) => v ?? "")
        .join("|");
    expect(drafted).toHaveLength(5);
    expect(drafted.map(parts).sort()).toEqual(shown.map(parts).sort());
  });
});

describe("what would stop a problem from recurring", () => {
  const suggestion = (id: string, ...caught: string[]): PreventionSuggestion => ({
    id,
    kind: "lint-rule",
    change: "Ban it",
    findings: caught.map((title) => ({ section: "bugs", title, path: null, line: null })),
    check: { name: "bun run check", path: "package.json", line: 9 },
    pastCases: [],
    falseAlarms: [],
    started: false,
    workspaceId: null,
  });
  const report = {
    bugs: check(finding("worst", { severity: "high" }), finding("minor", { severity: "low" })),
    quality: check(finding("elsewhere")),
  };
  const shownOn = (input: Partial<ReviewPageInput>) => {
    const p = page(report, input);
    return [...p.needsAnswer, ...p.low, ...p.followUps, ...p.disproved, ...p.rejected].flatMap(
      (i) => (i.prevention ? [[i.title, i.prevention.id]] : []),
    );
  };

  it("shows once, on the worst finding it would have caught", () => {
    expect(shownOn({ prevention: [suggestion("a", "worst", "minor")] })).toEqual([["worst", "a"]]);
    // Another check's finding of the same name isn't the one it is about.
    expect(shownOn({ prevention: [suggestion("a", "elsewhere")] })).toEqual([]);
  });

  it("goes on the finding at its line when two share a title", () => {
    const twice = [3, 40].map((line) => finding("same", { path: "a.ts", line, severity: "high" }));
    const about = { section: "bugs", title: "same", path: "a.ts", line: 40 };
    const p = page(
      { bugs: check(...twice) },
      { prevention: [{ ...suggestion("a"), findings: [about] }] },
    );
    expect(p.needsAnswer.filter((i) => i.prevention).map((i) => i.line)).toEqual([40]);
  });

  it("gives each finding at most one", () => {
    const prevention = [suggestion("a", "worst", "minor"), suggestion("b", "worst", "minor")];
    expect(shownOn({ prevention })).toEqual([
      ["worst", "a"],
      ["minor", "b"],
    ]);
  });

  it("leaves out a finding the reviewer rejected, wherever that shows", () => {
    const rejecting = (title: string) => ({
      prevention: [suggestion("a", "worst", "minor")],
      verdictOn: (t: ItemTarget) => (t.item.title === title ? ("rejected" as const) : null),
    });
    expect(shownOn(rejecting("worst"))).toEqual([["minor", "a"]]);
    expect(shownOn(rejecting("minor"))).toEqual([["worst", "a"]]);
    expect(shownOn({ ...rejecting("minor"), prevention: [suggestion("a", "minor")] })).toEqual([]);
    const answer = { runId: "r", section: "bugs", kind: "finding", itemKey: "k" } as const;
    const suggests = (answers: (typeof answer & { item: FeedbackItem })[]) => {
      const hole = finding("hole", { rejectedBefore: { reason: "no", answers } });
      const shown = page({ bugs: check(hole) }, { prevention: [suggestion("a", "hole")] });
      return shown.needsAnswer.map((i) => !!i.prevention);
    };
    expect(suggests([{ ...answer, item: { title: "hole", detail: "" } }])).toEqual([false]);
    // Only one like it was rejected.
    expect(suggests([])).toEqual([true]);
  });
});
