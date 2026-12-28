import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement, useState } from "react";
import {
  ENDS_ONE_TICKET,
  FACTORY_CACHE_KEYS,
  type FactoryConfig,
  type FactoryEvent,
  type FactoryFeedSkip,
  type FactoryRequest,
  type FactoryRun,
  type FactoryRunMetrics,
  type FactoryStep,
  type FactoryTicket,
  type FactoryTiming,
  NOTE_SAVED,
  type PrReview,
} from "../../lib/factory";
import type { ShapingRun } from "../../lib/factoryShaping";
import type { Repo } from "../../lib/repos";
import { clearResourceCache, invalidate } from "../../lib/resourceCache";
import type { FactoryLine } from "../../lib/settings";
import { resetCore, stubCore } from "../../test/coreApi";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetReposApi, stubReposApi } from "../../test/reposApi";
import { STUB_ASSERTION, stubSecurityKey } from "../../test/securityKey";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import FactoryPanel from "./FactoryPanel";
import FactoryRunPage from "./FactoryRunPage";

const REPO = { id: "r1", owner: "acme", repo: "widget" } as Repo;
const OTHER_REPO = { id: "r2", owner: "acme", repo: "gadget" } as Repo;

function line(over: Partial<FactoryLine>): FactoryLine {
  return {
    id: "main",
    name: "Main",
    priority: "normal",
    repos: ["r1"],
    harness: "claude",
    merge: "ask",
    inFlight: { limit: 1, mode: "hold" },
    maxQuestionRounds: 3,
    onVague: "stop",
    gateA: "auto",
    criteriaReview: "on",
    criteriaReviewRounds: 2,
    fixRounds: 2,
    ...over,
  };
}

let lines: FactoryLine[] = [];
let warningAt: number | null = null;

function run(over: Partial<FactoryRun>): FactoryRun {
  return {
    id: "f1",
    repoId: "r1",
    repoOwner: "acme",
    repoName: "widget",
    sourceKind: "github_issue",
    sourceNumber: 7,
    sourceTitle: "Fix the thing",
    sourceUrl: "https://github.com/acme/widget/issues/7",
    sourceKey: null,
    lineId: "main",
    lineName: "Main",
    status: "queued",
    stage: null,
    planningWorkspaceId: null,
    criteria: null,
    refineVerdict: null,
    refineNotes: null,
    tooBig: false,
    gateAPassedBy: null,
    criteriaReviews: [],
    prReviews: [],
    tickets: [],
    shipStage: null,
    githubIdentity: null,
    approvalReviewId: null,
    prReadyAt: null,
    builderIsolation: null,
    openRequestPurpose: null,
    workStreamId: null,
    shippedHeadSha: null,
    pausedAt: null,
    queuedBy: "user",
    awaitingConfirm: false,
    priority: 0,
    position: 1,
    workspaceId: null,
    prNumber: null,
    prUrl: null,
    error: null,
    createdAt: "2026-12-13T10:00:00Z",
    startedAt: null,
    finishedAt: null,
    updatedAt: "2026-12-13T10:00:00Z",
    steps: [],
    ...over,
  };
}

function request(over: Partial<FactoryRequest>): FactoryRequest {
  return {
    id: "q1",
    runId: "f1",
    stepId: "s1",
    kind: "question",
    status: "open",
    title: "Factory question: acme/widget#7",
    body: "Keep the old table?",
    bodySource: "builder",
    purpose: "question",
    checkerNotes: null,
    options: [
      { label: "Keep it", recommended: true },
      { label: "Drop it", recommended: false },
    ],
    answer: null,
    choice: null,
    createdAt: "2026-12-13T10:00:00Z",
    answeredAt: null,
    repoOwner: "acme",
    repoName: "widget",
    sourceNumber: 7,
    sourceTitle: "Fix the thing",
    ...over,
  };
}

let runs: FactoryRun[] = [];
let feedSkips: FactoryFeedSkip[] = [];
let feedSkipReads = 0;
let requests: FactoryRequest[] = [];
let events: FactoryEvent[] = [];
const posts: { path: string; body: unknown }[] = [];
let runsReads = 0;
let config: FactoryConfig = { paused: false, buildTimeoutMinutes: 120 };
const configSaves: FactoryConfig[] = [];
let configSaveFails = false;
/** When set, answering fails with this status. */
let answerStatus: number | null = null;
let unreadNoteIds: string[] = [];
let metrics: FactoryRunMetrics | null = null;
/** How the server answers a note: delivered or not, or a refusal. */
let noteReply: { delivered: boolean } | { error: string } = { delivered: false };

const SIGNED_STATEMENT = JSON.stringify({
  repo: "acme/widget",
  pr: 41,
  head: "abc123",
  base: "main",
});

const json = (value: unknown) =>
  new Response(JSON.stringify(value), { headers: { "content-type": "application/json" } });

stubReposApi({ listRepos: async () => [REPO, OTHER_REPO] });
stubCore({
  core: (async (command: string) => {
    if (command !== "get_settings") throw new Error(`unexpected ${command}`);
    return { factoryLines: lines.length ? lines : null, factoryInFlightWarning: warningAt };
  }) as never,
});
let shapingRuns: ShapingRun[] = [];
let timing: FactoryTiming = { stages: [], slow: [] };

stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    if (method === "POST") {
      posts.push({ path, body: init?.body ? JSON.parse(String(init.body)) : null });
      if (path === "/api/signed-approvals/challenge") {
        return json({
          challengeId: "c1",
          publicKey: { challenge: "abc" },
          statement: SIGNED_STATEMENT,
          pullRequest: { title: "Fix the thing", author: "yarvis[bot]", url: "", draft: true },
        });
      }
      if (path.startsWith("/api/factory/requests/")) {
        if (answerStatus !== null) {
          return new Response(JSON.stringify({ error: "the run already ended" }), {
            status: answerStatus,
            headers: { "content-type": "application/json" },
          });
        }
        requests = requests.filter((q) => path !== `/api/factory/requests/${q.id}/answer`);
      }
      if (path.endsWith("/notes")) {
        return "error" in noteReply
          ? new Response(JSON.stringify(noteReply), {
              status: 400,
              headers: { "content-type": "application/json" },
            })
          : json(noteReply);
      }
      return json({ ok: true, run: run({}) });
    }
    if (path === "/api/factory/requests") return json({ requests });
    if (path === "/api/factory/timing") return json(timing);
    if (path === "/api/factory/feed-skips") {
      feedSkipReads += 1;
      return json({ skips: feedSkips });
    }
    if (path === "/api/factory/config") {
      if (method === "PUT") {
        const sent = JSON.parse(String(init?.body)) as FactoryConfig;
        configSaves.push(sent);
        if (configSaveFails) {
          return new Response(JSON.stringify({ error: "config save failed" }), {
            status: 500,
            headers: { "content-type": "application/json" },
          });
        }
        config = sent;
      }
      return json(config);
    }
    const detail = path.match(/^\/api\/factory\/runs\/([^/]+)$/);
    if (detail) {
      const found = runs.find((r) => r.id === detail[1]);
      if (!found) return new Response("{}", { status: 404 });
      return json({
        run: found,
        events,
        requests: requests.filter((q) => q.runId === found.id),
        unreadNoteIds,
        metrics,
      });
    }
    if (path === "/api/factory/shaping") return json({ runs: shapingRuns });
    if (path === "/api/factory/shaping/s1") {
      return json({ run: shapingRuns[0], doc: { content: null, hash: null, problem: null } });
    }
    runsReads += 1;
    return json({ runs });
  },
});

afterAll(() => {
  resetSidecarApi();
  resetReposApi();
  resetCore();
});

beforeEach(() => {
  clearResourceCache();
  shapingRuns = [];
  timing = { stages: [], slow: [] };
  config = { paused: false, buildTimeoutMinutes: 120 };
  configSaves.length = 0;
  configSaveFails = false;
  posts.length = 0;
  lines = [line({})];
  warningAt = null;
  requests = [];
  feedSkips = [];
  feedSkipReads = 0;
  events = [];
  answerStatus = null;
  unreadNoteIds = [];
  metrics = null;
  noteReply = { delivered: false };
});

function step(over: Partial<FactoryStep>): FactoryStep {
  return {
    id: "s1",
    runId: "f1",
    kind: "build",
    status: "running",
    outcome: null,
    summary: null,
    data: null,
    workspaceId: "w1",
    createdAt: "2026-12-13T10:00:00Z",
    finishedAt: null,
    updatedAt: "2026-12-13T10:00:00Z",
    ...over,
  };
}

function ticket(over: Partial<FactoryTicket>): FactoryTicket {
  return {
    id: "t1",
    repoId: "r1",
    repoOwner: "acme",
    repoName: "widget",
    status: "build",
    criteria: ["Widget one", "Widget two"],
    workspaceId: null,
    prNumber: null,
    prUrl: null,
    shipStage: null,
    builderIsolation: null,
    githubIdentity: null,
    shippedHeadSha: null,
    approved: false,
    markedReady: false,
    error: null,
    replaced: false,
    ...over,
  };
}

const GADGET = { id: "t2", repoId: "r2", repoName: "gadget", criteria: ["Gadget one"] };

/** A run of an accepted plan for two repos. */
function planRun(over: Partial<FactoryRun>): FactoryRun {
  return run({
    sourceKind: "description",
    sourceNumber: null,
    sourceUrl: null,
    sourceTitle: "Link them",
    status: "building",
    stage: "build",
    gateAPassedBy: "auto",
    criteriaAccepted: true,
    ...over,
  });
}

const labelled = (host: HTMLElement, label: string) =>
  host.querySelector(`[aria-label="${label}"]`);

async function typeInto(input: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = input instanceof HTMLTextAreaElement ? HTMLTextAreaElement : HTMLInputElement;
  const setter = Object.getOwnPropertyDescriptor(proto.prototype, "value")?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
  await waitFor(() => input.value === value, "the typed text");
}

const timeLimit = (host: HTMLElement) =>
  [...host.querySelectorAll("label")]
    .find((l) => l.textContent?.includes("Time limit (min)"))
    ?.querySelector("input");

/** A run's page, as opening its card shows it. */
function runPage(
  runId = "f1",
  over: { onOpenWorkspace?: (id: string) => void; onOpenHeadsDown?: () => void } = {},
) {
  return createElement(FactoryRunPage, {
    runId,
    onBack: () => {},
    onOpenWorkspace: over.onOpenWorkspace ?? (() => {}),
    onOpenHeadsDown: over.onOpenHeadsDown ?? (() => {}),
    onChanged: async () => {},
  });
}

const panelProps = { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} };

/** The panel, asked for a run through the function it hands to `onAsk`. */
function RequestHost({ onAsk }: { onAsk: (request: (id: string) => void) => void }) {
  const [requestedRunId, setRequested] = useState<string | null>(null);
  onAsk(setRequested);
  return createElement(FactoryPanel, { ...panelProps, requestedRunId });
}

describe("FactoryPanel", () => {
  it("puts each run on its line's lane, in its stage's column, saying what it waits on", async () => {
    lines = [line({}), line({ id: "other", name: "Other", repos: ["r2"] })];
    runs = [
      run({ id: "b", status: "building", stage: "build", sourceTitle: "Being built" }),
      run({
        id: "x",
        status: "building",
        stage: "build",
        sourceTitle: "Being fixed",
        prReviews: [{ round: 1, verdict: "fix" } as PrReview],
      }),
      run({
        id: "g",
        lineId: "other",
        lineName: "Other",
        status: "building",
        stage: "gate_a",
        sourceTitle: "At the gate",
      }),
      run({
        id: "p",
        status: "pr_open",
        shipStage: "ci",
        prNumber: 41,
        prUrl: "https://github.com/acme/widget/pull/41",
        sourceTitle: "Shipping it",
      }),
    ];
    requests = [request({ id: "q9", runId: "g", kind: "gate", purpose: "gate" })];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Gate A: you") ?? false, "the board");
    const cell = (laneName: string, column: string) =>
      host
        .querySelector(`section[aria-label="${laneName} line"]`)
        ?.querySelector(`ul[aria-label="${column}"]`)?.textContent ?? "";
    expect(cell("Main", "Building")).toContain("Being built");
    expect(cell("Main", "Building")).toContain("Builder working");
    expect(cell("Main", "Fix rounds")).toContain("Builder fixing, round 1");
    expect(cell("Other", "Gate A")).toContain("At the gate");
    expect(cell("Other", "Gate A")).toContain("Gate A: you");
    expect(cell("Main", "Shipping")).toContain("PR #41");
    unmount();
  });

  it("lists what a line's feeder passed over, and why", async () => {
    lines = [
      line({
        id: "self-improve",
        name: "Self improve",
        feeder: { kind: "github-issues", repo: "r1", authorIds: [7], keepQueued: 2, labels: [] },
      }),
    ];
    runs = [];
    feedSkips = [
      {
        lineId: "self-improve",
        repoId: "r1",
        number: 12,
        title: "Someone else's idea",
        reason: "opened by someone not on the feeder's author list",
        seenAt: "2026-12-13T10:00:00Z",
      },
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(
      () => host.textContent?.includes("Passed over by feeders (1)") ?? false,
      "the skip list",
    );
    const listed = host.querySelector('[data-feed-skips="self-improve"]')?.textContent ?? "";
    expect(listed).toContain("#12");
    expect(listed).toContain("Someone else's idea");
    expect(listed).toContain("opened by someone not on the feeder's author list");
    unmount();
  });

  it("doesn't ask for feeder skips when no line has a feeder", async () => {
    runs = [run({ sourceTitle: "Queued by hand" })];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Queued by hand") ?? false, "the board");
    expect(feedSkipReads).toBe(0);
    expect(host.textContent).not.toContain("Passed over by feeders");
    unmount();
  });

  it("opens a run's page from its card and comes back", async () => {
    runs = [run({ status: "building", stage: "build", sourceTitle: "Being built" })];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Being built") ?? false, "the board");
    [...host.querySelectorAll("button")].find((b) => b.title === "Being built")?.click();
    await waitFor(() => host.textContent?.includes("← Factory") ?? false, "the run page");
    expect(host.querySelector("h1")?.textContent).toBe("Being built");
    [...host.querySelectorAll("button")].find((b) => b.textContent === "← Factory")?.click();
    await waitFor(() => host.textContent?.includes("Issue number") ?? false, "the board again");
    unmount();
  });

  it("opens a shaping run, and leaves it for the run a bell item asks for", async () => {
    runs = [run({ status: "building", stage: "build", sourceTitle: "From the bell" })];
    shapingRuns = [
      {
        id: "s1",
        kind: "pitch",
        title: "Faster refunds",
        pitch: "Refunds take days.",
        status: "done",
        workspaceId: null,
        workspaceStatus: null,
        workspaceError: null,
        createdAt: "2026-12-21T10:00:00Z",
        finishedAt: "2026-12-21T11:00:00Z",
      },
    ];
    let ask: (id: string) => void = () => {};
    const { host, unmount } = await mountForInteraction(
      createElement(RequestHost, {
        onAsk: (request) => {
          ask = request;
        },
      }),
    );
    const listed = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("Faster refunds"));
    await waitFor(() => listed() !== undefined, "the shaping run in the list");
    listed()?.click();
    await waitFor(() => host.textContent?.includes("Refunds take days.") ?? false, "its page");
    ask("f1");
    await waitFor(() => host.querySelector("h1")?.textContent === "From the bell", "the run page");
    unmount();
  });

  it("opens the run a bell item asked for", async () => {
    runs = [run({ status: "building", stage: "build", sourceTitle: "From the bell" })];
    let consumed = 0;
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, {
        onOpenWorkspace: () => {},
        onOpenHeadsDown: () => {},
        requestedRunId: "f1",
        onRequestConsumed: () => {
          consumed += 1;
        },
      }),
    );
    await waitFor(() => host.querySelector("h1")?.textContent === "From the bell", "the run page");
    expect(consumed).toBe(1);
    unmount();
  });

  it("queues the issue number on the chosen line, offering only that line's repos", async () => {
    runs = [];
    lines = [line({}), line({ id: "gadgets", name: "Gadgets", repos: ["r2"] })];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const selects = () => [...host.querySelectorAll("select")];
    await waitFor(() => (selects()[1]?.options.length ?? 0) > 0, "the repo list");
    const [linePicker, repoPicker] = selects();
    if (!linePicker || !repoPicker) throw new Error("no pickers");
    expect([...repoPicker.options].map((o) => o.textContent)).toEqual(["acme/widget"]);
    linePicker.value = "gadgets";
    linePicker.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(
      () => [...(selects()[1]?.options ?? [])].map((o) => o.value).join() === "r2",
      "the repos of the picked line",
    );
    const input = host.querySelector<HTMLInputElement>("input[placeholder='123']");
    if (!input) throw new Error("no issue input");
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
    setter?.call(input, "12");
    input.dispatchEvent(new Event("input", { bubbles: true }));
    await waitFor(() => input.value === "12", "the typed number");
    const readsBefore = runsReads;
    input.closest("form")?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await waitFor(() => posts.length === 1, "the queue request");
    expect(posts[0]).toEqual({
      path: "/api/factory/runs",
      body: { lineId: "gadgets", repoId: "r2", number: 12 },
    });
    await waitFor(() => runsReads > readsBefore, "the list re-read after queueing");
    unmount();
  });

  it("queues a description when the ticket has no issue", async () => {
    runs = [];
    lines = [line({})];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const selects = () => [...host.querySelectorAll("select")];
    // The shaping form above it has a text box and a submit of its own.
    const queueForm = () => selects()[0]?.closest("form");
    await waitFor(() => (selects()[1]?.options.length ?? 0) > 0, "the repo list");
    const kindPicker = selects()[2];
    if (!kindPicker) throw new Error("no ticket kind picker");
    kindPicker.value = "description";
    kindPicker.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => queueForm()?.querySelector("textarea") != null, "the description box");
    const title = host.querySelector<HTMLInputElement>("input[placeholder='What to build']");
    const text = queueForm()?.querySelector("textarea");
    if (!title || !text) throw new Error("no description fields");
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(
      title,
      "Add a dark theme",
    );
    title.dispatchEvent(new Event("input", { bubbles: true }));
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set?.call(
      text,
      "People read at night.",
    );
    text.dispatchEvent(new Event("input", { bubbles: true }));
    await waitFor(() => title.value === "Add a dark theme", "the typed title");
    queueForm()?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await waitFor(() => posts.length === 1, "the queue request");
    expect(posts[0]).toEqual({
      path: "/api/factory/runs",
      body: {
        lineId: "main",
        repoId: "r1",
        title: "Add a dark theme",
        description: "People read at night.",
      },
    });
    await waitFor(() => title.value === "", "the cleared form");
    unmount();
  });

  it("names a description run by its repo and short id, with no issue number", async () => {
    runs = [
      run({
        id: "1a2b3c4d-5e6f",
        sourceKind: "description",
        sourceNumber: null,
        sourceUrl: null,
      }),
      run({ id: "f2", sourceNumber: 7 }),
    ];
    lines = [line({})];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(
      () => host.textContent?.includes("widget description 1a2b3c4d") ?? false,
      "the card",
    );
    expect(host.textContent).not.toContain("#null");
    expect(host.textContent).not.toContain("1a2b3c4d-5e6f");
    expect(host.textContent).toContain("widget#7");
    unmount();
  });

  it("links an issue run's page to its issue, and names a description run without a link", async () => {
    runs = [
      run({}),
      run({
        id: "1a2b3c4d-5e6f",
        sourceKind: "description",
        sourceNumber: null,
        sourceUrl: null,
      }),
    ];
    lines = [line({})];
    const issuePage = await mountForInteraction(runPage("f1"));
    await waitFor(
      () => issuePage.host.textContent?.includes("acme/widget#7") ?? false,
      "the issue link",
    );
    const link = issuePage.host.querySelector<HTMLAnchorElement>(
      "a[href='https://github.com/acme/widget/issues/7']",
    );
    expect(link?.textContent).toBe("acme/widget#7");
    issuePage.unmount();

    const descriptionPage = await mountForInteraction(runPage("1a2b3c4d-5e6f"));
    await waitFor(
      () => descriptionPage.host.textContent?.includes("acme/widget description 1a2b3c4d") ?? false,
      "the description's name",
    );
    expect(descriptionPage.host.querySelector("a[href*='github.com']")).toBeNull();
    descriptionPage.unmount();
  });

  it("keeps Queue off until the ticket has an issue number or a title", async () => {
    runs = [];
    lines = [line({})];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const selects = () => [...host.querySelectorAll("select")];
    // The shaping form above it has a text box and a submit of its own.
    const queueForm = () => selects()[0]?.closest("form");
    const submit = () => queueForm()?.querySelector<HTMLButtonElement>("button[type='submit']");
    await waitFor(() => (selects()[1]?.options.length ?? 0) > 0, "the repo list");
    expect(submit()?.disabled).toBe(true);
    expect(queueForm()?.querySelector("textarea")).toBeNull();

    const number = host.querySelector<HTMLInputElement>("input[placeholder='123']");
    if (!number) throw new Error("no issue input");
    await typeInto(number, "12");
    await waitFor(() => submit()?.disabled === false, "Queue on with a number");

    const kindPicker = selects()[2];
    if (!kindPicker) throw new Error("no ticket kind picker");
    kindPicker.value = "description";
    kindPicker.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => queueForm()?.querySelector("textarea") != null, "the description box");
    expect(submit()?.disabled).toBe(true);

    const title = host.querySelector<HTMLInputElement>("input[placeholder='What to build']");
    if (!title) throw new Error("no title input");
    await typeInto(title, "   ");
    expect(submit()?.disabled).toBe(true);
    await typeInto(title, "Add a dark theme");
    await waitFor(() => submit()?.disabled === false, "Queue on with a title");

    const picker = selects()[2];
    if (!picker) throw new Error("no ticket kind picker");
    picker.value = "issue";
    picker.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => queueForm()?.querySelector("textarea") === null, "the issue form again");
    expect(submit()?.disabled).toBe(false);
    unmount();
  });

  it("shows each line's building count against its limit, amber past the warning", async () => {
    lines = [line({}), line({ id: "busy", name: "Busy", inFlight: { limit: 1, mode: "warn" } })];
    warningAt = 2;
    runs = [
      run({ id: "a", status: "building" }),
      run({ id: "b", status: "building", lineId: "busy", lineName: "Busy" }),
      run({ id: "c", status: "building", lineId: "busy", lineName: "Busy" }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("3 building") ?? false, "the counts");
    expect(host.textContent).toContain("Main: 1/1");
    expect(host.textContent).toContain("Busy: 2/1 (warn)");
    const total = [...host.querySelectorAll("span")].find((s) =>
      s.textContent?.startsWith("3 building"),
    );
    expect(total?.className).toContain("text-amber-400");
    unmount();
  });

  it("counts a shipping run outside the building total and its line's count", async () => {
    lines = [line({})];
    warningAt = null;
    runs = [
      run({ id: "a", status: "building" }),
      run({ id: "b", status: "pr_open", shipStage: "ci", prNumber: 5 }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("1 building") ?? false, "the counts");
    expect(host.textContent).toContain("Main: 1/1");
    expect(host.textContent).not.toContain("2 building");
    expect(host.textContent).toContain("Ship stream: CI");
    unmount();
  });

  it("asks for a line in Settings when there are none", async () => {
    lines = [];
    runs = [];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(
      () => host.textContent?.includes("Add a factory line in Settings") ?? false,
      "the prompt to add a line",
    );
    const submit = host.querySelector<HTMLButtonElement>("button[type='submit']");
    expect(submit?.disabled).toBe(true);
    unmount();
  });

  it("shows a run's steps with their workspaces, its ship stream and its timeline", async () => {
    runs = [
      run({
        status: "pr_open",
        shipStage: "ci",
        workStreamId: "ws1",
        steps: [
          step({
            status: "done",
            outcome: "done",
            summary: "Added the index and a test.",
            workspaceId: "w1",
          }),
        ],
      }),
    ];
    events = [
      { id: "e1", runId: "f1", kind: "queued", detail: null, createdAt: "2026-12-13T09:00:00Z" },
      {
        id: "e2",
        runId: "f1",
        kind: "pr_open",
        detail: "PR #41",
        createdAt: "2026-12-13T11:00:00Z",
      },
    ];
    requests = [
      request({
        status: "answered",
        choice: "Keep it",
        answer: "and add an index",
        answeredVia: "chat",
        createdAt: "2026-12-13T10:00:00Z",
        answeredAt: "2026-12-13T10:30:00Z",
      }),
    ];
    const opened: string[] = [];
    let headsDown = 0;
    const { host, unmount } = await mountForInteraction(
      runPage("f1", {
        onOpenWorkspace: (id) => opened.push(id),
        onOpenHeadsDown: () => {
          headsDown += 1;
        },
      }),
    );
    await waitFor(
      () => host.textContent?.includes("Added the index and a test.") ?? false,
      "the step's summary",
    );
    [...host.querySelectorAll("button")].find((b) => b.textContent === "Open workspace")?.click();
    expect(opened).toEqual(["w1"]);
    const stream = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Ship stream"),
    );
    stream?.click();
    expect(headsDown).toBe(1);
    // Each entry after its relative time, which depends on today.
    const timeline = [...host.querySelectorAll("ol li")].map((li) =>
      (li.textContent ?? "").slice((li.querySelector("span")?.textContent ?? "").length + 1),
    );
    expect(timeline).toEqual([
      "Queued",
      "Asked you: Factory question: acme/widget#7",
      "You answered (through the assistant): Factory question: acme/widget#7: Keep it — and add an index",
      "PR passed review: PR #41",
    ]);
    // Answered requests aren't offered to answer again.
    expect(host.textContent).not.toContain("Waiting on you");
    unmount();
  });

  it("answers an open request with one of its options", async () => {
    runs = [run({ status: "building" })];
    requests = [request({})];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Waiting on you (1)") ?? false, "the request");
    expect(host.textContent).toContain("The builder asks:");
    expect(host.textContent).toContain("Keep the old table?");
    const keep = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Keep it"),
    );
    keep?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]).toEqual({
      path: "/api/factory/requests/q1/answer",
      body: { choice: "Keep it" },
    });
    await waitFor(
      () => !(host.textContent?.includes("Waiting on you") ?? true),
      "the request gone after answering",
    );
    unmount();
  });

  it("works through the requests one at a time, keeping the one on screen", async () => {
    runs = [run({ status: "building" })];
    const first = request({ id: "q1", title: "First question", holdsUp: 3 });
    const second = request({ id: "q2", title: "Second question", holdsUp: 1 });
    const third = request({ id: "q3", title: "Third question", holdsUp: 1 });
    const fourth = request({ id: "q4", title: "Fourth question" });
    requests = [first, second, third];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const press = (text: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === text)?.click();
    const shown = () =>
      [first, second, third, fourth]
        .map((r) => r.title)
        .filter((title) => host.textContent?.includes(title));
    await waitFor(() => shown().length === 3, "every request");
    expect(host.textContent).toContain("Holds up 3 tickets");

    press("Work through what's on me");
    await waitFor(() => shown().join() === "First question", "only the first");
    press("Skip");
    await waitFor(() => shown().join() === "Second question", "the next one");

    // Another request moves ahead of it on the next read.
    requests = [third, first, second, fourth];
    invalidate(FACTORY_CACHE_KEYS.requests);
    await waitFor(() => host.textContent?.includes("on you (4)") ?? false, "the re-read");
    expect(shown()).toEqual(["Second question"]);

    press("Skip");
    await waitFor(() => shown().join() === "Third question", "the last one");
    press("Skip");
    await waitFor(() => host.textContent?.includes("Fourth question") ?? false, "the new one");
    press("Skip");
    await waitFor(() => shown().length === 4, "the whole list once none is left");
    const fifth = request({ id: "q5", title: "Fifth question" });
    requests = [...requests, fifth];
    invalidate(FACTORY_CACHE_KEYS.requests);
    await waitFor(() => host.textContent?.includes(fifth.title) ?? false, "a later request");
    expect(shown()).toHaveLength(4);
    unmount();
  });

  it("brings up the next request once one is answered, with its buttons off at first", async () => {
    runs = [run({ status: "building" })];
    const options = [{ label: "Keep it", recommended: true }];
    requests = [
      request({ id: "q1", title: "First question", options }),
      request({ id: "q2", title: "Second question", options }),
      request({ id: "q3", title: "Third question", options }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const button = (text: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith(text));
    const showing = (title: string) => host.textContent?.includes(title) ?? false;
    await waitFor(() => button("Work through") !== undefined, "the walk button");
    button("Work through")?.click();
    await waitFor(() => !showing("Second question"), "only the first");
    await waitFor(() => button("Keep it")?.disabled === false, "the first one's buttons");
    button("Keep it")?.click();

    await waitFor(() => showing("Second question"), "the next request");
    expect(button("Keep it")?.disabled).toBe(true);
    expect(showing("Third question")).toBe(false);
    expect(posts.map((p) => p.path)).toEqual(["/api/factory/requests/q1/answer"]);

    button("Show all")?.click();
    await waitFor(() => showing("Third question"), "the whole list");
    expect(button("Work through")).toBeDefined();
    unmount();
  });

  it("approves a PR with a security key's signature when the repo requires one", async () => {
    const key = stubSecurityKey();
    stubReposApi({ listRepos: async () => [{ ...REPO, requireSignedApproval: true }] });
    runs = [run({ status: "pr_open", githubIdentity: "app", prNumber: 41 })];
    requests = [
      request({
        kind: "escalation",
        purpose: "approve_pr",
        options: [
          { label: "Approve", recommended: true },
          { label: "Fail the run", recommended: false },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const button = (text: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith(text));
    try {
      await waitFor(() => button("Approve") !== undefined, "the request");
      button("Approve")?.click();
      await waitFor(() => button("Sign and approve") !== undefined, "the signing dialog");
      expect(host.textContent).toContain("acme/widget #41");
      expect(posts.map((p) => p.path)).toEqual(["/api/signed-approvals/challenge"]);

      button("Sign and approve")?.click();
      await waitFor(() => posts.length === 2, "the answer");
      expect(posts[1]).toEqual({
        path: "/api/factory/requests/q1/answer",
        body: {
          choice: "Approve",
          signature: {
            challengeId: "c1",
            statement: SIGNED_STATEMENT,
            assertion: STUB_ASSERTION,
          },
        },
      });
      await waitFor(() => host.querySelector('[role="dialog"]') === null, "the dialog closed");
    } finally {
      unmount();
      key.restore();
      stubReposApi({ listRepos: async () => [REPO, OTHER_REPO] });
    }
  });

  it("signs for the PR of the ticket the request is about", async () => {
    const key = stubSecurityKey();
    stubReposApi({
      listRepos: async () => [REPO, { ...OTHER_REPO, requireSignedApproval: true }],
    });
    runs = [
      planRun({
        status: "pr_open",
        stage: null,
        prNumber: 41,
        tickets: [
          ticket({ status: "pr_open", prNumber: 41 }),
          ticket({ ...GADGET, status: "pr_open", prNumber: 9 }),
        ],
      }),
    ];
    requests = [
      request({
        ticketId: "t2",
        repoOwner: OTHER_REPO.owner,
        repoName: OTHER_REPO.repo,
        runTickets: 2,
        kind: "gate",
        purpose: "approve_pr",
        options: [
          { label: "Approve", recommended: true },
          { label: "Fail the run", recommended: false },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const button = (text: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === text);
    try {
      await waitFor(() => button("Approve (recommended)") !== undefined, "the request");
      expect(host.textContent).toContain(ENDS_ONE_TICKET);
      button("Approve (recommended)")?.click();
      await waitFor(() => button("Sign and approve") !== undefined, "the signing dialog");
      expect(posts[0].body).toMatchObject({ number: 9 });
    } finally {
      unmount();
      key.restore();
      stubReposApi({ listRepos: async () => [REPO, OTHER_REPO] });
    }
  });

  it("approves a PR without a key when the repo doesn't require one", async () => {
    runs = [run({ status: "pr_open", githubIdentity: "app", prNumber: 41 })];
    requests = [
      request({
        kind: "escalation",
        purpose: "approve_pr",
        options: [{ label: "Approve", recommended: true }],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Waiting on you (1)") ?? false, "the request");
    [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Approve"))?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]?.body).toEqual({ choice: "Approve" });
    await waitFor(
      () => !(host.textContent?.includes("Waiting on you") ?? true),
      "the request gone after answering",
    );
    unmount();
  });

  it("sends a free-text answer to a question", async () => {
    runs = [run({ status: "building" })];
    requests = [request({ options: [] })];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const answerBox = () => host.querySelector<HTMLInputElement>("input[aria-label='Your answer']");
    await waitFor(() => answerBox() !== null, "the answer box");
    const input = answerBox();
    if (!input) throw new Error("no answer box");
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
    setter?.call(input, "Drop it, nothing reads it");
    input.dispatchEvent(new Event("input", { bubbles: true }));
    await waitFor(() => input.value === "Drop it, nothing reads it", "the typed answer");
    input.form?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]).toEqual({
      path: "/api/factory/requests/q1/answer",
      body: { answer: "Drop it, nothing reads it" },
    });
    unmount();
  });

  it("labels a step's report and the builder's summary", async () => {
    runs = [
      run({
        status: "building",
        workspaceId: "w1",
        steps: [
          step({ status: "waiting", outcome: "blocked", summary: "CI secrets are missing." }),
        ],
      }),
      run({
        id: "f2",
        status: "pr_open",
        workspaceId: "w2",
        steps: [step({ id: "s2", runId: "f2", status: "done", summary: "A PR was linked." })],
      }),
    ];
    const first = await mountForInteraction(runPage("f1"));
    await waitFor(() => first.host.textContent?.includes("CI secrets") ?? false, "the steps");
    expect(first.host.textContent).toContain("(reported blocked)");
    expect(first.host.textContent).toContain(": the builder says CI secrets are missing.");
    first.unmount();
    // A summary the app wrote isn't put in the builder's mouth.
    const second = await mountForInteraction(runPage("f2"));
    await waitFor(() => second.host.textContent?.includes("A PR was linked") ?? false, "the steps");
    expect(second.host.textContent).toContain(": A PR was linked.");
    expect(second.host.textContent).not.toContain("the builder says A PR was linked.");
    second.unmount();
  });

  it("answers an escalation only by picking an option", async () => {
    runs = [run({ status: "building" })];
    requests = [
      request({
        kind: "escalation",
        title: "Factory build needs you: acme/widget#7",
        body: "The builder ended 2 turns without reporting.",
        bodySource: "app",
        purpose: "unreported",
        options: [
          { label: "Continue the build", recommended: true },
          { label: "Fail the run", recommended: false },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const note = () =>
      host.querySelector<HTMLInputElement>("input[aria-label='A note for the session']");
    await waitFor(() => note() !== null, "the escalation");
    expect(host.textContent).not.toContain("The builder says:");
    const input = note();
    if (!input) throw new Error("no note box");
    await typeInto(input, "Check the CI log");
    input.form?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    expect(posts).toEqual([]);

    const proceed = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Continue the build"),
    );
    proceed?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]).toEqual({
      path: "/api/factory/requests/q1/answer",
      body: { choice: "Continue the build", answer: "Check the CI log" },
    });
    unmount();
  });

  it("labels a blocked report's body as the builder's", async () => {
    runs = [run({ status: "building" })];
    requests = [
      request({
        kind: "escalation",
        title: "Factory build blocked: acme/widget#7",
        body: "CI secrets are missing.",
        purpose: "blocked",
        options: [{ label: "Continue the build", recommended: true }],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("The builder says:") ?? false, "the label");
    unmount();
  });

  it("shows a refining run's stage, its planner and its criteria as the planner's", async () => {
    runs = [
      run({
        status: "building",
        stage: "refine",
        planningWorkspaceId: "p1",
        sourceTitle: "Being planned",
        steps: [step({ kind: "refine", workspaceId: "p1" })],
      }),
      run({
        id: "f2",
        status: "building",
        stage: "gate_a",
        planningWorkspaceId: "p2",
        criteria: ["The page lists devices", "An empty list says so"],
        refineVerdict: "too_big",
        refineNotes: "Split the API from the UI.",
        tooBig: true,
        steps: [
          step({
            id: "s2",
            runId: "f2",
            kind: "refine",
            status: "done",
            outcome: "done",
            summary: "Wrote two criteria.",
          }),
        ],
      }),
    ];
    const opened: string[] = [];
    const first = await mountForInteraction(
      runPage("f1", { onOpenWorkspace: (id: string) => opened.push(id) }),
    );
    await waitFor(() => first.host.textContent?.includes("Being planned") ?? false, "the run");
    expect(first.host.textContent).toContain("Refining");
    const planner = [...first.host.querySelectorAll("button")].find(
      (b) => b.textContent === "Open workspace",
    );
    planner?.click();
    expect(opened).toEqual(["p1"]);
    first.unmount();

    const second = await mountForInteraction(runPage("f2"));
    const text = () => second.host.textContent ?? "";
    await waitFor(() => text().includes("Criteria to approve"), "the run");
    expect(text()).toContain("Too big for one PR");
    expect(text()).toContain("Acceptance criteria, as the planner wrote them");
    expect(text()).toContain("too big for one PR)");
    expect(text()).toContain("The page lists devices");
    expect(text()).toContain("The planner's notes: Split the API from the UI.");
    expect(text()).toContain(": the planner says Wrote two criteria.");
    second.unmount();
  });

  it("shows the criteria checker's rounds as its words, and its step as the app's", async () => {
    runs = [
      run({
        status: "building",
        stage: "criteria_review",
        planningWorkspaceId: "p1",
        criteria: ["The page lists devices"],
        sourceTitle: "Being checked",
        steps: [
          step({
            id: "s2",
            kind: "criteria_review",
            status: "done",
            summary: "The criteria checker asked for changes (1 found).",
          }),
        ],
        criteriaReviews: [
          {
            id: "r1",
            runId: "f1",
            stepId: "s2",
            round: 1,
            agentRunId: "a1",
            verdict: "revise",
            problems: [{ kind: "missing", criterion: 1, detail: "Nothing covers an empty list." }],
            criteria: ["The page lists devices"],
            needsHuman: null,
            needsHumanReason: null,
            evidence: null,
            checkoutDirty: true,
            error: null,
            createdAt: "2026-12-13T10:00:00Z",
            finishedAt: "2026-12-13T10:01:00Z",
          },
          {
            id: "r2",
            runId: "f1",
            stepId: "s3",
            round: 2,
            agentRunId: "a2",
            verdict: null,
            problems: null,
            criteria: ["The page lists devices"],
            needsHuman: null,
            needsHumanReason: null,
            evidence: null,
            checkoutDirty: false,
            error: "timed out after 900s",
            createdAt: "2026-12-13T10:05:00Z",
            finishedAt: "2026-12-13T10:20:00Z",
          },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Being checked") ?? false, "the run");
    expect(host.textContent).toContain("Checking criteria");
    expect(host.textContent).toContain("Criteria check, round 1: the checker asked for changes");
    expect(host.textContent).toContain(
      "The checker says (missing, criterion 1): Nothing covers an empty list.",
    );
    expect(host.textContent).toContain("the planner's checkout had uncommitted changes");
    // A failed attempt says so without the run's own error text.
    expect(host.textContent).toContain("Criteria check, round 2: the check failed");
    expect(host.textContent).not.toContain("timed out after 900s");
    expect(host.textContent).toContain(
      "Criteria check done: The criteria checker asked for changes (1 found).",
    );
    expect(host.textContent).not.toContain("says The criteria checker");
    unmount();
  });

  for (const [gate, stage, purpose] of [
    ["A", "gate_a", "gate"],
    ["B", "gate_b", "gate_b"],
  ] as const)
    it(`answers gate ${gate}, and sends the plan back only with a note`, async () => {
      runs = [run({ status: "building", stage })];
      requests = [
        request({
          kind: "gate",
          stepId: null,
          title: "Factory criteria to approve: acme/widget#7",
          body: "Verdict: complete\n\nAcceptance criteria:\n1. The page lists devices",
          bodySource: "planner",
          purpose,
          options: [
            { label: "Approve", recommended: true },
            { label: "Send back", recommended: false },
            { label: "Fail the run", recommended: false },
          ],
        }),
      ];
      const { host, unmount } = await mountForInteraction(
        createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
      );
      await waitFor(() => host.textContent?.includes("The planner wrote:") ?? false, "the gate");
      const buttonNamed = (label: string) =>
        [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith(label));
      expect(buttonNamed("Send back")?.disabled).toBe(true);
      const input = host.querySelector<HTMLInputElement>(
        "input[aria-label='A note for the session']",
      );
      if (!input) throw new Error("no note box");
      expect(input.placeholder).toContain("needed to send back");
      await typeInto(input, "Cover the empty state");
      await waitFor(() => buttonNamed("Send back")?.disabled === false, "Send back enabled");
      buttonNamed("Send back")?.click();
      await waitFor(() => posts.length === 1, "the answer");
      expect(posts[0]).toEqual({
        path: "/api/factory/requests/q1/answer",
        body: { choice: "Send back", answer: "Cover the empty state" },
      });
      unmount();
    });

  it("gives a session's question with a 'Send back' button no gate behaviour", async () => {
    runs = [run({ status: "building" })];
    requests = [
      request({
        options: [
          { label: "Send back", recommended: false },
          { label: "Answer and refine again", recommended: false },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Waiting on you (1)") ?? false, "the request");
    const buttonNamed = (label: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith(label));
    expect(buttonNamed("Send back")?.disabled).toBe(false);
    expect(buttonNamed("Answer and refine again")?.disabled).toBe(false);
    buttonNamed("Send back")?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]?.body).toEqual({ choice: "Send back" });
    unmount();
  });

  it("refines again on a vague ticket only with the user's words", async () => {
    runs = [run({ status: "building" })];
    requests = [
      request({
        kind: "escalation",
        purpose: "vague_refine",
        bodySource: "app",
        title: "Factory ticket too vague: acme/widget#7",
        body: "The planner could not tell what to build.",
        options: [
          { label: "Answer and refine again", recommended: true },
          { label: "Fail the run", recommended: false },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const note = () =>
      host.querySelector<HTMLInputElement>("input[aria-label='A note for the session']");
    await waitFor(() => note() !== null, "the escalation");
    const refine = () =>
      [...host.querySelectorAll("button")].find((b) =>
        b.textContent?.startsWith("Answer and refine again"),
      );
    expect(refine()?.disabled).toBe(true);
    const input = note();
    if (!input) throw new Error("no note box");
    expect(input.placeholder).toContain("needed to refine again");
    await typeInto(input, "It is the devices page");
    await waitFor(() => refine()?.disabled === false, "refine again enabled");
    refine()?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]?.body).toEqual({
      choice: "Answer and refine again",
      answer: "It is the devices page",
    });
    unmount();
  });

  it("keeps a time limit being typed when a reload brings another saved one", async () => {
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const limit = () => timeLimit(host);
    await waitFor(() => limit()?.value === "120", "the saved limit");

    for (const saved of [90, 75]) {
      config = { paused: false, buildTimeoutMinutes: saved };
      invalidate(FACTORY_CACHE_KEYS.config);
      await waitFor(() => limit()?.value === String(saved), "the new saved limit");
    }

    const input = limit();
    if (!input) throw new Error("no time limit");
    await typeInto(input, "45");
    // Paused as well, so the page shows when the reload has landed.
    config = { paused: true, buildTimeoutMinutes: 60 };
    invalidate(FACTORY_CACHE_KEYS.config);
    await waitFor(() => host.textContent?.includes("Resume factory") ?? false, "the reload");
    expect(limit()).toBe(input);
    expect(input.value).toBe("45");
    unmount();
  });

  it("shows the time limit as saved, and the saved one again when a save fails", async () => {
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => timeLimit(host)?.value === "120", "the saved limit");
    const input = timeLimit(host);
    if (!input) throw new Error("no time limit");
    const leave = () => input.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));

    await typeInto(input, "090");
    leave();
    await waitFor(() => input.value === "90", "the number as saved");
    await waitFor(() => config.buildTimeoutMinutes === 90, "the save");

    await typeInto(input, "2");
    leave();
    await waitFor(() => input.value === "90", "the saved limit back, as 2 is too low");

    configSaveFails = true;
    await typeInto(input, "45");
    leave();
    await waitFor(() => host.textContent?.includes("config save failed") ?? false, "the error");
    await waitFor(() => input.value === "90", "the saved limit back");
    expect(configSaves.map((c) => c.buildTimeoutMinutes)).toEqual([90, 45]);
    unmount();
  });

  it("writes out what a request's text hides, and warns of it", async () => {
    runs = [];
    requests = [
      request({
        sourceTitle: "Fix\u200D it",
        body: "Keep\u200B it? <!-- psst -->",
        purpose: "gate",
        checkerNotes: "Fine\u202E",
        options: [{ label: "Keep\u2060 it", recommended: false }],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(
      () => host.textContent?.includes("Keep⟦U+200B⟧ it? <!-- psst -->") ?? false,
      "the body",
    );
    expect(host.textContent).toContain("Fix⟦U+200D⟧ it");
    expect(host.textContent).toContain("Fine⟦U+202E⟧");
    expect([...host.querySelectorAll("button")].map((b) => b.textContent)).toContain(
      "Keep⟦U+2060⟧ it",
    );
    const one = "has 1 invisible or direction-changing character(s)";
    expect([...host.querySelectorAll("[role=alert]")].map((a) => a.textContent)).toEqual([
      `The ticket's title ${one}.`,
      `This ${one}, 1 HTML comment(s).`,
      `This ${one}.`,
      `The text on the buttons below ${one}.`,
    ]);

    // The server matches the answer against the label as it was written.
    [...host.querySelectorAll("button")].find((b) => b.textContent === "Keep⟦U+2060⟧ it")?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]?.body).toMatchObject({ choice: "Keep\u2060 it" });
    unmount();
  });

  it("shows the checker's notes on a gate, apart from the planner's body", async () => {
    runs = [run({ status: "building", stage: "gate_a" })];
    requests = [
      request({
        kind: "gate",
        purpose: "gate",
        bodySource: "planner",
        body: "Acceptance criteria:\n1. The page lists devices",
        checkerNotes: "Criterion 1 is covered by the existing list view.",
        options: [{ label: "Approve", recommended: true }],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(
      () => host.textContent?.includes("The criteria checker says:") ?? false,
      "the checker's notes",
    );
    expect(host.textContent).toContain("The planner wrote:");
    expect(host.textContent).toContain("Criterion 1 is covered by the existing list view.");
    unmount();
  });

  it("shows the checker's call for a person and its evidence, also on a pass", async () => {
    runs = [
      run({
        status: "building",
        stage: "gate_a",
        sourceTitle: "Being checked",
        criteriaReviews: [
          {
            id: "r1",
            runId: "f1",
            stepId: "s2",
            round: 1,
            agentRunId: "a1",
            verdict: "pass",
            problems: [{ kind: "other", criterion: null, detail: "Wording is loose." }],
            criteria: ["A", "B"],
            needsHuman: true,
            needsHumanReason: "Criterion 2 depends on a product choice.",
            evidence: [
              { n: 1, ok: true, evidence: "The list view renders devices." },
              { n: 2, ok: false, evidence: "Nothing in the code decides this." },
            ],
            checkoutDirty: false,
            error: null,
            createdAt: "2026-12-13T10:00:00Z",
            finishedAt: "2026-12-13T10:01:00Z",
          },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Being checked") ?? false, "the run");
    expect(host.textContent).toContain("the checker passed them");
    expect(host.textContent).toContain(
      "The checker wants a person to look — the checker's words: Criterion 2 depends on a product choice.",
    );
    expect(host.textContent).toContain("Criterion 1: met — The list view renders devices.");
    expect(host.textContent).toContain("Criterion 2: not met — Nothing in the code decides this.");
    expect(host.textContent).toContain("The checker says (other): Wording is loose.");
    unmount();
  });

  it("shows the PR reviewer's findings as its words, and a shipping run's stage", async () => {
    runs = [
      run({
        status: "pr_open",
        sourceTitle: "Shipping it",
        prNumber: 41,
        prUrl: "https://github.com/acme/widget/pull/41",
        shipStage: "staging_test",
        shippedHeadSha: "abc1234def",
        prReviews: [
          {
            id: "p1",
            runId: "f1",
            stepId: "s3",
            round: 1,
            prNumber: 41,
            headSha: "abc123",
            agentRunId: "a2",
            verdict: "fix",
            findings: [
              {
                kind: "unmet",
                criterion: 1,
                location: "src/a.rs:3",
                detail: "The page doesn't list devices.",
              },
            ],
            criteriaResults: [{ n: 1, met: false, evidence: "No list in src/a.rs." }],
            criteria: ["The page lists devices"],
            needsHuman: false,
            needsHumanReason: null,
            diffTruncated: true,
            appFlag: "The change touches CI config: .github/workflows/ci.yml",
            uncovered: [
              { behaviour: "Refuses big uploads", path: "src/b.rs", line: 9 },
              { behaviour: "Rewords a log line", path: "src/a.rs", line: 4, minor: true },
            ],
            covered: [
              {
                behaviour: "Lists devices",
                path: "src/a.rs",
                line: 3,
                criteria: [1, 2],
                quote: null,
              },
              {
                behaviour: "Logs each upload",
                path: "src/b.rs",
                criteria: [],
                quote: "Don't log uploads.",
              },
            ],
            ledgerNotes: ["The blind reader didn't finish reading src/c.rs."],
            commentsNote: "Comments couldn't be removed for the blind reader from run.zig.",
            costUsd: 0.4242,
            error: null,
            createdAt: "2026-12-13T10:00:00Z",
            finishedAt: "2026-12-13T10:01:00Z",
          },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Shipping it") ?? false, "the run");
    expect(host.textContent).toContain("Shipping (Staging test)");
    expect(host.textContent).toContain("Reviewed at abc1234");
    expect(host.textContent).toContain(
      "PR review of #41, round 1: the reviewer asked for fixes · $0.42",
    );
    expect(host.textContent).toContain("(Diff cut short)");
    expect(host.textContent).toContain("The blind reader didn't finish reading src/c.rs.");
    const details = [...host.querySelectorAll("details")].map((d) => d.textContent);
    expect(details).toContain("1 minor change nobody asked forRewords a log line (src/a.rs:4)");
    expect(details).toContain(
      "2 changes matched to what asked for themLists devices (src/a.rs:3): criterion 1, 2" +
        "Logs each upload (src/b.rs): “Don't log uploads.”",
    );
    expect(host.textContent).toContain(
      "Comments couldn't be removed for the blind reader from run.zig.",
    );
    // It is shown as a finding, not here as well.
    expect(host.textContent).not.toContain("Refuses big uploads");
    expect(host.textContent).toContain("The change touches CI config: .github/workflows/ci.yml");
    expect(host.textContent).not.toContain("The reviewer's words: The change touches");
    expect(host.textContent).toContain("Criterion 1: not met — No list in src/a.rs.");
    expect(host.textContent).toContain(
      "The reviewer says (criterion not met, criterion 1, src/a.rs:3): The page doesn't list devices.",
    );
    expect([...host.querySelectorAll("button")].some((b) => b.textContent === "Cancel")).toBe(true);
    unmount();
  });

  it("labels the PR reviewer's notes and fixes again only with the user's words", async () => {
    runs = [run({ status: "building", stage: "pr_review" })];
    requests = [
      request({
        kind: "escalation",
        purpose: "pr_review_unresolved",
        bodySource: "app",
        title: "Factory PR still has review findings: acme/widget#7",
        body: "The PR reviewer still wants fixes.",
        checkerNotes: "unmet (criterion 1) at src/a.rs:3: The page doesn't list devices.",
        options: [
          { label: "Fix again", recommended: true },
          { label: "Ship it as is", recommended: false },
          { label: "Fail the run", recommended: false },
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    const note = () =>
      host.querySelector<HTMLInputElement>("input[aria-label='A note for the session']");
    await waitFor(() => note() !== null, "the escalation");
    expect(host.textContent).toContain("The PR reviewer says:");
    expect(host.textContent).not.toContain("The criteria checker says:");
    const fixAgain = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith("Fix again"));
    expect(fixAgain()?.disabled).toBe(true);
    const input = note();
    if (!input) throw new Error("no note box");
    expect(input.placeholder).toContain("needed to fix again");
    await typeInto(input, "List them in a table");
    await waitFor(() => fixAgain()?.disabled === false, "fix again enabled");
    fixAgain()?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]?.body).toEqual({ choice: "Fix again", answer: "List them in a table" });
    unmount();
  });

  it("says who let the criteria through gate A", async () => {
    runs = [
      run({ id: "a", sourceTitle: "A", criteria: ["x"], gateAPassedBy: "user" }),
      run({ id: "b", sourceTitle: "B", criteria: ["x"], gateAPassedBy: "auto" }),
      run({ id: "c", sourceTitle: "C", criteria: ["x"], gateAPassedBy: "auto_after_checker" }),
    ];
    const shown = async (runId: string, text: string) => {
      const { host, unmount } = await mountForInteraction(runPage(runId));
      await waitFor(() => host.textContent?.includes(text) ?? false, text);
      unmount();
    };
    await shown("a", "Approved by you");
    await shown("b", "Let through by the line");
    await shown("c", "Let through by the line after the checker passed them");
  });

  it("shows why an answer was refused and keeps the request", async () => {
    runs = [run({ status: "building" })];
    requests = [request({})];
    answerStatus = 409;
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => host.textContent?.includes("Waiting on you (1)") ?? false, "the request");
    const keep = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Keep it"),
    );
    keep?.click();
    await waitFor(() => host.textContent?.includes("409") ?? false, "the error");
    expect(host.textContent).toContain("Waiting on you (1)");
    unmount();
  });
});

describe("FactoryPanel timing", () => {
  it("flags the slow run's card, and shows where each line's time goes", async () => {
    runs = [
      run({ id: "f1", status: "building", stage: "build", sourceTitle: "Slow one" }),
      run({ id: "f2", status: "building", stage: "build", sourceTitle: "Quick one" }),
    ];
    timing = {
      stages: [
        {
          lineId: "main",
          lineName: "Main",
          stage: "shipping",
          stays: 6,
          medianSeconds: 7500,
          longestSeconds: 90000,
        },
        {
          lineId: "main",
          lineName: "Main",
          stage: "build",
          stays: 7,
          medianSeconds: 600,
          longestSeconds: 1800,
        },
      ],
      slow: [
        {
          runId: "f1",
          ticketId: "t1",
          stage: "build",
          since: new Date(Date.now() - 2 * 3_600_000).toISOString(),
          longestSeconds: 1800,
        },
      ],
    };
    const { host, unmount } = await mountForInteraction(
      <FactoryPanel onOpenWorkspace={() => {}} onOpenHeadsDown={() => {}} />,
    );
    await waitFor(() => host.textContent?.includes("Where time goes") ?? false, "the times");
    const card = (title: string) =>
      [...host.querySelectorAll("li")].find((li) => li.textContent?.includes(title))?.textContent;
    expect(card("Slow one")).toContain(
      "Slower than usual: Building for 2h 0m, longest before was 30m",
    );
    expect(card("Quick one")).not.toContain("Slower than usual");
    const rows = [...(labelled(host, "Times on Main")?.querySelectorAll("tbody tr") ?? [])];
    expect(rows.map((r) => [...r.children].map((c) => c.textContent))).toEqual([
      ["Shipping", "2h 5m", "25h 0m", "6"],
      ["Building", "10m", "30m", "7"],
    ]);
    unmount();
  });
});

describe("FactoryRunPage pause and notes", () => {
  const buttonNamed = (host: HTMLElement, name: string) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent === name);

  /** Types a note into the run page's box and presses Send. */
  async function sendNote(host: HTMLElement, text: string) {
    const box = host.querySelector<HTMLTextAreaElement>('textarea[aria-label="Note for the run"]');
    if (!box) throw new Error("no note box");
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set;
    setter?.call(box, text);
    box.dispatchEvent(new Event("input", { bubbles: true }));
    const send = buttonNamed(host, "Send");
    await waitFor(() => send?.disabled === false, "Send to enable");
    send?.click();
    return box;
  }

  it("pauses a building run, and resumes a paused one", async () => {
    runs = [run({ status: "building", stage: "build", sourceTitle: "Being built" })];
    const first = await mountForInteraction(runPage());
    await waitFor(() => first.host.textContent?.includes("Being built") ?? false, "the run");
    expect(first.host.textContent).not.toContain("Paused");
    buttonNamed(first.host, "Pause this run")?.click();
    await waitFor(() => posts.some((p) => p.path === "/api/factory/runs/f1/pause"), "the pause");
    first.unmount();

    clearResourceCache();
    runs = [run({ status: "building", stage: "build", pausedAt: "2026-12-13T10:00:00Z" })];
    const second = await mountForInteraction(runPage());
    await waitFor(() => buttonNamed(second.host, "Resume this run") !== undefined, "Resume");
    expect(second.host.textContent).toContain("Paused");
    buttonNamed(second.host, "Resume this run")?.click();
    await waitFor(() => posts.some((p) => p.path === "/api/factory/runs/f1/resume"), "the resume");
    second.unmount();
  });

  it("shows an ended run's isolation and metrics, with nulls as not recorded", async () => {
    runs = [run({ status: "failed", builderIsolation: "host" })];
    metrics = {
      builderIsolation: "host",
      outcome: "failed",
      outcomeReason: "the build broke",
      reviewerFixRounds: 1,
      ciFixRounds: null,
      buildSeconds: 3725,
      firstCommitSeconds: 42,
      mergeSeconds: null,
      inputTokens: 6,
      outputTokens: 1720,
      cacheReadTokens: 350100,
      cacheWriteTokens: 32010,
      transcripts: 2,
      sandboxDenials: 2,
      missingToolCommands: null,
      bellItems: 1,
    };
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.querySelector("[aria-label='Run metrics']") !== null, "the metrics");
    const text = host.textContent ?? "";
    expect(text).toContain("Builder: host");
    expect(text).toContain("Build time1h 2m");
    expect(text).toContain("To first commit42s");
    expect(text).toContain("CI fix roundsnot recorded");
    expect(text).toContain("6 / 1,720 / 350,100 / 32,010");
    expect(text).toContain("Commands not foundnot recorded");
    expect(text).toContain("Read from 2 Claude Code transcripts.");
    unmount();
  });

  it("shows no metrics block before the run's metrics are recorded", async () => {
    runs = [run({ status: "building", stage: "build" })];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Tell the run something") ?? false, "the page");
    expect(host.querySelector("[aria-label='Run metrics']")).toBeNull();
    unmount();
  });

  it("reports a problem with merged work, and offers it for nothing else", async () => {
    runs = [run({ status: "building", stage: "build" })];
    const live = await mountForInteraction(runPage());
    await waitFor(() => live.host.textContent?.includes("Tell the run") ?? false, "the page");
    expect(live.host.textContent).not.toContain("Report a problem");
    live.unmount();

    clearResourceCache();
    runs = [run({ status: "merged", tickets: [ticket({ id: "t9", status: "merged" })] })];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Report a problem") ?? false, "the form");
    const title = host.querySelector<HTMLInputElement>('input[aria-label="What\'s wrong"]');
    const details = host.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Details of the problem"]',
    );
    if (!title || !details) throw new Error("no form");
    expect(buttonNamed(host, "Queue a fix")?.disabled).toBe(true);
    await typeInto(title, "Saving twice loses text");
    await typeInto(details, "Press Save quickly.");
    await waitFor(() => buttonNamed(host, "Queue a fix")?.disabled === false, "the button");
    buttonNamed(host, "Queue a fix")?.click();
    await waitFor(() => host.textContent?.includes("Queued a new run") ?? false, "the result");
    expect(posts).toEqual([
      {
        path: "/api/factory/runs/f1/tickets/t9/problem",
        body: { title: "Saving twice loses text", details: "Press Save quickly." },
      },
    ]);
    expect(title.value).toBe("");
    unmount();
  });

  it("reports a problem with the merged ticket that is picked", async () => {
    runs = [
      run({
        status: "building",
        tickets: [
          ticket({ id: "t1", number: 1, status: "build" }),
          ticket({ id: "t2", number: 2, status: "handed_off" }),
          ticket({ id: "t3", number: 3, status: "merged" }),
          ticket({ id: "t4", number: 4, status: "merged" }),
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    const picker = () =>
      host.querySelector<HTMLSelectElement>('select[aria-label="Ticket with the problem"]');
    await waitFor(() => picker() !== null, "the ticket picker");
    const select = picker() as HTMLSelectElement;
    expect([...select.options].map((o) => o.value)).toEqual(["t3", "t4"]);
    select.value = "t4";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    const title = host.querySelector<HTMLInputElement>('input[aria-label="What\'s wrong"]');
    if (!title) throw new Error("no title field");
    await typeInto(title, "Broken");
    await waitFor(() => buttonNamed(host, "Queue a fix")?.disabled === false, "the button");
    buttonNamed(host, "Queue a fix")?.click();
    await waitFor(() => host.textContent?.includes("Queued a new run") ?? false, "the result");
    expect(posts.map((p) => p.path)).toEqual(["/api/factory/runs/f1/tickets/t4/problem"]);
    unmount();
  });

  it("saves a note without asking, and marks a note no session has had", async () => {
    runs = [run({ status: "building", stage: "build" })];
    events = [
      {
        id: "e1",
        runId: "f1",
        kind: "user_note",
        detail: "Use the v2 API.",
        createdAt: "2026-12-13T10:00:00Z",
      },
    ];
    unreadNoteIds = ["e1"];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Tell the run something") ?? false, "the box");
    expect(host.textContent).toContain("You left a note: Use the v2 API.(not delivered yet)");

    const box = await sendNote(host, "Skip the docs.");
    await waitFor(() => host.textContent?.includes(NOTE_SAVED) ?? false, "the result");
    expect(posts).toContainEqual({
      path: "/api/factory/runs/f1/notes",
      body: { text: "Skip the docs." },
    });
    expect(box.value).toBe("");
    unmount();
  });

  it("says when a note went straight to the running session", async () => {
    runs = [run({ status: "building", stage: "build" })];
    noteReply = { delivered: true };
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Tell the run something") ?? false, "the box");
    await sendNote(host, "Skip the docs.");
    await waitFor(
      () =>
        host.textContent?.includes("Sent to the running session, and saved on the run.") ?? false,
      "the result",
    );
    unmount();
  });

  it("shows why a note was refused and keeps its text", async () => {
    runs = [run({ status: "building", stage: "build" })];
    noteReply = { error: "a note is at most 2000 characters" };
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Tell the run something") ?? false, "the box");
    const box = await sendNote(host, "Too long, say.");
    await waitFor(
      () => host.textContent?.includes("a note is at most 2000 characters") ?? false,
      "the refusal",
    );
    expect(box.value).toBe("Too long, say.");
    unmount();
  });

  it("cancels a live run", async () => {
    runs = [run({ status: "queued", sourceTitle: "Waiting" })];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Waiting") ?? false, "the run");
    buttonNamed(host, "Cancel")?.click();
    await waitFor(() => posts.some((p) => p.path === "/api/factory/runs/f1/cancel"), "the cancel");
    unmount();
  });

  it("offers no pause on a shipping run, but still takes a note", async () => {
    runs = [run({ status: "pr_open", sourceTitle: "Shipping it" })];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("Shipping it") ?? false, "the run");
    expect(buttonNamed(host, "Pause this run")).toBeUndefined();
    expect(buttonNamed(host, "Resume this run")).toBeUndefined();
    expect(host.textContent).not.toContain("Paused");
    expect(host.textContent).toContain("Tell the run something");
    unmount();
  });

  it("resumes a run that was paused before it went on to ship", async () => {
    runs = [run({ status: "pr_open", pausedAt: "2026-12-13T10:00:00Z" })];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => buttonNamed(host, "Resume this run") !== undefined, "Resume");
    expect(host.textContent).toContain("Paused");
    buttonNamed(host, "Resume this run")?.click();
    await waitFor(() => posts.some((p) => p.path === "/api/factory/runs/f1/resume"), "the resume");
    unmount();
  });

  it("offers no note, pause or cancel on an ended run", async () => {
    runs = [run({ status: "merged", sourceTitle: "All done" })];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => host.textContent?.includes("All done") ?? false, "the run");
    expect(host.querySelector("textarea")).toBeNull();
    expect(buttonNamed(host, "Pause this run")).toBeUndefined();
    expect(buttonNamed(host, "Cancel")).toBeUndefined();
    unmount();
  });
});

describe("a run in several repos", () => {
  it("is one card that lists each ticket's stage and PR", async () => {
    runs = [
      planRun({
        prUrl: "https://github.com/acme/widget/pull/41",
        prNumber: 41,
        prReviews: [{ id: "v1", ticketId: "t1", round: 1, verdict: "pass" } as PrReview],
        tickets: [
          ticket({
            status: "pr_open",
            shipStage: "ci",
            prNumber: 41,
            prUrl: "https://github.com/acme/widget/pull/41",
          }),
          ticket({ ...GADGET, id: "t0", status: "failed", replaced: true }),
          ticket(GADGET),
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {}, onOpenHeadsDown: () => {} }),
    );
    await waitFor(() => labelled(host, "Tickets") !== null, "the tickets");
    // Only widget's PR was reviewed, so gadget's first build is no fix round.
    const card = labelled(host, "Building");
    expect(card?.textContent).toContain("widget + gadget description f1");
    const items = [...(labelled(host, "Tickets")?.querySelectorAll("li") ?? [])];
    expect(items.map((li) => li.textContent)).toEqual([
      "widget: Shipping (CI)PR #41",
      "gadget: Building",
    ]);
    expect(card?.querySelectorAll('a[href$="/pull/41"]')).toHaveLength(1);
    unmount();
  });

  it("groups steps, reviews, requests and the PR by ticket on its page", async () => {
    runs = [
      planRun({
        tickets: [ticket({ status: "merged" }), ticket({ ...GADGET, status: "pr_review" })],
        steps: [
          step({ id: "s0", kind: "refine", status: "done", ticketId: null }),
          step({ id: "s1", ticketId: "t1", summary: "widget built" }),
          step({ id: "s2", ticketId: "t2", summary: "gadget built" }),
        ],
        prReviews: [
          {
            id: "v2",
            ticketId: "t2",
            prNumber: 9,
            round: 1,
            verdict: "fix",
            findings: [{ kind: "unmet", criterion: 1, location: null, detail: "no gadget" }],
          } as PrReview,
        ],
      }),
    ];
    requests = [request({ id: "q2", ticketId: "t2", title: "Factory question: acme/gadget" })];
    events = [
      {
        id: "e1",
        runId: "f1",
        ticketId: "t2",
        kind: "building",
        detail: null,
        createdAt: "2026-12-13T10:00:00Z",
      },
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => labelled(host, "acme/gadget ticket") !== null, "the ticket sections");
    const widget = labelled(host, "acme/widget ticket")?.textContent ?? "";
    const gadget = labelled(host, "acme/gadget ticket")?.textContent ?? "";
    expect(widget).toContain("widget built");
    expect(widget).not.toContain("gadget built");
    expect(widget).not.toContain("Factory question");
    expect(gadget).toContain("gadget built");
    expect(gadget).toContain("Factory question: acme/gadget");
    // The page numbers criteria through every repo, and gadget's come third.
    expect(gadget).toContain("criterion 3");
    expect(host.querySelector('ol[start="3"]')?.textContent).toBe("Gadget one");
    expect(host.textContent).toContain("gadget: Build started");
    expect(host.textContent?.match(/Waiting on you/g)).toHaveLength(1);
    unmount();
  });

  it("shows each ticket's isolation, reviewed commit and refusal, and every owner", async () => {
    runs = [
      planRun({
        builderIsolation: "host",
        tickets: [
          ticket({ status: "pr_open", builderIsolation: "host", shippedHeadSha: "0123456789" }),
          ticket({
            ...GADGET,
            repoOwner: "other",
            status: "closed",
            builderIsolation: "container",
            error: "Couldn't queue the ticket again: full",
          }),
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => labelled(host, "other/gadget ticket") !== null, "the ticket sections");
    const widget = labelled(host, "acme/widget ticket")?.textContent ?? "";
    const gadget = labelled(host, "other/gadget ticket")?.textContent ?? "";
    expect(widget).toContain("Builder: host");
    expect(widget).toContain("Reviewed at 0123456");
    expect(gadget).toContain("Builder: container");
    expect(gadget).toContain("Couldn't queue the ticket again: full");
    const header = host.querySelector("header")?.textContent ?? "";
    expect(header).toContain("acme/widget + other/gadget description f1");
    expect(header).not.toContain("Builder:");
    unmount();
  });

  it("builds only the failed ticket again", async () => {
    runs = [
      planRun({
        status: "failed",
        stage: null,
        error: "it broke",
        tickets: [
          ticket({ status: "merged" }),
          ticket({ ...GADGET, status: "failed", error: "it broke" }),
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => labelled(host, "acme/gadget ticket") !== null, "the ticket sections");
    expect(labelled(host, "acme/gadget ticket")?.textContent).toContain("it broke");
    const retries = [...host.querySelectorAll("button")].filter(
      (b) => b.textContent === "Build it again",
    );
    expect(retries).toHaveLength(1);
    retries[0].click();
    await waitFor(() => posts.length === 1, "the retry");
    expect(posts[0].path).toBe("/api/factory/runs/f1/tickets/t2/retry");
    await waitFor(() => !retries[0].disabled, "the page to re-read");
    unmount();
  });

  it("shows a split run's tickets by number, with what each does and waits for", async () => {
    const split = { gateBPassedBy: "user", breakdown: { checks: ["Save, reload"], notes: null } };
    runs = [
      run({
        status: "building",
        stage: "build",
        gateAPassedBy: "user",
        ...(split as Partial<FactoryRun>),
        tickets: [
          ticket({ number: 1, title: "Store", scope: "Only the table.", criteria: ["Saves"] }),
          ticket({
            id: "t2",
            number: 2,
            title: "Page",
            dependsOn: [1],
            status: "build_queued",
            criteria: ["Loads"],
          }),
        ],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => labelled(host, "acme/widget ticket 2") !== null, "the ticket sections");
    const store = labelled(host, "acme/widget ticket 1")?.textContent ?? "";
    expect(store).toContain("The planner calls it: Store");
    expect(store).toContain("Only the table.");
    expect(labelled(host, "acme/widget ticket 2")?.textContent).toContain(
      "Waiting for ticket 1 to merge",
    );
    expect(host.textContent).toContain("Split into tickets. Approved by you");
    expect(host.textContent).toContain("Save, reload");
    unmount();
  });

  it("offers no retry when a run failed while its work was being split", async () => {
    runs = [
      planRun({
        status: "failed",
        stage: null,
        steps: [step({ kind: "breakdown", status: "failed" })],
        tickets: [ticket({ status: "failed" }), ticket({ ...GADGET, status: "failed" })],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => labelled(host, "acme/gadget ticket") !== null, "the ticket sections");
    expect(host.textContent).not.toContain("Build it again");
    unmount();
  });

  it("offers no retry when the plan itself failed", async () => {
    runs = [
      planRun({
        status: "failed",
        stage: null,
        gateAPassedBy: null,
        tickets: [ticket({ status: "failed" }), ticket({ ...GADGET, status: "failed" })],
      }),
    ];
    const { host, unmount } = await mountForInteraction(runPage());
    await waitFor(() => labelled(host, "acme/gadget ticket") !== null, "the ticket sections");
    expect(host.textContent).not.toContain("Build it again");
    unmount();
  });
});
