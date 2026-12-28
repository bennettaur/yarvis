import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { clearResourceCache } from "../../lib/resourceCache";
import type { Teammate, Teammates } from "../../lib/teammates";
import { resetPtyApi, stubPtyApi } from "../../test/ptyApi";
import { mountForInteraction, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

const attached: string[] = [];
const killed: string[] = [];
const resized: string[] = [];

stubPtyApi({
  attachPty: async (id: string) => {
    attached.push(id);
    return { scrollback: [], endOffset: 0 };
  },
  killPty: async (id: string) => {
    killed.push(id);
  },
  resizePty: async (id: string) => {
    resized.push(id);
  },
  writePty: async () => {},
  onPtyOutput: async () => () => {},
  onPtyExit: async () => () => {},
  onPtyGrid: () => () => {},
});
const { default: WorkspaceTeammates } = await import("./WorkspaceTeammates");

const teammate = (pane: number, fields: Partial<Teammate>): Teammate => ({
  id: `ws-teammate:w1/77/${pane}`,
  name: null,
  scrolledInTmux: false,
  work: null,
  lastAction: null,
  model: null,
  ...fields,
});

let answer: Teammates;
let status = 200;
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
  resized.length = 0;
  status = 200;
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
      return new Response(JSON.stringify(answer), { status });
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
    // Both are ready by the time xterm draws, which is when a panel that sizes
    // or focuses itself has done so.
    await waitFor(() => host.querySelectorAll(".xterm-rows > div").length > 2, "both screens");
    expect(resized).toEqual([]);
    expect(host.contains(document.activeElement)).toBe(false);
  });

  it("lays cards out in a grid or a row, at one size, and remembers it", async () => {
    // Its own panes, since a card's state outlives the tab.
    answer.teammates = [teammate(5, { name: "tests" }), teammate(6, { name: "docs" })];
    const button = (host: HTMLElement, text: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === text);
    const host = await mount();
    await waitFor(() => attached.length === 2, "both terminals");
    const layout = card(host, "tests").parentElement?.classList;
    expect(layout?.contains("grid")).toBe(true);
    expect(button(host, "Grid")?.getAttribute("aria-pressed")).toBe("true");
    card(host, "docs").querySelector<HTMLButtonElement>('[aria-label*="full width"]')?.click();
    await waitFor(() => !!host.querySelector('[aria-label="Shrink docs"]'), "the wide card");
    expect(card(host, "docs").style.gridColumn).toContain("-1");
    expect(card(host, "tests").style.gridColumn).toBe("");

    button(host, "Row")?.click();
    await waitFor(() => card(host, "tests").style.width === "520px", "the row");
    expect(layout?.contains("flex")).toBe(true);
    expect(card(host, "docs").style.width).toBe("100%");
    const size = host.querySelector<HTMLInputElement>('input[type="range"]');
    if (!size) throw new Error("no size slider");
    typeInto(size, "800");
    await waitFor(() => card(host, "tests").style.width === "800px", "the new size");
    unmount();

    const again = await mount();
    await waitFor(() => !!again.querySelector("section"), "the cards again");
    expect(button(again, "Row")?.getAttribute("aria-pressed")).toBe("true");
    expect(card(again, "tests").style.width).toBe("800px");
    card(again, "docs").querySelector<HTMLButtonElement>('[aria-label="Shrink docs"]')?.click();
    await waitFor(() => card(again, "docs").style.width === "800px", "the shrunk card");
  });

  it("says when the teammates can't be read", async () => {
    status = 500;
    const host = await mount();
    await waitFor(() => !!host.textContent?.includes("read teammates failed: 500"), "the error");
  });

  it("folds a card without ending its teammate, and remembers it", async () => {
    answer.teammates = [teammate(3, { name: "tests" }), teammate(4, { name: "docs" })];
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
    await waitFor(
      () => !!host.textContent?.includes("Typing here does nothing"),
      "the scrolled-back notice",
    );
  });

  it("says plainly when there is no team, or no tmux to show it with", async () => {
    answer = { teammates: [], tmuxMissing: false };
    const none = await mount();
    await waitFor(() => !!none.textContent?.includes("No agent team found"), "the empty text");
    unmount();
    clearResourceCache();
    answer = { teammates: [], tmuxMissing: true };
    const noTmux = await mount();
    await waitFor(() => !!noTmux.textContent?.includes("can't find tmux"), "the tmux text");
  });
});
