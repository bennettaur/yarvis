import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { FactoryRun } from "../../lib/factory";
import type { Repo } from "../../lib/repos";
import { clearResourceCache } from "../../lib/resourceCache";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetReposApi, stubReposApi } from "../../test/reposApi";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import FactoryPanel from "./FactoryPanel";

const REPO = { id: "r1", owner: "acme", repo: "widget" } as Repo;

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
    status: "queued",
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
    ...over,
  };
}

let runs: FactoryRun[] = [];
const posts: { path: string; body: unknown }[] = [];
let runsReads = 0;

const json = (value: unknown) =>
  new Response(JSON.stringify(value), { headers: { "content-type": "application/json" } });

stubReposApi({ listRepos: async () => [REPO] });
stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    if (method === "POST") {
      posts.push({ path, body: init?.body ? JSON.parse(String(init.body)) : null });
      return json({ ok: true, run: run({}) });
    }
    if (path === "/api/factory/config")
      return json({ maxInFlight: 1, paused: false, buildTimeoutMinutes: 120 });
    runsReads += 1;
    return json({ runs });
  },
});

afterAll(() => {
  resetSidecarApi();
  resetReposApi();
});

beforeEach(() => {
  clearResourceCache();
  posts.length = 0;
});

describe("FactoryPanel", () => {
  it("shows each run's state, its workspace and its PR", async () => {
    runs = [
      run({ id: "b", status: "building", workspaceId: "w1", sourceTitle: "Being built" }),
      run({
        id: "p",
        status: "pr_open",
        workspaceId: "w2",
        prNumber: 41,
        prUrl: "https://github.com/acme/widget/pull/41",
        sourceTitle: "Done",
      }),
    ];
    const opened: string[] = [];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: (id: string) => opened.push(id) }),
    );
    await waitFor(() => host.textContent?.includes("Being built") ?? false, "the runs");
    expect(host.textContent).toContain("Building");
    expect(host.textContent).toContain("PR ready");
    expect(host.textContent).toContain("PR #41");
    const workspaceButton = [...host.querySelectorAll("button")].find(
      (b) => b.textContent === "Workspace",
    );
    workspaceButton?.click();
    expect(opened).toEqual(["w1"]);
    unmount();
  });

  it("queues the issue number for the chosen repo", async () => {
    runs = [];
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryPanel, { onOpenWorkspace: () => {} }),
    );
    await waitFor(() => host.querySelector("option") !== null, "the repo list");
    const input = host.querySelector<HTMLInputElement>("input[placeholder='123']");
    if (!input) throw new Error("no issue input");
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
    setter?.call(input, "12");
    input.dispatchEvent(new Event("input", { bubbles: true }));
    await waitFor(() => input.value === "12", "the typed number");
    const readsBefore = runsReads;
    host
      .querySelector("form")
      ?.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    await waitFor(() => posts.length === 1, "the queue request");
    expect(posts[0]).toEqual({ path: "/api/factory/runs", body: { repoId: "r1", number: 12 } });
    await waitFor(() => runsReads > readsBefore, "the list re-read after queueing");
    unmount();
  });
});
