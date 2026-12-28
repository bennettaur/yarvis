import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act } from "react";
import { flushSync } from "react-dom";
import type { PrsPlace } from "../lib/pr/panelState";
import { clearResourceCache } from "../lib/resourceCache";
import { firstPaintOf, mountForInteraction, renderToHtml, typeInto, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import PrsPanel from "./PrsPanel";

const STORAGE_KEY = "yarvis.prs.place";

const MY_PR = {
  number: 7,
  title: "Teach the parser about tabs",
  url: "https://github.com/octo/repo/pull/7",
  owner: "octo",
  repo: "repo",
  author: "octo",
  draft: false,
  state: "open",
  createdAt: "2026-06-01T09:00:00.000Z",
  updatedAt: "2026-06-01T09:00:00.000Z",
};

/** What GitHub's searches answer with, saved filters aside. */
let myPrs = [MY_PR];

const REVIEWING_PR = { ...MY_PR, number: 9, title: "Drop the legacy shim" };
const REVIEWED_PR = { ...MY_PR, number: 11, title: "Retire the old parser" };

const summaryOf = (raw: typeof MY_PR) => ({
  ref: { provider: "github" as const, owner: raw.owner, repo: raw.repo, number: raw.number },
  title: raw.title,
  url: raw.url,
  author: raw.author,
  draft: raw.draft,
  state: raw.state,
  createdAt: raw.createdAt,
  updatedAt: raw.updatedAt,
});

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

/** The `pr.viewed` rows the event log answers with. */
let recentEvents: unknown[] = [];

/** Server routes made to fail with a 500. */
let failing: RegExp | null = null;

/** What GitHub's one-PR summary answers with. */
let summaryReply: typeof MY_PR = MY_PR;

/** UI event types posted during a render, so tests can assert on `pr.viewed`. */
let recordedEvents: string[] = [];

/**
 * When set, every server call blocks on it. A remount can then be inspected
 * knowing nothing it shows came off the wire — the whole point of the cache is
 * that it doesn't have to wait for one.
 */
let holdResponses: Promise<void> | null = null;

/** What GitHub's viewer probe answers with; null is a working token. */
let githubViewerReply: { status: number; body: Record<string, string> } | null = null;

/** The body Azure's viewer probe answers with, at the status the server gives it. */
let azureViewerBody: Record<string, string> = { error: "no pat" };

const FILTER_QUERY = "label:bug is:open";
const FILTER_PR = { ...MY_PR, number: 21, title: "Squash the flaky bug" };
let savedFilters: { id: string; name: string; query: string; createdAt: string }[] = [];
let filterSearchReply: () => unknown[] | Response | Promise<unknown[] | Response> = () => [
  FILTER_PR,
];
const OTHER_QUERY = "label:docs is:open";
const OTHER_PR = { ...MY_PR, number: 22, title: "Document the tabs" };
let otherSearchReply: () => unknown[] | Response | Promise<unknown[] | Response> = () => [OTHER_PR];
/** When set, creating a saved filter answers with this instead of saving it. */
let createFilterReply: Response | null = null;

// GitHub is the configured provider throughout; Azure is not, which is what
// lets the last test exercise a remembered Azure place going stale.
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
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if (holdResponses) await holdResponses;
    if (failing?.test(path)) return json({ error: "boom" }, 500);
    if (path.startsWith("/api/events?type=pr.viewed&"))
      return json({ items: recentEvents, total: 0 });
    if (path === "/api/events") {
      recordedEvents.push(JSON.parse(String(init?.body)).type);
      return json({ ok: true });
    }
    if (path === "/api/github/viewer") {
      return githubViewerReply
        ? json(githubViewerReply.body, githubViewerReply.status)
        : json({ login: "octo" });
    }
    if (path === "/api/github/stars")
      return json([
        {
          owner: MY_PR.owner,
          repo: MY_PR.repo,
          number: MY_PR.number,
          title: MY_PR.title,
          url: MY_PR.url,
        },
      ]);
    if (path === "/api/github/filters") {
      if (init?.method === "POST") {
        if (createFilterReply) return createFilterReply;
        const created = { id: "f2", createdAt: MY_PR.createdAt, ...JSON.parse(String(init.body)) };
        savedFilters.push(created);
        return json(created);
      }
      return json(savedFilters);
    }
    if (path.startsWith("/api/github/filters/") && init?.method === "DELETE") {
      const id = path.slice("/api/github/filters/".length);
      savedFilters = savedFilters.filter((f) => f.id !== id);
      return json({ deleted: true });
    }
    if (path.startsWith("/api/github/search")) {
      const q = new URL(path, "http://x").searchParams.get("q") ?? "";
      if (q === FILTER_QUERY || q === OTHER_QUERY) {
        const reply = await (q === FILTER_QUERY ? filterSearchReply : otherSearchReply)();
        return reply instanceof Response ? reply : json(reply);
      }
      return json(myPrs);
    }
    if (path === "/api/github/config")
      return json({ reviewQuery: "is:open", reviewingLookbackDays: 7 });
    if (path === "/api/github/reviewing")
      return json({
        inProgress: [{ summary: REVIEWING_PR, merged: false, myReviewStates: [] }],
        complete: [{ summary: REVIEWED_PR, merged: true, myReviewStates: [] }],
      });
    // The PR status route is `refApiPath` itself, with no suffix.
    if (/^\/api\/github\/pr\/[^/]+\/[^/]+\/\d+$/.test(path))
      return json({
        mergeable: true,
        mergeableState: "clean",
        checks: { total: 0, success: 0, failure: 0, pending: 0 },
      });
    if (path.endsWith("/detail"))
      return json({
        number: MY_PR.number,
        title: MY_PR.title,
        body: "",
        state: MY_PR.state,
        draft: false,
        author: MY_PR.author,
        baseRef: "main",
        headRef: "topic",
        fromFork: false,
        headSha: "abc123",
        additions: 0,
        deletions: 0,
        mergeable: "MERGEABLE",
        mergeMethods: [],
        autoMergeEnabled: false,
        canEnableAutoMerge: false,
        canDisableAutoMerge: false,
        canBypassRules: false,
        checks: [],
        reviewThreads: [],
        reviewers: [],
      });
    if (/^\/api\/github\/pr\/[^/]+\/[^/]+\/\d+\/summary$/.test(path)) return json(summaryReply);
    if (path.startsWith("/api/pr/insights")) return json({ insights: [] });
    if (/^\/api\/azure\/pr\/Shop\/web\/42\/summary\?/.test(path))
      return json({
        prId: 42,
        title: "Fix the cart",
        url: "https://dev.azure.com/acme/Shop/_git/web/pullrequest/42",
        org: "acme",
        project: "Shop",
        repo: "web",
        author: "someone",
        draft: false,
        status: "active",
        createdAt: "2026-06-01T09:00:00.000Z",
      });
    if (path.startsWith("/api/azure")) {
      return json(azureViewerBody, azureViewerBody.reason === "unauthorized" ? 502 : 400);
    }
    return json([]);
  },
  streamSSE: async function* () {},
});

function storePlace(place: PrsPlace): void {
  localStorage.setItem(STORAGE_KEY, JSON.stringify(place));
}

const readPlace = (): PrsPlace => JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null");

/** The list nav is absent while the detail view is up, so it tells the two apart. */
const LIST_NAV = "Needs review";

describe("PrsPanel place", () => {
  let mounted: Awaited<ReturnType<typeof mountForInteraction>> | null = null;
  afterEach(() => {
    mounted?.unmount();
    mounted = null;
  });

  beforeEach(() => {
    localStorage.clear();
    recordedEvents = [];
    recentEvents = [];
    failing = null;
    holdResponses = null;
    azureViewerBody = { error: "no pat" };
    githubViewerReply = null;
  });

  it("paints the lists from the cache when the tab is revisited", async () => {
    // Issue #275: a revisit must not blank the list and reload it. Every server
    // call is held open for the second visit, and the assertion is on the very
    // first frame — so the list it shows can only have come from the cache.
    await renderToHtml(<PrsPanel />);

    let release = () => {};
    holdResponses = new Promise<void>((resolve) => {
      release = resolve;
    });
    const revisit = firstPaintOf(<PrsPanel />);
    expect(revisit.text).toContain(LIST_NAV);
    expect(revisit.text).toContain(MY_PR.title);
    release();
    revisit.unmount();
  });

  it("opens on 'My PRs' when there's no remembered place", async () => {
    const html = await renderToHtml(<PrsPanel persistPlace />);

    expect(html).toContain(MY_PR.title);
    expect(html).not.toContain(REVIEWING_PR.title);
  });

  it("reopens the list the user left on", async () => {
    storePlace({ provider: "github", tab: "reviewing", selected: null });

    const html = await renderToHtml(<PrsPanel persistPlace />);

    expect(html).toContain(REVIEWING_PR.title);
    expect(html).toContain(REVIEWED_PR.title);
  });

  it("reopens the PR the user was reading", async () => {
    storePlace({ provider: "github", tab: "mine", selected: summaryOf(MY_PR) });

    const html = await renderToHtml(<PrsPanel persistPlace />);

    expect(html).toContain(MY_PR.title);
    expect(html).not.toContain(LIST_NAV);
  });

  it("shows whether the open PR is starred", async () => {
    storePlace({ provider: "github", tab: "mine", selected: summaryOf(MY_PR) });

    const html = await renderToHtml(<PrsPanel persistPlace />);

    expect(html).not.toContain(LIST_NAV);
    expect(html).toContain('title="Unstar"');
  });

  it("doesn't count reopening a remembered PR as viewing it", async () => {
    storePlace({ provider: "github", tab: "mine", selected: summaryOf(MY_PR) });

    await renderToHtml(<PrsPanel persistPlace />);

    // Otherwise every app-tab round-trip logs the same PR again, and the
    // Reviewing list reads those events to decide what's in progress.
    expect(recordedEvents).not.toContain("pr.viewed");
  });

  it("counts a PR another tab asked us to open as viewing it", async () => {
    await renderToHtml(<PrsPanel persistPlace requestedPr={summaryOf(MY_PR)} />);

    expect(recordedEvents).toContain("pr.viewed");
  });

  it("remembers the place it restored", async () => {
    const place: PrsPlace = { provider: "github", tab: "review", selected: null };
    storePlace(place);

    await renderToHtml(<PrsPanel persistPlace />);

    expect(readPlace()).toEqual(place);
  });

  it("ignores a remembered place when persistence is off", async () => {
    storePlace({ provider: "github", tab: "reviewing", selected: summaryOf(MY_PR) });

    const html = await renderToHtml(<PrsPanel />);

    expect(html).toContain(LIST_NAV);
    expect(html).not.toContain(REVIEWING_PR.title);
  });

  it("leaves the remembered place alone when persistence is off", async () => {
    const place: PrsPlace = { provider: "github", tab: "reviewing", selected: null };
    storePlace(place);

    await renderToHtml(<PrsPanel />);

    expect(readPlace()).toEqual(place);
  });

  const RECENT_PR = { ...MY_PR, number: 31, title: "Split the tokenizer" };

  const rowFor = (title: string) =>
    [...(mounted?.host.querySelectorAll("button") ?? [])].find((b) =>
      b.textContent?.includes(title),
    );

  it("opens a recently viewed PR with the summary read from the provider", async () => {
    recentEvents = [{ payload: summaryOf(RECENT_PR) }];
    summaryReply = { ...RECENT_PR, title: "Split the tokenizer in two" };
    mounted = await mountForInteraction(<PrsPanel persistPlace />);

    rowFor(RECENT_PR.title)?.click();
    await waitFor(() => !mounted?.host.textContent?.includes(LIST_NAV), "the detail view");
    // The place and the event are written after the detail view renders.
    await waitFor(() => readPlace().selected?.title === summaryReply.title, "the saved place");
    await waitFor(() => recordedEvents.includes("pr.viewed"), "the viewed event");
  });

  it("keeps the list up and says why when a recent PR can't be read", async () => {
    recentEvents = [{ payload: summaryOf(RECENT_PR) }];
    failing = /\/summary$/;
    mounted = await mountForInteraction(<PrsPanel />);

    rowFor(RECENT_PR.title)?.click();
    await waitFor(() => !!mounted?.host.textContent?.includes("Couldn't open"), "the error");

    expect(mounted.host.textContent).toContain(LIST_NAV);
    expect(rowFor(RECENT_PR.title)?.disabled).toBe(false);
  });

  it("leaves out recent PRs from a provider that isn't set up", async () => {
    const azure = {
      ref: { provider: "azure", org: "acme", project: "Shop", repo: "web", prId: 42 },
      title: "Fix the cart",
    };
    recentEvents = [{ payload: azure }, { payload: summaryOf(RECENT_PR) }];

    const html = await renderToHtml(<PrsPanel />);

    expect(html).toContain(RECENT_PR.title);
    expect(html).not.toContain(azure.title);
  });

  it("still shows the lists when the recently viewed log can't be read", async () => {
    failing = /^\/api\/events\?/;
    // The log may be cached from an earlier test.
    clearResourceCache();

    const html = await renderToHtml(<PrsPanel />);

    expect(html).toContain("load recently viewed PRs");
    expect(html).toContain(MY_PR.title);
  });

  it("stays folded when the tab is revisited", async () => {
    recentEvents = [{ payload: summaryOf(RECENT_PR) }];
    mounted = await mountForInteraction(<PrsPanel />);
    rowFor("Recently viewed")?.click();
    mounted.unmount();

    mounted = await mountForInteraction(<PrsPanel />);

    expect(mounted.host.textContent).toContain("Recently viewed");
    expect(mounted.host.textContent).not.toContain(RECENT_PR.title);
  });

  it("drops a remembered PR whose provider is no longer configured", async () => {
    storePlace({
      provider: "azure",
      tab: "mine",
      selected: {
        ref: { provider: "azure", org: "acme", project: "Shop", repo: "web", prId: 42 },
        title: "Fix the cart",
        url: "https://dev.azure.com/acme/Shop/_git/web/pullrequest/42",
        author: "someone",
        draft: false,
        state: "active",
        createdAt: "2026-06-01T09:00:00.000Z",
        updatedAt: "2026-06-01T09:00:00.000Z",
      },
    });

    const html = await renderToHtml(<PrsPanel persistPlace />);

    // Fell back to the configured provider's list rather than stranding the
    // user on a detail view Azure can no longer load.
    expect(html).toContain(LIST_NAV);
    expect(html).toContain(MY_PR.title);
    expect(readPlace().selected).toBeNull();
  });

  it("says why Azure is missing when Azure rejects the saved token", async () => {
    azureViewerBody = { error: "azure devops rejected the token", reason: "unauthorized" };

    const html = await renderToHtml(<PrsPanel />);

    expect(html).toContain("Azure DevOps rejected the saved token");
    expect(html).toContain(MY_PR.title);
  });

  it("says why GitHub is missing when GitHub rejects the saved token", async () => {
    githubViewerReply = {
      status: 502,
      body: { error: "GitHub rejected the token. It has expired.", reason: "unauthorized" },
    };

    const html = await renderToHtml(<PrsPanel />);

    expect(html).toContain("GitHub: GitHub rejected the token. It has expired.");
    expect(html).not.toContain(MY_PR.title);
  });

  it("says nothing about GitHub when no GitHub token is saved", async () => {
    githubViewerReply = {
      status: 400,
      body: { error: "github token not configured", reason: "missing_token" },
    };

    const html = await renderToHtml(<PrsPanel />);

    expect(html).not.toContain("GitHub: ");
    expect(html).toContain("No PR provider configured");
  });

  it("says nothing about Azure when no Azure token is saved", async () => {
    azureViewerBody = { error: "azure devops not configured", reason: "missing_token" };

    const html = await renderToHtml(<PrsPanel />);

    expect(html).not.toContain("Azure DevOps rejected");
    expect(html).not.toContain("organization URL");
    expect(html).toContain(MY_PR.title);
  });

  it("opens an Azure DevOps PR pasted into the locator", async () => {
    const { host, unmount } = await mountForInteraction(<PrsPanel />);
    try {
      const input = host.querySelector<HTMLInputElement>('input[placeholder^="PR link"]');
      const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
      setValue?.call(input, "https://dev.azure.com/acme/Shop/_git/web/pullrequest/42");
      input?.dispatchEvent(new Event("input", { bubbles: true }));
      input?.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
      await new Promise((resolve) => setTimeout(resolve, 100));

      // Azure's probe failed here, so the toggle stays put; the PR still opens
      // instead of being dropped by the switch back to a configured provider.
      // "Shop/web" is the Azure ref's project/repo; the GitHub PRs here are octo/*.
      expect(host.textContent).toContain("Shop/web");
      expect(host.textContent).not.toContain(LIST_NAV);
    } finally {
      unmount();
    }
  });

  it("names the missing organization URL when only the token is saved", async () => {
    azureViewerBody = { error: "azure devops not configured", reason: "missing_org_url" };

    const html = await renderToHtml(<PrsPanel />);

    expect(html).toContain("no organization URL is set");
  });
});

describe("PrsPanel saved filters", () => {
  const bugs = { id: "f1", name: "Bugs", query: FILTER_QUERY, createdAt: MY_PR.createdAt };
  const docs = { id: "f3", name: "Docs", query: OTHER_QUERY, createdAt: MY_PR.createdAt };
  let mounted: { host: HTMLElement; unmount: () => void } | null = null;

  beforeEach(() => {
    localStorage.clear();
    holdResponses = null;
    githubViewerReply = null;
    savedFilters = [bugs, docs];
    filterSearchReply = () => [FILTER_PR];
    otherSearchReply = () => [OTHER_PR];
    createFilterReply = null;
    storePlace({ provider: "github", tab: "filters", selected: null });
  });
  afterEach(() => mounted?.unmount());

  const chip = (name: string) =>
    [...(mounted?.host.querySelectorAll("button") ?? [])].find((b) => b.textContent === name);

  it("lists the PRs a saved filter finds when its chip is clicked", async () => {
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
    expect(mounted.host.textContent).toContain("Pick a filter");
    expect(mounted.host.textContent).not.toContain(FILTER_PR.title);

    chip("Bugs")?.click();
    await waitFor(() => mounted?.host.textContent?.includes(FILTER_PR.title) === true, "results");

    expect(chip("Bugs")?.getAttribute("aria-pressed")).toBe("true");
  });

  it("says so when a filter matches nothing", async () => {
    filterSearchReply = () => [];
    mounted = await mountForInteraction(<PrsPanel persistPlace />);

    chip("Bugs")?.click();
    await waitFor(() => mounted?.host.textContent?.includes("No PRs match") === true, "empty");
  });

  it("shows the failure when a filter's search errors", async () => {
    filterSearchReply = () => json({ error: "bad query" }, 422);
    mounted = await mountForInteraction(<PrsPanel persistPlace />);

    chip("Bugs")?.click();
    await waitFor(() => mounted?.host.textContent?.includes("bad query") === true, "error");
    expect(mounted.host.textContent).not.toContain("Pick a filter");
  });

  it("runs a newly added filter straight away", async () => {
    savedFilters = [];
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
    const name = mounted.host.querySelector<HTMLInputElement>(
      'input[aria-label="Name for the new saved filter"]',
    );
    const query = mounted.host.querySelector<HTMLInputElement>(
      'input[aria-label="GitHub search query for the new saved filter"]',
    );
    if (!name || !query) throw new Error("filter form missing");
    typeInto(name, "Bugs");
    typeInto(query, FILTER_QUERY);
    await waitFor(() => name.value === "Bugs" && query.value === FILTER_QUERY, "typed values");

    chip("Add")?.click();

    await waitFor(() => mounted?.host.textContent?.includes(FILTER_PR.title) === true, "results");
  });

  const text = () => mounted?.host.textContent ?? "";
  const pause = () => new Promise((resolve) => setTimeout(resolve, 20));

  /** A reply that waits for `release()`, then answers with `answer`; `settled()` says it has. */
  function held(answer: () => unknown[] | Response) {
    let release = () => {};
    let done = false;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    return {
      reply: async () => {
        await gate;
        done = true;
        return answer();
      },
      release,
      settled: () => done,
    };
  }

  const deleteButtons = () =>
    [
      ...(mounted?.host.querySelectorAll('button[aria-label="Delete this saved filter"]') ?? []),
    ] as HTMLElement[];

  it("keeps the newer filter's results when an older search lands late", async () => {
    const slow = held(() => [FILTER_PR]);
    filterSearchReply = slow.reply;
    mounted = await mountForInteraction(<PrsPanel persistPlace />);

    chip("Bugs")?.click();
    await waitFor(() => text().includes("Searching…"), "searching");
    chip("Docs")?.click();
    await waitFor(() => text().includes(OTHER_PR.title), "Docs results");
    slow.release();
    await waitFor(slow.settled, "the old search to answer");
    await pause();

    expect(text()).toContain(OTHER_PR.title);
    expect(text()).not.toContain(FILTER_PR.title);
    expect(chip("Docs")?.getAttribute("aria-pressed")).toBe("true");
    expect(chip("Bugs")?.getAttribute("aria-pressed")).toBe("false");
  });

  it("keeps the newer filter's results when an older search fails late", async () => {
    const slow = held(() => json({ error: "late failure" }, 422));
    filterSearchReply = slow.reply;
    mounted = await mountForInteraction(<PrsPanel persistPlace />);

    chip("Bugs")?.click();
    await waitFor(() => text().includes("Searching…"), "searching");
    chip("Docs")?.click();
    await waitFor(() => text().includes(OTHER_PR.title), "Docs results");
    slow.release();
    await waitFor(slow.settled, "the old search to answer");
    await pause();

    expect(text()).toContain(OTHER_PR.title);
    expect(text()).not.toContain("late failure");
    expect(chip("Docs")?.getAttribute("aria-pressed")).toBe("true");
  });

  it("shows that a search is running until it answers", async () => {
    const slow = held(() => [FILTER_PR]);
    filterSearchReply = slow.reply;
    mounted = await mountForInteraction(<PrsPanel persistPlace />);

    chip("Bugs")?.click();
    await waitFor(() => text().includes("Searching…"), "searching");
    expect(text()).not.toContain("Pick a filter");

    slow.release();
    await waitFor(() => text().includes(FILTER_PR.title), "results");
    expect(text()).not.toContain("Searching…");
  });

  it("goes back to the prompt when the active filter is deleted", async () => {
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
    chip("Bugs")?.click();
    await waitFor(() => text().includes(FILTER_PR.title), "results");

    deleteButtons()[0]?.click();

    await waitFor(() => chip("Bugs") === undefined, "Bugs to go");
    expect(text()).toContain("Pick a filter");
    expect(text()).not.toContain(FILTER_PR.title);
  });

  it("lets a search finish when a different filter is deleted meanwhile", async () => {
    const slow = held(() => [FILTER_PR]);
    filterSearchReply = slow.reply;
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
    chip("Bugs")?.click();
    await waitFor(() => text().includes("Searching…"), "searching");

    deleteButtons()[1]?.click();
    await waitFor(() => chip("Docs") === undefined, "Docs to go");
    slow.release();

    await waitFor(() => text().includes(FILTER_PR.title), "results");
    expect(chip("Bugs")?.getAttribute("aria-pressed")).toBe("true");
  });

  it("says so when adding a filter fails", async () => {
    createFilterReply = json({ error: "name already taken" }, 409);
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
    const name = mounted.host.querySelector<HTMLInputElement>(
      'input[aria-label="Name for the new saved filter"]',
    );
    const query = mounted.host.querySelector<HTMLInputElement>(
      'input[aria-label="GitHub search query for the new saved filter"]',
    );
    if (!name || !query) throw new Error("filter form missing");
    typeInto(name, "Bugs");
    typeInto(query, FILTER_QUERY);
    await waitFor(() => name.value === "Bugs" && query.value === FILTER_QUERY, "typed values");

    chip("Add")?.click();

    await waitFor(() => text().includes("name already taken"), "the failure");
  });
});

describe("PrsPanel keyboard, filter and row menu", () => {
  let mounted: { host: HTMLElement; unmount: () => void } | null = null;
  const OTHER = {
    ...MY_PR,
    number: 8,
    title: "Older one",
    url: "https://github.com/octo/repo/pull/8",
    createdAt: "2026-05-01T09:00:00.000Z",
  };

  beforeEach(async () => {
    localStorage.clear();
    holdResponses = null;
    githubViewerReply = null;
    failing = null;
    clearResourceCache();
    myPrs = [MY_PR, OTHER];
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
  });
  afterEach(() => {
    mounted?.unmount();
    myPrs = [MY_PR];
  });

  const text = () => mounted?.host.textContent ?? "";
  const rows = () => [...(mounted?.host.querySelectorAll<HTMLElement>("[data-pr-key]") ?? [])];
  const pickedRow = () => rows().find((r) => r.getAttribute("aria-current") === "true");
  const press = (
    key: string,
    target: EventTarget = document.body,
    init: KeyboardEventInit = {},
  ) => {
    // Runs the effects of what was just rendered, which attach the listeners.
    flushSync(() => {});
    target.dispatchEvent(
      new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }),
    );
  };
  const filterBox = () => {
    const box = mounted?.host.querySelector<HTMLInputElement>('input[placeholder^="Filter by"]');
    if (!box) throw new Error("filter box missing");
    return box;
  };

  it("moves the pick with the arrows, opens it with Enter, and comes back to it with Esc", async () => {
    press("ArrowDown");
    await waitFor(() => pickedRow()?.textContent?.includes(MY_PR.title) === true, "first row");
    press("ArrowDown");
    await waitFor(() => pickedRow()?.textContent?.includes(OTHER.title) === true, "second row");

    press("Enter");
    await waitFor(() => !text().includes(LIST_NAV), "the detail");
    press("Escape");
    await waitFor(() => text().includes(LIST_NAV), "the list");

    expect(pickedRow()?.textContent).toContain(OTHER.title);
  });

  it("takes an Esc pressed the moment the detail shows", async () => {
    const host = mounted?.host;
    if (!host) throw new Error("not mounted");
    press("ArrowDown");
    await waitFor(() => pickedRow() !== undefined, "the pick");
    const detailShown = new Promise<void>((resolve) => {
      const observer = new MutationObserver(() => {
        if (text().includes(LIST_NAV)) return;
        observer.disconnect();
        resolve();
      });
      observer.observe(host, { childList: true, subtree: true });
    });

    press("Enter");
    await detailShown;
    press("Escape");

    await waitFor(() => text().includes(LIST_NAV), "the list");
  });

  it("picks the PR a restored page had open, so Esc lands on it", async () => {
    mounted?.unmount();
    storePlace({ provider: "github", tab: "mine", selected: summaryOf(OTHER) });
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
    expect(text()).not.toContain(LIST_NAV);

    press("Escape");
    await waitFor(() => pickedRow()?.textContent?.includes(OTHER.title) === true, "the pick");
  });

  it("walks past the Reviewing tab's folded half", async () => {
    mounted?.unmount();
    storePlace({ provider: "github", tab: "reviewing", selected: null });
    mounted = await mountForInteraction(<PrsPanel persistPlace />);
    const pickIs = (title: string) => () => pickedRow()?.textContent?.includes(title) === true;
    await waitFor(() => rows().length === 2, "both halves");

    press("ArrowDown");
    await waitFor(pickIs(REVIEWING_PR.title), "the first pick");
    // `act` waits for the render, so a pick that did move would show.
    await act(async () => press("ArrowDown"));
    expect(pickIs(REVIEWING_PR.title)()).toBe(true);

    const complete = [...(mounted?.host.querySelectorAll("details") ?? [])].find((d) =>
      d.querySelector("summary")?.textContent?.includes("Complete"),
    );
    if (!complete) throw new Error("no Complete half");
    complete.open = true;
    complete.dispatchEvent(new Event("toggle"));
    press("ArrowDown");
    await waitFor(pickIs(REVIEWED_PR.title), "the pick in the opened half");
  });

  it("leaves the arrows alone in a field or with a modifier held", async () => {
    press("ArrowDown", filterBox());
    press("ArrowDown", document.body, { metaKey: true });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(pickedRow()).toBeUndefined();
  });

  it("narrows the list, and Enter in the box picks the first match", async () => {
    typeInto(filterBox(), "#8");
    await waitFor(() => rows().length === 1, "one row");
    expect(rows()[0]?.textContent).toContain(OTHER.title);

    press("Enter", filterBox());
    await waitFor(() => pickedRow() !== undefined, "the pick");
    press("Enter", document.activeElement ?? document.body);
    await waitFor(() => !text().includes(LIST_NAV), "the detail");
  });

  it("opens a row's menu on a right click, and Esc closes only the menu", async () => {
    rows()[0]?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    const items = () =>
      [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].map((i) => i.textContent);
    await waitFor(() => items().length > 0, "the menu");
    expect(items()).toEqual([
      "Open",
      "Open externally",
      "Copy link",
      "Unstar",
      "Open in review workspace",
    ]);

    press("ArrowDown", document.activeElement ?? document.body);
    expect(document.activeElement?.textContent).toBe("Open externally");
    expect(pickedRow()).toBeUndefined();

    press("Escape", document.activeElement ?? document.body);
    await waitFor(() => items().length === 0, "the menu to close");
    expect(text()).toContain(LIST_NAV);
  });

  it("says why a row's action failed", async () => {
    failing = /review-workspaces/;
    rows()[0]?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    const item = () =>
      [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
        (i) => i.textContent === "Open in review workspace",
      );
    await waitFor(() => item() !== undefined, "the menu");
    item()?.click();
    await waitFor(() => text().includes("boom"), "the failure");
  });

  it("ignores the keys as a widget until focus is inside it", async () => {
    mounted?.unmount();
    mounted = await mountForInteraction(<PrsPanel />);
    press("ArrowDown");
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(pickedRow()).toBeUndefined();

    press("ArrowDown", rows()[0]);
    await waitFor(() => pickedRow() !== undefined, "the pick");
  });
});

afterAll(resetSidecarApi);
