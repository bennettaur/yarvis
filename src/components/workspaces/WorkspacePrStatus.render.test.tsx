import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { onOpenPr } from "../../lib/nav";
import type { PrStack, PrSummary, StackEntry } from "../../lib/pr/types";
import { clearResourceCache, resourceCacheSize } from "../../lib/resourceCache";
import type { WorkspaceRepoDetail, WorkspaceRepoPr } from "../../lib/workspaces";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import WorkspacePrStatus, { DetectPrsButton } from "./WorkspacePrStatus";

interface SentRequest {
  path: string;
  method: string;
  body: Record<string, unknown> | null;
}

const sent: SentRequest[] = [];
let replies: Record<string, { status: number; body: unknown }> = {};

// The transport is stubbed rather than lib/workspaces, so the paths and bodies
// that client builds stay under test.
stubSidecarApi({
  getHealth: async () => ({
    status: "ok",
    service: "sidecar",
    uptimeMs: 0,
    ready: true,
    phase: "ready" as const,
  }),
  getStatus: async () => ({
    service: "sidecar",
    databaseConfigured: true,
    providers: { anthropic: false, gemini: false, cerebras: false, huggingface: false },
  }),
  getDbHealth: async () => ({ configured: true, reachable: true }),
  sidecarFetch: async (path: string, init: RequestInit = {}) => {
    sent.push({
      path,
      method: init.method ?? "GET",
      body: init.body ? JSON.parse(String(init.body)) : null,
    });
    const reply = Object.entries(replies).find(([suffix]) => path.endsWith(suffix))?.[1];
    // The status line's sync poll answers "in sync" unless a test says otherwise.
    const fallback = path.endsWith("/sync")
      ? { ahead: 0, behind: 0, baseBehind: 0, hasRemote: true }
      : null;
    return new Response(JSON.stringify(reply?.body ?? fallback), { status: reply?.status ?? 200 });
  },
  streamSSE: async function* () {},
});

const repo: WorkspaceRepoDetail = {
  id: "wr-1",
  workspaceId: "ws-1",
  repoId: "r-1",
  status: "ready",
  branch: "topic",
  existingBranch: true,
  baseBranch: "main",
  worktreePath: "/ws/widget",
  setupLog: null,
  setupExitCode: null,
  error: null,
  createdAt: "2026-01-01T00:00:00Z",
  repo: {
    id: "r-1",
    name: "widget",
    owner: "acme",
    repo: "widget",
    cloneUrl: "git@github.com:acme/widget.git",
    defaultBranch: "main",
    primaryClonePath: "/clones/widget",
    setupScript: null,
    runScript: null,
    pullIssues: false,
    tracker: null,
    playbooks: {},
    verificationChecks: null,
    decisionChecks: [],
    githubIdentity: "user",
    minBuilderIsolation: null,
    containerBuilds: false,
    protectedPaths: [],
    envTemplate: null,
    envPath: null,
    envTtlMinutes: null,
    requireSignedApproval: false,
    createdAt: "2026-01-01T00:00:00Z",
    updatedAt: "2026-01-01T00:00:00Z",
  },
  pr: null,
  prs: [],
  prsPolledAt: "2026-01-01T00:00:00Z",
};

const linkedPr = (prNumber: number, over: Partial<WorkspaceRepoPr> = {}): WorkspaceRepoPr => ({
  prNumber,
  prUrl: `https://github.com/acme/widget/pull/${prNumber}`,
  prState: "open",
  headBranch: "topic",
  isDraft: false,
  mergeable: "MERGEABLE",
  checkRollup: "success",
  checks: null,
  reviewDecision: null,
  lastPolledAt: "2026-01-01T00:00:00Z",
  lastError: null,
  ...over,
});

const button = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

function type(input: HTMLInputElement, value: string): void {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

let unmount = () => {};
let changed = 0;

beforeEach(() => {
  sent.length = 0;
  replies = {};
  changed = 0;
  clearResourceCache();
  // Every mount reads the stack; most tests are about a repo with none.
  replyStack(null);
});

afterEach(() => unmount());

afterAll(resetSidecarApi);

async function mountStatus(prs: WorkspaceRepoPr[] = [], over: Partial<WorkspaceRepoDetail> = {}) {
  const mounted = await mountForInteraction(
    createElement(WorkspacePrStatus, {
      workspaceId: "ws-1",
      repo: { ...repo, prs, pr: prs[0] ?? null, ...over },
      showRepoName: false,
      onPrsChanged: () => changed++,
    }),
  );
  unmount = mounted.unmount;
  return mounted.host;
}

describe("WorkspacePrStatus", () => {
  it("shows every linked PR, naming the branch of one that isn't the worktree's", async () => {
    const host = await mountStatus([
      linkedPr(5),
      linkedPr(9, { headBranch: "stack-2", checkRollup: "failure" }),
      linkedPr(3, { prState: "merged" }),
    ]);

    const rows = [...host.querySelectorAll("[data-testid=workspace-pr]")].map((r) => r.textContent);
    expect(rows).toHaveLength(3);
    expect(rows[0]).toContain("#5");
    expect(rows[0]).not.toContain("topic");
    expect(rows[1]).toContain("#9");
    expect(rows[1]).toContain("stack-2");
    expect(rows[1]).toContain("checks failing");
    expect(rows[2]).toContain("merged");
    expect(host.textContent).not.toContain("No PR yet");
  });

  it("names a PR's review state when it was approved or sent back", async () => {
    const host = await mountStatus([
      linkedPr(5, { reviewDecision: "approved" }),
      linkedPr(9, { reviewDecision: "changes_requested" }),
      linkedPr(3, { reviewDecision: "review_required" }),
    ]);

    const rows = [...host.querySelectorAll("[data-testid=workspace-pr]")].map((r) => r.textContent);
    expect(rows[0]).toContain("approved");
    expect(rows[1]).toContain("changes requested");
    expect(rows[2]).not.toContain("approved");
    expect(rows[2]).not.toContain("changes requested");
  });

  it("offers to track the checked-out branch when it isn't the tracked one", async () => {
    replies = {
      "/sync": {
        status: 200,
        body: { ahead: 0, behind: 0, baseBehind: 0, hasRemote: true, checkedOutBranch: "stacked" },
      },
      "/track-branch": {
        status: 200,
        body: { branch: "stacked", previousBranch: "topic", changed: true, unlinkedPrs: [] },
      },
    };
    const host = await mountStatus();

    await waitFor(() => button(host, "Track current branch") !== undefined, "the drift note");
    expect(host.querySelector("[data-testid=branch-drift]")?.textContent).toContain(
      "On stacked, tracking topic",
    );
    button(host, "Track current branch")?.click();

    await waitFor(() => changed === 1, "the workspace to be re-read");
    expect(sent.find((r) => r.method === "POST")).toEqual({
      path: "/api/workspaces/ws-1/repos/wr-1/track-branch",
      method: "POST",
      body: null,
    });
  });

  it("says nothing about drift while the tracked branch is checked out", async () => {
    replies = {
      "/sync": {
        status: 200,
        body: { ahead: 2, behind: 0, baseBehind: 0, hasRemote: true, checkedOutBranch: "topic" },
      },
    };
    const host = await mountStatus();

    // The push chip shows the sync reply has been applied.
    await waitFor(() => host.textContent?.includes("↑ 2 to push") ?? false, "the sync chips");
    expect(host.querySelector("[data-testid=branch-drift]")).toBeNull();
  });

  it("shows why tracking was refused and lets the user try again", async () => {
    replies = {
      "/sync": {
        status: 200,
        body: { ahead: 0, behind: 0, baseBehind: 0, hasRemote: true, checkedOutBranch: "shared" },
      },
      "/track-branch": {
        status: 400,
        body: { error: "shared collides with shared, which another workspace uses" },
      },
    };
    const host = await mountStatus();

    await waitFor(() => button(host, "Track current branch") !== undefined, "the drift note");
    button(host, "Track current branch")?.click();

    await waitFor(() => host.querySelector("[role=alert]") !== null, "the refusal");
    expect(host.querySelector("[role=alert]")?.textContent).toContain("another workspace uses");
    expect(changed).toBe(0);
    expect(button(host, "Track current branch")?.disabled).toBe(false);
  });

  it("says when the branches were searched and had no PR", async () => {
    const host = await mountStatus();
    expect(host.textContent).toContain("No PR yet");
  });

  it("unlinks one PR and leaves the others", async () => {
    replies = { "/repos/wr-1/prs/9": { status: 200, body: { ok: true } } };
    const host = await mountStatus([linkedPr(5), linkedPr(9)]);

    const second = host.querySelectorAll("[data-testid=workspace-pr]")[1] as HTMLElement;
    button(second, "Unlink")?.click();

    await waitFor(() => changed === 1, "the workspace to be re-read");
    expect(sent.filter((r) => r.method === "DELETE")).toEqual([
      { path: "/api/workspaces/ws-1/repos/wr-1/prs/9", method: "DELETE", body: null },
    ]);
  });

  it("links a PR by number, with or without its #", async () => {
    replies = { "/repos/wr-1/prs": { status: 200, body: { pr: {} } } };
    const host = await mountStatus();

    button(host, "Link PR")?.click();
    await waitFor(() => host.querySelector("input") !== null, "the number field");
    type(host.querySelector("input") as HTMLInputElement, "#42");
    await waitFor(() => button(host, "Link")?.disabled === false, "the Link button to enable");
    button(host, "Link")?.click();

    await waitFor(() => changed === 1, "the workspace to be re-read");
    expect(sent.find((r) => r.method === "POST")).toEqual({
      path: "/api/workspaces/ws-1/repos/wr-1/prs",
      method: "POST",
      body: { number: 42 },
    });
    expect(button(host, "Link PR")).toBeDefined();
  });

  it("shows why a link was refused and keeps the field open", async () => {
    replies = {
      "/repos/wr-1/prs": { status: 400, body: { error: "widget has no pull request #42" } },
    };
    const host = await mountStatus();

    button(host, "Link PR")?.click();
    await waitFor(() => host.querySelector("input") !== null, "the number field");
    type(host.querySelector("input") as HTMLInputElement, "42");
    await waitFor(() => button(host, "Link")?.disabled === false, "the Link button to enable");
    button(host, "Link")?.click();

    await waitFor(() => host.querySelector("[role=alert]") !== null, "the refusal");
    expect(host.querySelector("[role=alert]")?.textContent).toContain("no pull request #42");
    expect(host.querySelector("input")).not.toBeNull();
    expect(changed).toBe(0);
  });

  it("won't send a number that isn't a PR number", async () => {
    const host = await mountStatus();
    button(host, "Link PR")?.click();
    await waitFor(() => host.querySelector("input") !== null, "the number field");
    for (const notANumber of ["abc", "0", "1.5"]) {
      type(host.querySelector("input") as HTMLInputElement, notANumber);
      await waitFor(() => button(host, "Link") !== undefined, "the Link button");
      expect(button(host, "Link")?.disabled).toBe(true);
    }
  });

  it("closes the number field on Escape without sending anything", async () => {
    const host = await mountStatus();
    button(host, "Link PR")?.click();
    await waitFor(() => host.querySelector("input") !== null, "the number field");

    const input = host.querySelector("input") as HTMLInputElement;
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));

    await waitFor(() => host.querySelector("input") === null, "the field to close");
    expect(button(host, "Link PR")).toBeDefined();
    expect(sent.filter((r) => r.method === "POST")).toEqual([]);
  });
});

const layer = (number: number, headRef: string, extra: Partial<StackEntry> = {}): StackEntry => ({
  ref: { provider: "github", owner: "acme", repo: "widget", number },
  number,
  title: `layer ${number}`,
  url: `https://github.com/acme/widget/pull/${number}`,
  baseRef: "",
  headRef,
  state: "open",
  merged: false,
  draft: false,
  queued: false,
  checks: { total: 1, success: 1, failure: 0, pending: 0 },
  reviewDecision: null,
  isCurrent: false,
  needsUpdate: false,
  statusKnown: true,
  ...extra,
});

const makeStack = (entries: StackEntry[]): PrStack => ({
  trunk: "main",
  entries,
  stackNumber: 7,
  truncated: false,
});

function replyStack(stack: PrStack | null): void {
  replies["/repos/wr-1/stack"] = {
    status: 200,
    body: { stack, ghStackError: null, prStackError: null },
  };
}

const stackLine = (host: HTMLElement) =>
  host.querySelector("[data-testid=workspace-stack-layer]") as HTMLElement | null;

function pick(select: HTMLSelectElement, value: string): void {
  const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set;
  setter?.call(select, value);
  select.dispatchEvent(new Event("change", { bubbles: true }));
}

describe("WorkspacePrStatus with many PRs", () => {
  const rows = (host: HTMLElement) =>
    [...host.querySelectorAll("[data-testid=workspace-pr]")].map(
      (row) => row.querySelector("span.font-mono")?.textContent,
    );

  it("lists up to three PRs with nothing to unfold", async () => {
    const host = await mountStatus([linkedPr(3), linkedPr(2), linkedPr(1)]);

    expect(rows(host)).toEqual(["#3", "#2", "#1"]);
    expect(host.querySelector("[aria-expanded]")).toBeNull();
  });

  it("keeps the main PR and folds the rest behind a count per state", async () => {
    const host = await mountStatus([
      linkedPr(9),
      linkedPr(8, { prState: "merged" }),
      linkedPr(7, { prState: "merged" }),
      linkedPr(6, { checkRollup: "failure" }),
    ]);

    expect(rows(host)).toEqual(["#9"]);
    const counts = [...host.querySelectorAll("[role=img]")].map((c) =>
      c.getAttribute("aria-label"),
    );
    expect(counts).toEqual(["checks failing: 1", "merged: 2"]);

    button(host, "▸ Show 3 more PRs")?.click();
    await waitFor(() => rows(host).length === 4, "the folded PRs");
    expect(rows(host)).toEqual(["#9", "#8", "#7", "#6"]);
    expect(
      host.querySelectorAll("[data-testid=workspace-more-prs] [data-testid=workspace-pr]"),
    ).toHaveLength(3);

    button(host, "▾ Hide 3 PRs")?.click();
    await waitFor(() => rows(host).length === 1, "the PRs to fold again");
  });
});

describe("WorkspacePrStatus in a stack", () => {
  it("names the checked-out layer of a stack the poller found no PR for", async () => {
    // `gh stack add` checked out stack-2 in the workspace's own worktree, so
    // the poller, searching "topic", linked nothing (#402).
    replyStack(
      makeStack([
        layer(11, "stack-1"),
        layer(12, "stack-2", { isCurrent: true }),
        layer(13, "stack-3", { checks: { total: 1, success: 0, failure: 1, pending: 0 } }),
      ]),
    );
    const host = await mountStatus();

    await waitFor(() => stackLine(host) !== null, "the stack line");
    const line = stackLine(host) as HTMLElement;
    expect(line.textContent).toContain("PR 2 of 3 in stack #7");
    expect((line.querySelector("select") as HTMLSelectElement).value).toBe("stack-2");
    expect(host.textContent).not.toContain("No PR yet");
    expect(sent.some((r) => r.path === "/api/workspaces/ws-1/repos/wr-1/stack")).toBe(true);
  });

  it("switches to another layer and shows its state", async () => {
    replyStack(
      makeStack([
        layer(11, "stack-1"),
        layer(12, "stack-2", { isCurrent: true }),
        layer(13, "stack-3", { checks: { total: 1, success: 0, failure: 1, pending: 0 } }),
      ]),
    );
    const host = await mountStatus();
    await waitFor(() => stackLine(host) !== null, "the stack line");

    const select = (stackLine(host) as HTMLElement).querySelector("select") as HTMLSelectElement;
    const options = [...select.options].map((o) => o.textContent);
    // Top layer first, as a stack is drawn everywhere else.
    expect(options).toEqual(["#13 stack-3", "#12 stack-2 (checked out)", "#11 stack-1"]);
    pick(select, "stack-3");

    await waitFor(
      () => (stackLine(host)?.textContent ?? "").includes("PR 3 of 3"),
      "the picked layer",
    );
    expect(stackLine(host)?.textContent).toContain("checks failing");
  });

  it("opens the picked layer for review", async () => {
    replyStack(makeStack([layer(11, "stack-1", { isCurrent: true }), layer(12, "stack-2")]));
    const host = await mountStatus();
    await waitFor(() => stackLine(host) !== null, "the stack line");
    const opened: PrSummary[] = [];
    const stop = onOpenPr((pr) => opened.push(pr));

    pick((stackLine(host) as HTMLElement).querySelector("select") as HTMLSelectElement, "stack-2");
    await waitFor(() => (stackLine(host)?.textContent ?? "").includes("PR 2 of 2"), "the pick");
    button(stackLine(host) as HTMLElement, "Review")?.click();
    stop();

    expect(opened.map((pr) => pr.ref)).toEqual([
      { provider: "github", owner: "acme", repo: "widget", number: 12 },
    ]);
  });

  it("offers nothing to open on a layer with no PR yet", async () => {
    replyStack(
      makeStack([
        layer(11, "stack-1"),
        layer(0, "stack-2", { isCurrent: true, url: "", state: "none", statusKnown: false }),
      ]),
    );
    const host = await mountStatus();
    await waitFor(() => stackLine(host) !== null, "the stack line");

    const line = stackLine(host) as HTMLElement;
    expect(line.textContent).toContain("no pull request yet");
    expect(button(line, "Review")).toBeUndefined();
    expect(button(line, "Open ↗")).toBeUndefined();
  });

  it("reads the stack again on Refresh", async () => {
    replyStack(makeStack([layer(11, "stack-1", { isCurrent: true }), layer(12, "stack-2")]));
    const host = await mountStatus();
    await waitFor(() => stackLine(host) !== null, "the stack line");

    // Restacked in a terminal: a third layer now sits on top.
    replyStack(
      makeStack([
        layer(11, "stack-1", { isCurrent: true }),
        layer(12, "stack-2"),
        layer(13, "stack-3"),
      ]),
    );
    button(stackLine(host) as HTMLElement, "Refresh")?.click();

    await waitFor(
      () => (stackLine(host)?.textContent ?? "").includes("PR 1 of 3"),
      "the re-read stack",
    );
    expect(sent.filter((r) => r.path.endsWith("/repos/wr-1/stack"))).toHaveLength(2);
  });

  it("falls back to the workspace's branch when no layer is marked checked out", async () => {
    replyStack(makeStack([layer(11, "base"), layer(12, "topic"), layer(13, "above")]));
    const host = await mountStatus([linkedPr(12)]);

    await waitFor(() => stackLine(host) !== null, "the stack line");
    expect(stackLine(host)?.textContent).toContain("PR 2 of 3");
    // The linked PR row stays beside it.
    expect(host.querySelectorAll("[data-testid=workspace-pr]")).toHaveLength(1);
  });

  it("shows no stack line for a PR that isn't stacked", async () => {
    replyStack(makeStack([layer(12, "topic", { isCurrent: true })]));
    const host = await mountStatus();

    // The read is cached once its reply lands, and the render follows it.
    await waitFor(() => resourceCacheSize() > 0, "the stack read to land");
    await waitFor(() => host.textContent?.includes("No PR yet") ?? false, "the settled render");
    expect(stackLine(host)).toBeNull();
    expect(host.textContent).toContain("No PR yet");
  });

  it("doesn't read a stack for an Azure DevOps repo", async () => {
    const host = await mountStatus([], {
      repo: { ...repo.repo, cloneUrl: "https://dev.azure.com/acme/proj/_git/widget" },
    });

    await waitFor(() => sent.some((r) => r.path.endsWith("/sync")), "the sync poll");
    expect(sent.some((r) => r.path.endsWith("/stack"))).toBe(false);
    expect(host.textContent).toContain("No PR yet");
  });
});

describe("DetectPrsButton", () => {
  async function mountDetect() {
    const mounted = await mountForInteraction(
      createElement(DetectPrsButton, { workspaceId: "ws-1", onDetected: () => changed++ }),
    );
    unmount = mounted.unmount;
    return mounted.host;
  }

  it("says how many PRs it found", async () => {
    replies = {
      "/prs/detect": {
        status: 200,
        body: {
          repos: [
            {
              workspaceRepoId: "wr-1",
              prs: [
                { number: 5, url: "u5", branch: "topic" },
                { number: 9, url: "u9", branch: "stack-2" },
              ],
            },
            { workspaceRepoId: "wr-2", prs: [] },
          ],
        },
      },
    };
    const host = await mountDetect();

    button(host, "Detect PRs again")?.click();

    await waitFor(() => host.querySelector("[role=status]") !== null, "the result");
    expect(host.querySelector("[role=status]")?.textContent).toBe("Found 2 PRs");
    expect(sent).toEqual([{ path: "/api/workspaces/ws-1/prs/detect", method: "POST", body: null }]);
    expect(changed).toBe(1);
  });

  it("says when no token can read the repos", async () => {
    replies = { "/prs/detect": { status: 200, body: { repos: [] } } };
    const host = await mountDetect();

    button(host, "Detect PRs again")?.click();

    await waitFor(() => host.querySelector("[role=status]") !== null, "the result");
    expect(host.querySelector("[role=status]")?.textContent).toContain(
      "No GitHub or Azure DevOps token",
    );
  });
});

describe("WorkspacePrStatus sync buttons", () => {
  const inSync = { ahead: 0, behind: 0, baseBehind: 0, hasRemote: true, fetchError: null };
  const result = (message: string, over: Record<string, unknown> = {}) => ({
    status: 200,
    body: { message, conflicts: [], conflictCount: 0, sync: inSync, ...over },
  });

  it("offers only the actions that have work, naming the base", async () => {
    replies = { "/sync": { status: 200, body: { ...inSync, baseBehind: 3 } } };
    const host = await mountStatus();

    await waitFor(() => button(host, "Merge main") !== undefined, "the merge button");
    expect(button(host, "Pull")).toBeUndefined();
    expect(button(host, "Push")).toBeUndefined();
  });

  it("pulls, says what it did and takes the counts it answers with", async () => {
    replies = {
      "/sync": { status: 200, body: { ...inSync, behind: 2 } },
      "/pull": result("Pulled 2 commits from origin/topic"),
    };
    const host = await mountStatus();
    await waitFor(() => button(host, "Pull") !== undefined, "the pull button");

    button(host, "Pull")?.click();

    await waitFor(() => host.querySelector("[role=status]") !== null, "the result");
    expect(host.querySelector("[role=status]")?.textContent).toBe(
      "Pulled 2 commits from origin/topic",
    );
    expect(sent.filter((r) => r.method === "POST")).toEqual([
      { path: "/api/workspaces/ws-1/repos/wr-1/pull", method: "POST", body: null },
    ]);
    expect(button(host, "Pull")).toBeUndefined();
    expect(host.textContent).not.toContain("to pull");
  });

  it("shows a merge's conflicts as a warning", async () => {
    replies = {
      "/sync": { status: 200, body: { ...inSync, baseBehind: 1 } },
      "/merge-base": result("Merging origin/main left conflicts in 1 file", {
        conflicts: ["src/app.ts"],
        conflictCount: 1,
      }),
    };
    const host = await mountStatus();
    await waitFor(() => button(host, "Merge main") !== undefined, "the merge button");

    button(host, "Merge main")?.click();

    await waitFor(() => host.querySelector("[role=status]") !== null, "the result");
    const note = host.querySelector("[role=status]");
    expect(note?.textContent).toContain("left conflicts");
    expect(note?.className).toContain("text-amber-300");
  });

  it("shows why a push was refused and keeps the button", async () => {
    replies = {
      "/sync": { status: 200, body: { ...inSync, ahead: 1 } },
      "/push": { status: 400, body: { error: "! [rejected] topic -> topic (fetch first)" } },
    };
    const host = await mountStatus();
    await waitFor(() => button(host, "Push") !== undefined, "the push button");

    button(host, "Push")?.click();

    await waitFor(() => host.querySelector("[role=alert]") !== null, "the refusal");
    expect(host.querySelector("[role=alert]")?.textContent).toBe(
      "push failed: ! [rejected] topic -> topic (fetch first)",
    );
    expect(button(host, "Push")?.disabled).toBe(false);
  });
});
