import { afterAll, describe, expect, it, setSystemTime } from "bun:test";
import { createElement } from "react";
import { onNewWorkspace } from "../lib/nav";
import { clearResourceCache } from "../lib/resourceCache";
import type { Task } from "../lib/tasks";
import { firstPaintOf, mountForInteraction, renderToHtml, textOf, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import TasksPanel, { groupTasks } from "./TasksPanel";

setSystemTime(new Date("2026-06-17T12:00:00"));

const TASK_DEFAULTS = {
  owner: "user",
  reporter: "user",
  reporterName: null,
  stage: null,
  priority: null,
  dueAt: null,
  progress: [],
} as const satisfies Partial<Task>;

const TASKS: Task[] = [
  {
    ...TASK_DEFAULTS,
    id: "task-today",
    title: "Ship the delete button",
    status: "open",
    scope: "daily",
    targetDate: "2026-06-17",
    notes: null,
    sourceSessionId: null,
    createdAt: "2026-06-17T09:00:00.000Z",
    completedAt: null,
  },
  {
    ...TASK_DEFAULTS,
    id: "task-done",
    title: "Old finished task",
    status: "done",
    scope: "weekly",
    targetDate: null,
    notes: null,
    sourceSessionId: null,
    createdAt: "2026-06-10T09:00:00.000Z",
    completedAt: "2026-06-11T09:00:00.000Z",
  },
];

const requested: string[] = [];

/** What the mocked server returns for tasks; a test may swap it and must restore it. */
let currentTasks: Task[] = TASKS;

const WIP = {
  items: [
    { id: "pr", source: "pr", title: "Faster checkout", subtitle: null, navTarget: null },
    {
      id: "task:task-today",
      source: "task",
      title: "In a group",
      subtitle: null,
      navTarget: null,
      related: [
        { id: "w", source: "workspace", title: "Checkout", subtitle: null, navTarget: null },
      ],
    },
  ],
  unavailable: ["azure devops (request failed)"],
};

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
  streamSSE: async function* streamSSE() {},
  sidecarFetch: async (path: string, init?: RequestInit) => {
    requested.push(`${init?.method ?? "GET"} ${path}${init?.body ? ` ${init.body}` : ""}`);
    if (path === "/api/wip/overview") return new Response(JSON.stringify(WIP));
    if (path === "/api/wip/overview?refresh=true") {
      return new Response(JSON.stringify({ items: [WIP.items[0]], unavailable: [] }));
    }
    const query = new URL(path, "http://sidecar").searchParams;
    const listed = currentTasks.filter(
      (t) => t.status === query.get("status") && t.owner === (query.get("owner") ?? "user"),
    );
    return new Response(JSON.stringify(path.includes("/api/tasks") ? listed : {}), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  },
});

describe("TasksPanel", () => {
  it("shows a loading indicator, not empty groups, before the first load lands", async () => {
    clearResourceCache();
    const cold = firstPaintOf(createElement(TasksPanel));
    expect(cold.text).toContain("Loading tasks…");
    expect(cold.text).not.toContain("Nothing here yet.");
    cold.unmount();

    const html = await renderToHtml(createElement(TasksPanel));
    expect(html).not.toContain("Loading tasks…");
  });

  it("lists other work in progress, without the tasks, only when it can open it", async () => {
    clearResourceCache();
    const html = await renderToHtml(createElement(TasksPanel, { onOpenWip: () => {} }));
    expect(html).toContain("Faster checkout");
    expect(html).not.toContain("In a group");
    expect(html).toContain("Checkout");
    expect(textOf(html)).toContain("Couldn't read azure devops (request failed).");
    expect(await renderToHtml(createElement(TasksPanel))).not.toContain("Faster checkout");
  });

  it("shows the refreshed list, asking the server for fresh answers", async () => {
    clearResourceCache();
    const { host, unmount } = await mountForInteraction(
      createElement(TasksPanel, { onOpenWip: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Couldn't read") ?? false, "the list");
    const refresh = Array.from(host.querySelectorAll("button")).find(
      (b) => b.textContent === "Refresh",
    );
    refresh?.click();
    await waitFor(() => !host.textContent?.includes("Couldn't read"), "the refreshed list");
    expect(host.textContent).toContain("Faster checkout");
    unmount();
  });

  it("keeps today's tasks under today until local midnight", async () => {
    const noon = new Date();
    try {
      // Already June 18th in UTC, still the evening of the 17th in Toronto.
      setSystemTime(new Date("2026-06-17T23:30:00"));
      expect(await renderToHtml(createElement(TasksPanel))).not.toContain("Overdue");
      setSystemTime(new Date("2026-06-18T00:30:00"));
      clearResourceCache();
      expect(await renderToHtml(createElement(TasksPanel))).toContain("Overdue");
    } finally {
      setSystemTime(noon);
    }
  });

  it("shows Upcoming only when a task is due on a later day", async () => {
    clearResourceCache();
    expect(await renderToHtml(createElement(TasksPanel))).not.toContain("Upcoming");

    currentTasks = [
      ...TASKS,
      { ...TASKS[0], id: "task-friday", title: "Send the plan", targetDate: "2026-06-19" },
    ];
    try {
      clearResourceCache();
      const html = await renderToHtml(createElement(TasksPanel));
      expect(html).toContain("Upcoming");
      expect(html).toContain("Send the plan");
    } finally {
      currentTasks = TASKS;
      clearResourceCache();
    }
  });

  it("renders each open task with a delete affordance", async () => {
    const html = await renderToHtml(createElement(TasksPanel));

    expect(html).toContain("Ship the delete button");
    // The per-row delete button is what makes the task removable from the UI.
    expect(html).toContain('aria-label="Delete task"');
  });

  it("exposes create-workspace and start-work affordances only on open tasks", async () => {
    const html = await renderToHtml(createElement(TasksPanel));
    // Both open-task icons render — aria-label + title (tooltip) carry meaning.
    expect(html).toContain('aria-label="Create workspace for this task"');
    expect(html).toContain('title="Create workspace"');
    expect(html).toContain('aria-label="Start work on this task"');
    expect(html).toContain('title="Start work"');
    // Guard: fixture has one open and one done task, so each affordance must
    // appear exactly once — the done row must not offer workspace controls.
    const openIcons = html.match(/aria-label="Start work on this task"/g);
    expect(openIcons?.length).toBe(1);
  });
});

describe("whose tasks the panel shows", () => {
  const yarvisTask: Task = {
    ...TASKS[0],
    id: "yarvis-1",
    title: "Check whether that PR merged",
    owner: "yarvis",
    reporter: "yarvis",
    targetDate: null,
    stage: "blocked",
    priority: "urgent",
    notes: "It was close on Monday",
    progress: [
      { at: "2026-06-16T10:00:00.000Z", text: "asked in the channel" },
      { at: "2026-06-16T11:00:00.000Z", text: "waiting on CI" },
    ],
  };
  const agentTask: Task = {
    ...TASKS[0],
    id: "agent-1",
    title: "PR 2: move the callers",
    reporter: "agent",
    reporterName: "claude-code",
    stage: "in_progress",
    notes: "After the first one lands",
  };

  /** Mounts the panel over `tasks`, runs `body`, and puts the fixture back. */
  const withPanel = async (
    tasks: Task[],
    body: (panel: Awaited<ReturnType<typeof mountForInteraction>>) => Promise<void>,
  ) => {
    currentTasks = tasks;
    clearResourceCache();
    requested.length = 0;
    const panel = await mountForInteraction(createElement(TasksPanel));
    try {
      await body(panel);
    } finally {
      panel.unmount();
      currentTasks = TASKS;
      clearResourceCache();
    }
  };
  const press = (host: ParentNode, selector: string, label?: string) => {
    const button = [...host.querySelectorAll<HTMLButtonElement>(selector)].find(
      (b) => !label || b.textContent === label,
    );
    if (!button) throw new Error(`no button ${selector} ${label ?? ""}`);
    button.click();
  };

  it("starts on the user's own tasks and never asks for Yarvis's", async () => {
    await withPanel([...TASKS, yarvisTask], async ({ host }) => {
      await waitFor(() => host.textContent?.includes("Ship the delete button") ?? false);
      expect(host.textContent).not.toContain(yarvisTask.title);
      expect(requested).toContain("GET /api/tasks?owner=user&limit=30&status=done");
      expect(requested.some((r) => r.includes("owner=yarvis"))).toBe(false);
    });
  });

  it("shows Yarvis's tasks with where they stand, and no form to add one", async () => {
    await withPanel([...TASKS, yarvisTask], async ({ host }) => {
      press(host, "button", "Yarvis");
      await waitFor(() => host.textContent?.includes(yarvisTask.title) ?? false);
      const text = host.textContent ?? "";
      for (const shown of ["Blocked", "urgent", "It was close on Monday", "waiting on CI"]) {
        expect(text).toContain(shown);
      }
      expect(text).not.toContain("Ship the delete button");
      expect(host.querySelector('[aria-label="New task"]')).toBeNull();
      expect(host.querySelector('[aria-label="Start work on this task"]')).toBeNull();
    });
  });

  it("groups a coding agent's tasks apart from the user's plan and names the agent", async () => {
    await withPanel([...TASKS, agentTask], async ({ host }) => {
      await waitFor(() => host.textContent?.includes(agentTask.title) ?? false);
      const sections = [...host.querySelectorAll("section")];
      const holding = sections.filter((s) => s.textContent?.includes(agentTask.title));
      expect(holding).toHaveLength(1);
      const text = holding[0].textContent ?? "";
      expect(text).toContain("From coding agents");
      expect(text).toContain("Added by claude-code");
      expect(text).toContain("In progress");
      expect(text).toContain("After the first one lands");

      // Its title would otherwise head the session's instructions.
      const asked: string[] = [];
      const stop = onNewWorkspace((request) => asked.push(request.name ?? ""));
      holding[0]
        .querySelector<HTMLButtonElement>('[aria-label="Start work on this task"]')
        ?.click();
      stop();
      expect(asked).toEqual(["Task agent-1"]);
    });
  });

  it("keeps finished tasks crossed out in Done, where one can be reopened", async () => {
    await withPanel(TASKS, async ({ host }) => {
      await waitFor(() => host.textContent?.includes("Old finished task") ?? false);
      const done = [...host.querySelectorAll("section")].find((s) =>
        s.textContent?.includes("Old finished task"),
      );
      expect(done?.querySelector("h2")?.textContent).toBe("Done");
      expect(done?.querySelector(".line-through")?.textContent).toBe("Old finished task");

      press(host, '[aria-label="Reopen task"]');
      await waitFor(() => requested.some((r) => r.startsWith("PATCH")));
      expect(requested).toContain('PATCH /api/tasks/task-done {"status":"open"}');
    });
  });

  it("marks the owner of each finished task when both lists are shown", async () => {
    const finished: Task = {
      ...yarvisTask,
      status: "done",
      stage: "wont_do",
      completedAt: "2026-06-16T09:00:00.000Z",
    };
    await withPanel([...TASKS, finished], async ({ host }) => {
      press(host, "button", "All");
      await waitFor(() => host.textContent?.includes(finished.title) ?? false);
      const sections = host.querySelectorAll("section");
      const done = sections[sections.length - 1];
      const rows = [...(done?.querySelectorAll("li") ?? [])].map((li) => textOf(li.innerHTML));
      expect(rows).toHaveLength(2);
      expect(rows[0]).toContain(finished.title);
      expect(rows[0]).toContain("Yarvis");
      expect(rows[0]).toContain("Won't do");
      expect(rows[1]).toContain("Mine");
    });
  });
});

describe("groupTasks", () => {
  const task = (id: string, scope: Task["scope"], targetDate: string | null): Task => ({
    ...TASK_DEFAULTS,
    id,
    title: id,
    status: "open",
    scope,
    targetDate,
    notes: null,
    sourceSessionId: null,
    createdAt: "2026-06-10T09:00:00.000Z",
    completedAt: null,
  });
  const ids = (tasks: Task[]) => tasks.map((t) => t.id);

  it("puts a daily task dated after today under Upcoming", () => {
    const groups = groupTasks([task("friday", "daily", "2026-06-19")], "2026-06-17");
    expect(ids(groups.upcoming)).toEqual(["friday"]);
    expect(ids(groups.today)).toEqual([]);
  });

  it("lists an overdue weekly task once, under Overdue", () => {
    const groups = groupTasks([task("late", "weekly", "2026-06-12")], "2026-06-17");
    expect(ids(groups.overdue)).toEqual(["late"]);
    expect(ids(groups.weekly)).toEqual([]);
  });

  it("puts every task in exactly one group", () => {
    const tasks = [
      task("today", "daily", "2026-06-17"),
      task("undated-daily", "daily", null),
      task("weekly", "weekly", null),
      task("weekly-friday", "weekly", "2026-06-19"),
      task("upcoming", "daily", "2026-06-20"),
      task("overdue", "daily", "2026-06-16"),
    ];
    const groups = groupTasks(tasks, "2026-06-17");
    expect(ids(groups.today)).toEqual(["today"]);
    expect(ids(groups.weekly)).toEqual(["undated-daily", "weekly", "weekly-friday"]);
    expect(ids(groups.upcoming)).toEqual(["upcoming"]);
    expect(ids(groups.overdue)).toEqual(["overdue"]);
  });
});

afterAll(resetSidecarApi);
afterAll(() => setSystemTime());
