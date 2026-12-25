import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { WorkspaceEnvFile, WorkspaceRepoDetail } from "../../lib/workspaces";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../test/workspacesApi";
import WorkspaceEnvControl from "./WorkspaceEnvControl";

const FILE: WorkspaceEnvFile = {
  path: ".env",
  writtenAt: "2026-01-01T00:00:00Z",
  expiresAt: "2026-01-01T01:00:00Z",
};

let calls: string[] = [];
let failure: string | null = null;
let release = () => {};

stubWorkspacesApi({
  fillWorkspaceEnv: async (ws: string, wr: string) => {
    calls.push(`fill ${ws} ${wr}`);
    await new Promise<void>((resolve) => {
      release = resolve;
    });
    if (failure) throw new Error(failure);
    return FILE;
  },
  removeWorkspaceEnv: async (ws: string, wr: string) => {
    calls.push(`remove ${ws} ${wr}`);
  },
});
afterAll(resetWorkspacesApi);

let unmount = () => {};
beforeEach(() => {
  calls = [];
  failure = null;
});
afterEach(() => unmount());

async function mount(envTemplate: string | null, envFile: WorkspaceEnvFile | null, canFill = true) {
  const repo = { id: "wr", envFile, repo: { envTemplate, envPath: null } };
  let changed = 0;
  const view = await mountForInteraction(
    createElement(WorkspaceEnvControl, {
      workspaceId: "ws",
      repo: repo as unknown as WorkspaceRepoDetail,
      canFill,
      onChanged: () => {
        changed += 1;
      },
    }),
  );
  unmount = view.unmount;
  const buttons = () => [...view.host.querySelectorAll("button")];
  return {
    host: view.host,
    labels: () => buttons().map((b) => b.textContent),
    click: (label: string) =>
      buttons()
        .find((b) => b.textContent === label)
        ?.click(),
    changed: () => changed,
  };
}

describe("WorkspaceEnvControl", () => {
  it("shows nothing for a repo with no template and no file", async () => {
    expect((await mount(null, null)).host.textContent).toBe("");
  });

  it("fills only on a click, and waits for 1Password", async () => {
    const view = await mount("A=op://v/i/f", null);
    expect(view.labels()).toEqual(["Fill .env"]);
    expect(calls).toEqual([]);
    view.click("Fill .env");
    await waitFor(() => view.labels()[0] === "Waiting for 1Password…", "the waiting label");
    release();
    await waitFor(() => view.changed() === 1, "the reload");
    expect(calls).toEqual(["fill ws wr"]);
  });

  it("says why a fill failed", async () => {
    failure = "1Password: not signed in";
    const view = await mount("A=op://v/i/f", null);
    view.click("Fill .env");
    await waitFor(() => calls.length === 1, "the call");
    release();
    await waitFor(() => view.host.querySelector("[role=alert]") !== null, "the error");
    expect(view.host.textContent).toContain("not signed in");
    expect(view.changed()).toBe(0);
  });

  it("only offers removal while the repo isn't ready", async () => {
    expect((await mount("A=op://v/i/f", null, false)).labels()).toEqual([]);
    unmount();
    expect((await mount("A=op://v/i/f", FILE, false)).labels()).toEqual(["Remove secrets"]);
  });

  it("offers to remove a file whose template was since cleared", async () => {
    const view = await mount(null, FILE);
    expect(view.host.textContent).toContain(".env filled, removed ");
    expect(view.labels()).toEqual(["Remove secrets"]);
    view.click("Remove secrets");
    await waitFor(() => view.changed() === 1, "the reload");
    expect(calls).toEqual(["remove ws wr"]);
  });
});
