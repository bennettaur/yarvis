import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { act, createElement } from "react";
import type { NewComment, PrRef, SeenCommits } from "../../../lib/pr/types";
import type { ReviewDraft, ReviewDrafts } from "../../../lib/reviewWorkspaces/drafts";
import {
  type FeedbackInput,
  feedbackItemKey,
  type RejectedBefore,
} from "../../../lib/reviewWorkspaces/feedback";
import {
  type ChecklistItem,
  DEFAULT_SECTIONS,
  type EvidenceItem,
  type VerificationReport,
} from "../../../lib/reviewWorkspaces/verification";
import { resetPrApi, stubPrApi } from "../../../test/prApi";
import { mountForInteraction, textOf, waitFor } from "../../../test/render";
import DecisionPanel from "./DecisionPanel";
import { pageOf } from "./reviewPageFixture";

const prRef: PrRef = { provider: "github", owner: "o", repo: "r", number: 7 };
const seen = { headSha: "h".repeat(40), mergeBaseSha: "b".repeat(40) };

const report: VerificationReport = {
  summary: "Adds a cache.",
  mustRead: [{ path: "src/cache.ts", reason: "the eviction logic" }],
  changeMap: {
    intent: "Cache user lookups.",
    unmapped: [],
    themes: [
      {
        title: "Bump timeout",
        description: "",
        risk: "low",
        cohesion: "outlier",
        question: "Why the timeout?",
        files: [{ path: "src/http.ts", lines: { start: 4, end: 4 } }],
      },
    ],
  },
  claims: {
    items: [
      {
        claim: "Invalidates on write",
        source: "ABC-1",
        status: "missing",
        evidence: "No write path clears it",
        path: "src/users.ts",
        line: 30,
      },
    ],
    gaps: [],
  },
};

const green: EvidenceItem[] = [
  {
    id: "ci-checks",
    theme: "correctness",
    label: "CI checks",
    description: "",
    summary: "All 3 passed",
    tone: "good",
    entries: [],
    hiddenEntries: 0,
    note: null,
  },
];

/** Every default section with a result for this commit. */
const ranAll: ChecklistItem[] = DEFAULT_SECTIONS.map((section) => ({
  section,
  theme: "correctness",
  label: section,
  description: "",
  latest: null,
  result: {
    id: "r",
    status: "succeeded",
    live: false,
    headSha: seen.headSha,
    current: true,
    error: null,
    costUsd: null,
    startedAt: "",
    finishedAt: null,
  },
}));

let reviews: { action: string; body?: string }[] = [];
let comments: NewComment[] = [];
let recorded: FeedbackInput[] = [];
let unmount = () => {};

afterEach(() => {
  unmount();
  reviews = [];
  comments = [];
  recorded = [];
  resetPrApi();
});
afterAll(resetPrApi);

function stubReview({
  failComment,
  failVerdict,
}: {
  failComment?: string;
  failVerdict?: boolean;
} = {}) {
  stubPrApi({
    applyReviewAction: async (_ref, action, body) => {
      if (failVerdict) throw new Error("GitHub said no");
      reviews.push({ action, body });
    },
    postPrComment: async (_ref, comment) => {
      if (comment.path === failComment) throw new Error("line outside the diff");
      comments.push(comment);
      return { ok: true };
    },
  });
}

const NO_DRAFTS = { data: { headSha: null, drafts: [] }, error: null };

async function mount(
  over: {
    report?: VerificationReport;
    items?: ChecklistItem[];
    evidence?: EvidenceItem[];
    seen?: SeenCommits;
    newCommits?: boolean;
    reportSeen?: SeenCommits;
    currentSections?: string[];
    failRecording?: boolean;
    reviewDrafts?: { data: ReviewDrafts | null; error: string | null };
  } = {},
) {
  const panel = (at: SeenCommits, reportAt = over.reportSeen ?? over.seen ?? seen) =>
    createElement(DecisionPanel, {
      prRef,
      seen: at,
      reportSeen: reportAt,
      newCommits: over.newCommits ?? false,
      page: pageOf(over.report ?? report, {
        evidence: over.evidence ?? green,
        items: over.items ?? ranAll,
      }),
      report: over.report ?? report,
      evidence: green,
      currentSections: new Set(over.currentSections ?? ["claims", "changeMap"]),
      reviewDrafts: over.reviewDrafts ?? NO_DRAFTS,
      feedback: {
        runFor: (section) => `run-${section}`,
        get: () => undefined,
        save: async (input) => {
          if (over.failRecording) throw new Error("no database");
          recorded.push(input);
        },
      },
    });
  const mounted = await mountForInteraction(panel(over.seen ?? seen));
  unmount = mounted.unmount;
  return {
    host: mounted.host,
    moveTo: (...at: Parameters<typeof panel>) => mounted.rerender(panel(...at)),
  };
}

const button = (host: Element, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label) as HTMLButtonElement;

/** Types into a field through the prototype's setter, which React's change tracking needs. */
function typeInto(field: HTMLTextAreaElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set?.call(field, value);
  field.dispatchEvent(new Event("input", { bubbles: true }));
}

const field = (host: Element, label: string) =>
  host.querySelector(`textarea[aria-label="${label}"]`) as HTMLTextAreaElement;

async function openRequestChanges(host: HTMLElement) {
  button(host, "Request changes").click();
  await waitFor(() => !!button(host, "Request changes (2)"), "the drafted comments");
}

describe("DecisionPanel", () => {
  it("posts the ticked comments on their lines, then requests changes with the summary", async () => {
    stubReview();
    const { host } = await mount();
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments.map((c) => [c.path, c.line])).toEqual([
      ["src/users.ts", 30],
      ["src/http.ts", 4],
    ]);
    expect(comments[1]?.body).toContain("> Why the timeout?");
    expect(reviews).toEqual([
      {
        action: "request_changes",
        body: "Requesting changes based on the verification report.\n\n2 more comments are on the diff.",
      },
    ]);
    await waitFor(() => textOf(host.innerHTML).includes("Changes requested."), "the status");
  });

  it("posts comments at the report's commit and the verdict at the one on screen", async () => {
    const sent: [string, string | null | undefined][] = [];
    stubPrApi({
      postPrComment: async (_ref, _comment, at) => {
        sent.push(["comment", at?.headSha]);
        return { ok: true };
      },
      applyReviewAction: async (_ref, _action, _body, at) => {
        sent.push(["verdict", at?.headSha]);
      },
    });
    const read = "a".repeat(40);
    const { host } = await mount({ reportSeen: { headSha: read } });
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => sent.length === 3, "the verdict");
    expect(sent).toEqual([
      ["comment", read],
      ["comment", read],
      ["verdict", seen.headSha],
    ]);
  });

  it("approves the commit its form was opened at after the page moves on", async () => {
    const sent: (string | null | undefined)[] = [];
    stubPrApi({
      applyReviewAction: async (_ref, _action, _body, at) => {
        sent.push(at?.headSha);
      },
    });
    const newer = { headSha: "b".repeat(40) };
    const { host, moveTo } = await mount();
    button(host, "Approve").click();
    await waitFor(() => textOf(host.innerHTML).includes("Submit approval"), "the form");
    expect(textOf(host.innerHTML)).not.toContain("Your approval goes on");
    moveTo(newer);
    const notice = `Your approval goes on ${seen.headSha?.slice(0, 7)} only`;
    await waitFor(() => textOf(host.innerHTML).includes(notice), "the notice");
    button(host, "Submit approval").click();
    await waitFor(() => sent.length === 1, "the approval");
    // Opening the form again is how the newer commit gets approved.
    await waitFor(() => textOf(host.innerHTML).includes("Approved."), "the form to close");
    button(host, "Approve").click();
    await waitFor(() => textOf(host.innerHTML).includes("Submit approval"), "the form again");
    button(host, "Submit approval").click();
    await waitFor(() => sent.length === 2, "the second approval");
    expect(sent).toEqual([seen.headSha, newer.headSha]);
  });

  it("says so when the provider has commits this checkout doesn't", async () => {
    const { host } = await mount({ newCommits: true });
    button(host, "Approve").click();
    await waitFor(() => textOf(host.innerHTML).includes("Your approval goes on"), "the notice");
  });

  const kept = () => recorded.map((r) => [r.runId, r.kind, r.item.title, r.action]);

  it("keeps each comment as posted once it is up, and only once across a retry", async () => {
    stubReview({ failComment: "src/http.ts" });
    const { host } = await mount();
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => !!host.querySelector('[role="alert"]'), "the error");
    const claim = ["run-claims", "claim", "Invalidates on write", "posted-pr"];
    expect(kept()).toEqual([claim]);

    stubReview();
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("Changes requested."), "the status");
    expect(kept()).toEqual([claim, ["run-changeMap", "theme", "Bump timeout", "posted-pr"]]);
  });

  it("keeps a comment sent in the summary, unless the reviewer wrote it out", async () => {
    stubReview();
    const { host } = await mount({ currentSections: [] });
    await openRequestChanges(host);
    const summary = field(host, "Review summary");
    typeInto(summary, summary.value.slice(0, summary.value.indexOf("**Bump timeout**")));
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("Changes requested."), "the status");
    expect(comments).toEqual([]);
    expect(kept()).toEqual([["run-claims", "claim", "Invalidates on write", "posted-pr"]]);
  });

  it("doesn't keep a ticked comment the reviewer emptied", async () => {
    stubReview();
    const { host } = await mount({ currentSections: [] });
    await openRequestChanges(host);
    typeInto(field(host, "Comment on Bump timeout"), " ");
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("Changes requested."), "the status");
    expect(kept()).toEqual([["run-claims", "claim", "Invalidates on write", "posted-pr"]]);
  });

  it("still requests changes when what was posted can't be kept", async () => {
    stubReview();
    const { host } = await mount({ failRecording: true });
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("Changes requested."), "the status");
    expect(reviews).toHaveLength(1);
    expect(host.querySelector('[role="alert"]')).toBeNull();
  });

  it("sizes the drafted comments and the summary to their text", async () => {
    const proto = HTMLTextAreaElement.prototype;
    const original = Object.getOwnPropertyDescriptor(proto, "scrollHeight");
    Object.defineProperty(proto, "scrollHeight", { configurable: true, get: () => 420 });
    try {
      const { host } = await mount();
      await openRequestChanges(host);
      expect(field(host, "Comment on Bump timeout").style.height).toBe("420px");
      expect(field(host, "Review summary").style.height).toBe("420px");
    } finally {
      if (original) Object.defineProperty(proto, "scrollHeight", original);
      else Reflect.deleteProperty(proto, "scrollHeight");
    }
  });

  it("posts the reviewer's own words, for a comment and for the summary", async () => {
    stubReview();
    const { host } = await mount();
    await openRequestChanges(host);
    typeInto(field(host, "Comment on Bump timeout"), "Please split this out.");
    typeInto(field(host, "Review summary"), "Two things to fix.");
    button(host, "Request changes (2)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments.find((c) => c.path === "src/http.ts")?.body).toBe("Please split this out.");
    expect(reviews[0]?.body).toBe("Two things to fix.");
  });

  it("leaves out a finding already posted as a draft comment", async () => {
    stubReview();
    const draft: ReviewDraft = {
      id: "d",
      source: "verification",
      sourceKey: "claim:src/users.ts:invalidates on write",
      label: "Claim missing",
      path: "src/users.ts",
      line: 28,
      headSha: "older",
      title: "Invalidates on write",
      body: "b",
      editedBody: null,
      status: "posted",
      outcome: "accepted",
      stale: false,
    };
    const { host } = await mount({
      reviewDrafts: { data: { headSha: null, drafts: [draft] }, error: null },
      currentSections: ["changeMap"],
    });
    button(host, "Request changes").click();
    await waitFor(() => !!button(host, "Request changes (1)"), "the drafted comments");
    const tick = host.querySelector(
      'input[aria-label="Include Invalidates on write"]',
    ) as HTMLInputElement;
    expect([tick.checked, tick.disabled]).toEqual([false, true]);
    expect(tick.closest("li")?.textContent).toContain("posted");
    button(host, "Request changes (1)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments.map((c) => c.path)).toEqual(["src/http.ts"]);
    expect(reviews[0]?.body).not.toContain("Invalidates on write");
  });

  it("waits until it knows which findings are posted as draft comments", async () => {
    const { host } = await mount({ reviewDrafts: { data: null, error: null } });
    await openRequestChanges(host);
    expect(button(host, "Request changes (2)").disabled).toBe(true);
  });

  it("warns and lets the reviewer go on when the draft comments can't be read", async () => {
    const { host } = await mount({ reviewDrafts: { data: null, error: "server down" } });
    await openRequestChanges(host);
    expect(button(host, "Request changes (2)").disabled).toBe(false);
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("server down");
  });

  it("won't send an empty summary", async () => {
    const { host } = await mount();
    await openRequestChanges(host);
    typeInto(field(host, "Review summary"), "  ");
    await waitFor(() => button(host, "Request changes (2)").disabled, "the disabled button");
  });

  it("sends no verdict when a comment fails, and doesn't repeat the posted ones on a retry", async () => {
    stubReview({ failComment: "src/http.ts" });
    const { host } = await mount();
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("line outside the diff"), "the error");
    expect(reviews).toEqual([]);
    expect(comments.map((c) => c.path)).toEqual(["src/users.ts"]);
    const posted = host.querySelector(
      'input[aria-label="Include Invalidates on write"]',
    ) as HTMLInputElement;
    expect(posted.disabled).toBe(true);
    expect(textOf(host.innerHTML)).toContain("posted");

    stubReview();
    button(host, "Request changes (2)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments.map((c) => c.path)).toEqual(["src/users.ts", "src/http.ts"]);
  });

  it("doesn't repeat posted comments when the page moves to a newer commit before a retry", async () => {
    stubReview({ failComment: "src/http.ts" });
    const { host, moveTo } = await mount();
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("line outside the diff"), "the error");

    stubReview();
    await act(async () => moveTo({ headSha: "b".repeat(40) }));
    button(host, "Request changes (2)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments.map((c) => c.path)).toEqual(["src/users.ts", "src/http.ts"]);
  });

  it("posts every comment again once the report is for a newer commit", async () => {
    stubReview({ failComment: "src/http.ts" });
    const { host, moveTo } = await mount();
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("line outside the diff"), "the error");

    stubReview();
    const newer = { headSha: "b".repeat(40) };
    await act(async () => moveTo(newer, newer));
    button(host, "Request changes (2)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments.map((c) => c.path)).toEqual(["src/users.ts", "src/users.ts", "src/http.ts"]);
  });

  it("when only the verdict fails, a retry sends just the verdict", async () => {
    stubReview({ failVerdict: true });
    const { host } = await mount();
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => textOf(host.innerHTML).includes("GitHub said no"), "the error");
    expect(comments).toHaveLength(2);

    stubReview();
    button(host, "Request changes (2)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments).toHaveLength(2);
  });

  it("keeps a posted finding, gap and concern under the key each has on the page", async () => {
    const at = { detail: "d", severity: "high" as const, path: "src/users.ts" };
    const raised: VerificationReport = {
      ...report,
      changeMap: undefined,
      claims: { items: [], gaps: [{ title: "Gap", ...at, line: 31 }] },
      bugs: { status: "issues", findings: [{ title: "Bug", ...at, line: 32, fix: "Fix it." }] },
      risk: {
        level: "high",
        clientImpact: "",
        mitigations: [],
        concerns: [{ title: "Concern", ...at, line: 33 }],
      },
    };
    stubReview({ failVerdict: true });
    const { host } = await mount({ report: raised });
    button(host, "Request changes").click();
    await waitFor(() => !!button(host, "Request changes (3)"), "the drafted comments");
    button(host, "Request changes (3)").click();
    await waitFor(() => textOf(host.innerHTML).includes("GitHub said no"), "the error");
    // Bugs and risk have no current result here, so they go in the summary, which wasn't sent.
    expect(recorded.map((r) => r.item.title)).toEqual(["Gap"]);

    stubReview();
    button(host, "Request changes (3)").click();
    await waitFor(() => recorded.length === 3, "the ones in the summary");
    expect(recorded.map((r) => [r.runId, r.kind, r.action])).toEqual([
      ["run-claims", "gap", "posted-pr"],
      ["run-bugs", "finding", "posted-pr"],
      ["run-risk", "concern", "posted-pr"],
    ]);
    // The key the finding has on the page, where it reads as posted.
    const onPage = pageOf(raised).needsAnswer.find((i) => i.target?.item.title === "Bug")?.target;
    expect(recorded[1]?.itemKey).toBe(feedbackItemKey("finding", onPage!.item));
    expect(recorded[1]?.item.detail).toBe(onPage!.item.detail);
  });

  it("keeps a comment the reviewer ticked or edited when its finding folds, and drops the rest", async () => {
    stubReview();
    const reportWith = (folded?: true, rejectedBefore?: RejectedBefore): VerificationReport => ({
      mustRead: [],
      bugs: {
        status: "issues",
        findings: ["Ticked", "Edited", "Untouched"].map((title) => ({
          title,
          detail: "d",
          severity: "medium",
          folded,
          rejectedBefore,
        })),
      },
    });
    const panel = (r: VerificationReport) =>
      createElement(DecisionPanel, {
        prRef,
        seen,
        newCommits: false,
        reportSeen: seen,
        page: pageOf(r),
        report: r,
        evidence: green,
        currentSections: new Set(["bugs"]),
        reviewDrafts: NO_DRAFTS,
      });
    const mounted = await mountForInteraction(panel(reportWith()));
    unmount = mounted.unmount;
    const { host } = mounted;
    const box = (title: string) =>
      host.querySelector(`input[aria-label="Include ${title}"]`) as HTMLInputElement | null;
    button(host, "Request changes").click();
    await waitFor(() => !!box("Untouched"), "the drafts");
    box("Ticked")?.click();
    box("Edited")?.click();
    await waitFor(() => !!field(host, "Comment on Edited"), "the comment to edit");
    typeInto(field(host, "Comment on Edited"), "My words.");
    box("Edited")?.click();
    await waitFor(() => !field(host, "Comment on Edited"), "it to be unticked");

    mounted.rerender(panel(reportWith(true)));
    await waitFor(() => !box("Untouched"), "the untouched one to go");
    expect(box("Ticked")?.checked).toBe(true);
    expect(box("Edited")?.checked).toBe(false);
    expect(textOf(host.innerHTML)).toContain("disproved by the second opinion");
    mounted.rerender(panel(reportWith(true, { reason: "no", answers: [], folds: true })));
    await waitFor(() => textOf(host.innerHTML).includes("you rejected this"), "why it folded");
    expect(textOf(host.innerHTML)).not.toContain("disproved by");
    box("Edited")?.click();
    await waitFor(() => field(host, "Comment on Edited")?.value === "My words.", "their words");
  });

  it("sends nothing while the PR is still being cloned", async () => {
    stubReview();
    const { host } = await mount({ seen: { headSha: null } });
    const refusals = () => textOf(host.innerHTML).split("still being fetched").length - 1;
    await openRequestChanges(host);
    button(host, "Request changes (2)").click();
    await waitFor(() => refusals() === 1, "the refused request");
    button(host, "Approve").click();
    await waitFor(() => !!button(host, "Submit approval"), "the approval form");
    button(host, "Submit approval").click();
    await waitFor(() => refusals() === 1, "the refused approval");
    expect(comments).toEqual([]);
    expect(reviews).toEqual([]);
  });

  it("leaves out an unticked comment", async () => {
    stubReview();
    const { host } = await mount();
    await openRequestChanges(host);
    (host.querySelector('input[aria-label="Include Bump timeout"]') as HTMLInputElement).click();
    await waitFor(() => !!button(host, "Request changes (1)"), "one ticked");
    button(host, "Request changes (1)").click();
    await waitFor(() => reviews.length > 0, "the verdict");
    expect(comments.map((c) => c.path)).toEqual(["src/users.ts"]);
  });

  it("approves with the reviewer's note, trimmed, after saying what argues against it", async () => {
    stubReview();
    const { host } = await mount();
    button(host, "Approve").click();
    await waitFor(() => !!button(host, "Submit approval"), "the approval form");
    expect(textOf(host.innerHTML)).toContain("2 things above need an answer.");
    typeInto(field(host, "Approval comment"), "  Fine by me.  ");
    button(host, "Submit approval").click();
    await waitFor(() => reviews.length > 0, "the approval");
    expect(reviews).toEqual([{ action: "approve", body: "Fine by me." }]);
  });

  it("warns before approving while CI is still running", async () => {
    const { host } = await mount({
      report: { mustRead: [] },
      evidence: green.map((e) => ({ ...e, tone: "muted" as const, summary: "1 still running" })),
    });
    button(host, "Approve").click();
    await waitFor(() => !!button(host, "Submit approval"), "the approval form");
    expect(textOf(host.innerHTML)).toContain("CI or a check above hasn't given a clean result.");
  });

  it("warns before approving when checks haven't run, and shows a failed approval", async () => {
    stubReview({ failVerdict: true });
    const { host } = await mount({
      report: { mustRead: [] },
      items: ranAll.map((i) => ({ ...i, result: null })),
    });
    button(host, "Approve").click();
    await waitFor(() => !!button(host, "Submit approval"), "the approval form");
    // Improvements are follow-ups, so a run not had isn't one to wait on.
    const awaited = ranAll.filter((i) => i.section !== "improvements").length;
    expect(textOf(host.innerHTML)).toContain(`${awaited} checks haven't run on this commit.`);
    button(host, "Submit approval").click();
    await waitFor(() => !!host.querySelector('[role="alert"]'), "the error");
    expect(textOf(host.innerHTML)).toContain("GitHub said no");
    expect(textOf(host.innerHTML)).not.toContain("Approved.");
  });
});
