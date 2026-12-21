import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { ContainerStatus } from "../lib/factoryContainers";
import type { Repo } from "../lib/repos";
import { mountForInteraction, waitFor } from "../test/render";
import { resetReposApi, stubReposApi } from "../test/reposApi";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import FactoryContainersSection from "./FactoryContainersSection";

const REPOS = [
  { id: "r1", owner: "acme", repo: "widget", containerBuilds: true },
  { id: "r2", owner: "acme", repo: "gadget" },
] as unknown as Repo[];

const READY: ContainerStatus["runtime"] = {
  architecture: "arm64",
  macosVersion: "26.1",
  containerVersion: "1.7.1",
  systemRunning: true,
  claudeVersion: "2.1.3",
  problems: [],
};

let status: ContainerStatus;
const posts: string[] = [];

function json(body: unknown, init?: ResponseInit): Response {
  return new Response(JSON.stringify(body), {
    ...init,
    headers: { "content-type": "application/json" },
  });
}

stubReposApi({ listRepos: async () => REPOS });
stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if (init?.method === "POST") {
      posts.push(path);
      if (path.endsWith("/check")) {
        return json({ state: "stale", expectedTag: "t", commit: "abcdef0123456789" });
      }
      return json({ started: true }, { status: 202 });
    }
    if (path.endsWith("/output")) {
      return json({ output: "Step 3/9 apt-get", error: "`container build` failed" });
    }
    return json(status);
  },
});

afterAll(() => {
  resetSidecarApi();
  resetReposApi();
});

beforeEach(() => {
  posts.length = 0;
  status = {
    runtime: READY,
    images: [
      {
        key: "base",
        image: "base",
        repoId: null,
        status: "ready",
        tag: "yarvis-factory-base:0123456789abcdef",
        baseCommit: null,
        startedAt: null,
        finishedAt: "2026-12-15T09:00:00Z",
      },
    ],
  };
});

function button(scope: Element, text: string): HTMLButtonElement {
  const found = [...scope.querySelectorAll("button")].find((b) => b.textContent === text);
  if (!found) throw new Error(`no ${text} button`);
  return found;
}

describe("FactoryContainersSection", () => {
  it("says what the Mac is missing and builds nothing until it's fixed", async () => {
    status.runtime = {
      ...READY,
      containerVersion: null,
      systemRunning: false,
      problems: ["Apple's `container` CLI isn't installed."],
    };
    const { host, unmount } = await mountForInteraction(createElement(FactoryContainersSection));
    await waitFor(() => host.textContent?.includes("isn't installed") ?? false, "the problem");
    expect(host.textContent).toContain("not installed");
    expect(button(host, "Rebuild").disabled).toBe(true);
    expect(button(host, "Check").disabled).toBe(true);
    unmount();
  });

  it("lists a layer only for repos that build in a container, and rebuilds and checks it", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryContainersSection));
    await waitFor(() => host.textContent?.includes("acme/widget") ?? false, "the repo layer");
    expect(host.textContent).toContain("yarvis-factory-base:0123456789abcdef");
    expect(host.textContent).not.toContain("acme/gadget");

    const row = [...host.querySelectorAll("div.rounded-lg")].find((d) =>
      d.textContent?.includes("acme/widget"),
    );
    if (!row) throw new Error("no widget row");
    button(row, "Check").click();
    await waitFor(() => row.textContent?.includes("Out of date") ?? false, "the check");
    expect(row.textContent).toContain("abcdef012345");

    button(row, "Rebuild").click();
    await waitFor(() => posts.includes("/api/factory/containers/repos/r1/rebuild"), "the rebuild");
    expect(posts).toEqual([
      "/api/factory/containers/repos/r1/check",
      "/api/factory/containers/repos/r1/rebuild",
    ]);
    // The reload the rebuild starts.
    await waitFor(() => !button(row, "Rebuild").disabled, "the reload");
    unmount();
  });
});

describe("FactoryContainersSection build output", () => {
  it("reads a build's output only when asked", async () => {
    status.images[0] = { ...status.images[0], status: "failed" } as ContainerStatus["images"][0];
    const { host, unmount } = await mountForInteraction(createElement(FactoryContainersSection));
    await waitFor(() => host.textContent?.includes("The last build failed") ?? false, "the row");
    expect(host.textContent).not.toContain("apt-get");

    button(host, "Show build output").click();
    await waitFor(() => host.textContent?.includes("Step 3/9 apt-get") ?? false, "the output");
    expect(host.textContent).toContain("`container build` failed");
    unmount();
  });
});
