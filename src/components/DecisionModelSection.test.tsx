import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { DEFAULT_DECISION_MODEL_CONFIG } from "../lib/decisionModel";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import DecisionModelSection from "./DecisionModelSection";

const PROVIDERS = [
  {
    id: "custom:ollama",
    label: "Local Ollama",
    available: true,
    models: [{ id: "jev", capabilities: ["decision"] }],
  },
];

const REPORT = {
  tallies: [
    { choice: "quiet", outcome: "opened-soon", count: 3 },
    { choice: null, outcome: "waiting", count: 1 },
  ],
  records: [
    {
      id: "r1",
      mode: "trial",
      choice: "quiet",
      reason: "routine progress",
      acted: false,
      elapsedMs: 120,
      createdAt: "2026-12-01T10:00:00Z",
      subject: "Checks finished",
      detail: "All 40 passed",
      outcome: "opened-soon",
    },
  ],
};

// Spread over the defaults, as the server always answers with every field.
let config: Record<string, unknown> = { ...DEFAULT_DECISION_MODEL_CONFIG };
/** When set, the next PATCH answers with this status instead of succeeding. */
let nextPatchStatus: number | null = null;
const calls: { url: string; method: string; body?: string }[] = [];

stubSidecarApi({
  sidecarFetch: async (url: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    calls.push({ url, method, body: init.body as string | undefined });
    if (url.startsWith("/api/chat/providers")) {
      return new Response(JSON.stringify(PROVIDERS), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }
    if (url.startsWith("/api/decision-records")) {
      return new Response(JSON.stringify(REPORT), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }
    if (method === "PATCH" && nextPatchStatus !== null) {
      const status = nextPatchStatus;
      nextPatchStatus = null;
      return new Response(JSON.stringify({ error: "boom" }), { status });
    }
    if (method === "PATCH") config = { ...config, ...JSON.parse(init.body as string) };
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
  calls.length = 0;
  nextPatchStatus = null;
  config = { ...DEFAULT_DECISION_MODEL_CONFIG };
});

async function settle() {
  await new Promise((resolve) => setTimeout(resolve, 50));
}

function pick(select: HTMLSelectElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.call(select, value);
  select.dispatchEvent(new Event("change", { bubbles: true }));
}

const SAVED = { provider: "custom:ollama", model: "jev" };

describe("DecisionModelSection", () => {
  it("offers the providers' decision-capable models", async () => {
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();
    expect(calls.some((c) => c.url === "/api/chat/providers?capability=decision")).toBe(true);
    expect(mounted.host.textContent).toContain("Local Ollama");
  });

  it("saves the first model on picking a provider", async () => {
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();

    const providerSelect = mounted.host.querySelectorAll("select")[0] as HTMLSelectElement;
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.bind(
      providerSelect,
    );
    setter?.("custom:ollama");
    providerSelect.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();

    const saved = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(saved?.body ?? "{}")).toEqual({
      model: { provider: "custom:ollama", model: "jev" },
    });
  });

  it("keeps auto mode off until a model is chosen", async () => {
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();
    const checkbox = mounted.host.querySelector("input[type=checkbox]") as HTMLInputElement;
    expect(checkbox.disabled).toBe(true);
  });

  it("turns auto mode on once a model is chosen", async () => {
    config = { ...DEFAULT_DECISION_MODEL_CONFIG, model: SAVED, autoApproveTools: false };
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();

    const checkbox = mounted.host.querySelector("input[type=checkbox]") as HTMLInputElement;
    expect(checkbox.disabled).toBe(false);
    checkbox.click();
    await settle();

    const saved = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(saved?.body ?? "{}")).toEqual({ autoApproveTools: true });
  });

  it("turns on auto mode for heads-down mode on its own", async () => {
    config = {
      ...DEFAULT_DECISION_MODEL_CONFIG,
      model: SAVED,
      autoApproveTools: false,
      autoApproveHeadsDown: false,
    };
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();

    const headsDown = [...mounted.host.querySelectorAll("label")]
      .find((label) => label.textContent?.includes("Auto mode for heads-down mode"))
      ?.querySelector("input[type=checkbox]") as HTMLInputElement;
    headsDown.click();
    await settle();

    const saved = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(saved?.body ?? "{}")).toEqual({ autoApproveHeadsDown: true });
  });

  it("turns on specialist picking on its own", async () => {
    config = {
      ...DEFAULT_DECISION_MODEL_CONFIG,
      model: SAVED,
      autoApproveTools: false,
      pickSpecialists: false,
    };
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();

    const picking = [...mounted.host.querySelectorAll("label")]
      .find((label) => label.textContent?.includes("Pick specialists for delegated work"))
      ?.querySelector("input[type=checkbox]") as HTMLInputElement;
    picking.click();
    await settle();

    const saved = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(saved?.body ?? "{}")).toEqual({ pickSpecialists: true });
  });

  it("offers the playground only once a model is chosen", async () => {
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();
    expect(mounted.host.textContent).not.toContain("Try a decision");
  });

  it("offers the playground with a model chosen", async () => {
    config = { ...DEFAULT_DECISION_MODEL_CONFIG, model: SAVED };
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();
    expect(mounted.host.textContent).toContain("Try a decision");
  });

  it("clears the model on picking None", async () => {
    config = { ...DEFAULT_DECISION_MODEL_CONFIG, model: SAVED, autoApproveTools: true };
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();

    pick(mounted.host.querySelectorAll("select")[0] as HTMLSelectElement, "");
    await settle();

    const saved = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(saved?.body ?? "{}")).toEqual({ model: null });
  });

  it("reverts the optimistic update when the save fails", async () => {
    nextPatchStatus = 503;
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();

    pick(mounted.host.querySelectorAll("select")[0] as HTMLSelectElement, "custom:ollama");
    await settle();

    expect(mounted.host.textContent).toContain("failed");
    expect((mounted.host.querySelectorAll("select")[0] as HTMLSelectElement).value).toBe("");
  });

  it("keeps the uses with a trial mode off until a model is chosen, then saves the mode", async () => {
    const without = await mountForInteraction(createElement(DecisionModelSection));
    unmount = without.unmount;
    const find = (host: HTMLElement) =>
      host.querySelector<HTMLSelectElement>(
        "select[aria-label='Keep unimportant notifications quiet']",
      );
    expect(find(without.host)?.disabled).toBe(true);
    expect(find(without.host)?.value).toBe("off");
    without.unmount();

    config = { ...DEFAULT_DECISION_MODEL_CONFIG, model: SAVED };
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await waitFor(() => find(mounted.host)?.disabled === false, "the saved model to load");
    pick(find(mounted.host) as HTMLSelectElement, "trial");
    await waitFor(() => calls.some((c) => c.method === "PATCH"), "the save");
    const saved = calls.find((c) => c.method === "PATCH");
    expect(JSON.parse(saved?.body ?? "{}")).toEqual({ triageAttention: "trial" });
    await waitFor(() => find(mounted.host)?.value === "trial", "the saved mode");
  });

  it("compares what it decided with what happened", async () => {
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    const open = [...mounted.host.querySelectorAll("button")].find(
      (b) => b.textContent === "Compare what it decided",
    );
    open?.click();
    await waitFor(() => mounted.host.textContent?.includes("Checks finished") ?? false, "records");
    const rows = [...mounted.host.querySelectorAll("tbody tr")].map((r) =>
      [...r.children].map((c) => c.textContent),
    );
    expect(rows).toEqual([
      ["Keep quiet", "read within 5 minutes", "3"],
      ["No answer", "still waiting", "1"],
    ]);
    const picker = mounted.host.querySelector<HTMLSelectElement>(
      "select[aria-label='Decisions to show']",
    );
    pick(picker as HTMLSelectElement, "memory-save");
    await waitFor(
      () => calls.some((c) => c.url === "/api/decision-records?decision=memory-save"),
      "the other decision's records",
    );
  });

  it("says when the saved model can no longer be used", async () => {
    config = {
      ...DEFAULT_DECISION_MODEL_CONFIG,
      model: { provider: "custom:gone", model: "old" },
      autoApproveTools: true,
    };
    const mounted = await mountForInteraction(createElement(DecisionModelSection));
    unmount = mounted.unmount;
    await settle();
    expect(mounted.host.textContent).toContain("the features below are off until you pick another");
  });
});

afterAll(resetSidecarApi);
