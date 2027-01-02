import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { resetEditorPreviews } from "../lib/editorPreviews";
import { prDetailKey } from "../lib/pr/cache";
import type { PrDetail, PrRef } from "../lib/pr/types";
import { invalidate, primeCache } from "../lib/resourceCache";
import type {
  ChangedFile,
  WorkspaceRepoDetail,
  WorkspaceRepoWorktrees,
  worktreePr,
} from "../lib/workspaces";
import { clipboardWrites, resetClipboardWrites } from "../test/clipboard";
import { mountForInteraction, textOf, typeInto, waitFor } from "../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../test/workspacesApi";

let files: string[] = [];
let filesError: string | null = null;
let changes: ChangedFile[] = [];
let worktrees: WorkspaceRepoWorktrees[] = [];
/** The worktree each changes read asked for; undefined is the primary one. */
let changesReadFrom: (string | undefined)[] = [];
/** The worktrees a live PR lookup was asked for, and what it answers. */
let prLookups: string[] = [];
let prLookup: () => ReturnType<typeof worktreePr> = async () => ({ branch: null, pr: null });

// Only the worktree readers are stubbed; the rest of the module stays real.
stubWorkspacesApi({
  workspaceRepoFiles: async () => {
    if (filesError) throw new Error(filesError);
    return files;
  },
  workspaceRepoChanges: async (_workspaceId: string, _repoId: string, worktree?: string) => {
    changesReadFrom.push(worktree);
    return changes;
  },
  workspaceRepoFile: async (_workspaceId: string, _repoId: string, path: string) => ({
    path,
    content: "# Plan\n",
    unreadable: null,
    hash: "a".repeat(64),
    size: 7,
  }),
  listWorkspaceWorktrees: async () => worktrees,
  worktreePr: async (_workspaceId: string, _repoId: string, worktree: string) => {
    prLookups.push(worktree);
    return prLookup();
  },
});
afterAll(resetWorkspacesApi);

const { default: WorkspaceSidePanel } = await import("./WorkspaceSidePanel");
const { default: WorkspaceFileEditor } = await import("./workspaces/WorkspaceFileEditor");
type OpenFile = import("./shell/terminalTabs/TerminalTabs").OpenFileDiff;

// A workspace id distinct from every other test file: `useReviewComments`
// caches comments in a module-level Map keyed by this id, and that cache is
// shared across the whole `bun test` process — a colliding id would leak
// another file's comment fixtures into this one depending on file order.
const REPO: WorkspaceRepoDetail = {
  id: "wr-1",
  workspaceId: "ws-side-panel-1",
  repoId: "repo-1",
  status: "ready",
  branch: "feature",
  existingBranch: false,
  baseBranch: "main",
  worktreePath: "/tmp/ws-1/web",
  setupLog: null,
  setupExitCode: null,
  error: null,
  createdAt: "2026-06-01T09:00:00.000Z",
  repo: {
    id: "repo-1",
    name: "web",
    owner: "octo",
    repo: "web",
    cloneUrl: "https://github.com/octo/web.git",
    defaultBranch: "main",
    primaryClonePath: "/tmp/web",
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
    createdAt: "2026-06-01T09:00:00.000Z",
    updatedAt: "2026-06-01T09:00:00.000Z",
  },
  pr: null,
  prs: [],
};

/** What the background poller caches for a repo whose branch has a PR. */
const POLLED_PR: NonNullable<WorkspaceRepoDetail["pr"]> = {
  prNumber: 12,
  prUrl: "https://github.com/octo/web/pull/12",
  prState: "open",
  isDraft: false,
  mergeable: "clean",
  checkRollup: "success",
  reviewDecision: "approved",
  checks: { total: 2, success: 2, failure: 0, pending: 0 },
  lastPolledAt: "2026-06-01T10:00:00.000Z",
  lastError: null,
};

const settle = () => new Promise((resolve) => setTimeout(resolve, 100));

let unmount: (() => void) | null = null;

beforeEach(() => {
  resetClipboardWrites();
  resetEditorPreviews();
  worktrees = [];
  changesReadFrom = [];
  prLookups = [];
  prLookup = async () => ({ branch: "stack/api", pr: null });
  files = ["src/components/a.tsx", "src/components/b.tsx", "README.md"];
  filesError = null;
  changes = [
    { path: "src/components/a.tsx", status: "modified", additions: 3, deletions: 1 },
    { path: "README.md", status: "added", additions: 9, deletions: 0 },
  ];
});

afterEach(() => {
  unmount?.();
  unmount = null;
});

const mount = async (
  onOpenFile: (file: OpenFile) => void = () => {},
  onEditFile: (file: OpenFile) => void = () => {},
  repo: WorkspaceRepoDetail = REPO,
) => {
  const mounted = await mountForInteraction(
    <WorkspaceSidePanel
      workspaceId="ws-side-panel-1"
      repos={[repo]}
      onOpenFile={onOpenFile}
      onEditFile={onEditFile}
    />,
  );
  unmount = mounted.unmount;
  return mounted.host;
};

const clickCopy = async (host: HTMLElement, label: string) => {
  const button = host.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`);
  if (!button) throw new Error(`no "${label}" button`);
  button.click();
  await settle();
};

const clickTab = async (host: HTMLElement, label: string) => {
  const tab = [...host.querySelectorAll("button")].find((b) => b.textContent === label);
  if (!tab) throw new Error(`no ${label} tab`);
  tab.click();
  await settle();
};

const pathField = (host: HTMLElement) => {
  const input = host.querySelector<HTMLInputElement>('input[aria-label="Open a file by path"]');
  if (!input) throw new Error("no path field");
  return input;
};

const pastePath = (host: HTMLElement, path: string) => {
  const input = pathField(host);
  typeInto(input, path);
  const submit = new Event("submit", { bubbles: true, cancelable: true });
  input.form?.dispatchEvent(submit);
  // An unhandled submit would reload the whole app.
  expect(submit.defaultPrevented).toBe(true);
};

const refusal = (host: HTMLElement) => host.querySelector('[role="alert"]');

/** Mounts the editor tab a request opens, and waits for the file to show rendered. */
const expectPreview = async (file: OpenFile | undefined) => {
  if (!file) throw new Error("nothing was opened");
  const editor = await mountForInteraction(
    <WorkspaceFileEditor
      workspaceId="ws-side-panel-1"
      repoId={file.repoId}
      path={file.path}
      worktree={file.worktree}
    />,
  );
  try {
    await waitFor(() => editor.host.querySelector("h1")?.textContent === "Plan", "the preview");
  } finally {
    editor.unmount();
  }
};

const folderNames = (host: HTMLElement) =>
  [...host.querySelectorAll("details > summary")].map((s) => s.textContent?.replace("▶", ""));

describe("WorkspaceSidePanel", () => {
  // "Changed" is the view the panel opens on.
  it("groups the changed files under folder rows", async () => {
    const host = await mount();
    expect(folderNames(host)).toEqual(["src/components"]);
    expect(
      host.querySelector('details ul [title="Open diff for src/components/a.tsx"]'),
    ).not.toBeNull();
    // Rows show the basename; the full path lives on the row's title.
    expect(host.innerHTML).not.toContain(">src/components/a.tsx<");
  });

  it("opens the diff for a changed file's full path, not its basename", async () => {
    const opened: string[] = [];
    const host = await mount((file) => opened.push(file.path));
    const row = host.querySelector<HTMLButtonElement>(
      '[title="Open diff for src/components/a.tsx"]',
    );
    row?.click();
    expect(opened).toEqual(["src/components/a.tsx"]);
  });

  it("groups every tracked file under folder rows too", async () => {
    const host = await mount();
    await clickTab(host, "All files");
    expect(folderNames(host)).toEqual(["src/components"]);
    expect(host.querySelector('details ul [title="Edit src/components/b.tsx"]')).not.toBeNull();
    expect(host.innerHTML).not.toContain(">src/components/b.tsx<");
  });

  it("opens a tracked file in the editor from the all-files view", async () => {
    const edited: string[] = [];
    const host = await mount(
      () => {},
      (file) => edited.push(file.path),
    );
    await clickTab(host, "All files");
    host.querySelector<HTMLButtonElement>('[title="Edit src/components/b.tsx"]')?.click();
    expect(edited).toEqual(["src/components/b.tsx"]);
  });

  it("opens a pasted path, and says so when it's outside the worktrees", async () => {
    const edited: OpenFile[] = [];
    const host = await mount(
      () => {},
      (file) => edited.push(file),
    );
    await clickTab(host, "All files");

    pastePath(host, "  ");
    await settle();
    expect(refusal(host)).toBeNull();

    pastePath(host, "/tmp/elsewhere/plan.md");
    await waitFor(() => refusal(host) !== null, "the refusal to show");
    expect(edited).toEqual([]);
    // Kept, so a typo can be fixed in place.
    expect(pathField(host).value).toBe("/tmp/elsewhere/plan.md");
    typeInto(pathField(host), "/tmp/elsewhere/plan");
    await waitFor(() => refusal(host) === null, "the refusal to clear on typing");

    pastePath(host, "/tmp/ws-1/web/docs/plan.md");
    await waitFor(() => edited.length === 1, "the file to open");
    expect(edited).toEqual([{ repoId: REPO.id, path: "docs/plan.md" }]);
    await waitFor(() => pathField(host).value === "", "the field to empty");
    await expectPreview(edited[0]);
  });

  it("opens a pasted path when the worktree lists no files", async () => {
    files = [];
    const edited: string[] = [];
    const host = await mount(
      () => {},
      (file) => edited.push(file.path),
    );
    await clickTab(host, "All files");
    await waitFor(() => host.textContent?.includes("No files.") === true, "the empty list");
    pastePath(host, "docs/plan.md");
    await waitFor(() => edited.length === 1, "the file to open");
    expect(edited).toEqual(["docs/plan.md"]);
  });

  it("opens a pasted path when the files can't be listed", async () => {
    filesError = "git ls-files failed";
    const edited: string[] = [];
    const host = await mount(
      () => {},
      (file) => edited.push(file.path),
    );
    await clickTab(host, "All files");
    await waitFor(() => host.textContent?.includes("git ls-files failed") === true, "the error");
    pastePath(host, "docs/plan.md");
    await waitFor(() => edited.length === 1, "the file to open");
    expect(edited).toEqual(["docs/plan.md"]);
  });

  it("opens the listed file when a folder in the repo shares the repo's name", async () => {
    files = ["web/plan.md"];
    const edited: string[] = [];
    const host = await mount(
      () => {},
      (file) => edited.push(file.path),
    );
    await clickTab(host, "All files");
    await waitFor(() => host.textContent?.includes("1 file") === true, "the list");
    pastePath(host, "web/plan.md");
    await waitFor(() => edited.length === 1, "the file to open");
    expect(edited).toEqual(["web/plan.md"]);
  });

  it("offers an editor beside a changed file's diff", async () => {
    const edited: string[] = [];
    const host = await mount(
      () => {},
      (file) => edited.push(file.path),
    );
    host.querySelector<HTMLButtonElement>('[title="Edit src/components/a.tsx"]')?.click();
    expect(edited).toEqual(["src/components/a.tsx"]);
  });

  it("keeps the empty states of both views", async () => {
    files = [];
    changes = [];
    const host = await mount();
    expect(host.textContent).toContain("No changes on this branch.");
    await clickTab(host, "All files");
    expect(host.textContent).toContain("No files.");
  });

  // Both lists show basenames only, so a path leaves the panel through a copy
  // button — and the whole list through the one in the header.
  it("copies each full path and the whole list in both views", async () => {
    const host = await mount();
    expect(host.querySelector('[aria-label="Copy path src/components/a.tsx"]')).not.toBeNull();
    expect(host.textContent).toContain("2 changed files");
    await clickCopy(host, "Copy every path in this list");
    expect(clipboardWrites()).toEqual(["src/components/a.tsx\nREADME.md"]);

    await clickTab(host, "All files");
    expect(host.querySelector('[aria-label="Copy path src/components/b.tsx"]')).not.toBeNull();
    expect(host.textContent).toContain("3 files");
    resetClipboardWrites();
    await clickCopy(host, "Copy every path in this list");
    expect(clipboardWrites()).toEqual(["src/components/a.tsx\nsrc/components/b.tsx\nREADME.md"]);
  });

  it("counts a single file in the singular", async () => {
    changes = [{ path: "README.md", status: "added", additions: 1, deletions: 0 }];
    const host = await mount();
    expect(host.textContent).toContain("1 changed file");
    expect(host.textContent).not.toContain("1 changed files");
  });

  // The checks view is what gets handed to someone in chat when CI goes red, so
  // the copy carries the rollup, the counts and the PR's link.
  it("copies the check summary and the PR link", async () => {
    const host = await mount(
      () => {},
      () => {},
      {
        ...REPO,
        pr: {
          ...POLLED_PR,
          checkRollup: "failure",
          checks: { total: 4, success: 3, failure: 1, pending: 0 },
        },
      },
    );
    await clickTab(host, "PR checks");
    await clickCopy(host, "Copy the check summary and the PR link");
    expect(clipboardWrites()).toEqual([
      "web #12 · ✗ checks failing · 3 passing · 1 failing\nhttps://github.com/octo/web/pull/12",
    ]);

    resetClipboardWrites();
    await clickCopy(host, "Copy the link to web #12");
    expect(clipboardWrites()).toEqual(["https://github.com/octo/web/pull/12"]);
  });

  it("tells a branch searched without a PR from one never searched", async () => {
    const searched = await mount(
      () => {},
      () => {},
      {
        ...REPO,
        prsPolledAt: "2026-06-01T10:00:00.000Z",
      },
    );
    await clickTab(searched, "PR checks");
    expect(searched.textContent).toContain("No PR for feature yet.");
    unmount?.();

    const never = await mount();
    await clickTab(never, "PR checks");
    expect(never.textContent).toContain("Not polled yet.");
  });

  it("lists the PR's failing checks with a button to fix them", async () => {
    const prRef: PrRef = { provider: "github", owner: "octo", repo: "web", number: 12 };
    primeCache(prDetailKey(prRef), {
      state: "OPEN",
      headRef: "feature",
      fromFork: false,
      checks: [{ name: "lint", status: "COMPLETED", conclusion: "FAILURE", url: null }],
    } as PrDetail);
    try {
      const host = await mount(
        () => {},
        () => {},
        { ...REPO, pr: { ...POLLED_PR, checkRollup: "failure" } },
      );
      await clickTab(host, "PR checks");
      expect(host.querySelector("[data-testid=failing-checks]")?.textContent).toContain("lint");
      expect(
        [...host.querySelectorAll("button")].some((b) => b.textContent === "Fix with Claude"),
      ).toBe(true);
    } finally {
      invalidate(prDetailKey(prRef));
    }
  });

  describe("with a second worktree in the workspace", () => {
    const STACKED = "/tmp/ws-1/web-api";

    beforeEach(() => {
      worktrees = [
        {
          workspaceRepoId: REPO.id,
          worktrees: [
            { path: REPO.worktreePath, branch: "feature", primary: true },
            { path: STACKED, branch: "stack/api", primary: false },
          ],
          error: null,
        },
      ];
    });

    const pick = async (host: HTMLElement, label: string) => {
      const select = host.querySelector<HTMLSelectElement>(
        'select[aria-label="Repo and worktree to show"]',
      );
      const option = [...(select?.options ?? [])].find((o) => o.textContent === label);
      if (!select || !option) throw new Error(`no "${label}" worktree option`);
      select.value = option.value;
      select.dispatchEvent(new Event("change", { bubbles: true }));
      await settle();
    };

    it("offers each worktree and says which branch is showing", async () => {
      const host = await mount();
      const labels = [...host.querySelectorAll("option")].map((o) => o.textContent);
      expect(labels).toEqual(["feature (workspace branch)", "stack/api"]);
      expect(textOf(host.innerHTML)).toContain("Viewing feature");
    });

    it("reads the picked worktree and opens its files there", async () => {
      const opened: OpenFile[] = [];
      const host = await mount((file) => opened.push(file));
      await pick(host, "stack/api");

      expect(textOf(host.innerHTML)).toContain("Viewing stack/api");
      expect(changesReadFrom[changesReadFrom.length - 1]).toBe(STACKED);
      host.querySelector<HTMLButtonElement>('[title="Open diff for README.md"]')?.click();
      expect(opened).toEqual([
        { repoId: REPO.id, path: "README.md", worktree: STACKED, worktreeLabel: "stack/api" },
      ]);
    });

    it("opens a pasted path in the worktree it names, not the one on screen", async () => {
      const edited: OpenFile[] = [];
      const host = await mount(
        () => {},
        (file) => edited.push(file),
      );
      await clickTab(host, "All files");
      pastePath(host, `${STACKED}/docs/plan.md`);
      await waitFor(() => edited.length === 1, "the file to open");
      expect(edited).toEqual([
        { repoId: REPO.id, path: "docs/plan.md", worktree: STACKED, worktreeLabel: "stack/api" },
      ]);
      await expectPreview(edited[0]);
    });

    // The poller only caches the workspace branch's PR, so another worktree's
    // checks are a live lookup — and a failed one must still offer a retry.
    it("looks the picked worktree's PR up live, and keeps Refresh after a failure", async () => {
      prLookup = async () => {
        throw new Error("load pull request failed (502)");
      };
      const host = await mount();
      await pick(host, "stack/api");
      await clickTab(host, "PR checks");

      expect(prLookups).toEqual([STACKED]);
      expect(host.textContent).toContain("load pull request failed (502)");
      expect([...host.querySelectorAll("button")].some((b) => b.textContent === "Refresh")).toBe(
        true,
      );
    });

    it("asks no provider about a worktree on a detached HEAD", async () => {
      worktrees = [
        {
          workspaceRepoId: REPO.id,
          worktrees: [
            { path: REPO.worktreePath, branch: "feature", primary: true },
            { path: STACKED, branch: null, primary: false },
          ],
          error: null,
        },
      ];
      const host = await mount();
      await pick(host, "detached HEAD");
      await clickTab(host, "PR checks");

      expect(host.textContent).toContain("detached HEAD");
      expect(prLookups).toEqual([]);
    });
  });

  it("shows no picker for a repo with only its own worktree", async () => {
    const host = await mount();
    expect(host.querySelector("select")).toBeNull();
    expect(textOf(host.innerHTML)).toContain("Viewing feature");
  });

  it("reaches the self-review comments through their own tab", async () => {
    const host = await mount();
    await clickTab(host, "Comments");
    expect(host.textContent).toContain("No comments yet.");
    // With none open, the tab carries no count beside its label.
    const tab = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Comments"),
    );
    expect(tab?.textContent).toBe("Comments");
  });
});
