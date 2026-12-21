import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import {
  type OpenReviewRequest,
  type OpenWorkspaceRequest,
  onOpenPlace,
  onOpenReview,
  onOpenWorkspace,
} from "../../lib/nav";
import { visitPlace } from "../../lib/recentPlaces";
import { clearResourceCache } from "../../lib/resourceCache";
import { mountForInteraction, renderToHtml, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import QuickSwitcher from "./QuickSwitcher";

const WORKSPACES = [
  {
    id: "w1",
    name: "Auth token refresh",
    slug: "auth",
    status: "active",
    repoNames: ["yarvis"],
    prs: [],
  },
  {
    id: "w2",
    name: "Calendar sync fix",
    slug: "cal",
    status: "active",
    repoNames: ["yarvis"],
    prs: [],
  },
];

const REVIEWS = [
  {
    id: "r1",
    name: "Friday reviews",
    status: "active",
    prs: [
      {
        id: "r1-pr0",
        ref: { provider: "github", owner: "acme", repo: "api", number: 42 },
        title: "Speed up the PR poller",
        author: "octo",
        headRef: null,
      },
    ],
  },
];

/** While set, the workspace list doesn't answer until it resolves. */
let workspacesGate: Promise<void> | null = null;

stubSidecarApi({
  sidecarFetch: async (path: string) => {
    if (path.startsWith("/api/workspaces") && workspacesGate) await workspacesGate;
    const body = path.startsWith("/api/review-workspaces")
      ? REVIEWS
      : path.startsWith("/api/workspaces")
        ? WORKSPACES
        : [];
    return new Response(JSON.stringify(body), { status: 200 });
  },
});

const rowTitles = (host: HTMLElement) =>
  [...host.querySelectorAll("li button span.text-sm")].map((el) => el.textContent);

const pressKey = (target: Element, key: string) =>
  target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));

let unmount: (() => void) | undefined;
beforeEach(() => {
  clearResourceCache();
  localStorage.removeItem("yarvis.recentPlaces");
});
afterEach(() => {
  unmount?.();
  unmount = undefined;
  visitPlace(null);
});
afterAll(() => {
  resetSidecarApi();
  clearResourceCache();
  localStorage.removeItem("yarvis.recentPlaces");
});

async function mountOpen(onClose: () => void = () => {}) {
  const mounted = await mountForInteraction(createElement(QuickSwitcher, { open: true, onClose }));
  unmount = mounted.unmount;
  await waitFor(() => rowTitles(mounted.host).includes("Friday reviews"), "the lists to load");
  return mounted.host;
}

describe("QuickSwitcher", () => {
  it("renders nothing while closed", async () => {
    expect(
      await renderToHtml(createElement(QuickSwitcher, { open: false, onClose: () => {} })),
    ).toBe("");
  });

  it("opens with the previous workspace first, so Enter flips back to it", async () => {
    visitPlace({ kind: "workspace", id: "w1" });
    visitPlace({ kind: "workspace", id: "w2" });
    const opened: OpenWorkspaceRequest[] = [];
    const stop = onOpenWorkspace((r) => opened.push(r));
    let closed = false;
    try {
      const host = await mountOpen(() => {
        closed = true;
      });
      expect(rowTitles(host)[0]).toBe("Auth token refresh");
      pressKey(host.querySelector("input") as HTMLInputElement, "Enter");
      await waitFor(() => opened.length === 1, "the workspace to open");
      expect(opened[0]).toEqual({ id: "w1" });
      expect(closed).toBe(true);
    } finally {
      stop();
    }
  });

  it("finds a review PR by its title and opens it in its review workspace", async () => {
    const opened: OpenReviewRequest[] = [];
    const stop = onOpenReview((r) => opened.push(r));
    try {
      const host = await mountOpen();
      const input = host.querySelector("input") as HTMLInputElement;
      typeInto(input, "poller");
      await waitFor(() => rowTitles(host)[0] === "Speed up the PR poller", "the PR row");
      pressKey(input, "Enter");
      await waitFor(() => opened.length === 1, "the review to open");
      expect(opened[0]).toEqual({ workspaceId: "r1", prId: "r1-pr0" });
    } finally {
      stop();
    }
  });

  it("moves the selection with the arrow keys", async () => {
    const host = await mountOpen();
    const input = host.querySelector("input") as HTMLInputElement;
    const current = () => host.querySelector('[aria-current="true"]')?.textContent ?? "";
    const first = current();
    pressKey(input, "ArrowDown");
    await waitFor(() => current() !== first, "the selection to move");
    pressKey(input, "ArrowUp");
    await waitFor(() => current() === first, "the selection to move back");
  });

  it("doesn't let Enter go somewhere else while the previous place is still loading", async () => {
    visitPlace({ kind: "workspace", id: "w1" });
    visitPlace(null);
    let release = () => {};
    workspacesGate = new Promise((resolve) => {
      release = resolve;
    });
    const opened: OpenWorkspaceRequest[] = [];
    const stopWorkspace = onOpenWorkspace((r) => opened.push(r));
    const stopPlace = onOpenPlace(() => opened.push({ id: "place" }));
    try {
      const mounted = await mountForInteraction(
        createElement(QuickSwitcher, { open: true, onClose: () => {} }),
      );
      unmount = mounted.unmount;
      const input = mounted.host.querySelector("input") as HTMLInputElement;
      await waitFor(() => mounted.host.textContent?.includes("Loading…") ?? false, "loading");
      pressKey(input, "Enter");
      expect(opened).toEqual([]);

      release();
      await waitFor(() => rowTitles(mounted.host)[0] === "Auth token refresh", "the lists");
      pressKey(input, "Enter");
      await waitFor(() => opened.length === 1, "the workspace to open");
      expect(opened[0]).toEqual({ id: "w1" });
    } finally {
      workspacesGate = null;
      stopWorkspace();
      stopPlace();
    }
  });

  it("says so when nothing matches", async () => {
    const host = await mountOpen();
    typeInto(host.querySelector("input") as HTMLInputElement, "zzzz nothing");
    await waitFor(
      () => host.textContent?.includes("Nothing matches that.") ?? false,
      "the empty state",
    );
  });

  it("closes on Esc", async () => {
    let closed = false;
    await mountOpen(() => {
      closed = true;
    });
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(closed).toBe(true);
  });
});
