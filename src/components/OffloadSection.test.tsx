import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import OffloadSection from "./OffloadSection";

const DEFAULTS = { maxConcurrent: 1, timeoutMinutes: 15, yarvisTier: "max" };

let config: Record<string, unknown> = { ...DEFAULTS };
const puts: unknown[] = [];
const urls: string[] = [];
let refusePut = false;

stubSidecarApi({
  sidecarFetch: async (url: string, init: RequestInit = {}) => {
    urls.push(url);
    if (init.method === "PUT" && refusePut) {
      return new Response(JSON.stringify({ error: "maxConcurrent must be between 1 and 8" }), {
        status: 400,
        headers: { "content-type": "application/json" },
      });
    }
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
  urls.length = 0;
  refusePut = false;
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
  it("shows the saved config", async () => {
    config = { maxConcurrent: 3, timeoutMinutes: 45, yarvisTier: "low" };
    const mounted = await mountForInteraction(createElement(OffloadSection));
    unmount = mounted.unmount;
    await waitFor(() => mounted.host.querySelector("input")?.value === "3");

    const [limit, timeout] = [...mounted.host.querySelectorAll("input")];
    expect(limit.value).toBe("3");
    expect(timeout.value).toBe("45");
    expect((mounted.host.querySelector("select") as HTMLSelectElement).value).toBe("low");
    expect(urls[0]).toBe("/api/offload/config");
  });

  it("shows why a save was refused", async () => {
    refusePut = true;
    const mounted = await mountForInteraction(createElement(OffloadSection));
    unmount = mounted.unmount;
    await waitFor(() => mounted.host.querySelector("input") !== null);

    const save = [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === "Save");
    save?.click();

    await waitFor(() => mounted.host.textContent?.includes("must be between 1 and 8") ?? false);
    expect(mounted.host.textContent).not.toContain("Saved");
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
