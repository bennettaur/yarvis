import { afterAll, afterEach, beforeEach, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import { HEADS_DOWN_CACHE_KEYS } from "./headsDown";
import { setToolSettings, setToolsConsent } from "./mcp";
import { clearResourceCache, SIDECAR_FRESHNESS, useCachedResource } from "./resourceCache";

let loads = 0;
let unmount: (() => void) | null = null;

/** Reads the list the way the Heads down page does. */
function AllowedTools() {
  const { data } = useCachedResource(
    HEADS_DOWN_CACHE_KEYS.allowedTools,
    async () => ++loads,
    SIDECAR_FRESHNESS,
  );
  return createElement("p", null, data);
}

beforeEach(async () => {
  clearResourceCache();
  loads = 0;
  stubSidecarApi({ sidecarFetch: async () => new Response("{}", { status: 200 }) });
  ({ unmount } = await mountForInteraction(createElement(AllowedTools)));
  await waitFor(() => loads === 1);
});

afterEach(() => {
  unmount?.();
  clearResourceCache();
});

afterAll(resetSidecarApi);

const TOOLS = [{ id: "mcp:s1:post", contentHash: "v1" }];

it("reloads an open heads-down allowed list after a bulk change", async () => {
  await setToolsConsent(TOOLS, { headsDown: true });
  await waitFor(() => loads === 2);
});

it("reloads it after one tool is allowed from a prompt", async () => {
  await setToolSettings("mcp:s1:post", { approval: "auto", headsDown: true });
  await waitFor(() => loads === 2);
});

it("leaves it alone when only chat consent changes", async () => {
  await setToolSettings("mcp:s1:post", { approval: "auto" });
  await setToolsConsent(TOOLS, { chat: "auto" });
  expect(loads).toBe(1);
});
