import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../test/workspacesApi";

const patch = ["@@ -1,1 +1,1 @@", "-# Old", "+# New title"].join("\n");
const fileReads: string[] = [];

stubWorkspacesApi({
  workspaceRepoFileDiff: async (_ws, _repo, path) => ({ path, patch }),
  workspaceRepoFile: async (_ws, _repo, path) => {
    fileReads.push(path);
    return { path, content: "# New title\n\nBody", unreadable: null, hash: "h", size: 20 };
  },
});
afterAll(resetWorkspacesApi);

const { default: WorkspaceFileDiff } = await import("./WorkspaceFileDiff");

let cleanup: (() => void) | null = null;
afterEach(() => {
  cleanup?.();
  cleanup = null;
  fileReads.length = 0;
});

async function mount(path: string) {
  const mounted = await mountForInteraction(
    // A worktree other than the primary keeps the review-comment layer, and its
    // fetch, out of the way.
    createElement(WorkspaceFileDiff, { workspaceId: "ws", repoId: "r", path, worktree: "/wt" }),
  );
  cleanup = mounted.unmount;
  return mounted.host;
}

const button = (root: HTMLElement, label: string) =>
  [...root.querySelectorAll("button")].find((b) => b.textContent === label);

describe("WorkspaceFileDiff markdown preview", () => {
  it("offers no preview for a file that isn't markdown", async () => {
    const host = await mount("src/app.ts");
    expect(button(host, "Preview")).toBeUndefined();
  });

  // The worktree's copy is read only once the preview is asked for.
  it("renders the worktree's copy when Preview is chosen", async () => {
    const host = await mount("README.md");
    expect(fileReads).toEqual([]);

    button(host, "Preview")?.click();
    await waitFor(() => host.querySelector("[data-markdown-preview] h1") != null);

    expect(host.querySelector("[data-markdown-preview] h1")?.textContent).toBe("New title");
    expect(fileReads).toEqual(["README.md"]);

    button(host, "Diff")?.click();
    await waitFor(() => host.querySelector("[data-markdown-preview]") == null);
    expect(host.textContent).toContain("# Old");
  });
});
