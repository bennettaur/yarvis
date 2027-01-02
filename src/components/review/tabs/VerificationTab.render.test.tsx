import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { onOpenWorkspace } from "../../../lib/nav";
import { prDetailKey, prStatusKey } from "../../../lib/pr/cache";
import { type RunChoice, VERIFICATION_SETTINGS_KEY } from "../../../lib/pr/models";
import type { NewComment, PrDetail, PrStatus, SeenCommits } from "../../../lib/pr/types";
import { cachedFetch, invalidate, invalidatePrefix, primeCache } from "../../../lib/resourceCache";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import { changedFilesKey, reviewWorkspacePrefix } from "../../../lib/reviewWorkspaces/cache";
import type { DecisionChecksState } from "../../../lib/reviewWorkspaces/decisionChecks";
import type { ReviewDraft } from "../../../lib/reviewWorkspaces/drafts";
import {
  type FeedbackInput,
  feedbackItemKey,
  type ReportFeedback,
} from "../../../lib/reviewWorkspaces/feedback";
import type { MutationRun, MutationTestingState } from "../../../lib/reviewWorkspaces/mutation";
import {
  type ChecklistItem,
  type ChecklistRun,
  type ChecklistThemeId,
  DEFAULT_SECTIONS,
  type EvidenceItem,
  type PreventionSuggestion,
  REPORT_SECTIONS,
  type ReportSection,
  type VerificationChecklist,
  type VerificationEvidence,
  type VerificationFinding,
  type VerificationReport,
  type VerificationSize,
} from "../../../lib/reviewWorkspaces/verification";
import type { CreateReviewCommentInput } from "../../../lib/workspaceReview";
import { clipboardWrites, resetClipboardWrites } from "../../../test/clipboard";
import { fakeIntersectionObserver } from "../../../test/intersectionObserver";
import { resetPrApi, stubPrApi } from "../../../test/prApi";
import { mountForInteraction, textOf, waitFor } from "../../../test/render";
import { resetReviewComments, stubReviewComments } from "../../../test/reviewCommentsApi";
import { resetReviewApi, stubReviewApi } from "../../../test/reviewWorkspacesApi";
import { resetSidecarApi, stubSidecarApi } from "../../../test/sidecarApi";
import { draftsKey, evidenceKey, mutationKey, treeKey, verificationKey } from "./reviewData";
import type { TabContext, TabSpec } from "./types";
import VerificationTab, { findingPoster, resultVerdict } from "./VerificationTab";

const pr = {
  id: "pr1",
  ref: { provider: "github", owner: "octo", repo: "repo", number: 7 },
  title: "Cache user lookups",
  status: "ready",
  worktreeStatus: "ready",
  headSha: "h".repeat(40),
  mergeBaseSha: "b".repeat(40),
} as ReviewWorkspacePr;

const ctx: TabContext = {
  workspaceId: "ws",
  pr,
  prRef: pr.ref,
  diffMode: "split",
  openTab: () => {},
  openSetup: () => {},
};

let started: string[] = [];
let startedSections: (readonly ReportSection[])[] = [];
let cancelled: string[] = [];
// What the checklist reads as after the cache is invalidated.
let reread: VerificationChecklist;
let mutationState: MutationTestingState;
const NO_DECISION_CHECKS: DecisionChecksState = {
  modelReady: false,
  checks: [],
  resultHeadSha: null,
  resultMergeBaseSha: null,
  resultModel: null,
  run: null,
};
let decisionChecks: DecisionChecksState;
// The feedback the server has, and what the tab saved.
let feedbackRows: ReportFeedback[];
let savedFeedback: FeedbackInput[];

beforeEach(() => {
  resetClipboardWrites();
  stubPrApi({
    fetchPrDetail: async () => ({ headSha: pr.headSha }) as PrDetail,
    fetchPrStatus: async () => ({ headSha: pr.headSha }) as PrStatus,
  });
  started = [];
  startedSections = [];
  cancelled = [];
  reread = checklist();
  mutationState = { run: null, headSha: HEAD, blocked: null, sandboxNotes: "" };
  decisionChecks = NO_DECISION_CHECKS;
  invalidatePrefix(reviewWorkspacePrefix(pr.id));
  feedbackRows = [];
  savedFeedback = [];
  stubReviewApi({
    verificationFeedback: async () => feedbackRows,
    saveVerificationFeedback: async (_ws, _pr, input) => {
      savedFeedback.push(input);
      return {
        id: `f${savedFeedback.length}`,
        runId: input.runId,
        section: input.section,
        kind: input.kind,
        itemKey: input.itemKey,
        verdict: input.verdict ?? null,
        rating: input.rating ?? null,
        reason: input.reason ?? null,
        actions: input.action ? [input.action] : [],
        updatedAt: "",
      };
    },
    getMutationTesting: async () => mutationState,
    getDecisionChecks: async () => decisionChecks,
    verificationUpstack: async () => ({ headSha: HEAD, layers: [], note: null }),
    startVerification: async (_ws, prId, sections) => {
      started.push(prId);
      startedSections.push(sections);
      return {
        runs: sections.map((section) => ({ section, runId: `r9-${section}`, existing: false })),
        failed: [],
      };
    },
    // The checklist read again after a start or a cancel.
    verificationChecklist: async () => reread,
    cancelAgentRun: async (id) => {
      cancelled.push(id);
    },
  });
});

let unmount = () => {};
afterEach(() => {
  unmount();
  invalidate(prDetailKey(pr.ref));
  invalidate(prStatusKey(pr.ref));
  resetPrApi();
  resetReviewApi();
  resetSidecarApi();
});

const check = { status: "pass" as const, findings: [] };
const goodReport: VerificationReport = {
  summary: "Adds a cache in front of the user lookup.",
  mustRead: [],
  risk: { level: "low", clientImpact: "None.", mitigations: [], concerns: [] },
  quality: check,
  tests: check,
};

const THEMES: VerificationChecklist["themes"] = [
  { id: "understand", label: "Understand the change" },
  { id: "correctness", label: "Correctness and tests" },
  { id: "risk", label: "Risk and impact" },
  { id: "maintainability", label: "Maintainability" },
];

const ENTRY: Record<ReportSection, { theme: ChecklistThemeId; label: string }> = {
  summary: { theme: "understand", label: "Summary and must-read files" },
  flow: { theme: "understand", label: "Flow diagram" },
  changeMap: { theme: "understand", label: "Change map" },
  claims: { theme: "correctness", label: "Claims" },
  tests: { theme: "correctness", label: "Test quality" },
  bugs: { theme: "correctness", label: "Bugs" },
  performance: { theme: "correctness", label: "Performance" },
  observability: { theme: "correctness", label: "Observability" },
  risk: { theme: "risk", label: "Risk" },
  malice: { theme: "risk", label: "Malicious intent" },
  security: { theme: "risk", label: "Security" },
  rollout: { theme: "risk", label: "Rollout" },
  externalServices: { theme: "correctness", label: "External services" },
  complexity: { theme: "maintainability", label: "Complexity" },
  quality: { theme: "maintainability", label: "Code quality" },
  comments: { theme: "maintainability", label: "Comment quality" },
  improvements: { theme: "maintainability", label: "Improvements" },
  secondOpinion: { theme: "correctness", label: "Second opinion" },
  approach: { theme: "maintainability", label: "Simpler approach" },
  repoVerify: { theme: "repo", label: "Repo verification" },
  playbookVerify: { theme: "repo", label: "Playbook verification" },
};

const run = (over: Partial<ChecklistRun> = {}): ChecklistRun => ({
  id: "r1",
  status: "succeeded",
  live: false,
  headSha: pr.headSha,
  current: true,
  error: null,
  costUsd: null,
  startedAt: "2026-11-15T00:00:00Z",
  finishedAt: null,
  ...over,
});

const older = "g".repeat(40);

/** A checklist with every section, none run unless `items` says otherwise. */
const checklist = ({
  items = {},
  report = null,
  size = null,
}: {
  items?: Partial<Record<ReportSection, Partial<ChecklistItem>>>;
  report?: VerificationReport | null;
  size?: VerificationSize | null;
} = {}): VerificationChecklist => ({
  headSha: pr.headSha,
  themes: THEMES,
  items: REPORT_SECTIONS.map((section) => ({
    section,
    ...ENTRY[section],
    description: `What ${section} checks.`,
    latest: null,
    result: null,
    ...items[section],
  })),
  report,
  size,
  namedTickets: [],
  defaultSections: [...DEFAULT_SECTIONS],
});

/** Every section in `report` answered by one current run. */
const answered = (report: VerificationReport) =>
  Object.fromEntries(
    REPORT_SECTIONS.filter((s) => s in report).map((s) => [s, { latest: run(), result: run() }]),
  );

const HEAD = pr.headSha as string;
const NO_EVIDENCE: VerificationEvidence = { headSha: HEAD, items: [] };

async function mount(
  state: VerificationChecklist,
  evidence: VerificationEvidence = NO_EVIDENCE,
  drafts: Partial<ReviewDraft>[] = [],
  shown: TabContext = ctx,
) {
  const { pr } = shown;
  // Every read the tab makes comes from the cache, so none reaches a client.
  primeCache(verificationKey(pr.id), state);
  primeCache(evidenceKey(pr.id), evidence);
  primeCache(draftsKey(pr.id, pr.headSha, state), { drafts });
  primeCache(changedFilesKey(pr) ?? "", { headSha: "", mergeBaseSha: "", files: [] });
  primeCache(treeKey(pr) ?? "", { headSha: "", paths: [] });
  const mounted = await mountForInteraction(createElement(VerificationTab, { ctx: shown }));
  unmount = mounted.unmount;
  return mounted.host;
}

const button = (host: Element, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

/** The checklist row for a section, by its label. */
const row = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll('section[aria-label="Checklist"] li')].find((li) =>
    [...li.querySelectorAll("span")].some((s) => s.textContent === label),
  ) as HTMLElement;

/**
 * Types into a text field through the prototype's value setter, since React's
 * value tracker swallows the change event when the property is assigned directly.
 */
function typeInto(input: HTMLInputElement | HTMLTextAreaElement, value: string): void {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")?.set?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

const pick = (host: HTMLElement, label: string) =>
  host.querySelector(`input[aria-label="Pick ${label}"]`) as HTMLInputElement;

const recurring = (over: Partial<PreventionSuggestion> = {}): PreventionSuggestion => ({
  id: "s1",
  kind: "lint-rule",
  change: "Ban Date.now() in jobs/",
  findings: [{ section: "tests", title: "Reads the clock", path: "src/a.ts", line: null }],
  check: { name: "bun run check", path: "package.json", line: 12 },
  pastCases: [],
  falseAlarms: [],
  started: false,
  workspaceId: null,
  ...over,
});

describe("VerificationTab", () => {
  it("gives the same report and verdict when a decision check fails", async () => {
    const card = (host: HTMLElement) => host.querySelector('section[aria-label="Decision checks"]');
    const state = checklist({ items: answered(goodReport), report: goodReport });
    const plain = await mount(state);
    const before = plain.textContent;
    expect(before).toContain("Adds a cache in front of the user lookup.");
    expect(card(plain)).toBeNull();
    unmount();

    decisionChecks = {
      ...NO_DECISION_CHECKS,
      modelReady: true,
      resultHeadSha: HEAD,
      checks: [
        {
          name: "Debug code",
          question: "Does it add debug code?",
          asksAbout: "changedFiles",
          result: {
            status: "failed",
            files: [{ path: "src/a.ts", status: "failed", probability: 0.97, note: null }],
            passedFiles: 0,
            skippedBinary: 0,
            skippedLockfiles: 0,
          },
        },
      ],
    };
    invalidatePrefix(reviewWorkspacePrefix(pr.id));
    const host = await mount(state);
    await waitFor(() => card(host) !== null, "the decision checks");
    expect(card(host)?.textContent).toContain("Failed");
    const rest = host.cloneNode(true) as HTMLElement;
    card(rest)?.remove();
    expect(rest.textContent).toBe(before);
  });

  it("reads the decision checks again when the claim ledger has a new result", async () => {
    const answer = (note: string | null): DecisionChecksState => ({
      ...NO_DECISION_CHECKS,
      checks: [
        {
          name: "Claims match the code",
          question: "Any?",
          asksAbout: "claims",
          result: note
            ? {
                status: "notJudged",
                files: [{ path: "", status: "notJudged", probability: null, note }],
                passedFiles: 0,
                skippedBinary: 0,
                skippedLockfiles: 0,
              }
            : null,
        },
      ],
    });
    const withClaims = (over: Parameters<typeof run>[0]) =>
      checklist({ items: { claims: { latest: run(over), result: run(over) } } });
    decisionChecks = answer("first answer");
    const host = await mount(withClaims({ id: "c1" }));
    const card = () => host.querySelector('section[aria-label="Decision checks"]')?.textContent;
    await waitFor(() => card()?.includes("first answer") === true, "the answer");

    // The same head and tab, once the ledger was run again.
    decisionChecks = answer(null);
    reread = withClaims({ id: "c2" });
    invalidate(verificationKey(pr.id));
    await waitFor(() => card()?.includes("Not run") === true, "the answer gone");
    expect(card()).not.toContain("first answer");

    decisionChecks = answer("after a push");
    reread = withClaims({ id: "c2", current: false });
    invalidate(verificationKey(pr.id));
    await waitFor(() => card()?.includes("after a push") === true, "the checks read again");
  });

  it("groups the checks by theme and says what each one's result found", async () => {
    const report: VerificationReport = {
      ...goodReport,
      tests: {
        status: "issues",
        findings: [
          { title: "No test for eviction", detail: "d", severity: "high" },
          { title: "Mocks the cache", detail: "d", severity: "low" },
        ],
      },
    };
    const host = await mount(checklist({ items: answered(report), report }));
    const text = textOf(host.innerHTML);
    for (const theme of THEMES) expect(text).toContain(theme.label);
    expect(textOf(row(host, "Test quality").innerHTML)).toContain("2 findings");
    expect(textOf(row(host, "Code quality").innerHTML)).toContain("Pass");
    expect(textOf(row(host, "Flow diagram").innerHTML)).toContain("Not run");
    expect(button(row(host, "Flow diagram"), "Run")).toBeDefined();
    expect(button(row(host, "Test quality"), "Re-run")).toBeDefined();
    expect(text).toContain("Adds a cache in front of the user lookup.");
    expect(text).toContain("No test for eviction");
  });

  it("says why a check wasn't needed instead of saying it passed", async () => {
    const report: VerificationReport = {
      ...goodReport,
      rollout: { status: "pass", findings: [], notNeeded: "Not needed: no migration." },
      externalServices: { status: "pass", findings: [], notNeeded: "Not needed: no call." },
    };
    const host = await mount(checklist({ items: answered(report), report }));
    expect(textOf(row(host, "Rollout").innerHTML)).toContain("Not needed");
    expect(textOf(host.innerHTML)).toContain("Not needed: no migration.");
    expect(textOf(row(host, "External services").innerHTML)).toContain("Not needed: no call.");
  });

  it("offers what would stop a finding from recurring, until it is dismissed", async () => {
    const report: VerificationReport = {
      ...goodReport,
      tests: {
        status: "issues",
        findings: [{ title: "Reads the clock", detail: "d", severity: "high", path: "src/a.ts" }],
      },
    };
    const state = checklist({ items: answered(report), report });
    const dismissed: string[] = [];
    let refuse = true;
    stubReviewApi({
      dismissPreventionSuggestion: async (id) => {
        if (refuse) throw new Error("the server is down");
        dismissed.push(id);
        reread = state;
      },
    });
    const host = await mount({
      ...state,
      prevention: [
        recurring({
          falseAlarms: [{ path: "src/clock.ts", line: 4 }],
          pastCases: [3, 5, 5].map((number) => ({
            pr: { provider: "github", owner: "acme", repo: "web", number },
            title: `Clock in job ${number}`,
            path: null,
            line: null,
          })),
        }),
      ],
      preventionCostUsd: 0.12,
    });
    const line = () =>
      [...host.querySelectorAll("summary")].find((s) =>
        s.textContent?.startsWith("Stop this recurring"),
      );
    expect(line()?.textContent).toBe(
      "Stop this recurring with a lint rule: Ban Date.now() in jobs/ · seen on 2 other PRs · 1 likely false alarm · runs in bun run check",
    );
    const text = textOf(line()?.parentElement?.innerHTML ?? "");
    for (const said of ["#3 Clock in job 3", "src/clock.ts:4", "package.json:12"]) {
      expect(text).toContain(said);
    }
    // Once, with what the checks cost.
    expect(host.textContent?.split("$0.12")).toHaveLength(2);
    expect(text).not.toContain("$0.12");

    button(host, "Dismiss")?.click();
    await waitFor(() => !!host.textContent?.includes("the server is down"));
    expect(line()).toBeDefined();
    refuse = false;
    button(host, "Dismiss")?.click();
    await waitFor(() => line() === undefined);
    expect(dismissed).toEqual(["s1"]);
  });

  it("sends the ticked suggestions to one session, then links to its workspace", async () => {
    const titles = ["Reads the clock", "Drops the error", "Sleeps in a test"];
    const report: VerificationReport = {
      ...goodReport,
      tests: {
        status: "issues",
        findings: titles.map((title) => ({ title, detail: "d", severity: "high" })),
      },
    };
    const about = (title: string) => ({
      change: `Ban what ${title}`,
      findings: [{ section: "tests", title, path: null, line: null }],
    });
    const [s1, s2, s3] = titles.map((t, i) => recurring({ id: `s${i + 1}`, ...about(t) }));
    const state = checklist({ items: answered(report), report });
    const sent: unknown[] = [];
    let refuse = true;
    stubReviewApi({
      startPreventionSession: async (...args) => {
        sent.push(args);
        if (refuse) {
          // Another window dismissed the second.
          reread = { ...state, prevention: [s1, s3] };
          throw new Error("one of these was already dismissed");
        }
        const inSession = { started: true, workspaceId: "w9" };
        reread = {
          ...state,
          prevention: [
            { ...s1, ...inSession },
            { ...s3, started: true },
          ],
        };
      },
    });
    const host = await mount({
      ...state,
      prevention: [s1, s2, s3],
      preventionUnlimitedTools: true,
    });
    const ticks = () => [
      ...host.querySelectorAll<HTMLInputElement>('input[aria-label^="Send to a session"]'),
    ];
    const start = (n: number) => button(host, `Start a session with ${n}`);
    expect(ticks()).toHaveLength(3);
    expect(host.textContent).not.toContain("Start a session");
    expect(host.textContent).not.toContain("can't limit its tools");

    ticks()[0].click();
    ticks()[1].click();
    await waitFor(() => start(2) !== undefined);
    expect(host.textContent).toContain("can't limit its tools");
    start(2)?.click();
    await waitFor(() => start(1)?.disabled === false, "the dismissed one to drop out");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(
      "one of these was already dismissed",
    );
    expect(ticks().map((t) => t.checked)).toEqual([true, false]);

    refuse = false;
    start(1)?.click();
    await waitFor(() => button(host, "Open workspace") !== undefined);
    expect(sent).toEqual([
      ["ws", "pr1", ["s1", "s2"]],
      ["ws", "pr1", ["s1"]],
    ]);
    expect(host.textContent).not.toContain("Start a session");
    expect(ticks()).toHaveLength(0);
    // Only the one whose start was cut short, so it has no workspace.
    expect(
      [...host.querySelectorAll("button")].filter((b) => b.textContent === "Dismiss"),
    ).toHaveLength(1);

    const opened: string[] = [];
    const stop = onOpenWorkspace(({ id }) => opened.push(id));
    button(host, "Open workspace")?.click();
    stop();
    expect(opened).toEqual(["w9"]);
  });

  /** What a section or row of the page says, by its accessible name. */
  const area = (host: Element, label: string) =>
    textOf(host.querySelector(`section[aria-label="${label}"]`)?.innerHTML ?? "");
  const foldTitles = (host: Element) =>
    [...host.querySelectorAll("summary")].map((s) => s.textContent);

  it("opens the checks and gives no verdict before anything has run", async () => {
    const host = await mount(checklist());
    expect(host.querySelector("h2")?.textContent).toBe("Can't tell yet");
    expect(area(host, "Not covered")).toContain("No check has run on this PR yet.");
    expect(row(host, "Bugs").closest("details")?.open).toBe(true);
  });

  it("lists a repo's never-run check, weak mutation testing and a stale count", async () => {
    invalidate("");
    mutationState = {
      ...mutationState,
      run: {
        status: "succeeded",
        isCurrentHead: true,
        summary: { verdict: "mixed", survived: 2, valid: 8 },
      } as MutationRun,
    };
    const items = answered(goodReport);
    const host = await mount({
      ...checklist({
        items: {
          ...items,
          tests: { latest: run(), result: run({ headSha: older, current: false }) },
        },
        report: goodReport,
      }),
      defaultSections: ["playbookVerify"],
    });
    await waitFor(
      () => area(host, "Needs an answer").includes("missed 2 deliberate bugs of 8"),
      "the mutation result",
    );
    expect(area(host, "Not covered")).toContain("Playbook verification");
    const checks = [...host.querySelectorAll("details")].find((d) =>
      d.textContent?.startsWith("Checks and scores"),
    ) as HTMLDetailsElement;
    expect(checks.querySelector("summary")?.textContent).toContain(
      `(${Object.keys(items).length - 1} of `,
    );
    expect(checks.open).toBe(false);
    button(host, "Go to the checks")?.click();
    expect(checks.open).toBe(true);
  });

  it("leaves a rejected low finding under low findings when the server didn't fold it for that", async () => {
    invalidate("");
    const finding = { title: "Mocks the cache", detail: "d", severity: "low" as const };
    const report: VerificationReport = {
      ...goodReport,
      tests: { status: "issues", findings: [finding] },
    };
    feedbackRows = [
      {
        id: "f1",
        runId: run().id,
        section: "tests",
        kind: "finding",
        itemKey: feedbackItemKey("finding", finding),
        verdict: "rejected",
        rating: null,
        reason: "no",
        actions: [],
        updatedAt: "",
      },
    ];
    const host = await mount(checklist({ items: answered(report), report }));
    await waitFor(() => foldTitles(host).includes("Low findings (1)"), "the fold");
    expect(foldTitles(host).join()).not.toContain("You rejected");
  });

  const earlier = (runId: string, title: string) => {
    const item = { title, detail: "d", rating: "medium", path: "src/cache.test.ts", line: 4 };
    const itemKey = feedbackItemKey("finding", item);
    return { runId, section: "tests" as const, kind: "finding" as const, itemKey, item };
  };
  const rejectedBefore = {
    reason: "The cache is real here.",
    answers: [earlier("old-2", "Mocks the cache"), earlier("old-1", "Mocks a cache")],
  };
  const folding = {
    folded: true as const,
    rejectedBefore: { ...rejectedBefore, folds: true as const },
  };
  const again = {
    title: "Mocks the cache",
    detail: "d",
    severity: "medium" as const,
    path: "src/cache.test.ts",
    line: 9,
  };
  const withTests = (finding: VerificationFinding) => {
    const report: VerificationReport = {
      ...goodReport,
      tests: { status: "issues", findings: [finding] },
    };
    return checklist({ items: answered(report), report });
  };

  it("folds a finding the reviewer rejected before with their reason, and undoes every rejection of it", async () => {
    invalidate("");
    const host = await mount(withTests({ ...again, ...folding }));
    const title = "You rejected this before (1)";
    await waitFor(() => foldTitles(host).includes(title), "the fold");
    const fold = [...host.querySelectorAll("details")].find((d) =>
      d.querySelector("summary")?.textContent?.startsWith("You rejected"),
    );
    expect(fold?.textContent).toContain("The cache is real here.");
    // The title says it once.
    expect(fold?.textContent?.split("You rejected this before")).toHaveLength(2);
    for (const label of ["Post to PR", "Bring back", "Reject…"]) {
      expect(fold?.textContent).not.toContain(label);
    }
    expect(textOf(row(host, "Test quality").innerHTML)).toContain("1 rejected");

    reread = withTests(again);
    button(host, "Undo")?.click();
    await waitFor(() => !foldTitles(host).join().includes("You rejected"), "it back in view");
    expect(savedFeedback).toEqual(rejectedBefore.answers.map((a) => ({ ...a, verdict: null })));
    expect(area(host, "Needs an answer")).toContain("Mocks the cache");
  });

  it("leaves a finding that may not fold in view, saying it was rejected before", async () => {
    invalidate("");
    const host = await mount(withTests({ ...again, severity: "high", rejectedBefore }));
    const shown = () => area(host, "Needs an answer");
    await waitFor(() => shown().includes("You rejected this before"), "the note");
    expect(shown()).toContain("The cache is real here.");
    expect(button(host, "Reject…")).toBeDefined();
    expect(button(host, "Post to PR")).toBeDefined();
    expect(foldTitles(host).join()).not.toContain("You rejected");
  });

  it("offers to bring back what the second opinion folded, with a rejection of one like it noted", async () => {
    invalidate("");
    const noted = { folded: true as const, rejectedBefore: { reason: "No cache.", answers: [] } };
    const host = await mount(withTests({ ...again, ...noted }));
    const title = "Disproved by the second opinion (1)";
    await waitFor(() => foldTitles(host).includes(title), "the fold");
    expect(host.textContent).toContain("You rejected one like this before");
    expect(host.textContent).toContain("No cache.");
    expect(button(host, "Bring back")).toBeDefined();
    // The rejection is of another finding, so there is nothing here to take back.
    expect(button(host, "Undo")).toBeUndefined();
  });

  it("asks the server what folds once a finding is rejected, with no second opinion", async () => {
    invalidate("");
    const host = await mount(withTests(again));
    await waitFor(() => !!button(host, "Reject…"), "the finding");
    button(host, "Reject…")?.click();
    const box = () => host.querySelector<HTMLTextAreaElement>('textarea[aria-label^="Why"]');
    await waitFor(() => !!box(), "the reason box");
    typeInto(box() as HTMLTextAreaElement, "Not a mock.");
    await waitFor(() => button(host, "Save rejection")?.disabled === false, "save enabled");
    reread = withTests({ ...again, ...folding });
    button(host, "Save rejection")?.click();
    await waitFor(() => foldTitles(host).includes("You rejected this before (1)"), "the fold");
  });

  const disproved = {
    title: "Mocks the cache",
    detail: "d",
    severity: "medium" as const,
    path: "src/cache.test.ts",
    line: 4,
    secondOpinion: {
      verdict: "disagree" as const,
      reason: "It uses the real one.",
      path: "src/cache.test.ts",
      line: 9,
      quote: "const cache = new Cache();",
    },
  };
  const reportWith = (folded?: true): VerificationReport => ({
    ...goodReport,
    tests: { status: "issues", findings: [{ ...disproved, folded }] },
    secondOpinion: {
      ...check,
      unjudged: 0,
      ranOn: { harness: "claude", model: "opus" },
      sameModelSections: [],
      tally: { agree: 0, disagree: 1, unsure: 0, outdated: 0 },
    },
  });
  const withDisproved = (folded?: true) => {
    const report = reportWith(folded);
    return checklist({ items: answered(report), report });
  };

  it("folds what the second opinion disproved with its reason, and brings one back on request", async () => {
    invalidate("");
    const host = await mount(withDisproved(true));
    const title = "Disproved by the second opinion (1)";
    await waitFor(() => foldTitles(host).includes(title), "the fold");
    const fold = [...host.querySelectorAll("details")].find((d) =>
      d.querySelector("summary")?.textContent?.includes("Disproved"),
    );
    expect(fold?.textContent).toContain("It uses the real one.");
    expect(fold?.textContent).toContain("src/cache.test.ts:9");
    expect(fold?.textContent).toContain("const cache = new Cache();");
    expect(fold?.textContent).not.toContain("Post to PR");
    expect(fold?.textContent).not.toContain("Reject…");

    // As a diff open beside this tab holds them.
    const drafts = draftsKey(pr.id, pr.headSha, withDisproved(true));
    primeCache(drafts, "read while it was folded");
    reread = withDisproved();
    button(host, "Bring back")?.click();
    await waitFor(() => !foldTitles(host).join().includes("Disproved"), "the finding in view");
    expect(savedFeedback.map((f) => [f.section, f.verdict])).toEqual([["tests", "accepted"]]);
    expect(await cachedFetch(drafts, async () => "read again")).toBe("read again");
    expect(host.querySelector('section[aria-label="Needs an answer"]')?.textContent).toContain(
      "Mocks the cache",
    );
  });

  it("puts a finding back in view once a review the reviewer had ticked it for is sent", async () => {
    invalidate("");
    stubPrApi({ applyReviewAction: async () => {}, postPrComment: async () => ({ ok: true }) });
    const host = await mount(withDisproved());
    button(host, "Request changes")?.click();
    const box = () =>
      host.querySelector('input[aria-label="Include Mocks the cache"]') as HTMLInputElement | null;
    await waitFor(() => !!box(), "the draft");
    box()?.click();
    reread = withDisproved(true);
    invalidate(verificationKey(pr.id));
    const isFolded = () => foldTitles(host).join().includes("Disproved");
    await waitFor(isFolded, "the fold");

    reread = withDisproved();
    button(host, "Request changes (1)")?.click();
    await waitFor(() => !isFolded(), "the finding in view");
    expect(savedFeedback.map((f) => [f.runId, f.section, f.action])).toEqual([
      [withDisproved().items.find((i) => i.section === "tests")?.result?.id, "tests", "posted-pr"],
    ]);
  });

  it("says in the approval form that the PR has commits this checkout doesn't", async () => {
    // The PR bar's poll sees a push before the detail is read again.
    primeCache(prDetailKey(ctx.prRef), { headSha: pr.headSha });
    primeCache(prStatusKey(ctx.prRef), { headSha: "f".repeat(40) });
    const host = await mount(withDisproved());
    button(host, "Approve")?.click();
    await waitFor(
      () => host.textContent?.includes("The PR has moved on from") ?? false,
      "the notice",
    );
  });

  it("leaves a finding already posted from the diff out of Request changes", async () => {
    invalidate("");
    const sourceKey = "tests:src/cache.test.ts:mocks the cache";
    const host = await mount(withDisproved(), NO_EVIDENCE, [
      { source: "verification", sourceKey, status: "posted" },
    ]);
    button(host, "Request changes")?.click();
    const box = () =>
      host.querySelector('input[aria-label="Include Mocks the cache"]') as HTMLInputElement | null;
    await waitFor(() => !!box(), "the draft");
    expect(box()?.disabled).toBe(true);
  });

  it("copies the whole report as Markdown", async () => {
    const report: VerificationReport = {
      ...goodReport,
      tests: {
        status: "issues",
        findings: [{ title: "No test for eviction", detail: "d", severity: "high" }],
      },
    };
    const host = await mount(checklist({ items: answered(report), report }));
    const copy = host.querySelector(
      'button[aria-label="Copy the whole report as Markdown, to paste into Claude"]',
    ) as HTMLButtonElement;
    copy.click();
    await waitFor(() => clipboardWrites().length === 1);
    const [md] = clipboardWrites();
    expect(md).toContain("# Verification report: Cache user lookups");
    expect(md).toContain("PR: https://github.com/octo/repo/pull/7");
    expect(md).toContain("Suggested: **Changes needed**");
    expect(md).toContain("**[high] No test for eviction**");
  });

  it("keeps a section's last result under a failed re-run, marked as from an older head", async () => {
    const host = await mount(
      checklist({
        items: {
          tests: {
            latest: run({ id: "r2", status: "failed", error: "budget exceeded" }),
            result: run({ headSha: older, current: false }),
          },
        },
        report: { mustRead: [], tests: check },
      }),
    );
    const testRow = textOf(row(host, "Test quality").innerHTML);
    expect(testRow).toContain("Last run failed");
    expect(testRow).toContain("Pass");
    expect(testRow).toContain("older head (ggggggg)");
    const gaps = textOf(host.querySelector('section[aria-label="Not covered"]')?.innerHTML ?? "");
    expect(gaps).toContain("Last run failed (budget exceeded): Test quality.");
    expect(gaps).toContain("Checked at ggggggg, but the PR is now at hhhhhhh: Test quality.");
  });

  it("says a result read an older description when the commit is the PR's own", async () => {
    const host = await mount(
      checklist({
        items: { tests: { latest: run(), result: run({ current: false, storyOutdated: true }) } },
        report: { mustRead: [], tests: check },
      }),
    );
    expect(textOf(row(host, "Test quality").innerHTML)).toContain("older description");
    const text = textOf(host.innerHTML);
    expect(text).toContain("Read an older description of the PR: Test quality.");
    expect(text).not.toContain("older head");
  });

  // Its line numbers are for the head it read, which may be different code now.
  it("offers posting a finding only from a section whose result is on the current head", async () => {
    const report: VerificationReport = {
      ...goodReport,
      risk: {
        level: "medium",
        clientImpact: "None.",
        mitigations: [],
        concerns: [
          { title: "Stale reads", detail: "Edits stay stale.", path: "src/cache.ts", line: 3 },
        ],
      },
    };
    const current = await mount(checklist({ items: answered(report), report }));
    expect(button(current, "Post to PR")).toBeDefined();
    unmount();

    const stale = await mount(
      checklist({
        items: {
          ...answered(report),
          risk: { latest: run(), result: run({ headSha: older, current: false }) },
        },
        report,
      }),
    );
    expect(textOf(stale.innerHTML)).toContain("Stale reads");
    expect(button(stale, "Post to PR")).toBeUndefined();
    unmount();

    // Per check: an older head's test findings can't post while a current check's can.
    const located = (title: string) => ({
      status: "issues" as const,
      findings: [{ title, detail: "d", severity: "medium" as const, path: "src/a.ts", line: 4 }],
    });
    const mixed: VerificationReport = {
      mustRead: [],
      tests: located("No eviction test"),
      performance: located("Misses the delete path"),
    };
    const checks = await mount(
      checklist({
        items: {
          ...answered(mixed),
          tests: { latest: run(), result: run({ headSha: older, current: false }) },
        },
        report: mixed,
      }),
    );
    expect(textOf(checks.innerHTML)).toContain("Test qualityolder head");
    const posts = [...checks.querySelectorAll("button")].filter(
      (b) => b.textContent === "Post to PR",
    );
    // The one left is the current check's finding, not the older head's.
    expect(posts).toHaveLength(1);
    expect(posts[0]?.closest("li")?.textContent).toContain("Misses the delete path");
  });

  it("asks a follow-up at the head the report read, and shows why it was refused", async () => {
    let asked: Record<string, unknown> | null = null;
    stubSidecarApi({
      sidecarFetch: async (_path: string, init?: RequestInit) => {
        asked = JSON.parse(String(init?.body));
        return new Response(JSON.stringify({ error: "New commits were pushed" }), { status: 409 });
      },
    });
    const report: VerificationReport = {
      ...goodReport,
      quality: {
        status: "issues",
        findings: [
          { title: "Long name", detail: "d", severity: "medium", path: "src/a.ts", line: 4 },
        ],
      },
    };
    // The workspace has moved on, and the older head's report is still on screen.
    const moved = { ...ctx, pr: { ...pr, headSha: "f".repeat(40) } };
    const state = checklist({ items: answered(report), report });
    const host = await mount(state, NO_EVIDENCE, [], moved);
    button(host, "Ask a follow-up")?.click();
    const box = () => host.querySelector<HTMLInputElement>('[aria-label="Follow-up question"]');
    await waitFor(() => box() !== null, "the question box");
    typeInto(box() as HTMLInputElement, "Is this real?");
    await waitFor(() => button(host, "Ask")?.disabled === false, "ask enabled");
    button(host, "Ask")?.click();
    await waitFor(() => textOf(host.innerHTML).includes("New commits were pushed"), "the refusal");
    expect(asked).toMatchObject({ path: "src/a.ts", startLine: 4, headSha: HEAD });
  });

  it("posts the report's comments at the head it read once the workspace has moved on", async () => {
    const comments: (SeenCommits | undefined)[] = [];
    const verdicts: (SeenCommits | undefined)[] = [];
    stubPrApi({
      postPrComment: async (_ref, _comment, seen) => {
        comments.push(seen);
        return { ok: true, placement: "line" };
      },
      applyReviewAction: async (_ref, _action, _body, seen) => {
        verdicts.push(seen);
      },
    });
    stubSidecarApi({ sidecarFetch: async () => new Response(JSON.stringify({ drafts: [] })) });
    const report: VerificationReport = {
      ...goodReport,
      bugs: {
        status: "issues",
        findings: [
          { title: "Long name", detail: "d", severity: "high", path: "src/a.ts", line: 4 },
        ],
      },
    };
    const moved = { ...ctx, pr: { ...pr, headSha: "f".repeat(40) } };
    const state = checklist({ items: answered(report), report });
    // Posting a finding reads the checklist again.
    reread = state;
    const host = await mount(state, NO_EVIDENCE, [], moved);
    primeCache(changedFilesKey(moved.pr) ?? "", {
      headSha: moved.pr.headSha,
      mergeBaseSha: "",
      files: [{ path: "src/a.ts", status: "modified", additions: 1, deletions: 0, binary: false }],
    });
    button(host, "Post to PR")?.click();
    await waitFor(() => comments.length === 1, "the finding's comment");
    button(host, "Request changes")?.click();
    await waitFor(() => button(host, "Request changes (1)") !== undefined, "the drafted comment");
    button(host, "Request changes (1)")?.click();
    await waitFor(() => verdicts.length === 1, "the verdict");
    expect(comments).toEqual([{ headSha: HEAD }, { headSha: HEAD }]);
    expect(verdicts[0]?.headSha).toBe(moved.pr.headSha);
  });

  it("shows the verdicts saved on the run the report shows, and saves new ones against it", async () => {
    const report: VerificationReport = {
      ...goodReport,
      risk: {
        level: "medium",
        clientImpact: "None.",
        mitigations: [],
        concerns: [
          { title: "Stale reads", detail: "Edits stay stale.", path: "src/cache.ts", line: 3 },
          { title: "No eviction", detail: "It grows.", path: "src/cache.ts", line: 9 },
        ],
      },
    };
    feedbackRows = [
      {
        id: "f0",
        runId: "r-risk",
        section: "risk",
        kind: "concern",
        itemKey: JSON.stringify(["concern", "Stale reads", "src/cache.ts", 3]),
        verdict: "rejected",
        rating: null,
        reason: "Writes go through the cache.",
        actions: [],
        updatedAt: "",
      },
    ];
    // A saved verdict re-reads the checklist, which hasn't changed.
    reread = checklist({
      items: {
        ...answered(report),
        risk: { latest: run({ id: "r-risk" }), result: run({ id: "r-risk" }) },
      },
      report,
    });
    const host = await mount(reread);
    const item = (title: string) =>
      [...host.querySelectorAll("li")]
        .reverse()
        .find((li) => li.textContent?.includes(title)) as HTMLElement;
    await waitFor(
      () => textOf(item("Stale reads").innerHTML).includes("You rejected this"),
      "the saved verdict",
    );
    expect(textOf(item("Stale reads").innerHTML)).toContain("Writes go through the cache.");

    button(item("No eviction"), "Accept risk")?.click();
    await waitFor(
      () => textOf(item("No eviction").innerHTML).includes("You accepted this risk"),
      "the new verdict",
    );
    expect(savedFeedback[0]).toMatchObject({
      runId: "r-risk",
      section: "risk",
      verdict: "accepted",
    });
    // The row saved before stays shown beside the new one.
    expect(textOf(item("Stale reads").innerHTML)).toContain("You rejected this");
  });

  it("cancels a run going here", async () => {
    const host = await mount(
      checklist({ items: { tests: { latest: run({ id: "r7", status: "running", live: true }) } } }),
    );
    expect(textOf(row(host, "Test quality").innerHTML)).toContain("Running");
    button(row(host, "Test quality"), "Cancel")?.click();
    await waitFor(() => cancelled.length > 0, "the cancel");
    expect(cancelled).toEqual(["r7"]);
  });

  it("says when another instance is running a check, and offers no second run of it", async () => {
    const host = await mount(
      checklist({
        items: { tests: { latest: run({ id: "r7", status: "running", live: false }) } },
      }),
    );
    const testRow = row(host, "Test quality");
    expect(textOf(testRow.innerHTML)).toContain("Running in another Yarvis instance");
    expect(testRow.querySelector("button")).toBeNull();
    expect(pick(host, "Test quality").disabled).toBe(true);
  });

  it("picks the default checks with nothing for the current head, and runs what is picked", async () => {
    const host = await mount(
      checklist({
        items: {
          summary: { latest: run(), result: run() },
          risk: { latest: run(), result: run({ headSha: older, current: false }) },
        },
        report: { summary: "s", mustRead: [] },
      }),
    );
    // The summary has a current result and the diagram is off unless asked for.
    expect(pick(host, "Summary and must-read files").checked).toBe(false);
    expect(pick(host, "Flow diagram").checked).toBe(false);
    // A result for an older head is worth running again.
    expect(pick(host, "Risk").checked).toBe(true);
    const defaults = DEFAULT_SECTIONS.length - 1;
    expect(button(host, `Run picked (${defaults})`)).toBeDefined();

    pick(host, "Flow diagram").click();
    pick(host, "Performance").click();
    await waitFor(() => !pick(host, "Performance").checked, "the picks to change");
    button(host, `Run picked (${defaults})`)?.click();
    await waitFor(() => started.length > 0, "the runs to start");
    expect(startedSections[0]).toContain("flow");
    expect(startedSections[0]).toContain("risk");
    expect(startedSections[0]).not.toContain("performance");
    expect(startedSections[0]).not.toContain("summary");
  });

  it("says which commit a kept result is from, and runs the check anyway from its row", async () => {
    let fresh: boolean | undefined;
    stubReviewApi({
      startVerification: async (_ws, _pr, _sections, _tickets, _override, _harness, anyway) => {
        fresh = anyway;
        return { runs: [{ section: "risk", runId: "r9", existing: false }], failed: [] };
      },
    });
    const kept = run({ headSha: older, reusedFrom: older });
    const host = await mount(checklist({ items: { risk: { latest: kept, result: kept } } }));
    const riskRow = textOf(row(host, "Risk").innerHTML);
    expect(riskRow).toContain("reused from ggggggg");
    expect(riskRow).not.toContain("older head");
    button(row(host, "Risk"), "Run anyway")?.click();
    await waitFor(() => fresh !== undefined, "the start");
    expect(fresh).toBe(true);
  });

  it("says which picked checks weren't run and offers to run them anyway", async () => {
    const sent: { sections: readonly ReportSection[]; fresh?: boolean }[] = [];
    stubReviewApi({
      startVerification: async (_ws, _pr, sections, _tickets, _override, _harness, fresh) => {
        sent.push({ sections, fresh });
        const reused = (section: ReportSection) => !fresh && section !== "bugs";
        return {
          runs: sections.map((section) => ({
            section,
            runId: "r",
            existing: reused(section),
            ...(reused(section) && { reused: true }),
          })),
          failed: [],
        };
      },
    });
    const host = await mount(checklist());
    const picked = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Run picked"),
    );
    picked?.click();
    await waitFor(() => button(host, "Run anyway") !== undefined, "the note");
    const kept = (sent[0]?.sections ?? []).filter((s) => s !== "bugs");
    expect(textOf(host.innerHTML)).toContain(
      `${kept.length} checks not run: nothing they read has changed.`,
    );
    button(host, "Run anyway")?.click();
    await waitFor(() => sent.length === 2, "the second start");
    expect(sent[0]?.fresh).toBe(false);
    expect(sent[1]).toEqual({ sections: kept, fresh: true });
    await waitFor(() => !textOf(host.innerHTML).includes("not run: nothing"), "the note to go");
  });

  it("drops the note on kept checks once the PR moves to another commit", async () => {
    stubReviewApi({
      startVerification: async (_ws, _pr, sections) => ({
        runs: sections.map((section) => ({ section, runId: "r", existing: true, reused: true })),
        failed: [],
      }),
    });
    const host = await mount(checklist());
    const picked = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Run picked"),
    );
    picked?.click();
    await waitFor(() => button(host, "Run anyway") !== undefined, "the note");
    reread = { ...checklist(), headSha: "e".repeat(40) };
    invalidate(verificationKey(pr.id));
    await waitFor(() => button(host, "Run anyway") === undefined, "the note to go");
  });

  it("reads the drafts again once a result holds at the PR's commit", () => {
    const at = (current: boolean) =>
      draftsKey(pr.id, HEAD, checklist({ items: { risk: { result: run({ current }) } } }));
    expect(at(true)).not.toBe(at(false));
  });

  it("runs one check from its row and shows it running once the checklist is read again", async () => {
    reread = checklist({
      items: {
        performance: { latest: run({ id: "r9-performance", status: "running", live: true }) },
      },
    });
    const host = await mount(checklist());
    button(row(host, "Performance"), "Run")?.click();
    await waitFor(() => started.length > 0, "the run to start");
    expect(startedSections).toEqual([["performance"]]);
    await waitFor(() => button(row(host, "Performance"), "Cancel") !== undefined, "Cancel");
    button(row(host, "Performance"), "Cancel")?.click();
    await waitFor(() => cancelled.length > 0, "the cancel");
    expect(cancelled).toEqual(["r9-performance"]);
  });

  it("sends the tickets the reviewer named with the checks it starts", async () => {
    let named: readonly string[] = [];
    stubReviewApi({
      startVerification: async (_ws, _pr, sections, tickets = []) => {
        named = tickets;
        return {
          runs: sections.map((section) => ({ section, runId: "r", existing: false })),
          failed: [],
        };
      },
    });
    const host = await mount(checklist());
    const input = host.querySelector(
      'input[placeholder="ABC-123, #45 or a ticket link"]',
    ) as HTMLInputElement;
    typeInto(input, "ABC-12, #45  https://acme.atlassian.net/browse/XY-3");
    button(row(host, "Claims"), "Run")?.click();
    await waitFor(() => named.length > 0, "the start");
    expect(named).toEqual(["ABC-12", "#45", "https://acme.atlassian.net/browse/XY-3"]);
  });

  it("starts checks on the model and effort picked for the run, or each check's own", async () => {
    const sent: RunChoice[] = [];
    stubReviewApi({
      startVerification: async (_ws, _pr, sections, _tickets, override = {}) => {
        sent.push(override);
        return {
          runs: sections.map((section) => ({ section, runId: "r", existing: false })),
          failed: [],
        };
      },
    });
    const host = await mount(checklist());
    button(row(host, "Risk"), "Run")?.click();
    await waitFor(() => sent.length === 1, "the first start");
    const choose = (label: string, value: string) => {
      const select = host.querySelector(`select[aria-label="${label}"]`) as HTMLSelectElement;
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.call(
        select,
        value,
      );
      select.dispatchEvent(new Event("change", { bubbles: true }));
    };
    choose("Model for the checks you run", "haiku");
    choose("Effort for the checks you run", "low");
    await waitFor(
      () =>
        (
          host.querySelector(
            'select[aria-label="Effort for the checks you run"]',
          ) as HTMLSelectElement
        ).value === "low",
      "the picks to change",
    );
    button(row(host, "Risk"), "Run")?.click();
    await waitFor(() => sent.length === 2, "the second start");
    expect(sent).toEqual([{}, { model: "haiku", effort: "low" }]);
  });

  it("starts checks with the harness picked for the run, or the one set in Settings", async () => {
    primeCache(VERIFICATION_SETTINGS_KEY, {
      maxBudgetUsd: 2,
      sections: {},
      sectionDefaults: [],
      harness: "bedrock",
      harnesses: [
        { id: "claude", name: "Claude" },
        { id: "bedrock", name: "Bedrock" },
      ],
    });
    const sent: (string | undefined)[] = [];
    stubReviewApi({
      startVerification: async (_ws, _pr, sections, _tickets, _override, harness) => {
        sent.push(harness);
        return {
          runs: sections.map((section) => ({ section, runId: "r", existing: false })),
          failed: [],
        };
      },
    });
    try {
      const host = await mount(checklist());
      const select = host.querySelector(
        'select[aria-label="Harness for the checks you run"]',
      ) as HTMLSelectElement;
      // Settings' choice comes first and stands for itself; the others follow.
      expect([...select.options].map((o) => o.textContent)).toEqual(["Bedrock", "Claude"]);
      button(row(host, "Risk"), "Run")?.click();
      await waitFor(() => sent.length === 1, "the first start");
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.call(
        select,
        "claude",
      );
      select.dispatchEvent(new Event("change", { bubbles: true }));
      await waitFor(() => select.value === "claude", "the pick to change");
      button(row(host, "Risk"), "Run")?.click();
      await waitFor(() => sent.length === 2, "the second start");
      expect(sent).toEqual([undefined, "claude"]);
    } finally {
      invalidate(VERIFICATION_SETTINGS_KEY);
    }
  });

  it("offers the last run's tickets again, and sends at most five", async () => {
    let named: readonly string[] = [];
    stubReviewApi({
      startVerification: async (_ws, _pr, sections, tickets = []) => {
        named = tickets;
        return {
          runs: sections.map((section) => ({ section, runId: "r", existing: false })),
          failed: [],
        };
      },
    });
    const host = await mount({ ...checklist(), namedTickets: ["ABC-12", "#45"] });
    const input = host.querySelector(
      'input[placeholder="ABC-123, #45 or a ticket link"]',
    ) as HTMLInputElement;
    expect(input.value).toBe("ABC-12, #45");
    typeInto(input, "A-1 B-2 C-3 D-4 E-5 F-6");
    button(row(host, "Claims"), "Run")?.click();
    await waitFor(() => named.length > 0, "the start");
    expect(named).toEqual(["A-1", "B-2", "C-3", "D-4", "E-5"]);
  });

  it("names the checks that couldn't start, while the others run", async () => {
    stubReviewApi({
      startVerification: async () => ({
        runs: [{ section: "risk", runId: "r1", existing: false }],
        failed: [{ section: "tests", error: "no Claude Code here" }],
      }),
    });
    const host = await mount(checklist());
    // Picked by hand, so the picks after the run are what's left of these.
    pick(host, "Performance").click();
    await waitFor(() => !pick(host, "Performance").checked, "the picks to change");
    button(host, `Run picked (${DEFAULT_SECTIONS.length - 1})`)?.click();
    await waitFor(
      () => textOf(host.innerHTML).includes("Couldn't start Test quality: no Claude Code here"),
      "the partial failure",
    );
    // The one that didn't start stays picked for another try; the one that did isn't.
    expect(pick(host, "Test quality").checked).toBe(true);
    expect(pick(host, "Risk").checked).toBe(false);
    expect(pick(host, "Performance").checked).toBe(false);
  });

  it("re-reads the checklist until the second opinion that follows the checks has ended", async () => {
    let reads = 0;
    const report: VerificationReport = { mustRead: [], tests: check };
    const done = { tests: { latest: run(), result: run() } };
    const second = run({ status: "running", live: true });
    stubReviewApi({
      verificationChecklist: async () => {
        reads++;
        if (reads < 3) return { ...checklist({ items: done, report }), secondOpinionPending: true };
        if (reads > 3) return checklist({ items: done, report });
        const items = { ...done, secondOpinion: { latest: second } };
        return { ...checklist({ items, report }), secondOpinionPending: true };
      },
    });
    const host = await mount(
      checklist({ items: { tests: { latest: run({ status: "running", live: true }) } } }),
    );
    const says = (text: string) => textOf(row(host, "Second opinion").innerHTML).includes(text);
    await waitFor(() => says("Starts when the checks finish"), "the pending second opinion", 8_000);
    // Nothing runs on the first two reads, and it still shows up on the third.
    await waitFor(() => says("Running"), "the second opinion", 12_000);
    await waitFor(() => says("Not run"), "the read after it ended", 8_000);
    const settled = reads;
    // Nothing more is to come, so another interval passes with no read.
    await new Promise((resolve) => setTimeout(resolve, 3_500));
    expect(reads).toBe(settled);
  }, 35_000);

  it("shows what each check's last run cost", async () => {
    const host = await mount(
      checklist({
        items: { tests: { latest: run({ costUsd: 0.4242 }), result: run({ costUsd: 0.4242 }) } },
        report: { mustRead: [], tests: check },
      }),
    );
    expect(textOf(row(host, "Test quality").innerHTML)).toContain("$0.42");
  });

  const size = (over: Partial<VerificationSize> = {}): VerificationSize => ({
    binary: [],
    truncated: [],
    skimmed: [],
    ...over,
  });

  it("says up front what the checks won't read whole, and starts without asking", async () => {
    const binary = ["a.png", "b.png", "c.png", "d.png", "e.png"];
    const host = await mount(
      checklist({ size: size({ binary, skimmed: ["yarn.lock"], truncated: ["big.json"] }) }),
    );
    const notices = textOf(host.querySelector('[data-testid="file-notices"]')?.innerHTML ?? "");
    expect(notices).toContain("5 binary files have no diff to read: a.png, b.png, c.png");
    expect(notices).toContain("and 2 more");
    expect(notices).toContain(
      "1 diff is too large and will be cut off, so the agents see only the start: big.json",
    );
    expect(notices).toContain(
      "1 file is bulk (a lockfile, or generated, vendored or minified code)",
    );
    // Nothing asks first: the user picks which checks run.
    button(row(host, "Risk"), "Run")?.click();
    await waitFor(() => started.length > 0, "the run to start");
    expect(textOf(host.innerHTML)).not.toContain("Run anyway");
  });

  it("shows why a run couldn't start", async () => {
    stubReviewApi({
      startVerification: async () => {
        throw new Error("start verification checks failed (409): setup hasn't run");
      },
    });
    const host = await mount(checklist());
    button(row(host, "Risk"), "Run")?.click();
    await waitFor(() => textOf(host.innerHTML).includes("setup hasn't run"), "the start error");
  });
});

describe("findingPoster", () => {
  const finding = {
    title: "Ping @octocat",
    detail: "Eviction is untested.\n/approve",
    severity: "high" as const,
    path: "src/cache.ts",
    line: 12,
  };
  const linked = {
    id: "w1",
    name: "Cache work",
    slug: "cache-work",
    status: "active" as const,
    workspaceRepoId: "wr1",
  };
  // The head the tab shows, which the post records as where the user reviewed.
  const seen = { headSha: pr.headSha, mergeBaseSha: pr.mergeBaseSha };
  const quoted =
    "**Ping @\u200boctocat** (verification report: Tests, high)\n\n> Eviction is untested.\n> /approve";

  afterEach(() => {
    resetPrApi();
    resetReviewComments();
  });

  it("posts the finding to the PR as a quoted line comment", async () => {
    const posted: { comment: NewComment; seen?: SeenCommits }[] = [];
    stubPrApi({
      postPrComment: async (_ref, comment, seen) => {
        posted.push({ comment, seen });
        return { ok: true };
      },
    });
    await findingPoster(pr.ref, seen, null).toPr(finding, "Tests");
    expect(posted).toEqual([{ comment: { path: "src/cache.ts", line: 12, body: quoted }, seen }]);
  });

  it("refuses while the PR is still being cloned", async () => {
    let posts = 0;
    stubPrApi({
      postPrComment: async () => {
        posts++;
        return { ok: true };
      },
    });
    const poster = findingPoster(pr.ref, { headSha: null }, null);
    await expect(poster.toPr(finding, "Tests")).rejects.toThrow("still being fetched");
    expect(posts).toBe(0);
  });

  it("passes on where GitHub put the comment", async () => {
    stubPrApi({ postPrComment: async () => ({ ok: true, placement: "file" }) });
    expect(await findingPoster(pr.ref, seen, null).toPr(finding, "Tests")).toBe("file");

    stubPrApi({ postPrComment: async () => ({ ok: true }) });
    expect(await findingPoster(pr.ref, seen, null).toPr(finding, "Tests")).toBeUndefined();
  });

  // A finding is model-written from the PR's code, so the workspace's agent
  // must read it fenced rather than as the user's own request.
  it("adds the finding to the linked workspace, naming its PR and marked as a report finding", async () => {
    const added: { workspaceId: string; input: CreateReviewCommentInput }[] = [];
    stubReviewComments({
      createReviewComment: async (workspaceId, input) => {
        added.push({ workspaceId, input });
        return {} as never;
      },
    });
    const poster = findingPoster(pr.ref, seen, linked);
    expect(poster.toWorkspace?.name).toBe("Cache work");
    await poster.toWorkspace?.add(finding, "Tests");
    expect(added).toEqual([
      {
        workspaceId: "w1",
        input: {
          workspaceRepoId: "wr1",
          path: "src/cache.ts",
          startLine: 12,
          endLine: 12,
          body: `Raised on PR octo/repo#7\n\n${quoted}`,
          source: "verification",
        },
      },
    ]);
  });

  it("offers no workspace target for a PR no workspace raised", () => {
    expect(findingPoster(pr.ref, seen, null).toWorkspace).toBeUndefined();
  });
});

describe("resultVerdict", () => {
  const finding = (severity: "high" | "medium" | "low") => ({ title: "t", detail: "d", severity });
  const base: VerificationReport = { mustRead: [] };

  it("leaves what the second opinion disproved out of a check's count", () => {
    const folded = { ...finding("medium"), folded: true as const };
    const bugs = (...findings: (typeof folded | ReturnType<typeof finding>)[]) =>
      resultVerdict("bugs", { ...base, bugs: { status: "issues", findings } });
    expect(bugs(folded, finding("medium"))).toEqual({ text: "1 finding", tone: "warn" });
    expect(bugs(folded)).toEqual({ text: "1 disproved", tone: "good" });
    const noted = { ...folded, rejectedBefore: { reason: "no", answers: [] } };
    const rejected = {
      ...folded,
      rejectedBefore: { ...noted.rejectedBefore, folds: true as const },
    };
    expect(bugs(noted, rejected)).toEqual({ text: "1 disproved, 1 rejected", tone: "good" });
  });

  it("sums up a second opinion, which is clean only when it settled everything", () => {
    const second = (
      tally: Partial<{ agree: number; disagree: number; unsure: number }>,
      severities: ("high" | "medium")[] = [],
      unjudged = 0,
    ): VerificationReport => ({
      ...base,
      secondOpinion: {
        status: severities.length > 0 ? "issues" : "pass",
        findings: severities.map(finding),
        unjudged,
        ranOn: { harness: "claude", model: "opus" },
        sameModelSections: [],
        tally: { agree: 0, disagree: 0, unsure: 0, outdated: 0, ...tally },
      },
    });
    const verdict = (report: VerificationReport) => resultVerdict("secondOpinion", report);
    expect(verdict(second({ agree: 3 }))).toEqual({ text: "Nothing to add", tone: "good" });
    expect(verdict(second({ agree: 1, unsure: 1 }, [], 2))).toEqual({
      text: "3 unsettled",
      tone: "warn",
    });
    expect(verdict(second({ disagree: 2 }))).toEqual({ text: "disagrees with 2", tone: "warn" });
    expect(verdict(second({ disagree: 1 }, ["medium", "high"]))).toEqual({
      text: "disagrees with 1, found 2 more",
      tone: "bad",
    });
    expect(verdict(base)).toBeNull();
  });

  it("says what each kind of section found, and how worrying it is", () => {
    const cases: [ReportSection, VerificationReport, { text: string; tone: string } | null][] = [
      ["summary", { summary: "s", mustRead: [] }, { text: "Summary", tone: "muted" }],
      [
        "summary",
        { summary: "s", mustRead: [{ path: "a.ts", reason: "r" }] },
        { text: "1 must-read file", tone: "muted" },
      ],
      [
        "risk",
        {
          ...base,
          risk: { level: "high", clientImpact: "", mitigations: [], concerns: [] },
        },
        { text: "high risk", tone: "bad" },
      ],
      [
        "risk",
        {
          ...base,
          risk: {
            level: "medium",
            clientImpact: "",
            mitigations: [],
            concerns: [],
            impact: { band: 3 } as never,
          },
        },
        { text: "Impact 3/5", tone: "warn" },
      ],
      [
        "approach",
        { ...base, approach: { rating: "no-simpler", reason: "", alternative: "" } },
        { text: "No simpler way", tone: "good" },
      ],
      [
        "approach",
        { ...base, approach: { rating: "much-simpler", reason: "", alternative: "" } },
        { text: "Much simpler way", tone: "bad" },
      ],
      [
        "approach",
        { ...base, approach: { rating: "unrated", reason: "", alternative: "" } },
        { text: "Not rated", tone: "muted" },
      ],
      [
        "flow",
        { ...base, flow: { title: "", explanation: "", mermaid: "flowchart TD" } },
        { text: "Drawn", tone: "muted" },
      ],
      [
        "flow",
        {
          ...base,
          flow: { title: "", explanation: "", mermaid: "", graph: { nodes: [], edges: [] } },
        },
        { text: "Drawn", tone: "muted" },
      ],
      [
        "flow",
        { ...base, flow: { title: "", explanation: "", mermaid: "" } },
        { text: "Not drawn", tone: "muted" },
      ],
      ["tests", { ...base, tests: check }, { text: "Pass", tone: "good" }],
      [
        "rollout",
        { ...base, rollout: { ...check, notNeeded: "Not needed: no migration." } },
        { text: "Not needed", tone: "muted" },
      ],
      [
        "repoVerify",
        { ...base, repoVerify: { status: "incomplete", findings: [] } },
        { text: "Incomplete", tone: "warn" },
      ],
      [
        "tests",
        { ...base, tests: { status: "issues", findings: [finding("low"), finding("high")] } },
        { text: "2 findings", tone: "bad" },
      ],
      [
        "tests",
        { ...base, tests: { status: "issues", findings: [finding("medium")] } },
        { text: "1 finding", tone: "warn" },
      ],
      ["tests", base, null],
      [
        "changeMap",
        {
          ...base,
          changeMap: {
            intent: "i",
            unmapped: [],
            themes: [
              {
                title: "a",
                description: "",
                risk: "low",
                cohesion: "core",
                question: "",
                files: [],
              },
              {
                title: "b",
                description: "",
                risk: "low",
                cohesion: "outlier",
                question: "?",
                files: [],
              },
            ],
          },
        },
        { text: "2 themes, 1 outlier", tone: "warn" },
      ],
      [
        "changeMap",
        { ...base, changeMap: { intent: "i", unmapped: [], themes: [] } },
        { text: "0 themes", tone: "muted" },
      ],
      [
        "claims",
        {
          ...base,
          claims: {
            items: [
              { claim: "a", source: "title", status: "verified", evidence: "" },
              { claim: "b", source: "title", status: "contradicted", evidence: "" },
            ],
            gaps: [],
          },
        },
        { text: "1 of 2 verified", tone: "bad" },
      ],
      [
        "claims",
        {
          ...base,
          claims: {
            items: [{ claim: "a", source: "title", status: "verified", evidence: "" }],
            gaps: [finding("low")],
          },
        },
        { text: "1 of 1 verified", tone: "warn" },
      ],
      ...(
        [
          [["tested", "tested"], [], { text: "2 tested", tone: "good" }],
          // Nothing was run or tested, so it isn't a clean result.
          [["tested", "argued"], [], { text: "1 tested, 1 argued", tone: "muted" }],
          [
            ["tested"],
            [{ behaviour: "b", path: "a.ts" }],
            { text: "1 tested, 1 not covered by a claim", tone: "muted" },
          ],
          [
            [],
            [{ behaviour: "b", path: "a.ts" }],
            { text: "No claims, 1 not covered by a claim", tone: "muted" },
          ],
        ] as const
      ).map(
        ([supports, unclaimed, chip]) =>
          [
            "claims",
            {
              ...base,
              claims: {
                items: supports.map((support) => ({
                  claim: "a",
                  source: "title",
                  status: "verified" as const,
                  support,
                  evidence: "",
                })),
                gaps: [],
                unclaimed: [...unclaimed],
              },
            },
            chip,
          ] as [ReportSection, VerificationReport, typeof chip],
      ),
      [
        "claims",
        {
          ...base,
          claims: {
            items: [
              {
                claim: "a",
                source: "title",
                status: "verified",
                support: "tested",
                evidence: "",
                proof: { outcome: "failed", reason: "r", current: true },
              },
            ],
            gaps: [],
          },
        },
        { text: "1 of 1 verified", tone: "warn" },
      ],
      [
        "claims",
        { ...base, claims: { items: [], gaps: [] } },
        { text: "No claims", tone: "muted" },
      ],
      [
        "claims",
        { ...base, claims: { items: [], gaps: [finding("high")] } },
        { text: "1 gap", tone: "warn" },
      ],
      [
        "changeMap",
        { ...base, changeMap: { intent: "i", unmapped: ["a.ts"], themes: [] } },
        { text: "Not mapped", tone: "warn" },
      ],
      ["summary", base, null],
    ];
    for (const [section, report, verdict] of cases) {
      expect(resultVerdict(section, report)).toEqual(verdict as never);
    }
  });
});

describe("evidence from CI, scanners and bots", () => {
  const evidence: VerificationEvidence = {
    headSha: HEAD,
    items: [
      {
        id: "ci-checks",
        theme: "correctness",
        label: "CI checks",
        description: "The PR's CI checks.",
        summary: "1 of 4 failing",
        tone: "bad",
        entries: [
          {
            source: "tests",
            title: "tests: failed",
            detail: "2 tests failed",
            severity: "high",
            path: null,
            line: null,
            url: "https://github.com/octo/repo/actions/runs/1",
          },
          {
            source: "tests",
            title: "orders > sorts",
            detail: "expected 2, got 3",
            severity: "high",
            path: "src/order.test.ts",
            line: 12,
            url: null,
          },
        ],
        hiddenEntries: 0,
        note: null,
      },
      {
        id: "code-scanning",
        theme: "risk",
        label: "Code scanning alerts",
        description: "Open alerts.",
        summary: "Not available",
        tone: "muted",
        entries: [],
        hiddenEntries: 0,
        note: "Code scanning isn't set up for this repository.",
      },
    ],
  };

  const copyReport = async (host: HTMLElement) => {
    (
      host.querySelector(
        'button[aria-label="Copy the whole report as Markdown, to paste into Claude"]',
      ) as HTMLButtonElement
    ).click();
    await waitFor(() => clipboardWrites().length === 1, "the copied report");
    return clipboardWrites()[0] ?? "";
  };

  it("copies CI results for the checkout's commit with the report", async () => {
    const md = await copyReport(await mount(checklist(), evidence));
    expect(md).toContain("### CI checks: 1 of 4 failing");
    expect(md).toContain("- CI: 1 of 4 failing");
  });

  it("leaves CI results for another commit out of the copied report", async () => {
    const md = await copyReport(await mount(checklist(), { ...evidence, headSha: older }));
    expect(md).toContain("## CI, scanners and bots\n\nNo results for this commit.");
    expect(md).not.toContain("1 of 4 failing");
  });

  it("shows each tool's tally under its theme, and its entries on demand", async () => {
    const host = await mount(checklist(), evidence);
    const ci = row(host, "CI checks");
    expect(textOf(ci.innerHTML)).toContain("1 of 4 failing");
    expect(textOf(ci.innerHTML)).not.toContain("expected 2, got 3");
    expect(textOf(row(host, "Code scanning alerts").innerHTML)).toContain(
      "Code scanning isn't set up for this repository.",
    );
    // Nothing to run, so nothing to pick.
    expect(ci.querySelector("input")).toBeNull();

    button(ci, "Show 2")?.click();
    await waitFor(() => textOf(ci.innerHTML).includes("expected 2, got 3"), "the entries");
    expect(textOf(ci.innerHTML)).toContain("src/order.test.ts:12");
    expect(button(ci, "Open")).toBeDefined();
  });

  it("opens the diff at a line an annotation points at, and counts what isn't shown", async () => {
    const opened: unknown[] = [];
    primeCache(verificationKey(pr.id), checklist());
    primeCache(evidenceKey(pr.id), {
      ...evidence,
      items: [{ ...(evidence.items[0] as EvidenceItem), hiddenEntries: 3 }],
    });
    primeCache(changedFilesKey(pr) ?? "", {
      headSha: "",
      mergeBaseSha: "",
      files: [{ path: "src/order.test.ts" }],
    } as never);
    primeCache(treeKey(pr) ?? "", { headSha: "", paths: [] });
    const mounted = await mountForInteraction(
      createElement(VerificationTab, { ctx: { ...ctx, openTab: (tab) => opened.push(tab) } }),
    );
    unmount = mounted.unmount;
    const ci = row(mounted.host, "CI checks");
    button(ci, "Show 5")?.click();
    await waitFor(() => button(ci, "src/order.test.ts:12") !== undefined, "the location link");
    expect(textOf(ci.innerHTML)).toContain("3 more not shown; see the PR.");
    button(ci, "src/order.test.ts:12")?.click();
    expect(opened).toEqual([
      { kind: "diff", prId: pr.id, path: "src/order.test.ts", revealLine: 12 },
    ]);
  });

  it("says why CI results couldn't be read, and still shows the checklist", async () => {
    stubReviewApi({
      verificationEvidence: async () => {
        throw new Error("GitHub rate limit reached");
      },
    });
    primeCache(verificationKey(pr.id), checklist());
    primeCache(changedFilesKey(pr) ?? "", { headSha: "", mergeBaseSha: "", files: [] });
    primeCache(treeKey(pr) ?? "", { headSha: "", paths: [] });
    invalidate(evidenceKey(pr.id));
    const mounted = await mountForInteraction(createElement(VerificationTab, { ctx }));
    unmount = mounted.unmount;
    await waitFor(
      () => textOf(mounted.host.innerHTML).includes("Couldn't read CI results"),
      "the error",
    );
    expect(textOf(mounted.host.innerHTML)).toContain("GitHub rate limit reached");
    expect(row(mounted.host, "Test quality")).toBeDefined();
  });

  it("takes feedback on a mutation result that needs no answer, beside it in the checklist", async () => {
    invalidate("");
    mutationState = {
      ...mutationState,
      run: {
        id: "m1",
        status: "succeeded",
        isCurrentHead: true,
        summary: { verdict: "strong", killed: 9, survived: 0, uncovered: 0, valid: 9 },
      } as MutationRun,
    };
    const host = await mount(checklist({ items: answered(goodReport), report: goodReport }));
    const inRow = () => button(row(host, "Mutation testing"), "Agree");
    await waitFor(() => !!inRow(), "the question");
    inRow()?.click();
    await waitFor(
      () => textOf(row(host, "Mutation testing").innerHTML).includes("You agreed"),
      "the answer",
    );
    expect(savedFeedback[0]).toMatchObject({
      runId: "m1",
      section: "tests",
      kind: "mutation",
      item: { rating: "strong" },
    });
  });

  it("shows mutation testing with the checks, and opens its tab to run it", async () => {
    const opened: unknown[] = [];
    mutationState = {
      run: {
        id: "m1",
        headSha: older,
        status: "succeeded",
        phase: "done",
        execution: null,
        summary: {
          killed: 3,
          survived: 5,
          timeouts: 0,
          errors: 0,
          uncovered: 0,
          equivalent: 0,
          valid: 8,
          killRate: 0.375,
          verdict: "weak",
          notes: [],
        },
        findings: [],
        error: null,
        costUsd: null,
        startedAt: "",
        finishedAt: null,
        isCurrentHead: false,
        live: false,
      } as MutationRun,
      headSha: HEAD,
      blocked: null,
      sandboxNotes: "",
    };
    primeCache(mutationKey(pr.id), mutationState);
    primeCache(verificationKey(pr.id), checklist());
    primeCache(evidenceKey(pr.id), NO_EVIDENCE);
    primeCache(changedFilesKey(pr) ?? "", { headSha: "", mergeBaseSha: "", files: [] });
    primeCache(treeKey(pr) ?? "", { headSha: "", paths: [] });
    const mounted = await mountForInteraction(
      createElement(VerificationTab, { ctx: { ...ctx, openTab: (tab) => opened.push(tab) } }),
    );
    unmount = mounted.unmount;
    const mutation = row(mounted.host, "Mutation testing");
    expect(textOf(mutation.innerHTML)).toContain("Weak: 3 of 8 mutants caught");
    expect(textOf(mutation.innerHTML)).toContain(`older head (${older.slice(0, 7)})`);
    button(mutation, "Open")?.click();
    expect(opened).toEqual([{ kind: "mutation", prId: pr.id }]);
  });

  it("opens the flow diagram in its own tab, rather than drawing it in the report", async () => {
    const opened: TabSpec[] = [];
    const flow = { title: "How an order is saved", explanation: "", mermaid: "flowchart TD" };
    primeCache(
      verificationKey(pr.id),
      checklist({
        items: { flow: { latest: run(), result: run() } },
        report: { ...goodReport, flow },
      }),
    );
    primeCache(evidenceKey(pr.id), NO_EVIDENCE);
    primeCache(changedFilesKey(pr) ?? "", { headSha: "", mergeBaseSha: "", files: [] });
    primeCache(treeKey(pr) ?? "", { headSha: "", paths: [] });
    const mounted = await mountForInteraction(
      createElement(VerificationTab, { ctx: { ...ctx, openTab: (tab) => opened.push(tab) } }),
    );
    unmount = mounted.unmount;
    expect(textOf(mounted.host.innerHTML)).not.toContain("How an order is saved");
    // Only a section with its own tab offers to open it.
    expect(button(row(mounted.host, "Summary and must-read files"), "Open")).toBeUndefined();
    button(row(mounted.host, "Flow diagram"), "Open")?.click();
    expect(opened).toEqual([{ kind: "diagram", prId: pr.id }]);
  });

  it("offers no tab for a flow diagram that hasn't been drawn", async () => {
    const host = await mount(checklist());
    expect(button(row(host, "Flow diagram"), "Open")).toBeUndefined();
  });

  it("folds proved claims behind a count, with the way to run their tests again", async () => {
    const claims = (outcome: "proved" | "unchanged" | null) => ({
      items: [
        {
          claim: "Caches lookups",
          source: "title",
          status: "verified" as const,
          support: "tested" as const,
          evidence: "e",
          test: { path: "a.test.ts", line: 2 },
          proofTest: { name: "caches", reason: "r", slow: false, keepsBehaviour: false },
          ...(outcome && { proof: { outcome, reason: "why", current: true } }),
        },
      ],
      gaps: [],
      unclaimed: [],
    });
    const state = (outcome: "proved" | "unchanged" | null) =>
      checklist({
        items: { claims: { latest: run(), result: run() } },
        report: { ...goodReport, claims: claims(outcome) },
      });
    primeCache(mutationKey(pr.id), mutationState);
    const summaries = (host: HTMLElement) =>
      [...host.querySelectorAll("summary")].map((s) => s.textContent);
    const before = summaries(await mount(state(null)));
    expect(before).toContain("Claim ledger (1 tested)");
    expect(before).toContain("1 claim has a test that could prove it");
    unmount();
    const host = await mount({
      ...state("proved"),
      claimProof: { id: "p1", status: "succeeded", error: null, current: true },
    });
    expect(summaries(host)).toContain("Claim ledger (1 proved)");
    expect(summaries(host)).toContain("Proved (1)");
    const ledger = [...host.querySelectorAll("details")].find((d) =>
      d.querySelector("summary")?.textContent?.startsWith("Claim ledger"),
    );
    expect(ledger?.textContent).toContain("Run the claims' tests again");
    unmount();
    const same = summaries(await mount(state("unchanged")));
    expect(same).toContain("Claim ledger (1 unchanged)");
    expect(same).toContain("Unchanged (1)");
  });

  it("says why mutation testing can't run yet", async () => {
    mutationState = { ...mutationState, blocked: { reason: "Run setup first" } };
    primeCache(mutationKey(pr.id), mutationState);
    const host = await mount(checklist());
    expect(textOf(row(host, "Mutation testing").innerHTML)).toContain("Not run: Run setup first");
  });

  it("says when CI ran on a different commit than the checkout", async () => {
    const host = await mount(checklist(), { ...evidence, headSha: older });
    expect(textOf(host.innerHTML)).toContain(
      `CI results are for ${older.slice(0, 7)}; the checkout is at ${HEAD.slice(0, 7)}.`,
    );
  });

  it("re-reads the evidence when asked", async () => {
    let reads = 0;
    stubReviewApi({
      verificationEvidence: async () => {
        reads++;
        return evidence;
      },
    });
    const host = await mount(checklist(), NO_EVIDENCE);
    button(host, "Re-read CI results")?.click();
    await waitFor(() => textOf(host.innerHTML).includes("1 of 4 failing"), "the re-read evidence");
    expect(reads).toBe(1);
  });
});

describe("the decision panel on the tab", () => {
  it("drafts a finding from an older commit into the summary, not onto its line", async () => {
    const report: VerificationReport = {
      mustRead: [],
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
        ],
      },
    };
    const host = await mount(
      checklist({
        items: {
          tests: {
            latest: run({ current: false, headSha: older }),
            result: run({ current: false, headSha: older }),
          },
        },
        report,
      }),
    );
    expect(textOf(host.innerHTML)).toContain("Changes needed");
    button(host, "Request changes")?.click();
    await waitFor(
      () => !!host.querySelector('input[type="checkbox"][aria-label^="Include"]'),
      "the draft",
    );
    const draft = host
      .querySelector('input[aria-label="Include No eviction test"]')
      ?.closest("li") as HTMLElement;
    expect(textOf(draft.innerHTML)).toContain("in the summary");
  });
});

describe("recording that the report was seen", () => {
  let observer: ReturnType<typeof fakeIntersectionObserver>;
  let marked: string[][] = [];

  beforeEach(() => {
    marked = [];
    observer = fakeIntersectionObserver();
    stubReviewApi({
      markResultsViewed: async (_ws, _pr, runIds) => {
        marked.push(runIds);
      },
    });
  });
  afterEach(() => {
    observer.restore();
    Reflect.deleteProperty(document, "hidden");
  });

  const setHidden = (hidden: boolean) => {
    Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
    document.dispatchEvent(new Event("visibilitychange"));
  };

  it("names each run once, bar the diagram's, when the tab comes into view", async () => {
    const items = {
      ...answered(goodReport),
      tests: { latest: run({ id: "r2" }), result: run({ id: "r2" }) },
      flow: { latest: run({ id: "r3" }), result: run({ id: "r3" }) },
    };
    await mount(checklist({ items, report: goodReport }));
    expect(marked).toEqual([]);
    observer.show(true);
    await waitFor(() => marked.length > 0, "the record");
    expect(marked.map((ids) => [...ids].sort())).toEqual([["r1", "r2"]]);
  });

  it("doesn't count a hidden window until it is shown", async () => {
    await mount(checklist({ items: answered(goodReport), report: goodReport }));
    setHidden(true);
    observer.show(true);
    // Long enough for a wrong record to land: nothing else changes to wait on.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(marked).toEqual([]);
    setHidden(false);
    await waitFor(() => marked.length > 0, "the record");
    expect(marked).toEqual([["r1"]]);
  });
});
