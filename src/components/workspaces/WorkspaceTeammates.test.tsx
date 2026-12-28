import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { clearResourceCache } from "../../lib/resourceCache";
import type { Teammate, Teammates } from "../../lib/teammates";
import { resetPtyApi, stubPtyApi } from "../../test/ptyApi";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

const attached: string[] = [];
const killed: string[] = [];

stubPtyApi({
  attachPty: async (id: string) => {
    attached.push(id);
    return { scrollback: [], endOffset: 0 };
  },
  killPty: async (id: string) => {
    killed.push(id);
  },
  resizePty: async () => {},
  writePty: async () => {},
  onPtyOutput: async () => () => {},
  onPtyExit: async () => () => {},
  onPtyGrid: () => () => {},
});
const { default: WorkspaceTeammates } = await import("./WorkspaceTeammates");

const teammate = (pane: number, fields: Partial<Teammate>): Teammate => ({
  id: `ws-teammate:w1/77/${pane}`,
  name: null,
  leadSessionKey: "ws-claude:w1",
  claudeSessionId: null,
  cols: 99,
  rows: 30,
  scrolledInTmux: false,
  work: null,
  lastAction: null,
  model: null,
  ...fields,
});

let answer: Teammates;
let unmount = () => {};

async function mount() {
  const mounted = await mountForInteraction(
    createElement(WorkspaceTeammates, { workspaceId: "w1" }),
    0,
  );
  unmount = mounted.unmount;
  return mounted.host;
}

const card = (host: HTMLElement, name: string) => {
  const found = host.querySelector<HTMLElement>(`section[aria-label="${name}"]`);
  if (!found) throw new Error(`no card for ${name}`);
  return found;
};

beforeEach(() => {
  attached.length = 0;
  killed.length = 0;
  answer = {
    teammates: [
      teammate(0, { name: "tests", work: "testing", lastAction: "Bash cargo", model: "opus" }),
      teammate(1, { name: "docs" }),
    ],
    tmuxMissing: false,
  };
  stubSidecarApi({
    sidecarFetch: async (path: string) => {
      expect(path).toBe("/api/workspaces/w1/teammates");
      return new Response(JSON.stringify(answer));
    },
  });
});
afterEach(() => {
  unmount();
  clearResourceCache();
  localStorage.clear();
});
afterAll(() => {
  resetPtyApi();
  resetSidecarApi();
});

describe("WorkspaceTeammates", () => {
  it("shows each teammate's terminal with what it is doing", async () => {
    const host = await mount();
    await waitFor(() => attached.length === 2, "both terminals");
    expect(attached.sort()).toEqual(["ws-teammate:w1/77/0", "ws-teammate:w1/77/1"]);
    expect(card(host, "tests").textContent).toContain("🧪 testing · Bash cargo · opus");
    expect(card(host, "docs").textContent).toContain("No activity reported yet");
    expect(host.querySelector('[role="status"]')).toBeNull();
  });

  it("folds a card without ending its teammate, and remembers it", async () => {
    const host = await mount();
    await waitFor(() => attached.length === 2, "both terminals");
    card(host, "docs").querySelector<HTMLButtonElement>("button[aria-expanded]")?.click();
    await waitFor(() => !card(host, "docs").querySelector(".xterm"), "the folded card");
    expect(card(host, "tests").querySelector(".xterm")).not.toBeNull();
    unmount();

    const again = await mount();
    await waitFor(() => !!card(again, "tests").querySelector(".xterm"), "the open card");
    expect(card(again, "docs").querySelector(".xterm")).toBeNull();
    card(again, "docs").querySelector<HTMLButtonElement>("button[aria-expanded]")?.click();
    await waitFor(() => !!card(again, "docs").querySelector(".xterm"), "the card to open");
    expect(killed).toEqual([]);
  });

  it("says when typing goes nowhere because tmux is scrolled back", async () => {
    answer.teammates = [teammate(2, { name: "docs", scrolledInTmux: true })];
    const host = await mount();
    await waitFor(() => host.querySelector('[role="status"]') !== null, "the notice");
    expect(host.querySelector('[role="status"]')?.textContent).toContain(
      "Typing here does nothing",
    );
  });

  it("says plainly when there is no team, or no tmux to show it with", async () => {
    answer = { teammates: [], tmuxMissing: false };
    const none = await mount();
    await waitFor(() => !!none.textContent?.includes("No agent team is running"), "the empty text");
    unmount();
    clearResourceCache();
    answer = { teammates: [], tmuxMissing: true };
    const noTmux = await mount();
    await waitFor(() => !!noTmux.textContent?.includes("can't find tmux"), "the tmux text");
  });
});
