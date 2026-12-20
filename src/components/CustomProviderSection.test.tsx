import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import CustomProviderSection from "./CustomProviderSection";

const PROVIDER = {
  id: "p1",
  name: "litellm",
  baseUrl: "https://litellm.example.com/v1",
  apiKind: "openai",
  models: [
    { id: "bedrock-claude-opus-5-5", capabilities: ["chat"] },
    { id: "gpt-typo", capabilities: ["chat"] },
    { id: "whisper-1", capabilities: ["stt"] },
  ],
  headerNames: [],
  createdAt: "2026-10-21T00:00:00.000Z",
  updatedAt: "2026-10-21T00:00:00.000Z",
};

/** Requests the section made, so a test can assert what it wrote. */
const calls: { url: string; method: string; body?: string }[] = [];

const CONNECTED = { ok: true, latencyMs: 42, models: ["bedrock-claude-opus-5-5", "whisper-1"] };
/** What the next connection test answers; a test can swap it for a failure. */
let connectionReply: unknown = CONNECTED;

function reply(url: string, method: string): unknown {
  if (url.endsWith("/test")) return connectionReply;
  if (url.endsWith("/test-model")) {
    return {
      ok: false,
      latencyMs: 9,
      error: "Invalid JSON response (status 200)",
      detail: "body=...",
    };
  }
  if (method === "PATCH") return PROVIDER;
  return [PROVIDER];
}

stubSidecarApi({
  getHealth: async () => ({
    status: "ok",
    service: "sidecar",
    uptimeMs: 0,
    ready: true,
    phase: "ready" as const,
  }),
  sidecarFetch: async (url: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    calls.push({ url, method, body: init.body as string | undefined });
    return new Response(JSON.stringify(reply(url, method)), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  },
});

afterAll(resetSidecarApi);

let unmount: (() => void) | null = null;

afterEach(() => {
  unmount?.();
  unmount = null;
  calls.length = 0;
  connectionReply = CONNECTED;
});

async function mount(props: { onChanged?: () => void } = {}) {
  const mounted = await mountForInteraction(createElement(CustomProviderSection, props));
  unmount = mounted.unmount;
  return mounted.host;
}

function button(host: HTMLElement, text: string, index = 0): HTMLButtonElement | undefined {
  return [...host.querySelectorAll("button")].filter((b) => b.textContent === text)[index];
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

describe("CustomProviderSection", () => {
  it("tests the connection and flags a configured model the proxy doesn't list", async () => {
    const host = await mount();
    button(host, "Test connection")?.click();
    await settle();

    expect(
      calls.some((c) => c.method === "POST" && c.url === "/api/custom-providers/p1/test"),
    ).toBe(true);
    expect(host.textContent).toContain("Connected in 42 ms");
    expect(host.textContent).toContain("The proxy doesn't list gpt-typo");
  });

  it("shows why a model test failed", async () => {
    const host = await mount();
    button(host, "Test", 0)?.click();
    await settle();

    const sent = calls.find((c) => c.url === "/api/custom-providers/p1/test-model");
    expect(JSON.parse(sent?.body ?? "{}")).toEqual({ model: "bedrock-claude-opus-5-5" });
    expect(host.textContent).toContain("Invalid JSON response (status 200)");
  });

  it("saves a model's capability tags from the editor", async () => {
    const host = await mount();
    button(host, "Edit")?.click();
    await settle();

    // The first model's row in the editor, then its `reasoning` checkbox.
    const row = [...host.querySelectorAll("li")].find((li) =>
      li.textContent?.startsWith("bedrock-claude-opus-5-5"),
    );
    const reasoning = [...(row?.querySelectorAll("label") ?? [])].find(
      (l) => l.textContent === "reasoning",
    );
    reasoning?.querySelector("input")?.click();
    await settle();
    button(host, "Save")?.click();
    await settle();

    const patch = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(patch?.body ?? "{}").models).toEqual([
      { id: "bedrock-claude-opus-5-5", capabilities: ["chat", "reasoning"] },
      { id: "gpt-typo", capabilities: ["chat"] },
      { id: "whisper-1", capabilities: ["stt"] },
    ]);
  });

  it("tells the page when a provider is saved, so the Models list can reload", async () => {
    let changes = 0;
    const host = await mount({ onChanged: () => changes++ });
    button(host, "Edit")?.click();
    await settle();
    button(host, "Save")?.click();
    await settle();
    expect(changes).toBe(1);
  });

  it("keeps a model's last tag, since an untagged model would be offered nowhere", async () => {
    const host = await mount();
    button(host, "Edit")?.click();
    await settle();

    const row = [...host.querySelectorAll("li")].find((li) =>
      li.textContent?.startsWith("gpt-typo"),
    );
    const chat = [...(row?.querySelectorAll("label") ?? [])].find((l) => l.textContent === "chat");
    chat?.querySelector("input")?.click();
    await settle();
    button(host, "Save")?.click();
    await settle();

    const patch = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(patch?.body ?? "{}").models[1]).toEqual({
      id: "gpt-typo",
      capabilities: ["chat"],
    });
  });

  it("shows the provider's own error when the connection test fails", async () => {
    connectionReply = {
      ok: false,
      latencyMs: 5,
      error: "The provider refused the model list request (status 401)",
      detail: "body=bad key",
    };
    const host = await mount();
    button(host, "Test connection")?.click();
    await settle();

    expect(host.textContent).toContain("refused the model list request (status 401)");
    expect(host.textContent).not.toContain("Connected in");
  });

  it("offers Test only for models that answer a text prompt", async () => {
    const host = await mount();
    // Two chat models get a button; the speech-only model doesn't.
    expect(
      [...host.querySelectorAll("button")].filter((b) => b.textContent === "Test"),
    ).toHaveLength(2);
  });
});
