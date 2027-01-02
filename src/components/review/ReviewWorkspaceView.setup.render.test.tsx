import { afterAll, afterEach, beforeEach, expect, it } from "bun:test";
import { createElement } from "react";
import { invalidate } from "../../lib/resourceCache";
import type { ReviewWorkspace, ReviewWorkspacePr } from "../../lib/reviewWorkspaces/api";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetReviewApi, stubReviewApi } from "../../test/reviewWorkspacesApi";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import ReviewWorkspaceView from "./ReviewWorkspaceView";

const HEAD = "h".repeat(40);
const asked = {
  id: "pr1",
  workspaceId: "ws",
  refKey: "gh:octo/repo/7",
  ref: { provider: "github", owner: "octo", repo: "repo", number: 7 },
  title: "Cache user lookups",
  colorIndex: 0,
  position: 0,
  status: "ready",
  worktreeStatus: "ready",
  headSha: HEAD,
  mergeBaseSha: "b".repeat(40),
  setupConsent: null,
  setupStatus: null,
  setupLog: null,
} as ReviewWorkspacePr;

let unmount = () => {};
beforeEach(() => {
  localStorage.clear();
  invalidate("");
});
afterEach(() => unmount());
afterAll(() => {
  resetReviewApi();
  resetSidecarApi();
  invalidate("");
});

it("brings the output forward once the user agrees to run setup, then how it ended", async () => {
  let row = asked;
  let finish = () => {};
  const finished = new Promise<void>((resolve) => {
    finish = resolve;
  });
  stubSidecarApi({ sidecarFetch: async () => new Response("{}", { status: 503 }) });
  stubReviewApi({
    getReviewWorkspace: async () =>
      ({ id: "ws", name: "Cache review", status: "active", prs: [row] }) as ReviewWorkspace,
    reviewChangedFiles: async () => ({ headSha: HEAD, mergeBaseSha: "b".repeat(40), files: [] }),
    reviewTree: async () => ({ headSha: HEAD, paths: [] }),
    reviewSetupInfo: async () => ({
      script: "bun install",
      author: "octo",
      branch: "cache",
      headSha: HEAD,
      withheldEnv: [],
      consent: null,
      status: null,
      log: null,
    }),
    answerReviewSetup: async () => {
      row = { ...asked, setupConsent: "granted", setupHeadSha: HEAD, setupStatus: "running" };
      return row;
    },
    followReviewPrProgress: async function* () {
      yield { type: "log", text: "installing packages\n" };
      await finished;
      yield { type: "done", phase: "setup", status: "failed", error: "setup script exited 1" };
    },
  });
  const mounted = await mountForInteraction(
    createElement(ReviewWorkspaceView, {
      workspaceId: "ws",
      onFocusHandled: () => {},
      onBack: () => {},
      onArchived: () => {},
    }),
  );
  unmount = mounted.unmount;
  const { host } = mounted;
  const button = (label: string) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith(label));
  await waitFor(() => button("Setup hasn't run") !== undefined, "the offer to run setup");
  button("Setup hasn't run")?.click();
  await waitFor(() => button("Run setup") !== undefined, "the script to load");
  button("Run setup")?.click();
  await waitFor(
    () => host.textContent?.includes("installing packages") === true,
    "the setup output",
  );
  expect(host.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toContain("Setup");
  expect(button("Setup is running · see the output")).toBeDefined();
  row = { ...row, setupStatus: "failed", setupLog: "installing packages\nsetup script exited 1\n" };
  finish();
  await waitFor(
    () => host.querySelector("pre")?.textContent?.endsWith("setup script exited 1\n") === true,
    "the output kept",
  );
  expect(button("Setup failed · see the output")).toBeDefined();
});
