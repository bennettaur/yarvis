import { afterAll, afterEach, describe, expect, it } from "bun:test";
import type { BrowserHistoryStatus } from "../lib/browserHistory";
import { mountForInteraction, typeInto, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import BrowserHistorySection from "./BrowserHistorySection";

const realConfirm = window.confirm;

afterAll(resetSidecarApi);

describe("BrowserHistorySection", () => {
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
    window.confirm = realConfirm;
  });

  async function mount() {
    let stored: BrowserHistoryStatus = {
      retentionDays: 30,
      count: 12,
      oldestAt: "2026-03-02T09:00:00.000Z",
    };
    const calls: { method: string; body?: unknown }[] = [];
    stubSidecarApi({
      sidecarFetch: async (_path: string, init?: RequestInit) => {
        const method = init?.method ?? "GET";
        const body = init?.body ? JSON.parse(String(init.body)) : undefined;
        calls.push({ method, body });
        if (method === "PUT") stored = { ...stored, ...body };
        if (method === "DELETE") stored = { ...stored, count: 0, oldestAt: null };
        return new Response(JSON.stringify(stored));
      },
    });
    const { host, unmount } = await mountForInteraction(<BrowserHistorySection />, 0);
    cleanup = unmount;
    await waitFor(() => host.textContent?.includes("12 page visits stored") ?? false, "the count");
    const click = (label: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === label)?.click();
    const input = host.querySelector("input") as HTMLInputElement;
    return { host, calls, click, input };
  }

  it("saves how long pages are kept", async () => {
    const { host, calls, click, input } = await mount();
    expect(input.value).toBe("30");
    typeInto(input, "7");
    click("Save");
    await waitFor(() => host.textContent?.includes("Saved.") ?? false, "the save");
    expect(calls[calls.length - 1]).toEqual({ method: "PUT", body: { retentionDays: 7 } });
  });

  it("refuses a limit outside 1 to 365 days without sending it", async () => {
    const { host, calls, click, input } = await mount();
    for (const value of ["0", "366", ""]) {
      typeInto(input, value);
      click("Save");
      await waitFor(() => host.textContent?.includes("from 1 to 365") ?? false, "the error");
    }
    expect(calls.map((c) => c.method)).toEqual(["GET"]);
  });

  it("deletes everything only once confirmed", async () => {
    const { host, calls, click } = await mount();
    window.confirm = () => false;
    click("Delete everything");
    expect(calls).toHaveLength(1);
    window.confirm = () => true;
    click("Delete everything");
    await waitFor(() => host.textContent?.includes("No pages stored.") ?? false, "the delete");
    expect(calls[calls.length - 1]?.method).toBe("DELETE");
  });
});
