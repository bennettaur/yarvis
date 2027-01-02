import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { act, createElement, useState } from "react";
import type { MergeMethod, PrDetail, PrRef, PrSummary } from "../../lib/pr/types";
import { resetPrApi, stubPrApi } from "../../test/prApi";
import { mountForInteraction, renderToHtml, textOf, typeInto, waitFor } from "../../test/render";
import { stubSecurityKey } from "../../test/securityKey";
import { stubServerRoutes } from "../../test/serverRoutes";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import PrFloatingHeader from "./PrFloatingHeader";

// The header renders PrWorkspaceAction, which calls sidecarFetch to look up a
// linked workspace. Stub it to report "no workspace" so it falls back to the
// start-workspace button and the merge controls are the only variable under test.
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
  sidecarFetch: async () => new Response("null", { status: 200 }),
  streamSSE: async function* () {},
});

const summary = (overrides: Partial<PrSummary> = {}): PrSummary => ({
  ref: { provider: "github", owner: "octo", repo: "repo", number: 1 },
  title: "Add a thing",
  url: "https://example/p/1",
  author: "me",
  draft: false,
  state: "open",
  createdAt: "",
  updatedAt: "",
  ...overrides,
});

const detail = (overrides: Partial<PrDetail> = {}): PrDetail => ({
  number: 1,
  title: "Add a thing",
  body: "",
  state: "open",
  draft: false,
  author: "me",
  baseRef: "main",
  headRef: "feat",
  fromFork: false,
  headSha: "",
  additions: 0,
  deletions: 0,
  mergeable: "MERGEABLE",
  hasConflicts: false,
  mergeMethods: ["MERGE", "SQUASH", "REBASE"],
  autoMergeEnabled: false,
  canEnableAutoMerge: false,
  canDisableAutoMerge: false,
  canBypassRules: false,
  checks: [{ name: "ci", status: "COMPLETED", conclusion: "SUCCESS", url: null }],
  reviewThreads: [],
  reviewers: [],
  ...overrides,
});

const render = (d: PrDetail | null, starred = false) =>
  renderToHtml(
    createElement(PrFloatingHeader, {
      pr: summary(),
      detail: d,
      onBack: () => {},
      starred,
      onToggleStar: async () => {},
    }),
  );

/** The header on a detail that the setter it hands out replaces. */
function DetailHost({ onSetter }: { onSetter: (set: (d: PrDetail) => void) => void }) {
  const [d, set] = useState(detail({ viewerReview: "pending" }));
  onSetter(set);
  return createElement(PrFloatingHeader, {
    pr: summary(),
    detail: d,
    diffHeadSha: "d".repeat(40),
    onBack: () => {},
    starred: false,
    onToggleStar: async () => {},
  });
}

describe("PrFloatingHeader merge controls", () => {
  it("shows Merge (not Enable auto-merge) once the PR is ready to merge", async () => {
    const html = await render(detail());
    expect(html).toContain("Merge");
    expect(html).not.toContain("Enable auto-merge");
    expect(html).not.toContain("Auto-merge on");
  });

  it("shows Enable auto-merge when the PR isn't mergeable yet but the viewer may arm it", async () => {
    const html = await render(detail({ mergeable: "CONFLICTING", canEnableAutoMerge: true }));
    expect(html).toContain("Enable auto-merge");
  });

  it("shows the badge and Cancel auto-merge once auto-merge is armed", async () => {
    const html = await render(detail({ autoMergeEnabled: true, canDisableAutoMerge: true }));
    expect(html).toContain("Auto-merge on");
    expect(html).toContain("Cancel auto-merge");
    expect(html).not.toContain(">Merge<");
  });

  it("shows no merge controls when the repo exposes no merge methods (e.g. Azure)", async () => {
    const html = await render(detail({ mergeMethods: [], canEnableAutoMerge: true }));
    expect(html).not.toContain("Merge");
    expect(html).not.toContain("Enable auto-merge");
  });

  it("shows no merge controls on a merged PR", async () => {
    const html = await render(detail({ state: "MERGED" }));
    expect(html).not.toContain("Enable auto-merge");
    expect(html).not.toContain("Auto-merge on");
  });
});

describe("PrFloatingHeader conflicts", () => {
  it("leads with the conflict and the button to resolve it", async () => {
    const html = await render(detail({ mergeable: "CONFLICTING", hasConflicts: true }));
    expect(html).toContain("Conflicts with main");
    expect(html).toContain("Resolve conflicts");
  });

  it("says nothing about conflicts on a mergeable PR", async () => {
    const html = await render(detail());
    expect(html).not.toContain("Conflicts with");
    expect(html).not.toContain("Resolve conflicts");
  });
});

describe("PrFloatingHeader loading state", () => {
  // A stack layer swaps the pull request instantly and then waits on a provider
  // round trip. The summary already carries a title, so the only sign the page
  // is mid-navigation is this indicator (#268).
  it("says it is loading while the detail is on its way", async () => {
    const html = await renderToHtml(
      createElement(PrFloatingHeader, {
        pr: summary(),
        detail: null,
        loading: true,
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );

    expect(textOf(html)).toContain("Loading…");
    expect(html).toContain('aria-busy="true"');
  });

  it("says nothing once the detail has landed", async () => {
    const html = await render(detail());

    expect(textOf(html)).not.toContain("Loading…");
  });
});

describe("PrFloatingHeader refresh button", () => {
  const refreshButton = (host: HTMLElement) =>
    host.querySelector('button[aria-label="Refresh this pull request"]') as HTMLButtonElement;
  const mountHeader = (props: { loading?: boolean; refreshing?: boolean }) =>
    mountForInteraction(
      createElement(PrFloatingHeader, {
        pr: summary(),
        detail: detail(),
        ...props,
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );

  it("is enabled and still when nothing is loading", async () => {
    const { host, unmount } = await mountHeader({});
    expect(refreshButton(host).disabled).toBe(false);
    expect(refreshButton(host).innerHTML).not.toContain("animate-spin");
    unmount();
  });

  it("is disabled and spinning while the detail loads", async () => {
    const { host, unmount } = await mountHeader({ loading: true });
    expect(refreshButton(host).disabled).toBe(true);
    expect(refreshButton(host).innerHTML).toContain("animate-spin");
    unmount();
  });

  it("is disabled and spinning while a reload runs behind the detail", async () => {
    const { host, unmount } = await mountHeader({ refreshing: true });
    expect(refreshButton(host).disabled).toBe(true);
    expect(refreshButton(host).innerHTML).toContain("animate-spin");
    unmount();
  });
});

describe("PrFloatingHeader star", () => {
  it("offers to star a PR that isn't starred", async () => {
    const html = await render(detail());

    expect(html).toContain('title="Star"');
    expect(html).toContain('aria-pressed="false"');
  });

  it("offers to unstar a starred PR", async () => {
    const html = await render(detail(), true);

    expect(html).toContain('title="Unstar"');
    expect(html).toContain('aria-pressed="true"');
  });
});

describe("PrFloatingHeader merge pinning", () => {
  const merges: string[] = [];
  stubPrApi({
    mergePr: async (_ref: PrRef, _method: MergeMethod, headSha: string) => {
      merges.push(headSha);
      return { ok: true };
    },
  });
  afterAll(resetPrApi);

  // Opens the Merge menu and picks its first method.
  const merge = async (host: HTMLElement) => {
    const button = [...host.querySelectorAll("button")].find((b) => b.textContent === "Merge");
    await act(async () => button?.click());
    await act(async () => (host.querySelector(".absolute button") as HTMLButtonElement).click());
  };

  it("pins the merge to the diff's commit, not the detail's", async () => {
    merges.length = 0;
    const diffHead = "d".repeat(40);
    const { host, unmount } = await mountForInteraction(
      createElement(PrFloatingHeader, {
        pr: summary(),
        detail: detail({ headSha: "e".repeat(40) }),
        diffHeadSha: diffHead,
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );
    await merge(host);
    await waitFor(() => merges.length === 1);
    expect(merges).toEqual([diffHead]);
    unmount();
  });

  it("refuses to merge when the diff stops short of the PR's last file", async () => {
    merges.length = 0;
    const { host, unmount } = await mountForInteraction(
      createElement(PrFloatingHeader, {
        pr: summary(),
        detail: detail({ headSha: "e".repeat(40) }),
        diffHeadSha: "d".repeat(40),
        diffIncomplete: true,
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );
    await merge(host);
    await waitFor(() => (host.textContent ?? "").includes("first 3,000 changed files"));
    expect(merges).toEqual([]);
    unmount();
  });

  it("refuses to merge while the diff's commit is unknown", async () => {
    merges.length = 0;
    const { host, unmount } = await mountForInteraction(
      createElement(PrFloatingHeader, {
        pr: summary(),
        detail: detail({ headSha: "e".repeat(40) }),
        diffHeadSha: null,
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );
    await merge(host);
    await waitFor(() => (host.textContent ?? "").includes("no reviewed commit"));
    expect(merges).toEqual([]);
    unmount();
  });
});

describe("PrFloatingHeader star toggle", () => {
  const starButton = (host: HTMLElement) =>
    host.querySelector("button[aria-pressed]") as HTMLButtonElement;
  const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

  it("stars with the detail's title when the summary has none", async () => {
    // Summaries from the workspace poller cache carry no title.
    const calls: [PrSummary, boolean][] = [];
    const { host, unmount } = await mountForInteraction(
      createElement(PrFloatingHeader, {
        pr: summary({ title: "" }),
        detail: detail({ title: "Real title" }),
        onBack: () => {},
        starred: false,
        onToggleStar: async (pr, starred) => {
          calls.push([pr, starred]);
        },
      }),
    );

    starButton(host).click();
    await settle();

    expect(calls).toHaveLength(1);
    expect(calls[0]?.[0].title).toBe("Real title");
    expect(calls[0]?.[1]).toBe(false);
    unmount();
  });

  it("shows the error and re-enables the star when the toggle fails", async () => {
    const { host, unmount } = await mountForInteraction(
      createElement(PrFloatingHeader, {
        pr: summary(),
        detail: detail(),
        onBack: () => {},
        starred: true,
        onToggleStar: async () => {
          throw new Error("star failed");
        },
      }),
    );

    starButton(host).click();
    await settle();

    expect(host.textContent).toContain("star failed");
    expect(starButton(host).disabled).toBe(false);
    unmount();
  });
});

describe("PrFloatingHeader viewer's review", () => {
  it("shows the approval in place of the Approve button once the viewer approved", async () => {
    const html = await render(detail({ viewerReview: "approved" }));
    expect(html).toContain("✓ Approved");
    expect(html).not.toContain(">Approve<");
    expect(html).toContain("Request changes");
  });

  it("offers Approve when the viewer hasn't approved", async () => {
    const html = await render(detail({ viewerReview: "changes_requested" }));
    expect(html).toContain(">Approve<");
    expect(html).not.toContain("✓ Approved");
  });

  it("offers Approve when the provider couldn't say who the viewer is", async () => {
    const html = await render(detail());
    expect(html).toContain(">Approve<");
  });

  it("shows the approval as soon as the submit succeeds, then defers to the reloaded detail", async () => {
    // Stands in for the PR cache: the test hands the header a reloaded detail.
    let setDetail: (d: PrDetail) => void = () => {};
    const { host, unmount } = await mountForInteraction(
      createElement(DetailHost, {
        onSetter: (set) => {
          setDetail = set;
        },
      }),
    );
    const buttons = (label: string) =>
      [...host.querySelectorAll("button")].filter((b) => b.textContent === label);

    buttons("Approve")[0]?.click();
    await waitFor(() => buttons("Approve").length === 2, "the approval composer");
    // The header's Approve comes first, the composer's confirm after it.
    buttons("Approve")[1]?.click();
    await waitFor(() => host.textContent?.includes("✓ Approved") ?? false, "the approved label");
    expect(buttons("Approve")).toHaveLength(0);

    // The author asks for another look: the reloaded detail wins.
    act(() => setDetail(detail({ viewerReview: "pending" })));
    await waitFor(() => buttons("Approve").length === 1, "Approve to come back");
    expect(host.textContent).not.toContain("✓ Approved");
    unmount();
  });
});

describe("PrFloatingHeader close", () => {
  const closes: (string | undefined)[] = [];
  let refuse = false;
  // In beforeAll: an earlier suite's resetPrApi would clear a stub set while the file loads.
  beforeAll(() =>
    stubPrApi({
      closePr: async (_ref: PrRef, comment?: string) => {
        closes.push(comment);
        if (refuse) throw new Error("Resource not accessible by integration");
        return { ok: true };
      },
    }),
  );
  afterAll(resetPrApi);

  const mount = (pr: PrSummary, d: PrDetail) =>
    mountForInteraction(
      createElement(PrFloatingHeader, {
        pr,
        detail: d,
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );
  const buttons = (host: HTMLElement, label: string) =>
    [...host.querySelectorAll("button")].filter((b) => b.textContent === label);
  const commentBox = (host: HTMLElement) =>
    host.querySelector<HTMLTextAreaElement>('textarea[aria-label="Close pull request comment"]');
  // Opens the comment box from the header's Close button.
  const openClose = async (host: HTMLElement) => {
    const close = buttons(host, "Close")[0];
    expect(close).toBeDefined();
    await act(async () => close?.click());
    const box = commentBox(host);
    expect(box).not.toBeNull();
    return box as HTMLTextAreaElement;
  };

  it("closes only after the comment box is confirmed, sending the comment", async () => {
    closes.length = 0;
    refuse = false;
    const { host, unmount } = await mount(summary(), detail());
    const box = await openClose(host);
    expect(closes).toEqual([]);
    typeInto(box, "Superseded by #2");
    await act(async () => buttons(host, "Close pull request")[0]?.click());
    await waitFor(() => closes.length === 1, "the close request");
    expect(closes).toEqual(["Superseded by #2"]);
    await waitFor(() => commentBox(host) === null, "the comment box to close");
    unmount();
  });

  it("shows the error and keeps the comment box open when closing fails", async () => {
    closes.length = 0;
    refuse = true;
    const { host, unmount } = await mount(summary(), detail());
    await openClose(host);
    await act(async () => buttons(host, "Close pull request")[0]?.click());
    await waitFor(
      () => host.textContent?.includes("Resource not accessible by integration") ?? false,
      "the error",
    );
    expect(commentBox(host)).not.toBeNull();
    refuse = false;
    unmount();
  });

  it("sends nothing when the comment box is cancelled", async () => {
    closes.length = 0;
    const { host, unmount } = await mount(summary(), detail());
    await openClose(host);
    await act(async () => buttons(host, "Cancel")[0]?.click());
    expect(commentBox(host)).toBeNull();
    expect(closes).toEqual([]);
    unmount();
  });

  it("closes the approval box when Close opens, so one popover shows at a time", async () => {
    const { host, unmount } = await mount(summary(), detail());
    await act(async () => buttons(host, "Approve")[0]?.click());
    expect(host.querySelector('textarea[aria-label="Approve comment"]')).not.toBeNull();
    await openClose(host);
    expect(host.querySelector('textarea[aria-label="Approve comment"]')).toBeNull();
    unmount();
  });

  it("offers no Close on a merged, closed or Azure PR", async () => {
    expect(textOf(await render(detail({ state: "MERGED" })))).not.toMatch(/\bClose\b/);
    expect(textOf(await render(detail({ state: "CLOSED" })))).not.toMatch(/\bClose\b/);
    const azure = await renderToHtml(
      createElement(PrFloatingHeader, {
        pr: summary({ ref: { provider: "azure", org: "o", project: "p", repo: "r", prId: 1 } }),
        detail: detail({ mergeMethods: [] }),
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );
    expect(textOf(azure)).not.toMatch(/\bClose\b/);
  });
});
afterAll(resetSidecarApi);

describe("PrFloatingHeader signed approval", () => {
  const diffHead = "d".repeat(40);
  const providerHead = "e".repeat(40);
  const challenged = {
    challengeId: "c1",
    publicKey: {},
    statement: JSON.stringify({ repo: "octo/repo", pr: 1, head: providerHead, base: "main" }),
    pullRequest: { title: "Add a thing", author: "me", url: "", draft: false },
  };
  const server = stubServerRoutes({
    "GET /api/security-keys/export": () =>
      Response.json({ version: 1, keys: [{ name: "Titan", origin: window.location.origin }] }),
  });
  let key: ReturnType<typeof stubSecurityKey>;
  beforeAll(() => {
    key = stubSecurityKey();
    stubSidecarApi({
      sidecarFetch: async (path: string) =>
        path === "/api/signed-approvals/challenge"
          ? Response.json(challenged)
          : new Response("null", { status: 200 }),
    });
  });
  afterAll(() => {
    server.restore();
    key.restore();
  });

  const mountHeader = (diffIncomplete: boolean) =>
    mountForInteraction(
      createElement(PrFloatingHeader, {
        pr: summary(),
        detail: detail({ headSha: providerHead }),
        diffHeadSha: diffHead,
        diffIncomplete,
        onBack: () => {},
        starred: false,
        onToggleStar: async () => {},
      }),
    );
  const signButton = (host: HTMLElement) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent === "Approve with key");

  it("holds the signature to the diff's commit, not the detail's", async () => {
    const { host, unmount } = await mountHeader(false);
    await waitFor(() => signButton(host) !== undefined, "the button");
    signButton(host)?.click();
    await waitFor(
      () => host.textContent?.includes("has moved past the commit") ?? false,
      "the refusal",
    );
    unmount();
  });

  it("offers nothing to sign when the diff stops short of the PR's last file", async () => {
    const { host, unmount } = await mountHeader(true);
    await waitFor(() => signButton(host) !== undefined, "the button");
    expect(signButton(host)?.disabled).toBe(true);
    expect(signButton(host)?.title).toContain("3,000 changed files");
    unmount();
  });
});

describe("PrFloatingHeader approval commit", () => {
  const OLD = "a".repeat(40);
  const NEW = "b".repeat(40);

  afterAll(resetPrApi);

  const header = (diffHeadSha: string | null, newCommits = false, pr = summary()) =>
    createElement(PrFloatingHeader, {
      pr,
      detail: detail({ viewerReview: "pending" }),
      diffHeadSha,
      newCommits,
      onBack: () => {},
      starred: false,
      onToggleStar: async () => {},
    });

  const open = async (at: string | null = OLD) => {
    const mounted = await mountForInteraction(header(at));
    const approve = () =>
      [...mounted.host.querySelectorAll("button")].filter((b) => b.textContent === "Approve");
    await act(async () => approve()[0]?.click());
    return { ...mounted, approve };
  };

  it("approves the commit the form was opened at and says the PR moved on", async () => {
    const sent: (string | null | undefined)[] = [];
    stubPrApi({
      applyReviewAction: async (_ref, _action, _body, at) => {
        sent.push(at?.headSha);
      },
    });
    const { host, approve, rerender, unmount } = await open();
    expect(host.textContent).not.toContain("Your approval goes on");
    await act(async () => rerender(header(OLD, true)));
    expect(host.textContent).toContain("Your approval goes on aaaaaaa only");
    await act(async () => rerender(header(NEW)));
    expect(host.textContent).toContain("Your approval goes on aaaaaaa only");
    await act(async () => approve()[1]?.click());
    await waitFor(() => sent.length === 1, "the approval");
    expect(sent).toEqual([OLD]);
    await waitFor(() => !host.querySelector('[role="dialog"]'), "the form to close");
    unmount();
  });

  it("sends nothing from a form opened before any commit was on screen", async () => {
    const sent: unknown[] = [];
    stubPrApi({
      applyReviewAction: async (...args) => {
        sent.push(args);
      },
    });
    const { host, approve, rerender, unmount } = await open(null);
    await act(async () => rerender(header(NEW)));
    await act(async () => approve()[1]?.click());
    await waitFor(() => host.textContent?.includes("open it again") ?? false, "the refusal");
    expect(sent).toEqual([]);
    unmount();
  });

  it("requests changes on the commit on screen", async () => {
    const sent: unknown[] = [];
    stubPrApi({
      applyReviewAction: async (_ref, action, body, at) => {
        sent.push([action, body, at?.headSha]);
      },
    });
    const { host, rerender, unmount } = await mountForInteraction(header(OLD));
    const click = (label: string) =>
      act(async () =>
        [...host.querySelectorAll("button")].find((b) => b.textContent === label)?.click(),
      );
    await click("Request changes");
    await act(async () => rerender(header(NEW)));
    const box = host.querySelector("textarea");
    await act(async () => box && typeInto(box, "Fix it"));
    await click("Submit");
    await waitFor(() => sent.length === 1, "the review");
    expect(sent).toEqual([["request_changes", "Fix it", NEW]]);
    unmount();
  });

  it("closes the form when another PR of the stack is shown", async () => {
    const { host, rerender, unmount } = await open();
    expect(host.querySelector('[role="dialog"]')).not.toBeNull();
    const other = summary({ ref: { provider: "github", owner: "octo", repo: "repo", number: 2 } });
    await act(async () => rerender(header(NEW, false, other)));
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    unmount();
  });
});
