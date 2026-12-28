import { afterAll, beforeEach, describe, expect, it, spyOn } from "bun:test";
import * as settings from "../lib/settings";
import { mountForInteraction, waitFor } from "../test/render";
import CodeModeSection from "./CodeModeSection";

type Settings = settings.Settings;

let stored: boolean | null = null;
let refusal: string | null = null;
const get = spyOn(settings, "getSettings").mockImplementation(
  async () => ({ codeMode: stored }) as Settings,
);
const set = spyOn(settings, "setCodeMode").mockImplementation(async (enabled) => {
  if (refusal) throw new Error(refusal);
  stored = enabled ? true : null;
  return { codeMode: stored } as Settings;
});

afterAll(() => {
  get.mockRestore();
  set.mockRestore();
});

describe("CodeModeSection", () => {
  beforeEach(() => {
    stored = null;
    refusal = null;
  });

  async function mounted() {
    const { host, unmount } = await mountForInteraction(<CodeModeSection />, 0);
    const box = host.querySelector("input") as HTMLInputElement;
    await waitFor(() => !box.disabled, "the setting to load");
    return { host, box, unmount };
  }

  it("is off until it is ticked, and saves each tick", async () => {
    const { box, unmount } = await mounted();
    expect(box.checked).toBe(false);
    box.click();
    await waitFor(() => box.checked && !box.disabled, "the switch to turn on");
    box.click();
    await waitFor(() => !box.checked && !box.disabled, "the switch to turn off");
    expect(stored).toBeNull();
    unmount();
  });

  it("stays off and shows why when the server refuses", async () => {
    refusal = "Monty isn't installed at /x/monty.";
    const { host, box, unmount } = await mounted();
    box.click();
    await waitFor(() => host.textContent?.includes(refusal ?? "") === true, "the reason");
    expect(box.checked).toBe(false);
    unmount();
  });
});
