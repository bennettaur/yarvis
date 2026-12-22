import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, renderToHtml } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import ModelCatalogSection from "./ModelCatalogSection";

const CATALOG = {
  capabilities: ["chat", "stt", "tts", "vision", "embed"],
  defaults: {
    gemini: [
      { id: "gemini-3.5-flash", capabilities: ["chat", "vision", "stt"], compactAtTokens: 800000 },
      { id: "gemini-2.5-flash-preview-tts", capabilities: ["tts"] },
    ],
  },
  models: [
    {
      id: "row-1",
      providerId: "anthropic",
      modelId: "claude-sonnet-4-6",
      capabilities: ["chat"],
      enabled: true,
      sortOrder: 0,
      compactAtTokens: 90000,
    },
  ],
};

const PROVIDERS = [
  { id: "gemini", label: "Gemini", models: [], available: true },
  { id: "anthropic", label: "Anthropic", models: [], available: true },
];

/** Requests the section made, so a test can assert what it wrote. */
const calls: { url: string; method: string; body?: string }[] = [];

stubSidecarApi({
  getHealth: async () => ({
    status: "ok",
    service: "sidecar",
    uptimeMs: 0,
    ready: true,
    phase: "ready" as const,
  }),
  getStatus: async () => ({
    service: "sidecar",
    databaseConfigured: true,
    providers: { anthropic: false, gemini: false, cerebras: false, huggingface: false },
  }),
  getDbHealth: async () => ({ configured: true, reachable: true }),
  streamSSE: async function* streamSSE() {},
  sidecarFetch: async (url: string, init: RequestInit = {}) => {
    calls.push({ url, method: init.method ?? "GET", body: init.body as string | undefined });
    const body = url.startsWith("/api/chat/providers") ? PROVIDERS : CATALOG;
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  },
});

let unmount: (() => void) | null = null;

afterEach(() => {
  unmount?.();
  unmount = null;
  calls.length = 0;
});

describe("ModelCatalogSection", () => {
  it("shows a provider's built-in list as such until it is edited", async () => {
    const html = await renderToHtml(createElement(ModelCatalogSection));
    expect(html).toContain("gemini-3.5-flash");
    expect(html).toContain("gemini-2.5-flash-preview-tts");
    expect(html).toContain("built-in list");
  });

  it("marks a provider that has rows of its own as customised", async () => {
    const html = await renderToHtml(createElement(ModelCatalogSection));
    expect(html).toContain("claude-sonnet-4-6");
    expect(html).toContain("customised");
  });

  it("copies the built-in list into settings before adding to it", async () => {
    // Otherwise the first added model would replace the whole default list,
    // silently deleting every model beside it.
    const mounted = await mountForInteraction(createElement(ModelCatalogSection));
    unmount = mounted.unmount;

    const input = [...mounted.host.querySelectorAll("input")].find(
      (i) => i.placeholder === "model id",
    );
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.bind(
      input,
    );
    setter?.("gemini-9-flash");
    input?.dispatchEvent(new Event("input", { bubbles: true }));

    const add = [...mounted.host.querySelectorAll("button")].find(
      (b) => b.textContent === "Add model",
    );
    add?.click();
    await new Promise((resolve) => setTimeout(resolve, 50));

    const saved = calls
      .filter((c) => c.method === "PUT")
      .map((c) => JSON.parse(c.body ?? "{}") as { modelId: string; compactAtTokens?: number });
    expect(saved.map((s) => s.modelId)).toEqual([
      "gemini-3.5-flash",
      "gemini-2.5-flash-preview-tts",
      "gemini-9-flash",
    ]);
    // The copied default keeps its threshold, or adding a model would drop it.
    expect(saved[0]?.compactAtTokens).toBe(800000);
  });

  describe("compaction threshold", () => {
    /** Types into the saved row's threshold input and leaves it, as a user would. */
    async function editThreshold(value: string) {
      const mounted = await mountForInteraction(createElement(ModelCatalogSection));
      unmount = mounted.unmount;
      const input = mounted.host.querySelector<HTMLInputElement>(
        'input[aria-label="Summarize claude-sonnet-4-6 chats past (tokens)"]',
      );
      expect(input?.value).toBe("90000");
      const setter = Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value",
      )?.set?.bind(input);
      setter?.(value);
      input?.dispatchEvent(new Event("input", { bubbles: true }));
      input?.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
      await new Promise((resolve) => setTimeout(resolve, 50));
      return calls
        .filter((c) => c.method === "PUT")
        .map((c) => JSON.parse(c.body ?? "{}") as { compactAtTokens?: number | null });
    }

    it("saves an edited value as a number", async () => {
      expect((await editThreshold("120000")).map((p) => p.compactAtTokens)).toEqual([120000]);
    });

    it("clears the value when the field is emptied", async () => {
      expect((await editThreshold("")).map((p) => p.compactAtTokens)).toEqual([null]);
    });

    it("saves nothing when the value is unchanged", async () => {
      expect(await editThreshold("90000")).toEqual([]);
    });

    it("shows a built-in model's threshold as a read-only chip", async () => {
      const html = await renderToHtml(createElement(ModelCatalogSection));
      expect(html).toContain("summarize 800k");
    });
  });
});

afterAll(resetSidecarApi);

describe("ModelCatalogSection revision", () => {
  it("reloads the list when the revision changes", async () => {
    const mounted = await mountForInteraction(createElement(ModelCatalogSection));
    calls.length = 0;
    mounted.rerender(createElement(ModelCatalogSection, { revision: 1 }));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(calls.some((c) => c.url === "/api/model-catalog")).toBe(true);
    mounted.unmount();
  });
});
