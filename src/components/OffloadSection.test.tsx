import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, renderToHtml, textOf, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import OffloadSection from "./OffloadSection";

const DEFAULTS = { maxConcurrent: 1, timeoutMinutes: 15, yarvisTier: "max" };

let config: Record<string, unknown> = { ...DEFAULTS };
const puts: unknown[] = [];

stubSidecarApi({
  sidecarFetch: async (_url: string, init: RequestInit = {}) => {
    if (init.method === "PUT") {
      config = JSON.parse(init.body as string);
      puts.push(config);
    }
    return new Response(JSON.stringify(config), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  },
});

let unmount: (() => void) | null = null;

afterEach(() => {
  unmount?.();
  unmount = null;
  puts.length = 0;
  config = { ...DEFAULTS };
});

/** Sets a form control's value the way a user's edit would. */
function change(element: HTMLInputElement | HTMLSelectElement, value: string) {
  const proto = Object.getPrototypeOf(element);
  Object.getOwnPropertyDescriptor(proto, "value")?.set?.call(element, value);
  element.dispatchEvent(
    new Event(element.tagName === "SELECT" ? "change" : "input", { bubbles: true }),
  );
}

describe("OffloadSection", () => {
  it("explains what offloading is for", async () => {
    const text = textOf(await renderToHtml(createElement(OffloadSection)));
    expect(text).toContain("Offloaded tasks");
  });

  it("saves the limit, time limit and tier together", async () => {
    const mounted = await mountForInteraction(createElement(OffloadSection));
    unmount = mounted.unmount;
    await waitFor(() => mounted.host.querySelector("input") !== null);

    const [limit, timeout] = [...mounted.host.querySelectorAll("input")];
    change(limit, "2");
    change(timeout, "30");
    change(mounted.host.querySelector("select") as HTMLSelectElement, "medium");
    const save = [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === "Save");
    save?.click();

    await waitFor(() => mounted.host.textContent?.includes("Saved") ?? false);
    expect(puts).toEqual([{ maxConcurrent: 2, timeoutMinutes: 30, yarvisTier: "medium" }]);
  });
});

afterAll(resetSidecarApi);
