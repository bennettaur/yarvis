import { afterAll, afterEach, describe, expect, it } from "bun:test";
import type { KeepAwakeConfig } from "../lib/keepAwake";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import KeepAwakeSettings from "./KeepAwakeSettings";

afterAll(resetSidecarApi);

describe("KeepAwakeSettings", () => {
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
  });

  it("saves each tick at once, keeping the other setting", async () => {
    let stored: KeepAwakeConfig = { keepDisplayOn: false, duringHeadsDown: true };
    const saves: KeepAwakeConfig[] = [];
    stubSidecarApi({
      sidecarFetch: async (_path: string, init?: RequestInit) => {
        if (init?.method === "PUT") {
          stored = JSON.parse(String(init.body)) as KeepAwakeConfig;
          saves.push(stored);
        }
        return new Response(JSON.stringify(stored));
      },
    });
    const { host, unmount } = await mountForInteraction(<KeepAwakeSettings />, 0);
    cleanup = unmount;
    const box = (label: string) =>
      [...host.querySelectorAll("label")]
        .find((l) => l.textContent?.startsWith(label))
        ?.querySelector("input") ?? null;
    await waitFor(() => box("Keep the display on too") !== null, "the settings to load");
    expect(box("Keep awake while heads-down mode runs")?.checked).toBe(true);

    box("Keep the display on too")?.click();
    await waitFor(() => saves.length === 1, "the save");
    expect(saves[0]).toEqual({ keepDisplayOn: true, duringHeadsDown: true });
    await waitFor(() => box("Keep the display on too")?.checked === true, "the saved tick");

    box("Keep awake while heads-down mode runs")?.click();
    await waitFor(() => saves.length === 2, "the second save");
    expect(saves[1]).toEqual({ keepDisplayOn: true, duringHeadsDown: false });
    await waitFor(
      () => box("Keep awake while heads-down mode runs")?.checked === false,
      "the second saved tick",
    );
  });
});
