import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { PrDetail, ReviewThread } from "../../lib/pr/types";
import type { ReviewComment } from "../../lib/workspaceReview";
import type { WorkspaceRepoDetail } from "../../lib/workspaces";
import { clipboardWrites, resetClipboardWrites } from "../../test/clipboard";
import { resetPrCache, stubPrCache } from "../../test/prFiles";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetReviewComments, stubReviewComments } from "../../test/reviewCommentsApi";

/**
 * The exact copied text is `formatReviewComments`, covered in
 * `lib/workspaceReview.test.ts`. This suite checks when the copy is offered,
 * and, through `src/test/clipboard.ts`'s recording stub, which comments it hands over.
 */
let stored: ReviewComment[] = [];
const patched: { id: string; resolved?: boolean }[] = [];
const deleted: string[] = [];

const { default: WorkspaceReviewComments } = await import("./WorkspaceReviewComments");

const REPO = {
  id: "wr-1",
  repo: { name: "web" },
} as WorkspaceRepoDetail;

const comment = (over: Partial<ReviewComment> = {}): ReviewComment => ({
  id: "c-1",
  workspaceRepoId: "wr-1",
  path: "src/a.ts",
  startLine: 4,
  endLine: 4,
  commitSha: "abc1234def",
  body: "Rename this.",
  source: "user",
  resolvedAt: null,
  createdAt: "2026-06-01T09:00:00.000Z",
  updatedAt: "2026-06-01T09:00:00.000Z",
  ...over,
});

const settle = () => new Promise((resolve) => setTimeout(resolve, 30));

let unmount: (() => void) | null = null;

beforeEach(() => {
  stored = [comment()];
  patched.length = 0;
  deleted.length = 0;
  stubReviewComments({
    listReviewComments: async () => stored,
    updateReviewComment: async (_ws, id, patch) => {
      patched.push({ id, ...patch });
      const found = stored.find((c) => c.id === id);
      if (!found) throw new Error("no such comment");
      return { ...found, resolvedAt: patch.resolved ? "2026-06-01T10:00:00.000Z" : null };
    },
    deleteReviewComment: async (_ws, id) => {
      deleted.push(id);
    },
  });
});

afterEach(() => {
  unmount?.();
  unmount = null;
  resetReviewComments();
});

const mount = async (onOpenFile: (repoId: string, path: string) => void = () => {}) => {
  const mounted = await mountForInteraction(
    // A workspace id distinct from every other test file: `useReviewComments`
    // caches comments in a module-level Map keyed by this id, shared across
    // the whole `bun test` process — a colliding id would leak another
    // file's comment fixtures into this one depending on file order.
    <WorkspaceReviewComments
      workspaceId="ws-review-comments-1"
      repos={[REPO]}
      onOpenFile={onOpenFile}
    />,
  );
  unmount = mounted.unmount;
  return mounted.host;
};

const clickButton = async (host: HTMLElement, label: string) => {
  const button = [...host.querySelectorAll("button")].find((b) => b.textContent === label);
  if (!button) throw new Error(`no ${label} button`);
  button.click();
  await settle();
};

describe("WorkspaceReviewComments", () => {
  it("lists each comment with its file and lines", async () => {
    const host = await mount();
    expect(host.textContent).toContain("src/a.ts:4");
    expect(host.textContent).toContain("Rename this.");
    expect(host.textContent).toContain("1 open");
  });

  it("names the repo only when the workspace has more than one", async () => {
    const host = await mount();
    expect(host.textContent).not.toContain("web/src/a.ts");
  });

  it("offers the copy only while something is open to paste", async () => {
    const host = await mount();
    const copyButton = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Copy"));
    expect(copyButton()?.disabled).toBe(false);

    await clickButton(host, "Resolve");
    expect(patched).toEqual([{ id: "c-1", resolved: true }]);
    expect(host.textContent).toContain("0 open");
    expect(copyButton()?.disabled).toBe(true);
  });

  it("keeps a resolved comment listed rather than hiding the decision", async () => {
    const host = await mount();
    await clickButton(host, "Resolve");
    expect(host.textContent).toContain("Rename this.");
    expect(host.textContent).toContain("resolved");
    expect(host.textContent).toContain("1 resolved");
  });

  it("deletes a comment", async () => {
    const host = await mount();
    await clickButton(host, "×");
    expect(deleted).toEqual(["c-1"]);
    expect(host.textContent).toContain("No comments yet.");
  });

  it("opens the diff the comment was left on", async () => {
    const opened: string[] = [];
    const host = await mount((repoId, path) => opened.push(`${repoId}:${path}`));
    await clickButton(host, "src/a.ts:4");
    expect(opened).toEqual(["wr-1:src/a.ts"]);
  });
});

const prThread = (over: Partial<ReviewThread> = {}): ReviewThread => ({
  id: "t-1",
  path: "src/b.ts",
  line: 40,
  side: "RIGHT",
  isResolved: false,
  isOutdated: false,
  canReply: false,
  canResolve: false,
  canUnresolve: false,
  comments: [{ id: "rc-1", author: "octocat", body: "Handle the null case.", createdAt: "" }],
  ...over,
});

const REPO_WITH_PR = {
  id: "wr-1",
  repo: { name: "web", owner: "acme", repo: "web", cloneUrl: "https://github.com/acme/web.git" },
  pr: { prNumber: 12 },
} as unknown as WorkspaceRepoDetail;

describe("WorkspaceReviewComments with a pull request", () => {
  let detailRefs: string[] = [];

  beforeEach(() => {
    detailRefs = [];
    // One object for every render, as the real cache hands back: a fresh one
    // each time would read as new threads on every render.
    const detail = {
      reviewThreads: [
        prThread(),
        prThread({
          id: "t-2",
          isResolved: true,
          comments: [{ id: "rc-2", author: "hubot", body: "Fixed already.", createdAt: "" }],
        }),
      ],
      conversation: [{ id: "cv-1", author: "lint-bot", body: "Looks fine.", createdAt: "" }],
    } as PrDetail;
    stubPrCache({
      usePrDetail: (ref) => {
        if (ref) detailRefs.push(JSON.stringify(ref));
        return {
          data: detail,
          error: null,
          loading: false,
          refreshing: false,
          refresh: async () => {},
        };
      },
    });
  });

  afterAll(resetPrCache);

  beforeEach(resetClipboardWrites);

  // Each test takes its own workspace id: `useReviewComments` caches comments
  // per id for the whole run, so a shared one would start a test with the
  // previous test's comments.
  const mountWithPr = async (workspaceId: string) => {
    const mounted = await mountForInteraction(
      <WorkspaceReviewComments
        workspaceId={workspaceId}
        repos={[REPO_WITH_PR]}
        onOpenFile={() => {}}
      />,
    );
    unmount = mounted.unmount;
    return mounted.host;
  };
  const copyButton = (host: HTMLElement) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Copy"));

  it("reads the PR's threads from the provider under the local comments", async () => {
    const host = await mountWithPr("ws-review-comments-pr-1");
    expect(detailRefs).toContain(
      JSON.stringify({ provider: "github", owner: "acme", repo: "web", number: 12 }),
    );
    expect(host.textContent).toContain("web #12");
    expect(host.textContent).toContain("Handle the null case.");
    expect(host.textContent).toContain("Looks fine.");
    // The resolved thread waits behind a toggle.
    expect(host.textContent).not.toContain("Fixed already.");
    const toggle = [...host.querySelectorAll("button")].find(
      (b) => b.textContent === "Show 1 resolved",
    );
    toggle?.click();
    await waitFor(() => host.textContent?.includes("Fixed already.") ?? false, "resolved thread");
  });

  it("copies the open PR threads after the local comments", async () => {
    const host = await mountWithPr("ws-review-comments-pr-2");
    await waitFor(() => host.textContent?.includes("Rename this.") ?? false, "local comment");
    copyButton(host)?.click();
    await waitFor(() => clipboardWrites().length === 1, "a clipboard write");
    const text = clipboardWrites()[0] ?? "";
    expect(text).toContain("Rename this.");
    expect(text).toContain("web #12 · src/b.ts:40");
    expect(text).toContain("Handle the null case.");
    expect(text).not.toContain("Fixed already.");
    expect(text).not.toContain("Looks fine.");
  });

  it("leaves the PR threads out of the copy once unticked", async () => {
    const host = await mountWithPr("ws-review-comments-pr-3");
    await waitFor(() => host.textContent?.includes("Rename this.") ?? false, "local comment");
    host.querySelector<HTMLInputElement>('input[type="checkbox"]')?.click();
    await waitFor(
      () => host.querySelector<HTMLInputElement>('input[type="checkbox"]')?.checked === false,
      "the box unticked",
    );
    copyButton(host)?.click();
    await waitFor(() => clipboardWrites().length === 1, "a clipboard write");
    expect(clipboardWrites()[0]).toContain("Rename this.");
    expect(clipboardWrites()[0]).not.toContain("Handle the null case.");
  });

  it("enables Copy for PR threads alone, and disables it when they're left out", async () => {
    stored = [];
    const host = await mountWithPr("ws-review-comments-pr-4");
    await waitFor(() => host.textContent?.includes("0 open") ?? false, "the empty local list");
    await waitFor(() => copyButton(host)?.disabled === false, "Copy enabled");

    const include = host.querySelector<HTMLInputElement>('input[type="checkbox"]');
    expect(include?.checked).toBe(true);
    include?.click();
    await waitFor(() => copyButton(host)?.disabled === true, "Copy disabled");
  });
});
