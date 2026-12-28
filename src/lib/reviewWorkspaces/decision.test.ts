import { describe, expect, it } from "bun:test";
import { assessReview, draftComments, postedAsDraft, reviewSummary } from "./decision";
import type { ReviewDraft } from "./drafts";
import type { MutationRun } from "./mutation";
import type { VerificationUpstack } from "./verification";
import {
  type ChecklistItem,
  type ChecklistRun,
  DEFAULT_SECTIONS,
  type EvidenceItem,
  type ReportSection,
  type VerificationReport,
} from "./verification";

const run = (current: boolean): ChecklistRun => ({
  id: "r",
  status: "succeeded",
  live: false,
  headSha: "h",
  current,
  error: null,
  costUsd: null,
  startedAt: "",
  finishedAt: null,
});

/** Every default section, each with a current result unless listed in `notRun`. */
const items = (notRun: readonly ReportSection[] = []): ChecklistItem[] =>
  DEFAULT_SECTIONS.map((section) => ({
    section,
    theme: "correctness",
    label: section,
    description: "",
    latest: run(!notRun.includes(section)),
    result: notRun.includes(section) ? null : run(true),
  }));

const pass = { status: "pass" as const, findings: [] };

const clean: VerificationReport = {
  summary: "Adds a cache.",
  mustRead: [],
  changeMap: {
    intent: "Cache user lookups.",
    unmapped: [],
    themes: [
      {
        title: "Cache lookups",
        description: "",
        risk: "medium",
        cohesion: "core",
        question: "",
        files: [{ path: "src/cache.ts" }],
      },
    ],
  },
  claims: {
    items: [
      {
        claim: "Caches",
        source: "description",
        status: "verified",
        evidence: "",
        path: "src/cache.ts",
        line: 3,
      },
    ],
    gaps: [],
  },
  risk: { level: "low", clientImpact: "None.", mitigations: [], concerns: [] },
  tests: pass,
  complexity: pass,
  performance: pass,
  comments: pass,
  observability: pass,
  quality: pass,
  approach: { rating: "no-simpler", reason: "", alternative: "" },
};

const evidenceItem = (over: Partial<EvidenceItem> & Pick<EvidenceItem, "id">): EvidenceItem => ({
  theme: "correctness",
  label: over.id,
  description: "",
  summary: "",
  tone: "good",
  entries: [],
  hiddenEntries: 0,
  note: null,
  ...over,
});

const ci = (tone: EvidenceItem["tone"], summary: string): EvidenceItem =>
  evidenceItem({
    id: "ci-checks",
    summary,
    tone,
    entries:
      tone === "bad"
        ? [
            {
              source: "tests",
              title: "tests: failed",
              detail: "2 failed",
              severity: "high",
              path: null,
              line: null,
              url: null,
            },
            // An annotation shows on its line on the PR already.
            {
              source: "tests",
              title: "orders > sorts",
              detail: "expected 2",
              severity: "high",
              path: "src/a.test.ts",
              line: 4,
              url: null,
            },
          ]
        : [],
  });

const green = [ci("good", "All 4 passed")];

describe("the suggested decision", () => {
  it("suggests approving when CI passed and every check ran on this commit with nothing to raise", () => {
    expect(assessReview(clean, green, items())).toEqual({
      suggestion: "approve",
      blockers: [],
      concerns: [],
      attention: [],
      notRun: [],
    });
  });

  it("doesn't suggest approving when a repo command couldn't run", () => {
    const withCommand = (status: "passed" | "couldnt-run" | "not-run"): VerificationReport => ({
      ...clean,
      repoVerify: {
        status: status === "passed" ? "pass" : "incomplete",
        findings: [],
        commands: [
          { argv: ["bun", "test"], why: "w", status, exitCode: 1, reason: null, output: "" },
        ],
      },
    });
    expect(assessReview(withCommand("passed"), green, items()).suggestion).toBe("approve");
    for (const status of ["couldnt-run", "not-run"] as const) {
      const a = assessReview(withCommand(status), green, items());
      expect(a.suggestion).toBe("review_deeper");
      expect(a.concerns).toEqual([
        "Repo verification: 1 command didn't run, so nothing is known from it",
      ]);
    }
    const noCommands = { ...clean, repoVerify: { status: "incomplete" as const, findings: [] } };
    expect(assessReview(noCommands, green, items()).suggestion).toBe("review_deeper");
  });

  it("still suggests approving beside improvements, which are follow-ups", () => {
    const idea = (severity: "high" | "medium", line: number) => ({
      title: `Capture the selection, not the whole screen (${severity})`,
      detail: "d",
      severity,
      path: "src/screen.ts",
      line,
    });
    const withIdeas: VerificationReport = {
      ...clean,
      improvements: { status: "issues", findings: [idea("high", 4), idea("medium", 9)] },
    };
    // Even on lines a layer above changes, and with no improvements run on this commit.
    const upstack: VerificationUpstack = {
      headSha: "h",
      note: null,
      layers: [
        {
          number: 8,
          url: "u",
          stale: false,
          files: [{ path: "src/screen.ts", ranges: [{ start: 1, end: 10 }] }],
        },
      ],
    };
    expect(assessReview(withIdeas, green, items(), null, upstack)).toEqual({
      suggestion: "approve",
      blockers: [],
      concerns: [],
      attention: [],
      notRun: [],
    });
    expect(assessReview(clean, green, items(["improvements"])).suggestion).toBe("approve");
    const drafts = draftComments(withIdeas, [], new Set(["improvements"]));
    expect(drafts.map((d) => [d.source, d.severity, d.pickedByDefault])).toEqual([
      ["Improvements", "high", false],
      ["Improvements", "medium", false],
    ]);
  });

  it("holds the PR on a security finding", () => {
    const withHole = (severity: "high" | "medium"): VerificationReport => ({
      ...clean,
      security: {
        status: "issues",
        findings: [{ title: "Email text reaches the prompt unfenced", detail: "d", severity }],
      },
    });
    expect(assessReview(withHole("high"), green, items())).toMatchObject({
      suggestion: "request_changes",
      blockers: ["1 high finding"],
    });
    expect(assessReview(withHole("medium"), green, items()).suggestion).toBe("review_deeper");
  });

  it("won't suggest approving on a check that covered only part of the change", () => {
    const partial = items().map((i) =>
      i.section === "bugs" || i.section === "improvements"
        ? { ...i, result: { ...run(true), incomplete: "3 changed files not read" } }
        : i,
    );
    expect(assessReview(clean, green, partial)).toEqual({
      suggestion: "review_deeper",
      blockers: [],
      // Improvements are follow-ups, so a partial one isn't waited on.
      concerns: ["bugs is incomplete: 3 changed files not read"],
      attention: [],
      notRun: [],
    });
    // An older commit's result is only listed as not run.
    const stale = items().map((i) =>
      i.section === "bugs"
        ? { ...i, result: { ...run(false), incomplete: "part of it failed" } }
        : i,
    );
    expect(assessReview(clean, green, stale)).toMatchObject({ concerns: [], notRun: ["bugs"] });
  });

  it("puts a finding on a file the PR doesn't change into the summary, not on a line", () => {
    const report: VerificationReport = {
      ...clean,
      bugs: {
        status: "issues",
        findings: [
          {
            title: "Reaches an old bug",
            detail: "d",
            severity: "high",
            path: "src/old.ts",
            line: 3,
          },
          { title: "In the change", detail: "d", severity: "high", path: "src/new.ts", line: 7 },
        ],
      },
    };
    const drafts = draftComments(report, [], new Set(["bugs"]), new Set(["src/new.ts"]));
    expect(drafts.map((d) => [d.title, d.path, d.line])).toEqual([
      ["Reaches an old bug", undefined, undefined],
      ["In the change", "src/new.ts", 7],
    ]);
  });

  it("doesn't count or draft what the second opinion disproved", () => {
    const at = { detail: "d", severity: "medium" as const, path: "src/new.ts", line: 7 };
    const report = (folded?: true): VerificationReport => ({
      ...clean,
      bugs: { status: "issues", findings: [{ title: "Bug", ...at, folded }] },
      claims: { items: [], gaps: [{ title: "Gap", ...at, folded }] },
      risk: {
        level: "low",
        clientImpact: "",
        mitigations: [],
        concerns: [{ title: "Concern", ...at, folded }],
      },
    });
    const titles = (r: VerificationReport) =>
      draftComments(r, [], new Set(["bugs", "claims", "risk"]))
        .filter((d) => !d.folded)
        .map((d) => d.title);
    expect(titles(report()).sort()).toEqual(["Bug", "Concern", "Gap"]);
    expect(titles(report(true))).toEqual([]);
    expect(assessReview(report(), green, items()).concerns).toEqual(["2 medium findings"]);
    expect(assessReview(report(true), green, items()).suggestion).toBe("approve");
  });

  it("asks for changes for a high bug, like any other high finding", () => {
    const buggy: VerificationReport = {
      ...clean,
      bugs: {
        status: "issues",
        findings: [
          { title: "A second save drops the first", detail: "d", severity: "high", path: "a.ts" },
        ],
      },
    };
    expect(assessReview(buggy, green, items())).toMatchObject({
      suggestion: "request_changes",
      blockers: ["1 high finding"],
    });
  });

  it("won't suggest approving until CI has passed on this commit", () => {
    for (const [evidence, concern] of [
      [null, "No CI results for this commit yet"],
      [[], "No CI results for this commit yet"],
      [[ci("muted", "2 of 4 still running")], "CI: 2 of 4 still running"],
      [[ci("muted", "No checks reported")], "CI: No checks reported"],
    ] as const) {
      expect(assessReview(clean, evidence, items())).toMatchObject({
        suggestion: "review_deeper",
        concerns: [concern],
      });
    }
  });

  it("asks for changes for each thing that blocks on its own", () => {
    const blocked = (report: VerificationReport, evidence: EvidenceItem[] = green) =>
      assessReview(report, evidence, items()).blockers;
    expect(blocked(clean, [ci("bad", "1 of 4 failing")])).toEqual(["CI: 1 of 4 failing"]);
    expect(
      blocked(clean, [
        ...green,
        evidenceItem({
          id: "code-scanning",
          entries: [
            {
              source: "CodeQL",
              title: "XSS",
              detail: "",
              severity: "high",
              path: "a.ts",
              line: 1,
              url: null,
            },
          ],
        }),
      ]),
    ).toEqual(["1 high code scanning alert"]);
    for (const status of ["missing", "contradicted"] as const) {
      expect(
        blocked({
          ...clean,
          claims: {
            items: [{ claim: "Invalidates", source: "ABC-1", status, evidence: "" }],
            gaps: [],
          },
        }),
      ).toEqual([`Claim ${status}: Invalidates`]);
    }
    expect(
      blocked({
        ...clean,
        tests: { status: "issues", findings: [{ title: "t", detail: "", severity: "high" }] },
      }),
    ).toEqual(["1 high finding"]);
    // Unfinished work the claims check found counts like a finding.
    expect(
      blocked({
        ...clean,
        claims: { items: [], gaps: [{ title: "TODO", detail: "", severity: "high" }] },
      }),
    ).toEqual(["1 high finding"]);
  });

  it("says a risky change with nothing wrong has no issues, and which part to read", () => {
    const risk = { level: "high", clientImpact: "Stale profiles.", mitigations: [], concerns: [] };
    const wide = { ...risk, level: "low", clientImpact: "Wide.", impact: { band: 4 } };
    for (const [shape, said] of [
      [risk, "High risk: Stale profiles."],
      [wide, "High risk: Wide."],
    ] as const) {
      const report = { ...clean, risk: shape as never };
      expect(assessReview(report, green, items())).toEqual({
        suggestion: "read_first",
        blockers: [],
        concerns: [],
        attention: [said],
        notRun: [],
      });
      // A real problem still decides.
      expect(assessReview(report, [ci("bad", "1 failing")], items())).toMatchObject({
        suggestion: "request_changes",
        attention: [said],
      });
    }
  });

  it("suggests a closer look for each thing that deserves one", () => {
    const concerned = (report: VerificationReport, evidence: EvidenceItem[] = green) => {
      const assessed = assessReview(report, evidence, items());
      expect(assessed.suggestion).toBe("review_deeper");
      return assessed.concerns;
    };
    expect(
      concerned({
        ...clean,
        changeMap: {
          intent: "i",
          unmapped: [],
          themes: [
            {
              title: "Bump timeout",
              description: "",
              risk: "low",
              cohesion: "outlier",
              question: "Why?",
              files: [{ path: "src/http.ts" }],
            },
          ],
        },
      }),
    ).toEqual(["1 change doesn't seem to belong to the PR's goal: Bump timeout"]);
    expect(
      concerned({
        ...clean,
        claims: {
          items: [
            { claim: "c", source: "title", status: "partial", evidence: "", path: "a", line: 1 },
          ],
          gaps: [],
        },
      }),
    ).toEqual(["1 claim only partly met"]);
    const concern = { title: "Locks the table", detail: "d", severity: "high" as const };
    expect(
      concerned({
        ...clean,
        risk: {
          level: "low",
          clientImpact: "None.",
          mitigations: [],
          concerns: [
            concern,
            { ...concern, folded: true },
            { ...concern, severity: "medium" as const },
          ],
        },
      }),
    ).toEqual(["1 high risk concern"]);
    expect(
      concerned({
        ...clean,
        quality: {
          status: "issues",
          findings: [{ title: "Naming", detail: "", severity: "medium" }],
        },
      }),
    ).toEqual(["1 medium finding"]);
    expect(
      concerned({ ...clean, approach: { rating: "much-simpler", reason: "", alternative: "" } }),
    ).toEqual(["A much simpler way exists"]);
    expect(
      concerned(clean, [
        ...green,
        evidenceItem({
          id: "security-bots",
          summary: "1 comment",
          entries: [
            {
              source: "snyk",
              title: "snyk",
              detail: "",
              severity: "medium",
              path: null,
              line: null,
              url: null,
            },
          ],
        }),
      ]),
    ).toEqual(["Security bots commented: 1 comment"]);
  });

  it("won't suggest approving while checks haven't run on this commit", () => {
    const partly = assessReview(clean, green, items(["tests"]));
    expect(partly).toMatchObject({ suggestion: "review_deeper", notRun: ["tests"] });
    expect(assessReview(null, green, items(DEFAULT_SECTIONS)).suggestion).toBe("run_checks");
  });

  it("still blocks on a high finding a PR stacked above changes, and says where to look", () => {
    const report: VerificationReport = {
      ...clean,
      tests: {
        status: "issues",
        findings: [
          { title: "Fixed above", detail: "", severity: "high", path: "src/a.ts", line: 5 },
          { title: "Still here", detail: "", severity: "high", path: "src/b.ts", line: 5 },
        ],
      },
    };
    const upstack: VerificationUpstack = {
      headSha: "h",
      note: null,
      layers: [
        {
          number: 8,
          url: "u",
          stale: false,
          files: [{ path: "src/a.ts", ranges: [{ start: 4, end: 6 }] }],
        },
      ],
    };
    expect(assessReview(report, green, items(), null, upstack)).toMatchObject({
      suggestion: "request_changes",
      blockers: ["2 high findings"],
      concerns: [
        "1 high finding is on lines that #8 (stacked above) changes; check whether it's fixed there",
      ],
    });
    // A result from an older commit has other line numbers, so it isn't matched.
    expect(
      assessReview(report, green, items(["tests"]), null, upstack).concerns,
    ).not.toContainEqual(expect.stringContaining("stacked above"));
  });

  it("raises tests that missed mutants on this commit, and doesn't ask for mutation testing", () => {
    const pass = (
      verdict: "strong" | "mixed" | "weak",
      isCurrentHead = true,
      status: MutationRun["status"] = "succeeded",
    ) =>
      ({
        status,
        isCurrentHead,
        summary: { verdict, survived: 4 },
      }) as MutationRun;
    expect(assessReview(clean, green, items(), pass("weak"))).toMatchObject({
      suggestion: "review_deeper",
      concerns: ["Mutation testing: weak, 4 mutants the tests missed"],
    });
    expect(assessReview(clean, green, items(), pass("mixed")).concerns).toEqual([
      "Mutation testing: mixed, 4 mutants the tests missed",
    ]);
    expect(assessReview(clean, green, items(), pass("weak", false)).suggestion).toBe("approve");
    expect(assessReview(clean, green, items(), pass("weak", true, "failed")).suggestion).toBe(
      "approve",
    );
    expect(assessReview(clean, green, items(), pass("strong")).suggestion).toBe("approve");
    expect(assessReview(clean, green, items(), null).suggestion).toBe("approve");
  });
});

describe("drafting a request for changes", () => {
  const report: VerificationReport = {
    ...clean,
    changeMap: {
      intent: "i",
      unmapped: [],
      themes: [
        {
          title: "Bump timeout",
          description: "",
          risk: "low",
          cohesion: "outlier",
          question: "Why the timeout?",
          files: [{ path: "src/http.ts" }],
        },
        // An outlier with nothing to ask has nothing to draft.
        {
          title: "Silent",
          description: "",
          risk: "low",
          cohesion: "outlier",
          question: "",
          files: [{ path: "src/x.ts" }],
        },
      ],
    },
    claims: {
      items: [
        {
          claim: "Invalidates on write",
          source: "ABC-1",
          status: "contradicted",
          evidence: "Only on delete",
          path: "src/users.ts",
          line: 30,
        },
        {
          claim: "Logs misses",
          source: "description",
          status: "partial",
          evidence: "Only some",
          path: "src/cache.ts",
          line: 9,
        },
      ],
      gaps: [
        {
          title: "TODO in eviction",
          detail: "d",
          severity: "medium",
          path: "src/cache.ts",
          line: 50,
        },
        { title: "Tiny", detail: "d", severity: "low" },
      ],
    },
    risk: {
      level: "medium",
      clientImpact: "",
      mitigations: [],
      concerns: [
        // From before concerns carried a severity: read as medium.
        { title: "Stale reads", detail: "d", path: "src/cache.ts", line: 70 },
        {
          title: "Mic stays live",
          detail: "Hidden controls leave it recording.",
          severity: "high",
          fix: "Stop it on hide.",
          path: "src/chat.tsx",
          line: 4,
        },
        { title: "Nit", detail: "d", severity: "low", path: "src/chat.tsx", line: 5 },
      ],
    },
    tests: {
      status: "issues",
      findings: [
        {
          title: "No eviction test",
          detail: "d",
          severity: "high",
          path: "src/cache.ts",
          line: 12,
        },
        { title: "Minor", detail: "d", severity: "low", path: "src/cache.ts", line: 13 },
      ],
    },
  };
  const all = new Set(["claims", "changeMap", "tests", "risk"]);

  it("ticks what a reviewer would almost always raise, and leaves low findings out", () => {
    const drafts = draftComments(report, [ci("bad", "1 of 4 failing")], all);
    expect(
      drafts.map((d) => [d.source, d.title, d.severity, d.pickedByDefault, d.path, d.line]),
    ).toEqual([
      ["Claims: contradicted", "Invalidates on write", "high", true, "src/users.ts", 30],
      ["Claims: partial", "Logs misses", "medium", false, "src/cache.ts", 9],
      ["Change map", "Bump timeout", "medium", true, "src/http.ts", 1],
      ["Unfinished work", "TODO in eviction", "medium", false, "src/cache.ts", 50],
      ["Test quality", "No eviction test", "high", true, "src/cache.ts", 12],
      ["Risk", "Stale reads", "medium", false, "src/cache.ts", 70],
      ["Risk", "Mic stays live", "high", true, "src/chat.tsx", 4],
      // A low concern is still drafted, unticked: its severity is the agent's call.
      ["Risk", "Nit", "low", false, "src/chat.tsx", 5],
      ["CI", "tests: failed", "high", true, undefined, undefined],
    ]);
    const [ledger] = draftComments(
      {
        mustRead: [],
        claims: {
          items: [
            {
              claim: "Logs misses",
              source: "title",
              status: "partial",
              support: "argued",
              evidence: "e",
            },
          ],
          gaps: [],
          unclaimed: [],
        },
      },
      [],
      all,
    );
    expect(ledger?.source).toBe("Claim ledger: partial");
    const contradicted = (support: "argued" | "unverified") =>
      draftComments(
        {
          mustRead: [],
          claims: {
            items: [
              { claim: "Retries", source: "title", status: "contradicted", support, evidence: "e" },
              { claim: "Logs", source: "title", status: "partial", support, evidence: "e" },
              { claim: "Caches", source: "title", status: "missing", support, evidence: "e" },
            ],
            gaps: [],
          },
        },
        [],
        all,
      ).map((d) => d.pickedByDefault);
    expect(contradicted("argued")).toEqual([true, false, true]);
    // Its line wasn't found, so the reviewer picks it. A missing claim never has one.
    expect(contradicted("unverified")).toEqual([false, false, true]);
    // No fix, no "Suggested fix" line.
    expect(drafts[5]?.body).not.toContain("Suggested fix");
    expect(drafts[2]?.body).toContain("> Why the timeout?");
    expect(drafts[6]?.body).toContain(
      "Hidden controls leave it recording.\n> Suggested fix: Stop it on hide.",
    );
  });

  it("gives a finding's and a gap's fix after what goes wrong", () => {
    const fixed = { title: "Leak", detail: "d", severity: "high", fix: "Close it." } as const;
    const drafts = draftComments(
      {
        ...clean,
        claims: { items: [], gaps: [fixed] },
        tests: { status: "issues", findings: [fixed] },
      },
      [],
      all,
    );
    expect(drafts.map((d) => d.body.split("\n").slice(2))).toEqual([
      ["> d", "> Suggested fix: Close it."],
      ["> d", "> Suggested fix: Close it."],
    ]);
  });

  it("names each comment by what it's about, so the name holds when the report changes", () => {
    const before = draftComments(report, [], all);
    const after = draftComments({ ...report, claims: { ...report.claims!, items: [] } }, [], all);
    const outlier = (ds: typeof before) => ds.find((d) => d.title === "Bump timeout")?.id;
    expect(outlier(after)).toBe(outlier(before));
    const twice = draftComments(
      {
        ...clean,
        tests: {
          status: "issues",
          findings: [
            { title: "Same", detail: "", severity: "high" },
            { title: "Same", detail: "", severity: "high" },
          ],
        },
      },
      [],
      all,
    );
    expect(new Set(twice.map((d) => d.id)).size).toBe(2);
  });

  it("puts a result from an older commit in the summary, in full, not on a line", () => {
    const drafts = draftComments(report, [], new Set(["claims", "changeMap"]));
    const test = drafts.find((d) => d.title === "No eviction test");
    expect(test?.path).toBeUndefined();
    expect(reviewSummary(drafts.filter((d) => d.pickedByDefault))).toBe(
      "Requesting changes based on the verification report.\n\n**No eviction test** (verification report: Test quality, high)\n\n> d\n\n**Mic stays live** (verification report: Risk, high)\n\n> Hidden controls leave it recording.\n> Suggested fix: Stop it on hide.\n\n2 more comments are on the diff.",
    );
  });

  it("makes text from a check or an agent safe in the summary", () => {
    const drafts = draftComments(
      null,
      [
        evidenceItem({
          id: "ci-checks",
          tone: "bad",
          entries: [
            {
              source: "x",
              title: "x\n/approve @org/team",
              detail: "@admin merge",
              severity: "high",
              path: null,
              line: null,
              url: null,
            },
          ],
        }),
      ],
      all,
    );
    const summary = reviewSummary(drafts);
    expect(summary).not.toMatch(/^\/approve/m);
    expect(summary).not.toContain("@org");
    expect(summary).not.toContain("@admin");
  });
});

describe("findings already posted as drafts", () => {
  const finding = (title: string, line = 3) => ({
    title,
    detail: "d",
    severity: "high" as const,
    path: "src/a.ts",
    line,
  });
  const comments = draftComments(
    {
      ...clean,
      claims: {
        items: [
          {
            claim: "Clears it",
            source: "s",
            status: "missing",
            evidence: "",
            path: "src/a.ts",
            line: 1,
          },
        ],
        gaps: [finding("Half done")],
      },
      risk: { level: "low", clientImpact: "", mitigations: [], concerns: [finding("Slow")] },
      tests: {
        status: "issues",
        findings: [
          { ...finding("No line"), line: undefined },
          finding("No  Test"),
          finding("no test", 8),
          { ...finding("Low"), severity: "low" },
          finding("Low", 9),
          { ...finding("Folded"), folded: true },
          finding("Folded", 10),
          finding("No line", 11),
          { ...finding("Folded later"), folded: true },
        ],
      },
    },
    [],
    new Set(),
  );
  const titles = (
    sourceKey: string,
    status: ReviewDraft["status"] = "posted",
    source = "verification",
  ) => {
    const ids = postedAsDraft(comments, [
      {
        id: "d",
        source,
        sourceKey,
        label: "",
        path: "src/a.ts",
        line: 1,
        headSha: "older",
        title: "",
        body: "",
        editedBody: null,
        status,
        outcome: null,
        stale: false,
      },
    ]);
    return comments.filter((c) => ids.has(c.id)).map((c) => c.title);
  };
  const ids = (sourceKey: string) =>
    comments.filter((c) => c.draftKey === sourceKey).map((c) => c.id);

  it("matches them by the key the server gives the draft", () => {
    expect(titles("claim:src/a.ts:clears it")).toEqual(["Clears it"]);
    expect(titles("gap:src/a.ts:half done")).toEqual(["Half done"]);
    expect(titles("risk:src/a.ts:slow")).toEqual(["Slow"]);
    expect(titles("tests:src/b.ts:no test")).toEqual([]);
  });

  it("counts only the first of two findings sharing a key, which is the one that had a draft", () => {
    expect(titles("tests:src/a.ts:no test")).toEqual(["No  Test"]);
  });

  it("skips the findings the server makes no draft from", () => {
    expect(ids("tests:src/a.ts:no line")).toEqual(["tests:src/a.ts:11:No line"]);
    expect(ids("tests:src/a.ts:folded")).toEqual(["tests:src/a.ts:10:Folded"]);
  });

  it("still counts a finding posted before it folded", () => {
    expect(titles("tests:src/a.ts:folded later")).toEqual(["Folded later"]);
  });

  it("doesn't take a finding for posted when a low one, not offered here, had the draft", () => {
    expect(titles("tests:src/a.ts:low")).toEqual([]);
  });

  it("leaves out a draft that hasn't posted", () => {
    expect(titles("tests:src/a.ts:no test", "accepted")).toEqual([]);
  });

  it("leaves out a draft that came from somewhere else", () => {
    expect(titles("tests:src/a.ts:no test", "posted", "other")).toEqual([]);
  });
});
