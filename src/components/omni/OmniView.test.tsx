import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import OmniView from "./OmniView";

const json = (body: unknown) =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });

let serverUp = true;
const whenUp = <T,>(value: T): T => {
  if (!serverUp) throw new Error("server down");
  return value;
};

stubSidecarApi({
  getHealth: async () => whenUp({ status: "ok", service: "yarvis", uptimeSeconds: 1 }) as never,
  getStatus: async () =>
    whenUp({
      service: "yarvis",
      databaseConfigured: true,
      providers: { anthropic: true, gemini: false, cerebras: true, huggingface: false },
    }),
  getDbHealth: async () => ({ configured: true, reachable: true }),
  sidecarFetch: async (path: string) => {
    if (path.startsWith("/api/chat/providers"))
      return json([
        {
          id: "anthropic",
          label: "Anthropic",
          models: [{ id: "claude-sonnet-5", capabilities: ["chat"] }],
          available: true,
        },
      ]);
    if (path === "/api/omni/layouts") return json([]);
    return new Response("unexpected request", { status: 404 });
  },
});

let cleanup: (() => void) | null = null;
afterEach(() => {
  cleanup?.();
  cleanup = null;
  serverUp = true;
  localStorage.clear();
});
afterAll(() => resetSidecarApi());

async function mount() {
  const mounted = await mountForInteraction(<OmniView />);
  cleanup = mounted.unmount;
  return mounted.host;
}

describe("OmniView builder thread", () => {
  it("says there is no layout yet before the first request", async () => {
    const host = await mount();
    expect(host.querySelector('[role="log"]')?.textContent).toContain("No layout yet");
  });

  it("shows the saved turns in order, in the scrolling thread, labelled like the chat's", async () => {
    localStorage.setItem(
      "yarvis.omni.messages",
      JSON.stringify([
        { role: "user", content: "Build me a focus board" },
        { role: "assistant", content: "Here's a focus board" },
      ]),
    );
    const host = await mount();
    const thread = host.querySelector('[role="log"]');
    expect(thread?.textContent).not.toContain("No layout yet");
    const turns = Array.from(thread?.querySelectorAll(".is-user, .is-assistant") ?? []).map(
      (turn) => turn.textContent,
    );
    expect(turns).toEqual(["userBuild me a focus board", "assistantHere's a focus board"]);
  });
});

describe("OmniView Settings widget", () => {
  async function mountStatus() {
    localStorage.setItem(
      "yarvis.omni.spec",
      JSON.stringify({
        root: "status",
        elements: { status: { type: "Settings", props: {}, children: [] } },
      }),
    );
    return mount();
  }

  /** Each provider row's label and what its dot says, in order. */
  const keyRows = (host: HTMLElement) =>
    Array.from(host.querySelectorAll('[role="img"][aria-label*="key" i]')).map((dot) => [
      dot.parentElement?.previousElementSibling?.textContent,
      dot.getAttribute("aria-label"),
    ]);

  it("shows the server, the database and which provider keys are set", async () => {
    const host = await mountStatus();
    await waitFor(() => host.textContent?.includes("Databasereachable") ?? false);
    expect(host.textContent).toContain("Serverok");
    expect(keyRows(host)).toEqual([
      ["Anthropic key", "Key set"],
      ["Gemini key", "Key missing"],
      ["Cerebras key", "Key set"],
      ["Hugging Face key", "Key missing"],
    ]);
  });

  it("says the server is down, and claims nothing about the rest", async () => {
    serverUp = false;
    const host = await mountStatus();
    await waitFor(() => host.textContent?.includes("Serverdown") ?? false);
    expect(host.textContent).toContain("Databaseunknown");
    expect(new Set(keyRows(host).map(([, says]) => says))).toEqual(new Set(["Checking key"]));
  });
});
