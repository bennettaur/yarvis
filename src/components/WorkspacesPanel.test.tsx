import { afterAll, afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import { clearResourceCache } from "../lib/resourceCache";
import type { WorkspaceSummary } from "../lib/workspaces";
import { nativeInvoke } from "../test/nativeInvoke";
import { mountForInteraction, renderToHtml, typeInto, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

const EXISTING = {
  id: "ws-old",
  name: "Rename the API",
  slug: "rename-the-api",
  status: "active",
  rootPath: "/tmp/ws-old",
  summary: null,
  mergedPrUrl: null,
  error: null,
  createdAt: "2026-06-01T09:00:00.000Z",
  updatedAt: "2026-06-01T09:00:00.000Z",
  archivedAt: null,
  codeInContainer: false,
  repoNames: ["web"],
  mainPrNumber: 12,
  prs: [
    {
      repoName: "web",
      prNumber: 12,
      prState: "open",
      isDraft: false,
      mergeable: "clean",
      checkRollup: "failure",
      reviewDecision: "review_required",
    },
  ],
};

// An active workspace nobody has opened, and no agent has worked in, for ten days.
const IDLE = {
  ...EXISTING,
  id: "ws-idle",
  name: "Forgotten spike",
  slug: "forgotten-spike",
  prs: [],
  lastActiveAt: new Date(Date.now() - 10 * 24 * 60 * 60 * 1000).toISOString(),
};

// A workspace created after the panel last fetched its list: reachable by id but
// absent from `/api/workspaces` until the next refresh.
const JUST_CREATED = {
  ...EXISTING,
  id: "ws-new",
  name: "Fix the focus bug",
  slug: "fix-the-focus-bug",
  rootPath: "/tmp/ws-new",
  repos: [],
  tasks: [],
  issues: [],
};

const LIVE_SESSION = {
  workspaceId: JUST_CREATED.id,
  workspaceName: JUST_CREATED.name,
  sessionKey: `ws-claude:${JUST_CREATED.id}`,
  claudeSessionId: "s1",
  blocked: false,
  work: "testing",
  lastAction: "Bash cargo",
  model: null,
  contextTokens: null,
  contextWindow: null,
  subagents: [],
};

const WEB_REPO = {
  id: "wr-web",
  workspaceId: "ws-archiving",
  repoId: "repo-web",
  status: "ready",
  branch: "feature",
  existingBranch: false,
  baseBranch: "main",
  worktreePath: "/tmp/ws-archiving/web",
  setupLog: null,
  setupExitCode: null,
  error: null,
  createdAt: "2026-06-01T09:00:00.000Z",
  repo: {
    id: "repo-web",
    name: "web",
    owner: "octo",
    repo: "web",
    cloneUrl: "https://github.com/octo/web.git",
    defaultBranch: "main",
    primaryClonePath: "/tmp/web",
    setupScript: null,
    runScript: null,
    pullIssues: false,
    createdAt: "2026-06-01T09:00:00.000Z",
    updatedAt: "2026-06-01T09:00:00.000Z",
  },
  pr: null,
};

// An archive whose teardown is still deleting the worktrees.
const ARCHIVING = {
  ...JUST_CREATED,
  id: "ws-archiving",
  name: "Archive in flight",
  status: "archiving",
  error: null,
  repos: [WEB_REPO],
};

// An archive that stopped on a worktree with uncommitted work.
const ARCHIVE_STOPPED = {
  ...ARCHIVING,
  id: "ws-archive-stopped",
  name: "Archive stopped",
  error: "one or more worktrees could not be removed",
};

/** The repos the server has registered; empty for most tests. */
let registeredRepos: unknown[] = [];

// A factory build whose code lives in its container: repo rows, no checkout here.
const IN_CONTAINER = {
  ...ARCHIVING,
  id: "ws-container",
  name: "Container build",
  slug: "container-build",
  status: "active",
  codeInContainer: true,
  repos: [
    {
      ...WEB_REPO,
      workspaceId: "ws-container",
      prs: [],
      repo: { ...WEB_REPO.repo, runScript: "bun dev" },
    },
  ],
};

// A workspace whose one repo holds a markdown file.
const WITH_PLAN = {
  ...JUST_CREATED,
  id: "ws-plan",
  name: "Write the plan",
  slug: "write-the-plan",
  repos: [{ ...WEB_REPO, workspaceId: "ws-plan", worktreePath: "/tmp/ws-plan/web", prs: [] }],
};

/** List rows beyond the usual ones; empty for most tests. */
let extraRows: unknown[] = [];

/** Every path the panel asked the server for, in order. */
let requested: string[] = [];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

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
  sidecarFetch: async (url: string, init?: RequestInit) => {
    const path = url.split("?")[0]!;
    if (init?.method && init.method !== "GET") {
      writes.push({ path: url, method: init.method });
      if (path === "/api/workspaces") {
        lastCreationBody = JSON.parse(init.body as string) as Record<string, unknown>;
        return json(JUST_CREATED);
      }
      return stopFails ? json({ error: "database unavailable" }, 500) : json({ ok: true });
    }
    requested.push(url);
    if (path === "/api/repos") return json(registeredRepos);
    // Never answers, as with a slow fetch from the remote.
    if (path.endsWith("/branches")) return new Promise<Response>(() => {});
    // The panel flags its reads for the PR poller (`?badges=1`, `?viewing=1`),
    // which doesn't change what they return.
    if (path === "/api/workspaces")
      return json([
        { ...EXISTING, lastActiveAt: new Date().toISOString() },
        IDLE,
        { ...EXISTING, ...IN_CONTAINER, repoNames: ["web"], prs: [], lastActiveAt: null },
        ...extraRows,
      ]);
    if (path === "/api/workspaces/agent-activity")
      return json({ [EXISTING.id]: "working", [JUST_CREATED.id]: "blocked" });
    if (url === `/api/workspaces/live-sessions?workspaceId=${JUST_CREATED.id}`)
      return json([LIVE_SESSION]);
    if (path === `/api/workspaces/${JUST_CREATED.id}/teammates`)
      return json({ teammates: [], tmuxMissing: false });
    if (path === `/api/workspaces/${JUST_CREATED.id}`) return json(JUST_CREATED);
    if (path === `/api/workspaces/${ARCHIVING.id}`) return json(ARCHIVING);
    if (path === `/api/workspaces/${IN_CONTAINER.id}`) return json(IN_CONTAINER);
    if (path === `/api/workspaces/${ARCHIVE_STOPPED.id}`) return json(ARCHIVE_STOPPED);
    if (path === `/api/workspaces/${WITH_PLAN.id}`) return json(WITH_PLAN);
    if (path === `/api/workspaces/${WITH_PLAN.id}/repos/${WEB_REPO.id}/files`)
      return json(["plan.md"]);
    if (path === `/api/workspaces/${WITH_PLAN.id}/repos/${WEB_REPO.id}/file`)
      return json({
        path: "plan.md",
        content: "# Plan\n",
        unreadable: null,
        hash: "a".repeat(64),
        size: 7,
      });
    if (path.startsWith("/api/workspaces/ws-missing")) return json({ error: "not found" }, 404);
    return json([]);
  },
  // The attention store subscribes to an SSE stream; an empty one keeps it quiet.
  streamSSE: async function* () {},
});

/** Server calls other than reads, which is what a user action sends. */
let writes: { path: string; method: string }[] = [];
/** Makes the server refuse the agent-tab stop, as when its database write fails. */
let stopFails = false;
/** The body of the last workspace-creation POST, which is what a create sends. */
let lastCreationBody: Record<string, unknown> | null = null;
/** Whether the core reports an agent session alive in the new workspace. */
let agentLive = true;

/** Harnesses the core reports beyond the built-in one; empty for most tests. */
let extraHarnesses: { id: string; name: string; kind: string; command: string }[] = [];
/** The harness the core says the live agent session runs, or null. */
let liveHarness: { id: string; name: string } | null = null;
/** Every `pty_start_claude` the panel sent. */
let started: unknown[] = [];

// The agent tab shows only while the core reports its session alive.
mock.module("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: { id?: string }) => {
    if (command === "pty_exists") return agentLive && args?.id === `ws-claude:${JUST_CREATED.id}`;
    if (command === "pty_session_harness") return liveHarness;
    if (command === "pty_start_claude") {
      started.push(args);
      return null;
    }
    if (command === "get_agent_config") {
      const config = (await nativeInvoke(command)) as { harnesses: unknown[] };
      return { ...config, harnesses: [...config.harnesses, ...extraHarnesses] };
    }
    return nativeInvoke(command);
  },
}));

// Imported after the mock so the panel binds to it.
const {
  default: WorkspacesPanel,
  groupWorkspaces,
  groupWorkspacesByRun,
} = await import("./WorkspacesPanel");

const EMPTY_STATE = "Select a workspace or create a new one";

describe("WorkspacesPanel", () => {
  // The panel persists its selection, so each test starts from a clean slate.
  beforeEach(() => {
    localStorage.clear();
    requested = [];
  });

  it("tells the PR poller which list and workspace are on screen", async () => {
    const realHasFocus = document.hasFocus.bind(document);
    document.hasFocus = () => true;
    clearResourceCache();
    try {
      await renderToHtml(<WorkspacesPanel requested={{ id: JUST_CREATED.id }} />);
    } finally {
      document.hasFocus = realHasFocus;
    }

    expect(requested).toContain("/api/workspaces?badges=1");
    expect(requested).toContain(`/api/workspaces/${JUST_CREATED.id}?viewing=1`);
  });

  it("keeps a just-created workspace selected even though the list predates it", async () => {
    const html = await renderToHtml(<WorkspacesPanel requested={{ id: JUST_CREATED.id }} />);

    expect(html).not.toContain(EMPTY_STATE);
    // The detail view for the new workspace is on screen, not just its list row.
    expect(html).toContain(JUST_CREATED.name);
  });

  it("shows what the workspace's sessions are doing in its header", async () => {
    const { host, unmount } = await mountForInteraction(
      <WorkspacesPanel requested={{ id: JUST_CREATED.id }} />,
    );
    try {
      await waitFor(() => !!host.textContent?.includes("testing"), "the session's work");
    } finally {
      unmount();
    }
  });

  it("flags the PR state on the list row, beside the workspace status", async () => {
    const html = await renderToHtml(<WorkspacesPanel />);

    expect(html).toContain("web #12 checks failing");
  });

  it("shows agent activity on the list rows and in the open workspace's header", async () => {
    const { host, unmount } = await mountForInteraction(
      <WorkspacesPanel requested={{ id: JUST_CREATED.id }} />,
    );
    try {
      await waitFor(
        () => host.querySelector('main [aria-label="Agent is waiting on you"]') !== null,
        "the open workspace's activity in its header",
      );
      const row = [...host.querySelectorAll("aside li button")].find((b) =>
        b.textContent?.includes(EXISTING.name),
      );
      expect(row).toBeDefined();
      expect(row?.querySelector('[aria-label="Agent is working"]')).toBeInstanceOf(Element);
      // The idle workspace's row has none.
      const idleRow = [...host.querySelectorAll("aside li button")].find((b) =>
        b.textContent?.includes(IDLE.name),
      );
      expect(idleRow).toBeDefined();
      expect(idleRow?.querySelector('[role="img"]')).toBeNull();
    } finally {
      unmount();
    }
  });

  it("shows the main PR's number after the workspace's name on the list row", async () => {
    const html = await renderToHtml(<WorkspacesPanel />);

    expect(html).toContain(">#12</span>");
  });

  it("marks a workspace idle for a week or more, and dims its name", async () => {
    const html = await renderToHtml(<WorkspacesPanel />);

    expect(html).toContain("idle 10d");
    expect(html).toMatch(/class="truncate opacity-60">Forgotten spike</);
    // The recently used one is neither.
    expect(html).toContain("Rename the API");
    expect(html).not.toMatch(/opacity-60">Rename the API</);
    expect(html.match(/>idle [^<]*</g)).toEqual([">idle 10d<"]);
  });

  it("hides the right column while an archive is deleting the worktrees", async () => {
    const html = await renderToHtml(<WorkspacesPanel requested={{ id: ARCHIVING.id }} />);

    expect(html).toContain("Removing worktrees…");
    expect(html).not.toContain("All files");
  });

  it("keeps the right column for an archive stopped on a dirty worktree", async () => {
    const html = await renderToHtml(<WorkspacesPanel requested={{ id: ARCHIVE_STOPPED.id }} />);

    expect(html).not.toContain("Removing worktrees…");
    expect(html).toContain("All files");
  });

  it("badges an in-container workspace and hides its repo code controls", async () => {
    const list = await renderToHtml(<WorkspacesPanel />);
    expect(list.match(/In container/g)).toHaveLength(1);

    const html = await renderToHtml(<WorkspacesPanel requested={{ id: IN_CONTAINER.id }} />);
    expect(html).toContain("In container");
    expect(html).toContain("There is no checkout on this Mac.");
    expect(html).toContain("The code lives in this build");
    expect(html).not.toContain("All files");
    expect(html).not.toMatch(/>Run</);
    expect(html).not.toContain(">Teammates<");
    const normal = await renderToHtml(<WorkspacesPanel requested={{ id: JUST_CREATED.id }} />);
    expect(normal).toContain(">Teammates<");
  });

  it("shows no badge and keeps the repo code controls for a normal workspace", async () => {
    const html = await renderToHtml(<WorkspacesPanel requested={{ id: ARCHIVE_STOPPED.id }} />);

    // The list still holds the container row's badge, so look for the page's note.
    expect(html).not.toContain("The code lives in this build");
    expect(html).toContain("All files");
  });

  it("drops the selection when the workspace really is gone", async () => {
    const html = await renderToHtml(<WorkspacesPanel requested={{ id: "ws-missing" }} />);

    expect(html).toContain(EMPTY_STATE);
  });
});

describe("WorkspacesPanel agent tab", () => {
  let unmount: (() => void) | null = null;
  const globalWithObserver = globalThis as { IntersectionObserver?: unknown };
  const hadObserver = "IntersectionObserver" in globalWithObserver;

  beforeEach(() => {
    localStorage.clear();
    writes = [];
    // xterm builds one when the agent tab's terminal opens, and happy-dom has none.
    globalWithObserver.IntersectionObserver ??= class {
      observe() {}
      unobserve() {}
      disconnect() {}
      takeRecords() {
        return [];
      }
    };
  });

  afterEach(() => {
    unmount?.();
    unmount = null;
    if (!hadObserver) delete globalWithObserver.IntersectionObserver;
  });

  async function closeAgentTab(): Promise<HTMLElement> {
    const mounted = await mountForInteraction(
      <WorkspacesPanel requested={{ id: JUST_CREATED.id }} />,
      200,
    );
    unmount = mounted.unmount;
    mounted.host.querySelector<HTMLButtonElement>('[aria-label="End Claude"]')?.click();
    await new Promise((resolve) => setTimeout(resolve, 50));
    return mounted.host;
  }

  it("ends the agent's registration in the server when the user closes its tab", async () => {
    await closeAgentTab();

    // Without this the server resumes the closed session on the next start.
    expect(writes).toContainEqual({
      path: `/api/workspaces/${JUST_CREATED.id}/agent/stop`,
      method: "POST",
    });
  });

  it("opens the teammates tab from the header, and goes back to it when asked again", async () => {
    const mounted = await mountForInteraction(
      <WorkspacesPanel requested={{ id: JUST_CREATED.id }} />,
    );
    unmount = mounted.unmount;
    const { host } = mounted;
    const shown = () => !!host.textContent?.includes("No agent team found");
    const tab = (title: string) =>
      host.querySelector<HTMLButtonElement>(`[data-tab-strip] button[title^="${title}"]`);
    const open = () =>
      [...host.querySelectorAll("button")]
        .find((b) => b.textContent === "Teammates" && !b.closest("[data-tab-strip]"))
        ?.click();
    await waitFor(() => tab("Claude") !== null, "the agent tab");
    open();
    await waitFor(shown, "the teammates tab");
    tab("Claude")?.click();
    await waitFor(() => !shown(), "the agent tab in front");
    open();
    await waitFor(shown, "the teammates tab again");
    const tabs = [...host.querySelectorAll("[data-tab-strip] button")];
    expect(tabs.filter((b) => b.textContent === "Teammates")).toHaveLength(1);
  });

  it("opens a pasted markdown path rendered, and forgets that once its tab is closed", async () => {
    const mounted = await mountForInteraction(<WorkspacesPanel requested={{ id: WITH_PLAN.id }} />);
    unmount = mounted.unmount;
    const { host } = mounted;
    const rendered = () => [...host.querySelectorAll("h1")].some((h) => h.textContent === "Plan");
    const pathField = () =>
      host.querySelector<HTMLInputElement>('input[aria-label="Open a file by path"]');
    const closeButton = () => host.querySelector<HTMLButtonElement>('[aria-label="Close plan.md"]');
    const treeRow = () => host.querySelector<HTMLButtonElement>('[title="Edit plan.md"]');

    const allFiles = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === "All files");
    await waitFor(() => allFiles() !== undefined, "the side panel");
    allFiles()?.click();
    await waitFor(() => treeRow() !== null, "the file list");

    const field = pathField();
    if (!field) throw new Error("no path field");
    typeInto(field, "/tmp/ws-plan/web/plan.md");
    field.form?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await waitFor(rendered, "the preview");

    closeButton()?.click();
    await waitFor(() => closeButton() === null, "the tab to close");

    treeRow()?.click();
    await waitFor(() => host.querySelector(".cm-content") !== null, "the source");
    expect(rendered()).toBe(false);
  });

  it("titles the agent tab after the harness the live session runs", async () => {
    liveHarness = { id: "pi", name: "Pi" };
    try {
      const mounted = await mountForInteraction(
        <WorkspacesPanel requested={{ id: JUST_CREATED.id }} />,
        200,
      );
      unmount = mounted.unmount;
      await waitFor(() => mounted.host.querySelector('[aria-label="End Pi"]') !== null);
    } finally {
      liveHarness = null;
    }
  });

  it("starts the harness picked in the header, offering a picker only when there is a choice", async () => {
    const builtinOnly = await closeAgentTab();
    // Wait for the start button first, or "no picker" holds before the panel renders.
    await waitFor(() => builtinOnly.textContent?.includes("Start Claude session") ?? false);
    expect(builtinOnly.querySelector('select[aria-label="Agent harness"]')).toBeNull();
    unmount?.();
    unmount = null;

    extraHarnesses = [{ id: "pi", name: "Pi", kind: "pi", command: "pi" }];
    started = [];
    try {
      const host = await closeAgentTab();
      const picker = await (async () => {
        await waitFor(() => host.querySelector('select[aria-label="Agent harness"]') !== null);
        return host.querySelector<HTMLSelectElement>('select[aria-label="Agent harness"]')!;
      })();
      pickOption(picker, "pi");
      await waitFor(() => host.textContent?.includes("Start Pi session") ?? false);
      Array.from(host.querySelectorAll("button"))
        .find((b) => b.textContent === "Start Pi session")
        ?.click();
      await waitFor(() => started.length > 0);
      expect(started[0]).toMatchObject({ workspaceId: JUST_CREATED.id, harness: "pi" });
    } finally {
      extraHarnesses = [];
    }
  });

  it("says so when the server couldn't record the close", async () => {
    stopFails = true;
    try {
      const host = await closeAgentTab();
      expect(host.textContent).toContain("may come back after a restart");
    } finally {
      stopFails = false;
    }
  });

  /** Opens the New Workspace form from the sidebar's New button. */
  async function openNewWorkspaceForm(): Promise<HTMLElement> {
    const mounted = await mountForInteraction(<WorkspacesPanel />, 200);
    unmount = mounted.unmount;
    const findNew = () =>
      Array.from(mounted.host.querySelectorAll("button")).find((b) => b.textContent === "New");
    await waitFor(() => findNew() !== undefined);
    findNew()!.click();
    await waitFor(() => mounted.host.textContent?.includes("New workspace") ?? false);
    return mounted.host;
  }

  const pickOption = (select: HTMLSelectElement, value: string) => {
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set;
    setter?.call(select, value);
    select.dispatchEvent(new Event("change", { bubbles: true }));
  };

  it("sends a typed branch while the branch list is still loading", async () => {
    registeredRepos = [WEB_REPO.repo];
    clearResourceCache();
    lastCreationBody = null;
    try {
      const host = await openNewWorkspaceForm();
      typeInto(
        host.querySelector<HTMLInputElement>('input[placeholder="rename the API"]')!,
        "Fix the focus bug",
      );
      await waitFor(() => host.querySelector('input[type="checkbox"]') !== null);
      host.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click();
      await waitFor(() => host.querySelector('[role="combobox"]') !== null);
      typeInto(host.querySelector<HTMLInputElement>('[role="combobox"]')!, "  feature/pasted  ");
      Array.from(host.querySelectorAll("button"))
        .find((b) => b.textContent === "Create")
        ?.click();
      await waitFor(() => lastCreationBody !== null);
      expect(lastCreationBody).toMatchObject({
        existingBranches: { "repo-web": "feature/pasted" },
      });
    } finally {
      registeredRepos = [];
      clearResourceCache();
    }
  });

  it("offers the agent picker in the new-workspace form only when there is a choice", async () => {
    const builtinOnly = await openNewWorkspaceForm();
    expect(builtinOnly.querySelector('select[aria-label="Agent"]')).toBeNull();
    unmount?.();
    unmount = null;

    extraHarnesses = [{ id: "pi", name: "Pi", kind: "pi", command: "pi" }];
    try {
      const host = await openNewWorkspaceForm();
      const picker = await (async () => {
        await waitFor(() => host.querySelector('select[aria-label="Agent"]') !== null);
        return host.querySelector<HTMLSelectElement>('select[aria-label="Agent"]')!;
      })();
      expect(picker.querySelectorAll("option")).toHaveLength(2);
      // The user's default is what's selected until they pick another.
      expect(picker.value).toBe("claude");
    } finally {
      extraHarnesses = [];
    }
  });

  it("creates the workspace on the agent the form picked, and starts its session on it", async () => {
    extraHarnesses = [{ id: "pi", name: "Pi", kind: "pi", command: "pi" }];
    // No live session, so opening the created workspace auto-starts one.
    agentLive = false;
    started = [];
    lastCreationBody = null;
    try {
      const host = await openNewWorkspaceForm();
      const name = host.querySelector<HTMLInputElement>('input[placeholder="rename the API"]')!;
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
      setter?.call(name, "Fix the focus bug");
      name.dispatchEvent(new Event("input", { bubbles: true }));
      const picker = await (async () => {
        await waitFor(() => host.querySelector('select[aria-label="Agent"]') !== null);
        return host.querySelector<HTMLSelectElement>('select[aria-label="Agent"]')!;
      })();
      pickOption(picker, "pi");
      Array.from(host.querySelectorAll("button"))
        .find((b) => b.textContent === "Create")
        ?.click();
      await waitFor(() => started.length > 0);
      expect(lastCreationBody).toMatchObject({ name: "Fix the focus bug", harness: "pi" });
      expect(started[0]).toMatchObject({ workspaceId: JUST_CREATED.id, harness: "pi" });
    } finally {
      extraHarnesses = [];
      agentLive = true;
    }
  });

  it("sends no harness when the form's picker is left on the default", async () => {
    extraHarnesses = [{ id: "pi", name: "Pi", kind: "pi", command: "pi" }];
    lastCreationBody = null;
    try {
      const host = await openNewWorkspaceForm();
      const name = host.querySelector<HTMLInputElement>('input[placeholder="rename the API"]')!;
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
      setter?.call(name, "Fix the focus bug");
      name.dispatchEvent(new Event("input", { bubbles: true }));
      // The picker shows the default selected, but nothing was picked.
      await waitFor(() => host.querySelector('select[aria-label="Agent"]') !== null);
      Array.from(host.querySelectorAll("button"))
        .find((b) => b.textContent === "Create")
        ?.click();
      await waitFor(() => lastCreationBody !== null);
      // No harness rides the create, so the workspace opens on the user's
      // default rather than pinning one into the row.
      const body = lastCreationBody!;
      expect("harness" in body).toBe(false);
    } finally {
      extraHarnesses = [];
    }
  });
});

describe("WorkspacesPanel grouping by factory run", () => {
  let unmount: (() => void) | null = null;
  const run = { id: "run-1", title: "Fix <b>login</b>", sourceNumber: 42 };
  const row = (id: string, name: string) => ({
    ...EXISTING,
    id,
    name,
    prs: [],
    lastActiveAt: null,
    factoryRun: run,
  });

  beforeEach(() => {
    localStorage.clear();
    clearResourceCache();
    extraRows = [row("ws-plan", "Plan: Fix login"), row("ws-build", "Fix login")];
  });

  afterEach(() => {
    unmount?.();
    unmount = null;
    extraRows = [];
    clearResourceCache();
  });

  const groupByPicker = (host: HTMLElement) =>
    host.querySelector<HTMLSelectElement>("aside label select");
  const runHeading = (host: HTMLElement) =>
    [...host.querySelectorAll<HTMLButtonElement>("aside button")].find(
      (b) => b.textContent === "Fix <b>login</b>#42",
    );

  it("groups by repo until the user picks factory run, then remembers it", async () => {
    const opened: string[] = [];
    const panel = <WorkspacesPanel onOpenFactoryRun={(id) => opened.push(id)} />;
    const first = await mountForInteraction(panel);
    unmount = first.unmount;
    await waitFor(() => groupByPicker(first.host) !== null, "the Group by picker");
    const picker = groupByPicker(first.host)!;
    expect(picker.value).toBe("repo");
    expect(runHeading(first.host)).toBeUndefined();

    picker.value = "run";
    picker.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => runHeading(first.host) !== undefined, "the run's heading");
    const names = [...runHeading(first.host)!.parentElement!.querySelectorAll("li button")].map(
      (b) => b.getAttribute("title"),
    );
    expect(names).toEqual(["Plan: Fix login", "Fix login"]);
    runHeading(first.host)!.click();
    expect(opened).toEqual(["run-1"]);

    first.unmount();
    const second = await mountForInteraction(panel);
    unmount = second.unmount;
    await waitFor(() => runHeading(second.host) !== undefined, "the remembered grouping");
  });

  it("offers no picker when no listed workspace belongs to a run", async () => {
    extraRows = [];
    const { host, unmount: stop } = await mountForInteraction(<WorkspacesPanel />);
    unmount = stop;
    await waitFor(() => !!host.textContent?.includes(EXISTING.name), "the list");
    expect(groupByPicker(host)).toBeNull();
  });
});

describe("groupWorkspacesByRun", () => {
  const summary = (id: string, repoNames: string[], factoryRun?: WorkspaceSummary["factoryRun"]) =>
    ({ ...EXISTING, id, repoNames, prs: [], lastActiveAt: null, factoryRun }) as WorkspaceSummary;

  it("lists runs newest first, then the other workspaces grouped by repo", () => {
    const older = { id: "r1", title: "Same title", sourceNumber: 7 };
    const newer = { id: "r2", title: "Same title", sourceNumber: null };
    const groups = groupWorkspacesByRun([
      summary("plan-1", ["api", "web"], older),
      summary("mine", ["web"]),
      summary("plan-2", ["web"], newer),
      summary("build-1", ["api"], older),
      summary("scratch", [], null),
    ]);

    expect(groups.map((g) => [g.label, g.items.map((w) => w.id)])).toEqual([
      ["Same title", ["plan-2"]],
      ["Same title #7", ["plan-1", "build-1"]],
      ["Scratch", ["scratch"]],
      ["web", ["mine"]],
    ]);
  });

  it("keeps a run's place when its first workspace is archived and hidden", () => {
    const older = { id: "r1", title: "Older", sourceNumber: 1 };
    const newer = { id: "r2", title: "Newer", sourceNumber: 2 };
    const all = [
      summary("plan-1", ["web"], older),
      summary("plan-2", ["web"], newer),
      summary("build-2", ["web"], newer),
      summary("build-1", ["web"], older),
    ];
    const visible = all.filter((w) => !w.id.startsWith("plan"));

    expect(groupWorkspacesByRun(visible, all).map((g) => g.label)).toEqual([
      "Newer #2",
      "Older #1",
    ]);
  });
});

describe("groupWorkspaces", () => {
  const summary = (id: string, repoNames: string[]) =>
    ({ ...EXISTING, id, repoNames, prs: [], lastActiveAt: null }) as WorkspaceSummary;

  it("puts multi-repo workspaces holding the same repos in one group", () => {
    const groups = groupWorkspaces([
      summary("ws-a", ["femr", "llm-service"]),
      summary("ws-b", ["llm-service", "femr"]),
    ]);

    expect(groups).toHaveLength(1);
    expect(groups[0]?.label).toBe("femr + llm-service");
    expect(new Set(groups[0]?.items.map((w) => w.id))).toEqual(new Set(["ws-a", "ws-b"]));
  });

  it("keeps multi-repo workspaces holding different repos in separate groups", () => {
    const groups = groupWorkspaces([
      summary("ws-a", ["femr", "llm-service"]),
      summary("ws-c", ["femr", "web"]),
    ]);

    expect(groups.map((g) => g.label)).toEqual(["femr + llm-service", "femr + web"]);
  });

  it("orders single-repo groups before multi-repo groups, each by label", () => {
    const items = [
      summary("ws-zebra", ["zebra", "alpha"]),
      summary("ws-beta", ["beta", "alpha"]),
      summary("ws-single", ["web"]),
      summary("ws-scratch", []),
    ];

    const labels = (list: WorkspaceSummary[]) => groupWorkspaces(list).map((g) => g.label);

    expect(labels(items)).toEqual(["Scratch", "web", "alpha + beta", "alpha + zebra"]);
    // Group order must not follow the list's arrival order, or it would shuffle
    // between the panel's periodic refetches.
    expect(labels([...items].reverse())).toEqual(labels(items));
  });
});

// `mock.module` lasts for the whole run, so hand later suites the shared stub back.
afterAll(() => {
  resetSidecarApi();
  mock.module("@tauri-apps/api/core", () => ({ invoke: nativeInvoke }));
});
