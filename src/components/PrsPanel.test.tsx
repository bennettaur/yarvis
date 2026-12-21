import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { PrsPlace } from "../lib/pr/panelState";
import { clearResourceCache } from "../lib/resourceCache";
import { firstPaintOf, mountForInteraction, renderToHtml, waitFor } from "../test/render";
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
    if (path.startsWith("/api/github/search")) return json([MY_PR]);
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

afterAll(resetSidecarApi);
