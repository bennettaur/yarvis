import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { clearResourceCache, useCachedResource } from "../lib/resourceCache";
import { REVIEW_STREAM_CACHE_KEY } from "../lib/reviewPrep";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import ReviewPrepSection from "./ReviewPrepSection";

let saves: unknown[] = [];
let saveFails = false;

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

stubSidecarApi({
  sidecarFetch: async (path: string, init: RequestInit = {}) => {
    expect(path).toBe("/api/review-prep/config");
    if (init.method !== "PATCH") return json({ maxReady: 5 });
    const body = JSON.parse(init.body as string);
    saves.push(body);
    return saveFails ? json({ error: "boom" }, 503) : json(body);
  },
});

const mounted: (() => void)[] = [];

afterEach(() => {
  for (const unmount of mounted.splice(0)) unmount();
  clearResourceCache();
  saves = [];
  saveFails = false;
});

afterAll(resetSidecarApi);

async function mountSection() {
  const { host, unmount } = await mountForInteraction(createElement(ReviewPrepSection));
  mounted.push(unmount);
  const input = host.querySelector("input") as HTMLInputElement;
  await waitFor(() => input.value === "5");
  return { host, input };
}

function commit(input: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
  input.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
}

/** Subscribes to the cached review stream, so dropping it calls `load` again. */
function StreamWatcher({ load }: { load: () => Promise<number> }) {
  useCachedResource(REVIEW_STREAM_CACHE_KEY, load, { ttlMs: 60_000, hardMs: 600_000 });
  return null;
}

describe("ReviewPrepSection", () => {
  it("saves the number on leaving the field and drops the cached review stream", async () => {
    let loads = 0;
    const watcher = await mountForInteraction(
      createElement(StreamWatcher, {
        load: async () => {
          loads += 1;
          return loads;
        },
      }),
    );
    mounted.push(watcher.unmount);
    await waitFor(() => loads === 1);

    const { input } = await mountSection();
    commit(input, "8");
    await waitFor(() => loads === 2);
    expect(saves).toEqual([{ maxReady: 8 }]);
    expect(input.value).toBe("8");
  });

  it("refuses a number out of range without sending it", async () => {
    const { host, input } = await mountSection();
    commit(input, "51");
    await waitFor(() => host.textContent?.includes("from 1 to 50") ?? false);
    expect(saves).toEqual([]);
    expect(input.value).toBe("5");
  });

  it("puts the saved number back when the save fails", async () => {
    saveFails = true;
    const { host, input } = await mountSection();
    commit(input, "8");
    await waitFor(() => host.querySelector(".text-red-400") !== null);
    expect(input.value).toBe("5");
  });
});
