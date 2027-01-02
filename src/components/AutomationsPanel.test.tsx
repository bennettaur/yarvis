import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { clearResourceCache } from "../lib/resourceCache";
import { mountForInteraction, renderToHtml, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

const JOB = {
  id: "11111111-1111-1111-1111-111111111111",
  name: "Morning sweep",
  description: "What is waiting for me",
  cron: "0 9 * * 1-5",
  prompt: "summarize what is waiting for me",
  enabled: true,
  target: { kind: "yarvis", specialist: null },
  createdAt: "2026-09-01T09:00:00.000Z",
  updatedAt: "2026-09-01T09:00:00.000Z",
};

const PAUSED_JOB = {
  ...JOB,
  id: "22222222-2222-2222-2222-222222222222",
  name: "Repo audit",
  enabled: false,
  target: { kind: "claude-code", cwd: "/Users/me/dev/app", model: null, permissionMode: "plan" },
};

const RUNS = [
  {
    id: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
    jobId: JOB.id,
    trigger: "schedule",
    status: "ok",
    output: "Two PRs are waiting on you.",
    error: null,
    startedAt: "2026-09-21T09:00:00.000Z",
    finishedAt: "2026-09-21T09:00:12.000Z",
  },
  {
    id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb",
    jobId: JOB.id,
    trigger: "manual",
    status: "error",
    output: null,
    error: "no chat model is configured",
    startedAt: "2026-09-20T09:00:00.000Z",
    finishedAt: "2026-09-20T09:00:01.000Z",
  },
];

/** Paths the panel asked for, so a test can assert what it did. */
const requested: string[] = [];

/** Bodies the panel sent, so a write test can read what it submitted. */
const sent: unknown[] = [];
/** Set by a test that wants the next write to fail. */
let writeFailure: string | null = null;
/** Set by a test that wants Run now to fail. */
let runFailure: string | null = null;
/** The status Run now fails with. */
let runFailureStatus = 500;
/** Set by a test that wants Run now answered with a 409 that isn't JSON. */
let runConflictText: string | null = null;
/** What Run now answers. */
let runOutcome = { ran: true, status: "ok", detail: "done" };
/** Set by a test that wants Run now to wait until it says so. */
let runGate: Promise<void> | null = null;
/** Set by a test that wants the server to hold no jobs. */
let noJobs = false;
/** Jobs the server says are running, by id. */
const running = new Set<string>();
/** Set by a test that wants the next write to wait until it says so. */
let saveGate: Promise<void> | null = null;
/** Set by a test that wants the next read of the job list to wait until it says so. */
let listGate: Promise<void> | null = null;
/** The same for a write to anything but a job. */
let formGate: Promise<void> | null = null;
/** Set by a test that wants a chat task to have run already. */
let taskGone = false;
const WORKSPACE_ID = "33333333-3333-3333-3333-333333333333";

stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    requested.push(`${method} ${path}`);
    const json = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), {
        status,
        headers: { "content-type": "application/json" },
      });
    if (path === "/api/heads-down/stream") return passStream();
    if (path === "/api/workspaces") return json([{ id: WORKSPACE_ID, name: "Billing" }]);
    if (method === "DELETE" && path.startsWith("/api/scheduled-tasks/") && taskGone) {
      return json({ error: "that task already ran or was cancelled" }, 404);
    }
    if (method !== "GET" && formGate && !path.startsWith("/api/jobs")) await formGate;
    const other = otherSource(method, path);
    if (other !== undefined && !(method !== "GET" && writeFailure)) {
      if (typeof init?.body === "string") sent.push(JSON.parse(init.body));
      return other === null ? json({ error: "disk on fire" }, 500) : json(other);
    }
    if (method !== "GET" && !path.endsWith("/run")) {
      if (typeof init?.body === "string") sent.push(JSON.parse(init.body));
      if (saveGate) await saveGate;
      if (writeFailure) return json({ error: writeFailure }, 409);
      if (method === "DELETE") return json({ deleted: true });
      const body = typeof init?.body === "string" ? JSON.parse(init.body) : {};
      const saved = path.includes(PAUSED_JOB.id) ? PAUSED_JOB : JOB;
      return json({ job: { ...saved, ...body } }, method === "POST" ? 201 : 200);
    }
    if (path.endsWith("/runs")) return json({ runs: path.includes(JOB.id) ? RUNS : [] });
    if (path.endsWith("/run")) {
      if (runGate) await runGate;
      if (runConflictText) return new Response(runConflictText, { status: 409 });
      if (runFailure) return json({ error: runFailure }, runFailureStatus);
      return json(runOutcome, runOutcome.status === "busy" ? 409 : 200);
    }
    if (path.startsWith("/api/specialists")) {
      return json({
        specialists: [
          { name: "planner", kind: "task", enabled: true },
          { name: "complexity-router", kind: "decision", enabled: true },
        ],
        problems: [],
        userDir: "",
      });
    }
    if (path.startsWith("/api/jobs/agent-jobs")) {
      if (listGate) await listGate;
      if (noJobs) return json({ jobs: [] });
      return json({
        jobs: [
          {
            job: JOB,
            nextRunAt: "2026-09-22T09:00:00.000Z",
            cronValid: true,
            lastRun: RUNS[0],
            running: running.has(JOB.id),
          },
          {
            job: PAUSED_JOB,
            nextRunAt: null,
            cronValid: true,
            lastRun: null,
            running: running.has(PAUSED_JOB.id),
          },
        ],
      });
    }
    // Anything it does not recognise fails rather than being handed the job
    // list, which a caller expecting its own shape would read as valid data.
    return json({ error: `unexpected path: ${path}` }, 404);
  },
});

/** Sends an event down the open heads-down stream. */
let sendPassEvent: (event: unknown) => void = () => {};
const passStream = () =>
  new Response(
    new ReadableStream({
      start(controller) {
        sendPassEvent = (event) =>
          controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`));
      },
    }),
    { headers: { "content-type": "text/event-stream" } },
  );

/** What the other sources answer; null makes that one fail. */
const EMPTY_SOURCES = {
  routines: {
    routines: [],
    problems: [],
    userDir: "/home/me/.yarvis/routines",
    maxRoutinesPerPass: 2,
  },
  streams: [],
  tasks: { tasks: [] },
  headsDown: { run: null, lastPass: null, nextPassAt: null, passesToday: 0, maxPassesPerDay: null },
  builtIn: { jobs: [] },
};
let sources: Record<keyof typeof EMPTY_SOURCES, unknown> = EMPTY_SOURCES;

/** Answers the reads and writes of everything but the user's own jobs. */
function otherSource(method: string, path: string): unknown {
  if (path.startsWith("/api/heads-down/routines")) return sources.routines;
  if (path.startsWith("/api/work-streams")) return method === "GET" ? sources.streams : {};
  if (path.startsWith("/api/scheduled-tasks")) return sources.tasks;
  if (path === "/api/heads-down") return sources.headsDown;
  if (path === "/api/jobs") return sources.builtIn;
  return undefined;
}

const AutomationsPanel = (await import("./AutomationsPanel")).default;

afterEach(() => {
  clearResourceCache();
  requested.length = 0;
  sent.length = 0;
  writeFailure = null;
  runFailure = null;
  runFailureStatus = 500;
  runConflictText = null;
  runOutcome = { ran: true, status: "ok", detail: "done" };
  runGate = null;
  saveGate = null;
  listGate = null;
  formGate = null;
  taskGone = false;
  running.clear();
  noJobs = false;
  sources = EMPTY_SOURCES;
});

/** Clicks the first button whose label contains `label`. */
function click(host: HTMLElement, label: string): void {
  [...host.querySelectorAll("button")].find((b) => b.textContent?.includes(label))?.click();
}

/** Types into the input or textarea whose placeholder contains `placeholder`. */
function type(host: HTMLElement, placeholder: string, value: string): void {
  const field = [...host.querySelectorAll("input, textarea")].find((f) =>
    (f as HTMLInputElement).placeholder?.includes(placeholder),
  ) as HTMLInputElement | HTMLTextAreaElement | undefined;
  if (!field) throw new Error(`no field with placeholder ${placeholder}`);
  const setter = Object.getOwnPropertyDescriptor(
    field instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype,
    "value",
  )?.set;
  setter?.call(field, value);
  field.dispatchEvent(new Event("input", { bubbles: true }));
}

const settle = (ms = 80) => new Promise((resolve) => setTimeout(resolve, ms));

describe("AutomationsPanel", () => {
  it("lists each job with when it next runs, and a disabled one under Off", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      await waitFor(() => host.textContent?.includes("Repo audit") ?? false, "the jobs");
      expect(row(host, "Morning sweep").textContent).toContain("Sep 22");
      const off = [...host.querySelectorAll("details")].find((d) =>
        d.textContent?.startsWith("Off (1)"),
      );
      expect(off?.textContent).toContain("Repo audit");
      expect(off?.textContent).not.toContain("Morning sweep");
      expect(host.textContent).not.toContain("Run history");
    } finally {
      unmount();
    }
  });

  it("opens a job's editor and run history when it is selected", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      const jobButton = [...host.querySelectorAll("button")].find((b) =>
        b.textContent?.includes("Morning sweep"),
      );
      jobButton?.click();
      await new Promise((resolve) => setTimeout(resolve, 100));

      const text = host.textContent ?? "";
      expect(text).toContain("Run history");
      expect(text).toContain("manual");
      // The failure's reason is what a user opens the history for.
      expect(requested).toContain(`GET /api/jobs/agent-jobs/${JOB.id}/runs`);
    } finally {
      unmount();
    }
  });

  it("runs a job on demand and reports the outcome", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      [...host.querySelectorAll("button")]
        .find((b) => b.textContent?.includes("Morning sweep"))
        ?.click();
      await new Promise((resolve) => setTimeout(resolve, 100));

      [...host.querySelectorAll("button")].find((b) => b.textContent === "Run now")?.click();
      await new Promise((resolve) => setTimeout(resolve, 150));

      expect(requested).toContain(`POST /api/jobs/agent-jobs/${JOB.id}/run`);
      expect(host.textContent).toContain("Finished.");
    } finally {
      unmount();
    }
  });

  it("creates a job from the editor", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      click(host, "New");
      await settle(40);
      type(host, "Morning sweep", "Nightly audit");
      type(host, "What the agent should do", "check the release notes");
      await settle(40);
      click(host, "Create job");
      await settle();

      expect(requested).toContain("POST /api/jobs/agent-jobs");
      expect(sent[0]).toMatchObject({ name: "Nightly audit", prompt: "check the release notes" });
    } finally {
      unmount();
    }
  });

  it("refuses to submit a job with no prompt", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      click(host, "New");
      await settle(40);
      type(host, "Morning sweep", "Nameless");
      await settle(40);
      const create = [...host.querySelectorAll("button")].find(
        (b) => b.textContent === "Create job",
      ) as HTMLButtonElement;
      expect(create.disabled).toBe(true);
    } finally {
      unmount();
    }
  });

  it("saves an edit to an existing job", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      click(host, "Morning sweep");
      await settle();
      click(host, "Save changes");
      await settle();
      expect(requested).toContain(`PUT /api/jobs/agent-jobs/${JOB.id}`);
    } finally {
      unmount();
    }
  });

  it("shows why a save was refused", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      click(host, "Morning sweep");
      await settle();
      writeFailure = "a job with that name already exists";
      click(host, "Save changes");
      await settle();
      expect(host.textContent).toContain("a job with that name already exists");
    } finally {
      unmount();
    }
  });

  it("asks twice before deleting a job", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      click(host, "Morning sweep");
      await settle();
      click(host, "Delete");
      await settle(40);
      expect(requested.some((r) => r.startsWith("DELETE"))).toBe(false);
      click(host, "Delete for good?");
      await settle();
      expect(requested).toContain(`DELETE /api/jobs/agent-jobs/${JOB.id}`);
    } finally {
      unmount();
    }
  });

  it("warns when a headless job is set to ask for nothing", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      click(host, "Repo audit");
      await settle();
      expect(host.textContent).not.toContain("unsupervised");

      const select = [...host.querySelectorAll("select")].find((s) =>
        [...s.options].some((o) => o.value === "bypassPermissions"),
      ) as HTMLSelectElement;
      select.value = "bypassPermissions";
      select.dispatchEvent(new Event("change", { bubbles: true }));
      await settle(40);
      expect(host.textContent).toContain("unsupervised");
    } finally {
      unmount();
    }
  });

  it("offers the Claude Code fields once that backend is chosen", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      [...host.querySelectorAll("button")].find((b) => b.textContent === "New")?.click();
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(host.textContent).toContain("Specialist");

      [...host.querySelectorAll("button")]
        .find((b) => b.textContent?.includes("Repo audit"))
        ?.click();
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(host.textContent).toContain("Working directory");
      expect(host.textContent).toContain("headless");
    } finally {
      unmount();
    }
  });

  // A decision specialist picks an option; it can't run a job's prompt.
  it("offers task specialists for a new job, never decision ones", async () => {
    const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
    try {
      [...host.querySelectorAll("button")].find((b) => b.textContent === "New")?.click();
      await new Promise((resolve) => setTimeout(resolve, 50));
      const offered = [...host.querySelectorAll("option")].map((o) => o.value);
      expect(offered).toContain("planner");
      expect(offered).not.toContain("complexity-router");
    } finally {
      unmount();
    }
  });
});

/** The job list's row, which is the first button naming the job. */
function row(host: HTMLElement, name: string): HTMLButtonElement {
  const found = [...host.querySelectorAll<HTMLButtonElement>("li button")].find((b) =>
    b.textContent?.includes(name),
  );
  if (!found) throw new Error(`no row for ${name}`);
  return found;
}

function button(host: HTMLElement, label: string): HTMLButtonElement {
  const found = [...host.querySelectorAll("button")].find((b) => b.textContent === label);
  if (!found) throw new Error(`no button ${label}`);
  return found;
}

const field = (host: HTMLElement, placeholder: string) =>
  host.querySelector<HTMLInputElement>(`[placeholder="${placeholder}"]`);

/** Whether the open job's save button is back from "Saving…". */
const canSave = (host: HTMLElement) =>
  [...host.querySelectorAll("button")].some((b) => b.textContent === "Save changes" && !b.disabled);

const listReads = () => requested.filter((r) => r === "GET /api/jobs/agent-jobs").length;

async function openMenu(host: HTMLElement, name: string): Promise<HTMLElement> {
  const event = new MouseEvent("contextmenu", {
    bubbles: true,
    cancelable: true,
    clientX: 10,
    clientY: 10,
  });
  row(host, name).dispatchEvent(event);
  // Otherwise the browser's own menu opens over this one.
  expect(event.defaultPrevented).toBe(true);
  await waitFor(() => host.querySelector('[role="menu"]') !== null, "the menu");
  return host.querySelector('[role="menu"]') as HTMLElement;
}

describe("the job list's search, menu and unsaved edits", () => {
  let host: HTMLElement;
  let unmount: () => void = () => {};

  beforeEach(async () => {
    ({ host, unmount } = await mountForInteraction(createElement(AutomationsPanel)));
    await waitFor(() => host.textContent?.includes("Repo audit") ?? false, "the jobs");
  });
  afterEach(() => unmount());

  /** Opens Morning sweep and changes its description. */
  async function editMorningSweep() {
    row(host, "Morning sweep").click();
    await waitFor(() => field(host, "What this job is for") !== null, "the editor");
    type(host, "What this job is for", "edited");
    await waitFor(() => field(host, "What this job is for")?.value === "edited", "the edit");
  }

  it("filters the list by name or description", async () => {
    type(host, "Search automations", "audit");
    await waitFor(() => !host.textContent?.includes("Morning sweep"), "the filter");
    expect(host.textContent).toContain("Repo audit");
    expect(host.textContent).not.toContain("Nothing matches your search.");

    type(host, "Search automations", "nothing like it");
    await waitFor(
      () => host.textContent?.includes("Nothing matches your search.") ?? false,
      "the empty state",
    );
  });

  it("asks before dropping unsaved edits, and keeps them on Keep editing", async () => {
    await editMorningSweep();
    row(host, "Repo audit").click();
    await waitFor(
      () => host.textContent?.includes("Discard unsaved changes?") ?? false,
      "the prompt",
    );
    expect(host.textContent).toContain("What you typed hasn't been saved.");
    button(host, "Keep editing").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') === null, "the prompt to go");
    expect(field(host, "What this job is for")?.value).toBe("edited");
    await waitFor(() => document.activeElement === row(host, "Repo audit"), "focus on the row");

    button(host, "New").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
    button(host, "Discard changes").click();
    await waitFor(() => host.textContent?.includes("Create job") ?? false, "a new job");
    expect(field(host, "What this job is for")?.value).toBe("");
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("switches straight away when nothing was edited", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    row(host, "Repo audit").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Repo audit", "the other job");
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("has nothing to discard once the edits are saved", async () => {
    await editMorningSweep();
    const reads = listReads();
    button(host, "Save changes").click();
    await waitFor(() => listReads() > reads && canSave(host), "the save");
    row(host, "Repo audit").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Repo audit", "the other job");
  });

  it("opens a job with its saved values before the list is read again", async () => {
    await editMorningSweep();
    let release = () => {};
    listGate = new Promise((resolve) => {
      release = resolve;
    });
    const reads = listReads();
    button(host, "Save changes").click();
    // The list is asked for only once the save has answered.
    await waitFor(() => listReads() > reads, "the reload to start");
    row(host, "Repo audit").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Repo audit", "the other job");
    row(host, "Morning sweep").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Morning sweep", "the job again");
    expect(field(host, "What this job is for")?.value).toBe("edited");
    release();
    await waitFor(() => canSave(host), "the save to finish");
  });

  /** Holds the next write until the returned function is called. */
  function holdWrites(): () => void {
    let release = () => {};
    saveGate = new Promise((resolve) => {
      release = resolve;
    });
    return release;
  }

  /** Leaves an edited Morning sweep for Repo audit, dropping the edits. */
  async function moveToRepoAudit() {
    row(host, "Repo audit").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
    button(host, "Discard changes").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Repo audit", "the other job");
  }

  it("keeps what was typed while a save ran, as unsaved edits", async () => {
    await editMorningSweep();
    const release = holdWrites();
    const reads = listReads();
    button(host, "Save changes").click();
    await waitFor(() => sent.length > 0, "the save to start");
    type(host, "What this job is for", "edited again");
    await waitFor(() => field(host, "What this job is for")?.value === "edited again", "the edit");
    release();
    await waitFor(() => listReads() > reads && canSave(host), "the save");
    expect(sent[0]).toMatchObject({ description: "edited" });
    expect(field(host, "What this job is for")?.value).toBe("edited again");

    row(host, "Repo audit").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
  });

  it("leaves the job the user moved to alone when a slow save answers", async () => {
    await editMorningSweep();
    const release = holdWrites();
    const reads = listReads();
    button(host, "Save changes").click();
    await moveToRepoAudit();
    release();
    await waitFor(() => listReads() > reads && canSave(host), "the save");
    expect(field(host, "Morning sweep")?.value).toBe("Repo audit");

    // The next save goes to the job on screen, not the one the slow save was for.
    const before = listReads();
    button(host, "Save changes").click();
    await waitFor(() => listReads() > before, "the second save");
    const writes = requested.filter((r) => r.startsWith("PUT") || r.startsWith("PATCH"));
    expect(writes.map((r) => r.split("/").pop())).toEqual([JOB.id, PAUSED_JOB.id]);
    expect(sent[1]).toMatchObject({ name: "Repo audit" });
  });

  it("shows the saved values when the job is left and opened again mid-save", async () => {
    await editMorningSweep();
    const release = holdWrites();
    const reads = listReads();
    button(host, "Save changes").click();
    await moveToRepoAudit();
    row(host, "Morning sweep").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Morning sweep", "the first job");
    expect(field(host, "What this job is for")?.value).not.toBe("edited");
    release();
    await waitFor(() => listReads() > reads, "the save");
    await waitFor(() => field(host, "What this job is for")?.value === "edited", "saved values");
  });

  it("keeps a new job open as a saved one, in the same fields", async () => {
    button(host, "New").click();
    await waitFor(() => host.textContent?.includes("Create job") ?? false, "a new job");
    type(host, "Morning sweep", "Evening sweep");
    type(host, "What the agent should do", "Read the mail");
    await waitFor(() => !button(host, "Create job").disabled, "a complete job");
    const nameField = field(host, "Morning sweep");
    button(host, "Create job").click();
    await waitFor(
      () => [...host.querySelectorAll("button")].some((b) => b.textContent === "Save changes"),
      "the saved job",
    );
    expect(host.textContent).toContain("Run history");
    expect(field(host, "Morning sweep")?.value).toBe("Evening sweep");
    // The same element, so focus and later typing stay in it.
    expect(field(host, "Morning sweep")).toBe(nameField);
  });

  it("shows a failed save of the open job in the editor", async () => {
    await editMorningSweep();
    writeFailure = "database is down";
    button(host, "Save changes").click();
    await waitFor(() => host.textContent?.includes("database is down") ?? false, "the failure");
    const [list, editor] = host.querySelectorAll("section");
    expect(editor?.textContent).toContain("database is down");
    expect(list?.textContent).not.toContain("database is down");
    expect(field(host, "What this job is for")?.value).toBe("edited");
  });

  it("reports a save that fails after the user moved on with the list", async () => {
    await editMorningSweep();
    const release = holdWrites();
    writeFailure = "database is down";
    button(host, "Save changes").click();
    await moveToRepoAudit();
    release();
    await waitFor(() => host.textContent?.includes("database is down") ?? false, "the failure");
    const [list, editor] = host.querySelectorAll("section");
    expect(list?.textContent).toContain("database is down");
    expect(editor?.textContent).not.toContain("database is down");
  });

  /** Deletes the open job with the editor's own button, which asks twice. */
  async function deleteFromEditor() {
    button(host, "Delete").click();
    await waitFor(() => host.textContent?.includes("Delete for good?") ?? false, "the second ask");
    button(host, "Delete for good?").click();
  }

  it("closes the editor after its own Delete, and shows a failed one there", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    writeFailure = "database is down";
    await deleteFromEditor();
    await waitFor(() => host.textContent?.includes("database is down") ?? false, "the failure");
    expect(host.querySelectorAll("section")[1]?.textContent).toContain("database is down");

    writeFailure = null;
    button(host, "Delete for good?").click();
    await waitFor(() => host.querySelectorAll("section").length === 1, "the editor to close");
  });

  it("reports a Delete that fails after the user moved on with the list", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    const release = holdWrites();
    writeFailure = "database is down";
    await deleteFromEditor();
    row(host, "Repo audit").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Repo audit", "the other job");
    release();
    await waitFor(() => host.textContent?.includes("database is down") ?? false, "the failure");
    expect(host.querySelectorAll("section")[0]?.textContent).toContain("database is down");
  });

  it("sends one Delete however often its button is pressed", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    const release = holdWrites();
    const reads = listReads();
    await deleteFromEditor();
    button(host, "Delete for good?").click();
    release();
    await waitFor(() => listReads() > reads, "the delete");
    expect(requested.filter((r) => r.startsWith("DELETE"))).toHaveLength(1);
  });

  it("leaves the job the user moved to open when a slow Delete answers", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    const release = holdWrites();
    const reads = listReads();
    await deleteFromEditor();
    row(host, "Repo audit").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Repo audit", "the other job");
    release();
    await waitFor(() => listReads() > reads, "the delete");
    expect(field(host, "Morning sweep")?.value).toBe("Repo audit");
  });

  it("does nothing when the open job's row is clicked again", async () => {
    await editMorningSweep();
    row(host, "Morning sweep").click();
    // A prompt would be up before the search's own re-render.
    type(host, "Search automations", "sweep");
    await waitFor(() => !host.textContent?.includes("Repo audit"), "the filter");
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
    expect(field(host, "What this job is for")?.value).toBe("edited");
  });

  it("runs a job from its menu and turns Run now off until it ends", async () => {
    let release = () => {};
    runGate = new Promise((resolve) => {
      release = resolve;
    });
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(
      () => row(host, "Morning sweep").textContent?.includes("running") ?? false,
      "the running label",
    );
    expect(requested).toContain(`POST /api/jobs/agent-jobs/${JOB.id}/run`);

    expect(button(await openMenu(host, "Morning sweep"), "Run now").disabled).toBe(true);
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    const history = [...host.querySelectorAll("button")].filter((b) => b.textContent === "Run now");
    expect(history.every((b) => b.disabled)).toBe(true);
    expect(history.some((b) => b.title === "Already running.")).toBe(true);
    expect(host.textContent).not.toContain("Running…");

    release();
    await waitFor(
      () => !row(host, "Morning sweep").textContent?.includes("running"),
      "the run to end",
    );
    expect(host.textContent).toContain("Finished.");
  });

  it("keeps a background run's result off the open job, and re-reads its history", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    const reads = listReads();
    button(await openMenu(host, "Repo audit"), "Run now").click();
    await waitFor(() => listReads() > reads, "the background run");
    await waitFor(
      () => !row(host, "Repo audit").textContent?.includes("running"),
      "the run to end",
    );
    expect(host.textContent).not.toContain("Finished.");
    expect(host.textContent).not.toContain("Running…");

    const runs = `GET /api/jobs/agent-jobs/${JOB.id}/runs`;
    const historyReads = () => requested.filter((r) => r === runs).length;
    const before = historyReads();
    let release = () => {};
    runGate = new Promise((resolve) => {
      release = resolve;
    });
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(() => host.textContent?.includes("Running…") ?? false, "the running notice");
    release();
    await waitFor(() => host.textContent?.includes("Finished.") ?? false, "the notice");
    await waitFor(() => historyReads() > before, "the history");
  });

  it("keeps one job running when another's run ends", async () => {
    let release = () => {};
    runGate = new Promise((resolve) => {
      release = resolve;
    });
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(() => requested.some((r) => r.endsWith(`${JOB.id}/run`)), "the first run");
    runGate = null;
    const reads = listReads();
    button(await openMenu(host, "Repo audit"), "Run now").click();
    await waitFor(
      () => listReads() > reads && !row(host, "Repo audit").textContent?.includes("running"),
      "the second run to end",
    );
    expect(row(host, "Morning sweep").textContent).toContain("running");
    release();
    await waitFor(() => !row(host, "Morning sweep").textContent?.includes("running"), "the first");
  });

  it("says when a run was refused or failed", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    runOutcome = { ran: false, status: "busy", detail: "" };
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(() => host.textContent?.includes("Already running.") ?? false, "the refusal");
    await waitFor(() => !row(host, "Morning sweep").textContent?.includes("running"), "the end");

    runOutcome = { ran: true, status: "error", detail: "no such model" };
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(() => host.textContent?.includes("Failed: no such model") ?? false, "the error");
    await waitFor(() => !row(host, "Morning sweep").textContent?.includes("running"), "the end");

    // Only a busy 409 means the job is running.
    runFailure = "that job changed";
    runFailureStatus = 409;
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(() => host.textContent?.includes("that job changed") ?? false, "the conflict");
    expect(host.textContent).not.toContain("Already running.");
    await waitFor(() => !row(host, "Morning sweep").textContent?.includes("running"), "the end");

    runConflictText = "a proxy's plain text";
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(() => host.textContent?.includes("a proxy's plain text") ?? false, "the text");
  });

  it("marks a job that isn't open as running when its Run now finds it busy", async () => {
    runOutcome = { ran: false, status: "busy", detail: "already running" };
    // The panel polls only while the list itself says a job is running, so the
    // poll starting tells that apart from a Run now still waiting here.
    const every = globalThis.setInterval;
    const poll = spyOn(globalThis, "setInterval").mockImplementation(((fn: () => void) =>
      every(fn, 5)) as typeof setInterval);
    try {
      const menu = await openMenu(host, "Repo audit");
      running.add(PAUSED_JOB.id);
      button(menu, "Run now").click();
      await waitFor(() => poll.mock.calls.length > 0, "the list to say it is running");
      expect(row(host, "Repo audit").textContent).toContain("running");

      running.clear();
      await waitFor(() => !row(host, "Repo audit").textContent?.includes("running"), "the end");
      expect(host.textContent).not.toContain("409");
    } finally {
      poll.mockRestore();
    }
  });

  it("shows a failed run of the open job in the editor", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    runFailure = "server not ready";
    button(await openMenu(host, "Morning sweep"), "Run now").click();
    await waitFor(() => host.textContent?.includes("server not ready") ?? false, "the error");
    const [list, editor] = host.querySelectorAll("section");
    expect(editor?.textContent).toContain("server not ready");
    expect(list?.textContent).not.toContain("server not ready");
  });

  it("opens a job from the menu's Edit, and closes the menu on Escape", async () => {
    const menu = await openMenu(host, "Repo audit");
    menu.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await waitFor(() => host.querySelector('[role="menu"]') === null, "the menu to close");
    await waitFor(() => document.activeElement === row(host, "Repo audit"), "focus on the row");

    button(await openMenu(host, "Repo audit"), "Edit").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Repo audit", "the editor");
    expect(host.querySelector('[role="menu"]')).toBeNull();
  });

  it("deletes from the menu only once confirmed, and keeps the dialog on a failure", async () => {
    button(await openMenu(host, "Repo audit"), "Delete…").click();
    await waitFor(() => host.textContent?.includes("Delete “Repo audit”?") ?? false, "the confirm");
    expect(requested.some((r) => r.startsWith("DELETE"))).toBe(false);

    writeFailure = "database is down";
    button(host, "Delete").click();
    await waitFor(() => host.textContent?.includes("database is down") ?? false, "the failure");

    writeFailure = null;
    const reads = listReads();
    button(host, "Delete").click();
    await waitFor(
      () => listReads() > reads && host.querySelector('[role="alertdialog"]') === null,
      "the list to be read again",
    );
    expect(requested).toContain(`DELETE /api/jobs/agent-jobs/${PAUSED_JOB.id}`);
  });

  it("returns focus to what asked when a delete is cancelled", async () => {
    const cancel = async () => {
      await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the confirm");
      button(host.querySelector('[role="alertdialog"]') as HTMLElement, "Cancel").click();
      await waitFor(() => host.querySelector('[role="alertdialog"]') === null, "it to go");
    };
    const cross = host.querySelector<HTMLButtonElement>('[aria-label="Delete Repo audit"]');
    cross?.click();
    await cancel();
    await waitFor(() => document.activeElement === cross, "focus on the ✕");

    button(await openMenu(host, "Morning sweep"), "Delete…").click();
    await cancel();
    await waitFor(() => document.activeElement === row(host, "Morning sweep"), "focus on the row");
  });

  /** Deletes a job from its row's menu, through the confirm. */
  async function deleteFromMenu(name: string) {
    button(await openMenu(host, name), "Delete…").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the confirm");
    const reads = listReads();
    // Looked up in the dialog, since an open editor has a Delete of its own.
    button(host.querySelector('[role="alertdialog"]') as HTMLElement, "Delete").click();
    await waitFor(
      () => listReads() > reads && host.querySelector('[role="alertdialog"]') === null,
      "the delete",
    );
  }

  it("reports a failed run of a job that isn't open with the list", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    runFailure = "server not ready";
    button(await openMenu(host, "Repo audit"), "Run now").click();
    await waitFor(() => host.textContent?.includes("server not ready") ?? false, "the error");

    expect(requested).toContain(`POST /api/jobs/agent-jobs/${PAUSED_JOB.id}/run`);
    const [list, editor] = host.querySelectorAll("section");
    expect(list?.textContent).toContain("server not ready");
    expect(editor?.textContent).toContain("Run history");
    expect(editor?.textContent).not.toContain("server not ready");
  });

  it("closes the editor when the open job is deleted from its menu", async () => {
    row(host, "Morning sweep").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    await deleteFromMenu("Morning sweep");
    expect(requested).toContain(`DELETE /api/jobs/agent-jobs/${JOB.id}`);
    expect(host.textContent).not.toContain("Run history");
  });

  it("leaves the open draft alone when another job is deleted", async () => {
    await editMorningSweep();
    await deleteFromMenu("Repo audit");
    expect(requested).toContain(`DELETE /api/jobs/agent-jobs/${PAUSED_JOB.id}`);
    expect(field(host, "Morning sweep")?.value).toBe("Morning sweep");
    expect(field(host, "What this job is for")?.value).toBe("edited");
  });

  it("moves through the menu with the arrow keys, wrapping at the ends", async () => {
    const menu = await openMenu(host, "Repo audit");
    const press = (key: string) =>
      document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
    await waitFor(() => document.activeElement === button(menu, "Run now"), "the first item");
    press("ArrowDown");
    expect(document.activeElement?.textContent).toBe("Edit");
    press("ArrowUp");
    press("ArrowUp");
    expect(document.activeElement?.textContent).toBe("Delete…");
  });

  it("closes the menu on a press outside it", async () => {
    const menu = await openMenu(host, "Repo audit");
    await waitFor(() => menu.contains(document.activeElement), "the menu to take focus");
    row(host, "Morning sweep").dispatchEvent(new Event("pointerdown", { bubbles: true }));
    await waitFor(() => host.querySelector('[role="menu"]') === null, "the menu to close");
  });
});

it("says only that nothing is scheduled when every list is empty", async () => {
  noJobs = true;
  const html = await renderToHtml(createElement(AutomationsPanel));
  expect(html).toContain("Nothing is scheduled yet.");
  expect(html).not.toContain("Nothing matches your search.");
});

it("keeps a running job's own history when the user leaves it and comes back", async () => {
  running.add(JOB.id);
  const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
  try {
    const history = () => host.querySelectorAll("section")[1]?.textContent ?? "";
    await waitFor(() => host.textContent?.includes("Repo audit") ?? false, "the jobs");
    row(host, "Morning sweep").click();
    await waitFor(() => history().includes("Run history"), "the editor");
    await waitFor(() => !history().includes("This job hasn't run yet."), "its history");

    row(host, "Repo audit").click();
    await waitFor(() => history().includes("This job hasn't run yet."), "the other history");
    row(host, "Morning sweep").click();
    await waitFor(() => field(host, "Morning sweep")?.value === "Morning sweep", "the first job");
    await waitFor(() => !history().includes("This job hasn't run yet."), "its history again");
  } finally {
    unmount();
  }
});

it("turns Run now back on once a scheduled run ends", async () => {
  // The panel's own poll, sped up.
  const every = globalThis.setInterval;
  const fast = spyOn(globalThis, "setInterval").mockImplementation(((fn: () => void) =>
    every(fn, 5)) as typeof setInterval);
  const stopped = spyOn(globalThis, "clearInterval");
  running.add(PAUSED_JOB.id);
  const { host, unmount } = await mountForInteraction(createElement(AutomationsPanel));
  try {
    await waitFor(() => host.textContent?.includes("running") ?? false, "the running job");
    expect(button(await openMenu(host, "Morning sweep"), "Run now").disabled).toBe(false);
    expect(button(await openMenu(host, "Repo audit"), "Run now").disabled).toBe(true);

    // Opening it also closes the menu, leaving the history's own Run now.
    button(host, "Edit").click();
    await waitFor(() => host.textContent?.includes("Run history") ?? false, "the editor");
    const runs = `GET /api/jobs/agent-jobs/${PAUSED_JOB.id}/runs`;
    const historyReads = () => requested.filter((r) => r === runs).length;
    await waitFor(() => historyReads() > 0, "the history");
    const before = historyReads();
    expect(button(host, "Run now").disabled).toBe(true);

    running.clear();
    await waitFor(() => !button(host, "Run now").disabled, "Run now to come back");
    await waitFor(() => historyReads() > before, "the finished run in the history");
    expect(stopped).toHaveBeenCalledWith(fast.mock.results[0]?.value);
  } finally {
    unmount();
    fast.mockRestore();
    stopped.mockRestore();
  }
});

describe("the other kinds of automation", () => {
  let host: HTMLElement;
  let unmount: () => void = () => {};

  const soon = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();
  const ROUTINE = {
    name: "triage",
    description: "Sorts new issues",
    everyMinutes: 45,
    workingHoursOnly: false,
    nightShift: "skip",
    enabled: true,
    enabledByDefault: true,
    switchedTo: null,
    once: false,
    source: "user",
    path: "/home/me/.yarvis/routines/triage.md",
    tools: ["slack_read_channel"],
    config: { channels: ["#eng", "#ops"] },
    body: "Read the channels.",
    lastDoneAt: null,
    nextPass: true,
    queued: false,
    dueAt: soon(-10),
    heldBy: null,
  };
  const WATCH = {
    id: "w1",
    kind: "watch",
    title: "Release is out",
    status: "active",
    pausedAt: null,
    watchCondition: "acme/web has a release tagged v2.4.0",
    watchEveryMinutes: 180,
    wakeAt: soon(60),
    expiresAt: soon(6000),
    waitingOn: "still v2.3.9",
    links: [],
    comments: [],
  };
  const TASK = {
    id: "t1",
    sessionId: "s1",
    title: "**Check** CI",
    prompt: "Look at [the run](https://evil.example/x)",
    dueAt: soon(5),
    createdAt: soon(-5),
    wakesPass: false,
  };
  const SHIPPED = {
    ...ROUTINE,
    name: "notes",
    source: "builtin",
    path: null,
    enabled: false,
    enabledByDefault: false,
  };
  const ALL = {
    routines: {
      ...EMPTY_SOURCES.routines,
      routines: [ROUTINE, SHIPPED],
      problems: [{ path: "/home/me/.yarvis/routines/x.md", message: "'every' is required" }],
    },
    streams: [WATCH, { ...WATCH, id: "s1", kind: "work", title: "A ticket" }],
    tasks: { tasks: [TASK] },
    headsDown: {
      ...EMPTY_SOURCES.headsDown,
      run: { id: "r1", pausedAt: null, stopAt: null },
      nextPassAt: soon(20),
    },
    builtIn: {
      jobs: [
        {
          name: "nightly-recap",
          description: "Writes the recap",
          schedule: { kind: "interval", everyMs: 5 * 60_000 },
          lastFinishedAt: soon(-60),
          lastStatus: "error",
          lastError: "no model",
          running: false,
          due: false,
          nextRunAt: soon(3 * 24 * 60),
        },
        {
          name: "scheduled-tasks",
          description: "Runs chat tasks",
          schedule: { kind: "interval", everyMs: 0 },
          lastFinishedAt: soon(-1),
          lastStatus: "ok",
          lastError: null,
          running: false,
          due: true,
          nextRunAt: soon(-1),
        },
        {
          name: "daily-rollup",
          description: "Sums up the day",
          schedule: { kind: "daily", hour: 3 },
          lastFinishedAt: null,
          lastStatus: null,
          lastError: null,
          running: false,
          due: true,
          nextRunAt: null,
        },
      ],
    },
  };

  const open = async (answers: Partial<typeof sources> = {}) => {
    sources = { ...ALL, ...answers };
    ({ host, unmount } = await mountForInteraction(createElement(AutomationsPanel)));
    await waitFor(
      () =>
        !host.textContent?.includes("Loading…") &&
        host.textContent?.includes("Built-in jobs") === true,
      "the lists",
    );
  };
  afterEach(() => unmount());

  const labelled = (label: string) => {
    const found = host.querySelector<HTMLElement>(`[aria-label="${label}"]`);
    if (!found) throw new Error(`nothing labelled ${label}`);
    return found;
  };
  const dialogButton = (label: string) =>
    button(host.querySelector('[role="alertdialog"]') as HTMLElement, label);
  const reads = (path: string) => requested.filter((r) => r === `GET ${path}`).length;

  it("lists every kind once, with what each is, and built-in jobs folded below", async () => {
    await open();
    for (const [name, label] of [
      ["**Check** CI", "Chat task"],
      ["triage", "Routine"],
      ["Release is out", "Watch"],
      ["Morning sweep", "Job, Yarvis"],
      ["Repo audit", "Job, Claude Code"],
    ] as const) {
      expect(row(host, name).textContent).toContain(label);
    }
    expect(host.textContent).not.toContain("A ticket");
    expect(row(host, "Release is out").textContent).toContain("still v2.3.9");
    expect(host.textContent).toContain("Off (2)");
    expect(host.textContent).toContain("Built-in jobs (3), 1 failed");
    const builtIn = [...host.querySelectorAll("details")].pop()?.textContent ?? "";
    expect(builtIn).toMatch(/every 5m, next \w+, /);
    expect(builtIn).toContain("every minuteok");
    expect(builtIn).toContain("daily around 03:00, due now");
    expect(builtIn).toContain("Sums up the day");
    expect(host.textContent).toContain("'every' is required");
    expect(host.textContent).not.toContain("Heads down is off");
  });

  it("shows one source's failure beside the rest, and retries only that one", async () => {
    await open({ tasks: null });
    expect(host.textContent).toContain("Couldn't load chat tasks:");
    expect(host.textContent).toContain("triage");
    const others = reads("/api/work-streams");
    sources = ALL;
    button(host, "Retry").click();
    await waitFor(() => host.textContent?.includes("**Check** CI") ?? false, "the tasks");
    expect(host.textContent).not.toContain("Couldn't load");
    expect(reads("/api/work-streams")).toBe(others);
  });

  it("says once that heads down is off", async () => {
    await open({ headsDown: EMPTY_SOURCES.headsDown });
    expect(host.textContent).toContain("Heads down is off, so routines and watches won't run.");
  });

  it("shows a chat task's prompt as plain text, and cancels it once confirmed", async () => {
    await open();
    row(host, "**Check** CI").click();
    await waitFor(() => host.textContent?.includes(TASK.prompt) ?? false, "the prompt");
    expect(host.querySelector('a[href*="evil"]')).toBeNull();
    // It can only be cancelled, so there is no switch.
    expect(host.querySelector('[aria-label="**Check** CI is on"]')).toBeNull();

    labelled("Cancel **Check** CI").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the confirm");
    expect(requested.some((r) => r.startsWith("DELETE"))).toBe(false);
    const before = reads("/api/scheduled-tasks");
    dialogButton("Cancel").click();
    await waitFor(() => reads("/api/scheduled-tasks") > before, "the list again");
    expect(requested).toContain("DELETE /api/scheduled-tasks/t1");
    expect(host.querySelectorAll("section")).toHaveLength(1);
  });

  it("turns each kind off from its row", async () => {
    await open();
    labelled("triage is on").click();
    await waitFor(
      () => requested.includes("PUT /api/heads-down/routines/triage/enabled"),
      "the routine",
    );
    const watches = reads("/api/work-streams");
    labelled("Release is out is on").click();
    await waitFor(() => reads("/api/work-streams") > watches, "the watch");
    expect(requested).toContain("PATCH /api/work-streams/w1");
    const before = listReads();
    labelled("Morning sweep is on").click();
    await waitFor(() => listReads() > before, "the job");
    expect(sent).toEqual([
      { enabled: false },
      { paused: true },
      // Only the switch: the rest of the job here may be older than the server's.
      { enabled: false },
    ]);
    expect(requested).toContain(`PUT /api/jobs/agent-jobs/${JOB.id}/enabled`);
  });

  it("keeps the open job's other edits when its row is switched off", async () => {
    await open();
    row(host, "Morning sweep").click();
    await waitFor(() => field(host, "What this job is for") !== null, "the editor");
    type(host, "What this job is for", "edited");
    const before = listReads();
    labelled("Morning sweep is on").click();
    await waitFor(() => listReads() > before, "the switch");
    expect(sent[0]).toEqual({ enabled: false });
    expect(field(host, "What this job is for")?.value).toBe("edited");
    button(host, "Save changes").click();
    await waitFor(() => listReads() > before + 1 && canSave(host), "the save");
    expect(sent[1]).toMatchObject({ description: "edited", enabled: false });
  });

  it("deletes the user's own routine and drops a watch, but not a shipped routine", async () => {
    await open();
    expect(host.querySelector('[aria-label="Delete notes"]')).toBeNull();
    labelled("Delete triage").click();
    await waitFor(
      () => host.textContent?.includes("This deletes /home/me") ?? false,
      "the confirm",
    );
    dialogButton("Delete").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') === null, "it to close");
    expect(requested).toContain("DELETE /api/heads-down/routines/triage");
    labelled("Drop Release is out").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the confirm");
    const before = reads("/api/work-streams");
    dialogButton("Drop").click();
    await waitFor(() => reads("/api/work-streams") > before, "the drop");
    expect(sent).toEqual([{ status: "dropped" }]);
  });

  it("opens a routine's and a watch's detail", async () => {
    await open();
    row(host, "triage").click();
    await waitFor(() => host.textContent?.includes("Read the channels.") ?? false, "the routine");
    expect(host.textContent).toContain("every 45m, skip at night, not done in the last 30 days");
    expect(host.textContent).toContain("channels: #eng, #ops");
    expect(host.textContent).toContain("Tools: slack_read_channel");
    row(host, "Release is out").click();
    await waitFor(() => host.textContent?.includes(WATCH.watchCondition) ?? false, "the watch");
    expect(host.textContent).toContain("every 3h until");
    expect(host.textContent).not.toContain("Read the channels.");
    row(host, "notes").click();
    await waitFor(() => detail().includes("ships turned off"), "the shipped");
  });

  const detail = () => host.querySelector('section[aria-label="Details"]')?.textContent ?? "";

  it("warns before turning on a routine that ships off, and shows what it does", async () => {
    await open();
    expect(host.textContent).toContain("need setup or reach other people");
    expect(row(host, "notes").textContent).toContain("Sorts new issues");
    unmount();
    clearResourceCache();
    const mine = { ...ROUTINE, enabled: false, switchedTo: false, lastDoneAt: soon(-180) };
    await open({ routines: { ...ALL.routines, routines: [mine] } });
    expect(host.textContent).not.toContain("need setup or reach other people");
    expect(row(host, "triage").textContent).toContain("you turned it off");
    expect(row(host, "triage").textContent).not.toContain("Sorts new issues");
    row(host, "triage").click();
    await waitFor(() => detail().includes("done 3 hours ago, you turned it off"), "the detail");
  });

  it("marks a watch done, and links the workspaces its last check names", async () => {
    await open({ streams: [{ ...WATCH, waitingOn: `Waits for ${WORKSPACE_ID}` }] });
    await waitFor(
      () => row(host, "Release is out").textContent?.includes("Waits for Billing") ?? false,
      "the name",
    );
    row(host, "Release is out").click();
    await waitFor(() => detail().includes("Waits for Billing"), "the finding");
    expect(host.querySelector(`[title="Open workspace ${WORKSPACE_ID}"]`)).not.toBeNull();
    const before = reads("/api/work-streams");
    labelled("Mark Release is out done").click();
    await waitFor(() => reads("/api/work-streams") > before && detail() === "", "it to close");
    expect(sent).toEqual([{ status: "done" }]);
  });

  it("asks before dropping a half-typed comment on a watch", async () => {
    await open();
    row(host, "Release is out").click();
    await waitFor(() => detail().includes("Add a comment"), "the watch");
    button(host, "Add a comment").click();
    await waitFor(() => host.querySelector("textarea") !== null, "the box");
    type(host, "Ask Sam", "also check the tag");
    await waitFor(() => !button(host, "Send comment").disabled, "the comment to count as typed");
    row(host, "triage").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
    dialogButton("Discard changes").click();
    await waitFor(() => detail().includes("Read the channels."), "the routine");
    // Dropped, so nothing is left to ask about.
    row(host, "Release is out").click();
    await waitFor(() => detail().includes("Add a comment"), "the watch again");
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("asks nothing about a comment on a watch a pass has closed", async () => {
    await open();
    row(host, "Release is out").click();
    await waitFor(() => detail().includes("Add a comment"), "the watch");
    button(host, "Add a comment").click();
    await waitFor(() => host.querySelector("textarea") !== null, "the box");
    type(host, "Ask Sam", "also check the tag");
    sources = { ...ALL, streams: [] };
    sendPassEvent({ type: "changed" });
    await waitFor(() => detail() === "", "the watch to go");
    row(host, "triage").click();
    await waitFor(() => detail().includes("Read the channels."), "the routine");
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("reads everything a pass can change again when one finishes", async () => {
    await open();
    const before = [
      "/api/work-streams",
      "/api/heads-down/routines",
      "/api/scheduled-tasks",
      "/api/heads-down",
    ].map((path) => ({ path, count: reads(path) }));
    sendPassEvent({ type: "pass-finished", passId: "p1", sleepMinutes: 5, nextPassAt: soon(5) });
    for (const { path, count } of before) await waitFor(() => reads(path) > count, path);
  });

  it("reads the lists again when a time it shows passes", async () => {
    await open({
      tasks: { tasks: [{ ...TASK, dueAt: new Date(Date.now() + 2_000).toISOString() }] },
    });
    // Nothing else reads the jobs again, so the second read is the refresh.
    await waitFor(() => listReads() >= 2, "the jobs again", 4_000);
    const since = requested.slice(requested.lastIndexOf("GET /api/jobs/agent-jobs"));
    expect(since).toContain("GET /api/scheduled-tasks");
  });

  it("reads the built-in jobs again when a next run passes, but not for one that runs every minute", async () => {
    const job = ALL.builtIn.jobs[0];
    const due = Date.now() + 2_000;
    await open({
      builtIn: {
        jobs: [
          { ...job, nextRunAt: new Date(due).toISOString() },
          {
            ...job,
            name: "scheduled-tasks",
            schedule: { kind: "interval", everyMs: 0 },
            nextRunAt: new Date(due - 1_000).toISOString(),
          },
        ],
      },
    });
    await waitFor(() => reads("/api/jobs") >= 2, "the built-in jobs again", 4_000);
    expect(Date.now()).toBeGreaterThanOrEqual(due);
  });

  it("reloads the list when a cancelled chat task had already run", async () => {
    await open();
    labelled("Cancel **Check** CI").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the confirm");
    taskGone = true;
    sources = { ...ALL, tasks: { tasks: [] } };
    dialogButton("Cancel").click();
    await waitFor(() => host.textContent?.includes("already ran") ?? false, "why it failed");
    await waitFor(() => !host.querySelector('[aria-label="Cancel **Check** CI"]'), "it to go");
  });

  it("moves focus into what a row opens, and back to the row on close", async () => {
    await open();
    row(host, "triage").click();
    await waitFor(
      () => document.activeElement?.getAttribute("aria-label") === "Details",
      "the pane to take focus",
    );
    button(host, "Close").focus();
    button(host, "Close").click();
    await waitFor(() => document.activeElement === row(host, "triage"), "the row to get it back");
  });

  it("leaves the editor the user moved to alone when an earlier form's save lands", async () => {
    await open();
    for (const fail of [false, true]) {
      await openNew("Watch");
      await waitFor(() => field(host, "Release 2.4 is out") !== null, "the watch form");
      type(host, "Release 2.4 is out", "Deploy done");
      type(host, "acme/web has", "acme/web deployed");
      await waitFor(() => !button(host, "Start watching").disabled, "a complete watch");
      const gate = Promise.withResolvers<void>();
      formGate = gate.promise;
      button(host, "Start watching").click();
      row(host, "Morning sweep").click();
      await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
      dialogButton("Discard changes").click();
      await waitFor(() => field(host, "What this job is for") !== null, "the job");
      type(host, "What this job is for", "edited");
      if (!fail) {
        sources = { ...ALL, streams: [WATCH, { ...WATCH, id: "w2", title: "Deploy done" }] };
      }
      formGate = null;
      writeFailure = fail ? "watch refused" : null;
      gate.resolve();
      if (fail) {
        await waitFor(() => host.textContent?.includes("watch refused") ?? false, "the failure");
      } else {
        // Listed only after the save has decided whether to close the form.
        await waitFor(() => host.textContent?.includes("Deploy done") ?? false, "the new watch");
      }
      expect(field(host, "What this job is for")?.value).toBe("edited");
      writeFailure = null;
      row(host, "triage").click();
      await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
      dialogButton("Discard changes").click();
      await waitFor(() => detail().includes("Read the channels."), "the routine");
    }
  });

  /** Opens New and picks a kind. */
  async function openNew(kind: string) {
    button(host, "New").click();
    await waitFor(() => host.querySelector("fieldset") !== null, "the form");
    [...host.querySelectorAll("fieldset label")]
      .find((l) => l.textContent === kind)
      ?.querySelector("input")
      ?.click();
  }

  it("adds a one-off routine, and shows why one was refused", async () => {
    await open();
    await openNew("Routine");
    await waitFor(() => field(host, "check-release") !== null, "the routine form");
    type(host, "check-release", "check-release");
    type(host, "One line", "Checks the release channel");
    type(host, "slack_read_channel", "slack_read_channel, ");
    type(host, "Read the #releases", "Tell me what shipped.");
    const once = [...host.querySelectorAll<HTMLInputElement>('[name="routine-schedule"]')][1];
    once?.click();
    await waitFor(() => once?.checked === true, "once picked");

    writeFailure = "name taken";
    button(host, "Save routine").click();
    await waitFor(() => host.textContent?.includes("name taken") ?? false, "the refusal");
    writeFailure = null;
    button(host, "Save routine").click();
    await waitFor(() => host.querySelector("fieldset") === null, "the form to close");
    expect(sent[sent.length - 1]).toEqual({
      name: "check-release",
      description: "Checks the release channel",
      once: true,
      tools: ["slack_read_channel"],
      body: "Tell me what shipped.",
    });
  });

  it("returns focus to the kind radio after Keep editing", async () => {
    await open();
    await openNew("Watch");
    await waitFor(() => field(host, "Release 2.4 is out") !== null, "the watch form");
    type(host, "Release 2.4 is out", "Deploy done");
    // Clicked, not focused first: WebKit doesn't focus a pressed control.
    const other = [...host.querySelectorAll<HTMLInputElement>('input[type="radio"]')].find(
      (radio) => !radio.checked,
    ) as HTMLInputElement;
    other.click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
    dialogButton("Keep editing").click();
    await waitFor(() => document.activeElement === other, "focus on the radio");
  });

  it("starts a watch, and asks before dropping what was typed", async () => {
    await open();
    await openNew("Watch");
    await waitFor(() => field(host, "Release 2.4 is out") !== null, "the watch form");
    type(host, "Release 2.4 is out", "Deploy done");
    row(host, "triage").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') !== null, "the prompt");
    dialogButton("Keep editing").click();
    await waitFor(() => host.querySelector('[role="alertdialog"]') === null, "it to close");
    type(host, "acme/web has", "acme/web deployed");
    await waitFor(() => !button(host, "Start watching").disabled, "a complete watch");
    const before = reads("/api/work-streams");
    button(host, "Start watching").click();
    await waitFor(() => reads("/api/work-streams") > before, "the list again");
    expect(requested).toContain("POST /api/work-streams/quick-task");
    expect(sent).toEqual([
      {
        kind: "watch",
        title: "Deploy done",
        focus: "acme/web deployed",
        priority: "medium",
        links: [],
      },
    ]);
  });

  it("reloads the routine files, and says when that fails", async () => {
    await open();
    sources = { ...ALL, routines: { ...ALL.routines, routines: [{ ...ROUTINE, name: "focus" }] } };
    button(host, "Reload files").click();
    await waitFor(() => host.textContent?.includes("focus") ?? false, "the reload");
    expect(requested).toContain("POST /api/heads-down/routines/reload");
    sources = { ...ALL, routines: null };
    await waitFor(() => !button(host, "Reload files").disabled, "the button back");
    button(host, "Reload files").click();
    await waitFor(() => host.textContent?.includes("disk on fire") ?? false, "the failure");

    // A reload that works clears the last one's error, and only one runs at a time.
    sources = ALL;
    const gate = Promise.withResolvers<void>();
    formGate = gate.promise;
    await waitFor(() => !button(host, "Reload files").disabled, "the button back");
    button(host, "Reload files").click();
    await waitFor(() => button(host, "Reload files").disabled, "the button to wait");
    gate.resolve();
    await waitFor(() => !button(host, "Reload files").disabled, "the end");
    expect(host.textContent).not.toContain("disk on fire");
  });

  it("runs a built-in job", async () => {
    await open();
    const before = reads("/api/jobs");
    labelled("Run nightly-recap now").click();
    await waitFor(() => host.textContent?.includes("nightly-recap: ok, done") ?? false, "the end");
    await waitFor(() => reads("/api/jobs") > before, "the list again");
  });
});

afterAll(resetSidecarApi);
