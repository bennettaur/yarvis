import { afterAll, afterEach, describe, expect, it, mock } from "bun:test";
import { createElement, useEffect, useState } from "react";
import type { HealthResponse } from "../lib/api";
import { deleteSession } from "../lib/chat";
import { MODEL_HINT, PROVIDER_HINT, SESSION_HINT } from "../lib/chatControlHints";
import { EFFORT_HINT } from "../lib/effort";
import { OmniChatOverlayProvider } from "../lib/omniChatOverlay";
import type { TurnStreamHandlers } from "../lib/turnStream";
import { useChatThread } from "../lib/useChatThread";
import { REASONING_HINT } from "../lib/useReasoningPreference";
import { type UseVoiceResult, useVoice, type VoiceIO } from "../lib/useVoice";
import { DEFAULT_VOICE_CONFIG, type VoiceConfig } from "../lib/voiceConfig";
import { resetChatApi, stubChatApi } from "../test/chatApi";
import { promptTool } from "../test/promptTool";
import { mountForInteraction, textOf, waitFor } from "../test/render";
import { realSidecarApi, resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import ChatPanel from "./ChatPanel";

/**
 * The Chat tab over a stubbed server. What matters here is that the surface
 * still owns its session picker while `useChatThread` owns the turn — the
 * sessions the hook creates have to reach the list, since the hook decides when
 * they happen.
 */

const providers = [
  {
    id: "anthropic",
    label: "Anthropic",
    models: [
      { id: "claude-sonnet-5", capabilities: ["chat"] },
      { id: "claude-opus-5", capabilities: ["chat", "reasoning"] },
    ],
    available: true,
  },
  { id: "gemini", label: "Gemini", models: [], available: false },
  {
    id: "openai",
    label: "OpenAI",
    models: [
      { id: "gpt-6", capabilities: ["chat"] },
      { id: "gpt-6-mini", capabilities: ["chat"] },
    ],
    available: true,
  },
];

let sessions: Array<{ id: string; title: string | null; createdAt: string; updatedAt: string }> =
  [];
let created = 0;
/** Events the next turn streams back, in order. */
let scripted: unknown[] = [];
/** Turns parked on a `gate` event, oldest first. A test calls one to let that turn go on. */
let gates: Array<() => void> = [];
/** Bodies of the tool settings the approval bar saved. */
let toolSettings: unknown[] = [];
/** The tool changed on its server since the prompt, so consent is refused. */
let toolChanged = false;
let answeredCalls: string[] = [];
/** Bodies of every chat request, so a test can see what was re-sent. */
let sent: Array<Record<string, unknown>> = [];
/** What `/health` answers after a dropped stream, and how long it takes. */
let health: HealthResponse | Error = { status: "ok", service: "s", uptimeMs: 3_600_000 };
let healthDelayMs = 0;
/** What `/api/voice/config` answers; unset leaves voice unconfigured. */
let voiceConfig: VoiceConfig | null = null;

/** While set, creating a chat and reading one's messages wait for it. */
let sessionGate: Promise<void> | null = null;
/** How many of those requests have been made. */
let sessionRequests = 0;
/** What each chat's messages read answers; a chat not named here is empty. */
let storedMessages: Record<
  string,
  { id: string; role: string; content: string; metadata?: { source: string } }[]
> = {};

const ARTIFACT_ID = "6f1c2b3a-4d5e-4f60-8a9b-0c1d2e3f4a5b";
const artifact = {
  id: ARTIFACT_ID,
  title: "Launch plan",
  format: "markdown",
  content: "Ship it on Thursday.",
  createdBy: "chat",
  untrusted: false,
  createdAt: "2026-01-01T00:00:00Z",
  updatedAt: "2026-01-01T00:00:00Z",
};

const json = (body: unknown) =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });

stubSidecarApi({
  getHealth: async () => {
    await new Promise((resolve) => setTimeout(resolve, healthDelayMs));
    if (health instanceof Error) throw health;
    return health;
  },
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if (path.startsWith("/api/chat/providers")) return json(providers);
    if (path === "/api/chat/sessions" && init?.method === "POST") {
      sessionRequests++;
      await sessionGate;
      created += 1;
      const session = {
        id: `new-session-${created}`,
        title: `Fresh chat ${created}`,
        createdAt: "2026-01-01T00:00:00Z",
        updatedAt: "2026-01-01T00:00:00Z",
      };
      sessions = [session, ...sessions];
      return json(session);
    }
    if (path === "/api/chat/sessions") return json(sessions);
    if (path.startsWith("/api/mcp/tools/mcp")) {
      return json(promptTool("mcp:server-uuid:search_pages"));
    }
    if (path === "/api/mcp/tools/consent") {
      toolSettings.push(JSON.parse(String(init?.body)));
      const ids = ["mcp:server-uuid:search_pages"];
      return json(
        toolChanged
          ? { updated: [], changed: ids, missing: [] }
          : { updated: ids, changed: [], missing: [] },
      );
    }
    if (path.startsWith("/api/chat/approvals/")) {
      answeredCalls.push(path);
      return json({ delivered: true });
    }
    if (init?.method === "DELETE") return new Response(null, { status: 204 });
    if (path.endsWith("/messages")) {
      sessionRequests++;
      await sessionGate;
      return json(storedMessages[path.split("/").slice(-2)[0] ?? ""] ?? []);
    }
    if (path === "/api/voice/config" && voiceConfig) return json(voiceConfig);
    // A detector that never finishes starting, so the mic stays at "Starting".
    if (path.startsWith("/api/voice/turn-detector")) {
      return json({ state: "starting", log: [], error: null });
    }
    if (path === `/api/artifacts/${ARTIFACT_ID}`) return json(artifact);
    // An unknown path fails loudly rather than reaching the real client.
    return new Response("unexpected request", { status: 404 });
  },
  // An open artifact's stream stays quiet until the pane closes.
  streamSSE: async function* (path: string, init: RequestInit = {}) {
    if (!path.startsWith("/api/artifacts/")) {
      yield* realSidecarApi.streamSSE(path, init);
      return;
    }
    yield JSON.stringify({ type: "ping" });
    await new Promise<void>((resolve) =>
      init.signal?.addEventListener("abort", () => resolve(), { once: true }),
    );
  },
});

mock.module("@tauri-apps/api/core", () => ({ invoke: async () => ({ port: 1, token: "t" }) }));

/**
 * The turn itself is faked at `streamChat` rather than at the socket, so the
 * test scripts chat events instead of SSE frames.
 */
stubChatApi({
  streamChat: async function* (req: Record<string, unknown>, init: { signal?: AbortSignal } = {}) {
    sent.push(req);
    for (const event of scripted) {
      // A turn that never finishes on its own, so a test can stop it. The real
      // stream rejects on abort; this one has to as well.
      // A pause mid-turn, long enough for a test to act while it streams.
      if ((event as { type?: string }).type === "wait") {
        await new Promise((resolve) => setTimeout(resolve, 200));
        continue;
      }
      // Lets what has streamed so far render, as separate network reads would.
      if ((event as { type?: string }).type === "tick") {
        await new Promise((resolve) => setTimeout(resolve, 5));
        continue;
      }
      // A pause the test ends itself, for a test that has to know the turn is still running.
      if ((event as { type?: string }).type === "gate") {
        await new Promise<void>((resolve) => gates.push(resolve));
        continue;
      }
      // The connection failing underneath the turn, as WebKit reports it.
      if ((event as { type?: string }).type === "drop") {
        throw new TypeError((event as { message?: string }).message ?? "Load failed");
      }
      if ((event as { type?: string }).type === "hang") {
        await new Promise((_resolve, reject) => {
          init.signal?.addEventListener("abort", () => reject(init.signal?.reason), { once: true });
        });
      }
      yield event;
    }
  } as unknown as typeof import("../lib/chat").streamChat,
});

/**
 * The turn machine on its own, for what the Chat tab has no affordance to
 * drive — a spoken turn, over the `streamChat` stub above.
 */
let thread: ReturnType<typeof useChatThread> | null = null;
/** What the harness reports as on screen, as Omni Chat would. */
let screen: string | undefined;
function ThreadHarness() {
  thread = useChatThread({ getContext: () => screen });
  return null;
}

let voice: UseVoiceResult | null = null;
/** Stands in for the turn detector: hands `voice` a finished turn. */
let finishSpokenTurn: () => void = () => {};
/** The detector hears the user start talking. */
let startSpokenTurn: () => void = () => {};
/** What the next spoken turns say; a promise is a transcription still running. */
let transcripts: (string | Promise<string>)[] = [];
let transcribing = 0;
const spokenIO = {
  loadConfig: async () => ({
    ...DEFAULT_VOICE_CONFIG,
    sttProvider: "custom:a",
    sttModel: "stt",
    continuous: true,
  }),
  startDetector: async () => ({ state: "running", log: [], error: null }),
  openStream: async (_url: string, handlers: TurnStreamHandlers) => {
    startSpokenTurn = handlers.onSpeechStart;
    finishSpokenTurn = () => handlers.onTurn(new Blob(["pcm"]));
    return { close: () => {} };
  },
  transcribe: async () => {
    transcribing++;
    return (await transcripts.shift()) ?? "spoken follow-up";
  },
} as unknown as VoiceIO;

/** The chats `useChatThread` told its host it created. */
let announced: string[] = [];
const announce = (session: { id: string }) => void announced.push(session.id);

/** What `useVoice` last acted on. */
let spokenThread: { sessionId: string | null; holding: boolean; conversation: number } | null =
  null;

/** A thread with voice around it, as the chat surfaces have. */
function SpokenThreadHarness() {
  const chat = useChatThread({ onSessionCreated: announce });
  thread = chat;
  voice = useVoice({ ...chat, visible: true, io: spokenIO });
  // Declared after `useVoice`, so its effects have seen the same render.
  useEffect(() => {
    spokenThread = {
      sessionId: chat.sessionId,
      holding: chat.holdSpoken,
      conversation: chat.conversation,
    };
  });
  return null;
}

const settle = (ms = 80) => new Promise((resolve) => setTimeout(resolve, ms));

/** A host that can take the panel off screen and back, as the tab switch does. */
let setHostActive: (active: boolean) => void = () => {};
function TogglingHost({
  initiallyActive = true,
  focusOnShow = false,
}: {
  initiallyActive?: boolean;
  focusOnShow?: boolean;
}) {
  const [active, setActive] = useState(initiallyActive);
  setHostActive = setActive;
  return createElement(ChatPanel, { active, focusOnShow });
}

const composerOf = (host: HTMLElement) =>
  host.querySelector<HTMLTextAreaElement>('textarea[placeholder="Message..."]');

/** Types a message into the composer and presses the named button (Send by default). */
async function say(host: HTMLElement, text: string, button = "Send") {
  const box = host.querySelector("textarea")!;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set as (
    v: string,
  ) => void;
  setter.call(box, text);
  box.dispatchEvent(new Event("input", { bubbles: true }));
  await new Promise((resolve) => setTimeout(resolve, 20));
  Array.from(host.querySelectorAll("button"))
    .find((b) => b.textContent === button)
    ?.click();
  await new Promise((resolve) => setTimeout(resolve, 80));
}

let unmount: (() => void) | null = null;

afterAll(() => {
  resetSidecarApi();
  resetChatApi();
});

afterEach(() => {
  unmount?.();
  unmount = null;
  thread = null;
  screen = undefined;
  sessions = [];
  created = 0;
  scripted = [];
  for (const release of gates) release();
  gates = [];
  sent = [];
  health = { status: "ok", service: "s", uptimeMs: 3_600_000 };
  healthDelayMs = 0;
  voiceConfig = null;
  sessionGate = null;
  sessionRequests = 0;
  storedMessages = {};
  spokenThread = null;
  announced = [];
  transcripts = [];
  transcribing = 0;
  localStorage.clear();
});

/** The panel under an overlay that opens with the setter it hands out. */
function OverlayHost({ onSetter }: { onSetter: (set: (open: boolean) => void) => void }) {
  const [open, setOpen] = useState(false);
  onSetter(setOpen);
  return createElement(OmniChatOverlayProvider, { value: open }, createElement(ChatPanel));
}

describe("resending a message", () => {
  it.each([
    ["scheduled-task", { source: "scheduled-task" as const }],
    // Sent again from this surface, so no longer from Telegram.
    ["telegram", null],
  ])(
    "keeps only a scheduled task's marker when a %s message is resent",
    async (source, metadata) => {
      storedMessages = {
        "chat-a": [
          { id: "a1", role: "user", content: "check CI", metadata: { source } },
          { id: "a2", role: "assistant", content: "still running" },
        ],
      };
      scripted = [{ type: "hang" }];
      const mounted = await mountForInteraction(createElement(ThreadHarness));
      unmount = mounted.unmount;
      await waitFor(() => thread?.provider === "anthropic", "the providers");
      await thread?.loadSession("chat-a");
      await waitFor(() => thread?.messages.length === 2, "the thread");
      thread?.rewind("a1", "check CI");
      await waitFor(() => thread?.messages.length === 1, "the turn to start");
      expect(thread?.messages).toEqual([{ role: "user", content: "check CI", metadata }]);
    },
  );
});

describe("ChatPanel", () => {
  it("lists the existing sessions and the available providers", async () => {
    sessions = [
      {
        id: "s1",
        title: "Yesterday",
        createdAt: "2026-01-01T00:00:00Z",
        updatedAt: "2026-01-01T00:00:00Z",
      },
    ];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    const text = textOf(mounted.host.innerHTML);
    expect(text).toContain("Yesterday");
    expect(text).toContain("Anthropic");
    expect(text).toContain("Gemini (no key)");
  });

  it("explains the Thinking checkbox in a tooltip", async () => {
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    await settle();
    const label = Array.from(mounted.host.querySelectorAll("label")).find(
      (l) => l.textContent?.trim() === "Thinking",
    );
    expect(label).toBeTruthy();
    expect(label?.getAttribute("title")).toBe(REASONING_HINT);
  });

  it("labels the session, provider and model pickers", async () => {
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    await settle();
    const titles = Array.from(mounted.host.querySelectorAll("select")).map((s) =>
      s.getAttribute("title"),
    );
    expect(titles).toEqual([SESSION_HINT, PROVIDER_HINT, MODEL_HINT]);
  });

  it("offers an effort only for a model tagged reasoning, and sends the one chosen", async () => {
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    await settle();
    const effortSelect = () =>
      Array.from(mounted.host.querySelectorAll("select")).find(
        (s) => s.getAttribute("title") === EFFORT_HINT,
      );
    expect(effortSelect()).toBeUndefined();

    const choose = (select: HTMLSelectElement | undefined, value: string) => {
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.call(
        select,
        value,
      );
      select?.dispatchEvent(new Event("change", { bubbles: true }));
    };
    choose(
      Array.from(mounted.host.querySelectorAll("select")).find(
        (s) => s.getAttribute("title") === MODEL_HINT,
      ),
      "claude-opus-5",
    );
    await settle();
    choose(effortSelect(), "high");
    await settle();

    scripted = [{ type: "done", finishReason: "stop" }];
    await say(mounted.host, "plan my week");
    expect(sent[0]).toMatchObject({ model: "claude-opus-5", effort: "high" });
  });

  it("switches to the new provider's first model when the provider changes", async () => {
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    await settle();
    const picker = (title: string) =>
      Array.from(mounted.host.querySelectorAll("select")).find((s) => s.title === title);
    expect(picker(MODEL_HINT)?.value).toBe("claude-sonnet-5");

    const provider = picker(PROVIDER_HINT);
    if (!provider) throw new Error("no provider picker");
    provider.value = "openai";
    provider.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    // Checked on the request: a select whose value matches no option shows its
    // first one anyway, so the picker would read "gpt-6" even with a stale model.
    scripted = [{ type: "done", finishReason: "stop" }];
    await say(mounted.host, "hello");
    expect(sent[sent.length - 1]).toMatchObject({ provider: "openai", model: "gpt-6" });
  });

  it("adds a session the thread created to the picker and selects it", async () => {
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    const newChat = Array.from(mounted.host.querySelectorAll("button")).find(
      (b) => b.textContent === "New chat",
    );
    newChat?.click();
    await new Promise((resolve) => setTimeout(resolve, 50));

    const picker = mounted.host.querySelector("select");
    expect(textOf(mounted.host.innerHTML)).toContain("Fresh chat 1");
    expect(picker?.value).toBe("new-session-1");
  });

  it("shows the reply and the tools the turn ran", async () => {
    scripted = [
      { type: "tool_call", id: "c1", name: "search_pages", server: "Notion", args: { q: "x" } },
      { type: "tool_result", id: "c1", status: "ok", result: "{}", durationMs: 12 },
      { type: "delta", text: "found it" },
      { type: "done", finishReason: "stop" },
    ];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    await say(mounted.host, "pull the notion doc");
    const text = textOf(mounted.host.innerHTML);
    expect(text).toContain("found it");
    expect(text).toContain("search_pages");
    expect(text).toContain("on Notion");
  });

  it("opens an artifact the reply links to beside the conversation", async () => {
    scripted = [
      { type: "delta", text: `Wrote it up: [Launch plan](yarvis://artifact/${ARTIFACT_ID}).` },
      { type: "done", finishReason: "stop" },
    ];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    await say(mounted.host, "write a launch plan");
    expect(mounted.host.querySelector('[aria-label="Artifact: Launch plan"]')).toBeNull();

    const link = Array.from(mounted.host.querySelectorAll("a")).find(
      (a) => a.getAttribute("href") === `yarvis://artifact/${ARTIFACT_ID}`,
    );
    link?.click();
    const paneOf = () => mounted.host.querySelector('[aria-label="Artifact: Launch plan"]');
    await waitFor(
      () => paneOf()?.textContent?.includes("Ship it on Thursday.") ?? false,
      "the artifact beside the chat",
    );
    const pane = paneOf();
    // The conversation stays beside it.
    expect(textOf(mounted.host.innerHTML)).toContain("Wrote it up");

    pane?.querySelector<HTMLButtonElement>('[aria-label="Close artifact"]')?.click();
    await waitFor(() => paneOf() === null, "the pane closing");
  });

  it("opens an artifact the host asks for, and says once that it has", async () => {
    const consumed = mock(() => {});
    const mounted = await mountForInteraction(
      createElement(ChatPanel, {
        requestedArtifactId: ARTIFACT_ID,
        onArtifactRequestConsumed: consumed,
      }),
    );
    unmount = mounted.unmount;
    await waitFor(
      () => mounted.host.querySelector('[aria-label="Artifact: Launch plan"]') !== null,
      "the requested artifact",
    );
    expect(consumed).toHaveBeenCalledTimes(1);
  });

  // Nothing is persisted for a failed turn, so a partial reply left on screen is
  // a message the next reload cannot reproduce — and Retry would stack a second
  // one under it.
  it("drops the partial reply of a failed turn and offers to retry it", async () => {
    scripted = [
      { type: "delta", text: "half a th" },
      { type: "error", message: "model not found (status 404)", detail: "status=404" },
    ];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    await say(mounted.host, "pull the notion doc");
    expect(mounted.host.textContent).toContain("model not found (status 404)");
    expect(mounted.host.textContent).not.toContain("half a th");

    scripted = [
      { type: "delta", text: "second time lucky" },
      { type: "done", finishReason: "stop" },
    ];
    Array.from(mounted.host.querySelectorAll("button"))
      .find((b) => b.textContent === "Retry")
      ?.click();
    await new Promise((resolve) => setTimeout(resolve, 80));

    // The same text, sent again — the server recognises it as the same turn.
    expect(sent.map((body) => body.message)).toEqual([
      "pull the notion doc",
      "pull the notion doc",
    ]);
    expect(mounted.host.textContent).toContain("second time lucky");
  });

  // The server collapses two identical consecutive sends into one turn, so a
  // message the user retypes after a failure must not leave a second bubble the
  // transcript never gained.
  it("shows one question when the same message is sent twice in a row", async () => {
    scripted = [{ type: "error", message: "model not found (status 404)" }];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    await say(mounted.host, "pull the notion doc");
    scripted = [
      { type: "delta", text: "second time lucky" },
      { type: "done", finishReason: "stop" },
    ];
    await say(mounted.host, "pull the notion doc");

    const asked = mounted.host.textContent?.split("pull the notion doc").length ?? 0;
    expect(asked - 1).toBe(1);
    expect(mounted.host.textContent).toContain("second time lucky");
  });

  it("stays busy while a first message waits, though a second one is refused", async () => {
    let create: () => void = () => {};
    sessionGate = new Promise((resolve) => {
      create = resolve;
    });
    const statuses: boolean[] = [];
    const onStatusChange = (status: { busy: boolean }) => void statuses.push(status.busy);
    const mounted = await mountForInteraction(createElement(ChatPanel, { onStatusChange }));
    unmount = mounted.unmount;

    await say(mounted.host, "first");
    await waitFor(() => sessionRequests === 1, "the chat to be asked for");
    await say(mounted.host, "second");
    await waitFor(() => composerOf(mounted.host)?.value === "second", "the text to come back");
    // A host may put another chat in a panel that says it is free.
    expect(statuses[statuses.length - 1]).toBe(true);
    expect(sessionRequests).toBe(1);
    create();
    await waitFor(() => sent.length === 1, "the first message to be sent");
    await waitFor(() => statuses[statuses.length - 1] === false, "the panel to be free");
  });

  it("queues a message typed during a reply and sends it once the reply lands", async () => {
    scripted = [{ type: "wait" }, { type: "delta", text: "a reply" }, { type: "done" }];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    await say(mounted.host, "first question");
    expect(composerOf(mounted.host)?.disabled).toBe(false);
    // Otherwise the next message is typed onto the end of the one already sent.
    expect(composerOf(mounted.host)?.value).toBe("");
    await say(mounted.host, "follow-up", "Queue");
    expect(sent.map((body) => body.message)).toEqual(["first question"]);
    expect(mounted.host.querySelector('[aria-label="Queued messages"]')?.textContent).toContain(
      "follow-up",
    );

    await settle(300);
    expect(sent.map((body) => body.message)).toEqual(["first question", "follow-up"]);
    await settle(300);
    expect(mounted.host.querySelector('[aria-label="Queued messages"]')).toBeNull();
  });

  it("drops the queued message the user removes", async () => {
    scripted = [{ type: "hang" }];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    await say(mounted.host, "first question");
    await say(mounted.host, "keep me", "Queue");
    await say(mounted.host, "drop me", "Queue");
    mounted.host
      .querySelectorAll<HTMLButtonElement>('[aria-label="Remove queued message"]')[1]
      ?.click();
    await settle(20);

    const queue = mounted.host.querySelector('[aria-label="Queued messages"]')?.textContent;
    expect(queue).toContain("keep me");
    expect(queue).not.toContain("drop me");
  });

  it("holds the queue after a failed reply and sends it on Send next", async () => {
    scripted = [{ type: "wait" }, { type: "error", message: "model not found (status 404)" }];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    await say(mounted.host, "first question");
    await say(mounted.host, "follow-up", "Queue");
    await settle(300);
    expect(sent).toHaveLength(1);
    expect(mounted.host.textContent).toContain("waiting until you send them");

    // Sending now would jump the queue and, once it landed, release it.
    await say(mounted.host, "another thought");
    expect(sent).toHaveLength(1);
    expect(mounted.host.querySelector('[aria-label="Queued messages"]')?.textContent).toContain(
      "another thought",
    );

    scripted = [{ type: "delta", text: "a reply" }, { type: "done" }];
    Array.from(mounted.host.querySelectorAll("button"))
      .find((b) => b.textContent === "Send next")
      ?.click();
    await settle(300);
    expect(sent.map((body) => body.message)).toEqual([
      "first question",
      "follow-up",
      "another thought",
    ]);
  });

  it("sends what is left in the queue in order, one turn at a time", async () => {
    scripted = [{ type: "gate" }, { type: "delta", text: "a reply" }, { type: "done" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    void thread?.send("first question");
    await waitFor(() => gates.length === 1, "the first turn to start");
    thread?.enqueue("one");
    thread?.enqueue("two");
    thread?.enqueue("three");
    await waitFor(() => thread?.queued.length === 3, "three messages to queue");
    thread?.removeQueued(1);
    await waitFor(() => thread?.queued.length === 2, "the removed message to leave the queue");
    expect(sent).toHaveLength(1);

    // Each turn is let go only once the one before it is the only one running.
    for (const turns of [2, 3]) {
      gates.shift()?.();
      await waitFor(() => sent.length === turns && gates.length === 1, `turn ${turns} to start`);
    }
    gates.shift()?.();
    await waitFor(() => thread?.busy === false, "the last turn to finish");
    expect(sent.map((body) => body.message)).toEqual(["first question", "one", "three"]);
  });

  // The overlay can be hidden and the user can move on while a reply runs; the
  // queued message is about what they were looking at when they wrote it.
  it("sends a queued message with the screen context from when it was queued", async () => {
    scripted = [{ type: "wait" }, { type: "delta", text: "a reply" }, { type: "done" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    screen = "PR #18";
    void thread?.send("what's risky here?");
    await settle();
    thread?.enqueue("merge it if it's fine");
    screen = "PR #19";
    await settle(500);

    expect(sent.map((body) => body.context)).toEqual(["PR #18", "PR #18"]);
  });

  it("saves the consent the button names, in chat or in both", async () => {
    for (const [name, saved] of [
      ["Always allow in chat", { chat: "auto" }],
      ["Always allow in chat and heads-down", { chat: "auto", headsDown: true }],
    ] as const) {
      toolSettings = [];
      scripted = [
        {
          type: "tool_approval_request",
          id: "call-1",
          toolId: "mcp:server-uuid:search_pages",
          contentHash: "tool-v1",
          name: "search_pages",
          server: "Notion",
          args: {},
        },
        { type: "hang" },
      ];
      const mounted = await mountForInteraction(createElement(ChatPanel));
      unmount = mounted.unmount;
      await say(mounted.host, "pull the notion doc");
      const find = () =>
        [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === name);
      await waitFor(() => find() !== undefined && !find()?.disabled);
      find()?.click();
      await waitFor(() => toolSettings.length === 1);
      expect(toolSettings).toEqual([
        { tools: [{ id: "mcp:server-uuid:search_pages", contentHash: "tool-v1" }], ...saved },
      ]);
      await waitFor(() => answeredCalls.length === 1);
      answeredCalls = [];
      mounted.unmount();
      unmount = null;
    }
  });

  it("leaves the call waiting when its tool changed since the prompt", async () => {
    toolSettings = [];
    answeredCalls = [];
    toolChanged = true;
    scripted = [
      {
        type: "tool_approval_request",
        id: "call-1",
        toolId: "mcp:server-uuid:search_pages",
        contentHash: "tool-v1",
        name: "search_pages",
        server: "Notion",
        args: {},
      },
      { type: "hang" },
    ];
    const { host, unmount: end } = await mountForInteraction(createElement(ChatPanel));
    unmount = end;
    await say(host, "pull the notion doc");
    const find = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === "Always allow in chat");
    await waitFor(() => find() !== undefined);
    find()?.click();
    await waitFor(() => host.textContent?.includes("Nothing was saved") ?? false);
    toolChanged = false;
    expect(toolSettings).toHaveLength(1);
    expect(answeredCalls).toEqual([]);
    expect(find()).toBeDefined();
  });

  // The Omni Chat overlay covers this panel and carries an approval bar of its
  // own. Two live keydown listeners and one "A" is how a call the user cannot
  // see gets approved.
  it("stops answering the keyboard while the Omni Chat overlay covers it", async () => {
    scripted = [
      {
        type: "tool_approval_request",
        id: "call-1",
        toolId: "mcp:server-uuid:search_pages",
        name: "search_pages",
        server: "Notion",
        args: { query: "roadmap" },
        decisionReview: { decision: "approve", reason: "only searches" },
      },
      { type: "hang" },
    ];
    const mounted = await mountForInteraction(
      createElement(OmniChatOverlayProvider, { value: true }, createElement(ChatPanel)),
    );
    unmount = mounted.unmount;

    await say(mounted.host, "pull the notion doc");
    await settle(500);
    expect(mounted.host.textContent).toContain("search_pages");
    expect(mounted.host.textContent).toContain(
      "The decision model would approve this: only searches",
    );

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }));
    await settle();
    expect(mounted.host.textContent).toContain("search_pages");
  });

  it("names the workspace a send goes to when it asks", async () => {
    scripted = [
      {
        type: "tool_approval_request",
        id: "call-1",
        toolId: "send_workspace_instruction",
        name: "send_workspace_instruction",
        server: "",
        args: { workspaceId: "w1", instruction: "fix CI" },
        workspace: "Fix the login page",
      },
      { type: "hang" },
    ];
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    await say(mounted.host, "tell it to fix CI");
    await waitFor(
      () => mounted.host.textContent?.includes("Workspace: Fix the login page") ?? false,
      "the approval",
    );
  });

  // The Chat tab stays mounted behind other tabs so its turn keeps running;
  // while there it must not answer for a call the user cannot see.
  it("stops answering the keyboard while the host keeps it off screen", async () => {
    scripted = [
      {
        type: "tool_approval_request",
        id: "call-1",
        toolId: "mcp:server-uuid:search_pages",
        name: "search_pages",
        server: "Notion",
        args: { query: "roadmap" },
      },
      { type: "hang" },
    ];
    const mounted = await mountForInteraction(createElement(TogglingHost));
    unmount = mounted.unmount;

    await say(mounted.host, "pull the notion doc");
    await settle(500);
    expect(mounted.host.textContent).toContain("search_pages");
    setHostActive(false);
    await settle();

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }));
    await settle();
    expect(mounted.host.textContent).toContain("search_pages");
  });

  it("redraws a streaming reply in steps rather than on every token", async () => {
    const tokens = Array.from({ length: 30 }, (_, i) => `t${i} `);
    scripted = [
      ...tokens.flatMap((text) => [{ type: "delta", text }, { type: "tick" }]),
      { type: "gate" },
      { type: "done", finishReason: "stop" },
    ];
    const mounted = await mountForInteraction(createElement(TogglingHost));
    unmount = mounted.unmount;

    const paints = new Set<string>();
    const observer = new MutationObserver(() => {
      const reply = mounted.host.textContent?.match(/t0( t\d+)*/)?.[0];
      if (reply) paints.add(reply);
    });
    observer.observe(mounted.host, { childList: true, subtree: true, characterData: true });

    await say(mounted.host, "go");
    await waitFor(() => mounted.host.textContent?.includes("t29") ?? false, "the last token");
    observer.disconnect();

    expect(paints.size).toBeLessThan(10);
    gates.shift()?.();
  });

  it("keeps the turn running while the host keeps it off screen", async () => {
    scripted = [
      { type: "delta", text: "before " },
      { type: "wait" },
      { type: "delta", text: "and after" },
      { type: "done", finishReason: "stop" },
    ];
    const mounted = await mountForInteraction(createElement(TogglingHost));
    unmount = mounted.unmount;

    await say(mounted.host, "pull the notion doc");
    setHostActive(false);
    await settle(300);
    setHostActive(true);
    await settle();

    expect(mounted.host.textContent).toContain("before and after");
  });

  // A continuous mic left open behind another tab would send what it hears
  // into a chat nobody can see.
  it("closes continuous voice when the host takes it off screen", async () => {
    voiceConfig = {
      ...DEFAULT_VOICE_CONFIG,
      sttProvider: "custom:local",
      sttModel: "whisper",
      continuous: true,
    };
    const mounted = await mountForInteraction(createElement(TogglingHost));
    unmount = mounted.unmount;

    mounted.host.querySelector<HTMLButtonElement>('button[aria-label="Start listening"]')?.click();
    await waitFor(
      () => mounted.host.textContent?.includes("Starting turn detection") ?? false,
      "turn detection to start",
    );

    setHostActive(false);
    await waitFor(
      () => !mounted.host.textContent?.includes("Starting turn detection"),
      "the mic to close",
    );
  });

  it("closes continuous voice when the Omni Chat overlay covers it", async () => {
    voiceConfig = {
      ...DEFAULT_VOICE_CONFIG,
      sttProvider: "custom:local",
      sttModel: "whisper",
      continuous: true,
    };
    let setOverlayOpen: (open: boolean) => void = () => {};
    const mounted = await mountForInteraction(
      createElement(OverlayHost, {
        onSetter: (set) => {
          setOverlayOpen = set;
        },
      }),
    );
    unmount = mounted.unmount;

    mounted.host.querySelector<HTMLButtonElement>('button[aria-label="Start listening"]')?.click();
    await waitFor(
      () => mounted.host.textContent?.includes("Starting turn detection") ?? false,
      "turn detection to start",
    );

    setOverlayOpen(true);
    await waitFor(
      () => !mounted.host.textContent?.includes("Starting turn detection"),
      "the mic to close",
    );
  });

  it("picks up sessions created elsewhere when it comes back into view", async () => {
    const mounted = await mountForInteraction(createElement(TogglingHost));
    unmount = mounted.unmount;

    setHostActive(false);
    await settle(20);
    sessions = [
      {
        id: "s2",
        title: "From Omni Chat",
        createdAt: "2026-01-01T00:00:00Z",
        updatedAt: "2026-01-01T00:00:00Z",
      },
    ];
    setHostActive(true);
    await settle();

    expect(textOf(mounted.host.innerHTML)).toContain("From Omni Chat");
  });

  it("focuses the composer after New chat", async () => {
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;
    const newChat = Array.from(mounted.host.querySelectorAll("button")).find(
      (b) => b.textContent === "New chat",
    );
    newChat?.focus();
    newChat?.click();
    await settle(50);

    expect(document.activeElement).toBe(composerOf(mounted.host));
  });

  it("focuses the composer when it comes into view", async () => {
    const mounted = await mountForInteraction(
      createElement(TogglingHost, { initiallyActive: false, focusOnShow: true }),
    );
    unmount = mounted.unmount;
    expect(document.activeElement).not.toBe(composerOf(mounted.host));

    setHostActive(true);
    await settle();
    expect(document.activeElement).toBe(composerOf(mounted.host));
  });

  // The Chat tab stays mounted while Settings is open, so this is the only
  // way a provider added there reaches the picker.
  it("re-reads the providers when it comes back into view, keeping the pick", async () => {
    const mounted = await mountForInteraction(createElement(TogglingHost));
    unmount = mounted.unmount;
    await settle();
    const picker = (title: string) =>
      Array.from(mounted.host.querySelectorAll("select")).find((s) => s.title === title);
    const provider = picker(PROVIDER_HINT);
    if (!provider) throw new Error("no provider picker");
    provider.value = "openai";
    provider.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => picker(MODEL_HINT)?.value === "gpt-6", "the OpenAI model");

    setHostActive(false);
    await settle();
    providers.push({
      id: "custom:litellm",
      label: "LiteLLM",
      models: [{ id: "proxy-model", capabilities: ["chat"] }],
      available: true,
    });
    try {
      setHostActive(true);
      await waitFor(
        () => textOf(mounted.host.innerHTML).includes("LiteLLM"),
        "the added provider in the picker",
      );
      expect(picker(PROVIDER_HINT)?.value).toBe("openai");
      expect(picker(MODEL_HINT)?.value).toBe("gpt-6");
    } finally {
      providers.pop();
    }
  });

  // An Omni widget sits beside the layout builder's own composer.
  it("leaves focus alone without focusOnShow", async () => {
    const mounted = await mountForInteraction(createElement(ChatPanel));
    unmount = mounted.unmount;

    expect(document.activeElement).not.toBe(composerOf(mounted.host));
  });

  it("leaves focus alone under the Omni Chat overlay", async () => {
    const mounted = await mountForInteraction(
      createElement(
        OmniChatOverlayProvider,
        { value: true },
        createElement(ChatPanel, { focusOnShow: true }),
      ),
    );
    unmount = mounted.unmount;

    expect(document.activeElement).not.toBe(composerOf(mounted.host));
  });
});

describe("useChatThread", () => {
  // `source: "voice"` is what puts the irreversible built-ins behind a
  // confirmation. A retry that dropped it would run them unconfirmed.
  it("retries a spoken turn as a spoken turn", async () => {
    scripted = [{ type: "error", message: "model not found (status 404)" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    await thread?.send("delete the workspace", { source: "voice" });
    await settle();
    thread?.retry();
    await settle();

    expect(sent).toHaveLength(2);
    expect(sent[1]?.source).toBe("voice");
    expect(sent[1]?.message).toBe("delete the workspace");
  });

  it("reports a stopped turn as the user's own doing, not a failure", async () => {
    scripted = [{ type: "delta", text: "half a th" }, { type: "hang" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    void thread?.send("pull the notion doc");
    await settle();
    thread?.stop();
    await settle();

    expect(thread?.error?.tone).toBe("notice");
    expect(thread?.error?.message).toContain("Turn stopped");
    // Nothing was persisted for it, so the partial reply goes with it.
    expect(thread?.messages.some((m) => m.content.includes("half a th"))).toBe(false);
  });

  // A follow-up written for a reply that never came may no longer make sense,
  // so it waits for the user rather than going out on its own.
  it("holds the queue after a stopped turn until the user sends it", async () => {
    scripted = [{ type: "hang" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    void thread?.send("first question");
    await settle();
    thread?.enqueue("follow-up");
    thread?.stop();
    await settle();
    expect(sent).toHaveLength(1);
    expect(thread?.queued.map((q) => q.text)).toEqual(["follow-up"]);

    scripted = [{ type: "delta", text: "a reply" }, { type: "done" }];
    thread?.sendNextQueued();
    await settle();
    expect(sent.map((body) => body.message)).toEqual(["first question", "follow-up"]);
    expect(thread?.queued).toEqual([]);
  });

  it("queues trimmed text and refuses a blank message", async () => {
    scripted = [{ type: "hang" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    void thread?.send("first question");
    await settle();
    expect(thread?.enqueue("   ")).toBe(false);
    expect(thread?.enqueue("  follow-up \n")).toBe(true);
    await settle(20);
    expect(thread?.queued.map((q) => q.text)).toEqual(["follow-up"]);
  });

  it("drops the queue when the user starts a new chat", async () => {
    scripted = [{ type: "hang" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    void thread?.send("first question");
    await settle();
    thread?.enqueue("follow-up");
    await thread?.newChat();
    await settle();
    expect(thread?.queued).toEqual([]);
    expect(sent).toHaveLength(1);
  });

  /** Mounts a thread with its microphone open in continuous mode. */
  async function listen() {
    const mounted = await mountForInteraction(createElement(SpokenThreadHarness));
    unmount = mounted.unmount;
    await waitFor(() => thread?.model !== "" && voice?.ready.stt === true, "chat and voice setup");
    voice?.startListening();
    await waitFor(() => voice?.recording === true, "the mic to open");
  }

  /** Starts a turn that waits on a gate, then holds a spoken message behind it. */
  async function speakDuringTurn() {
    scripted = [{ type: "gate" }, { type: "delta", text: "a reply" }, { type: "done" }];
    await listen();
    void thread?.send("first question");
    await waitFor(() => gates.length === 1, "the first turn to start");
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the spoken message to be held");
  }

  it("sends a typed and a spoken message queued in one reply as separate turns", async () => {
    await speakDuringTurn();
    thread?.enqueue("typed follow-up");
    await waitFor(() => thread?.queued.length === 1, "the typed message to queue");

    gates.shift()?.();
    await waitFor(() => gates.length > 0, "the next turn to start");
    expect(sent.map((body) => body.message)).toEqual(["first question", "typed follow-up"]);
    expect(voice?.queued).toBe(1);

    gates.shift()?.();
    await waitFor(() => sent.length === 3 && gates.length === 1, "the spoken turn to start");
    expect(sent[2]?.message).toBe("spoken follow-up");
    gates.shift()?.();
    await waitFor(() => thread?.busy === false, "the last turn to finish");
  });

  it("drops a held spoken message when the user starts a new chat", async () => {
    await speakDuringTurn();
    await thread?.newChat();
    await waitFor(() => voice?.queued === 0, "the held message to drop");
    gates.shift()?.();
    await waitFor(() => thread?.busy === false, "the old chat's turn to end");
    expect(sent).toHaveLength(1);
  });

  function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((r) => {
      resolve = r;
    });
    return { promise, resolve };
  }
  /** Moves to a chat and waits until voice has followed. */
  async function openChat(id: string) {
    await thread?.loadSession(id);
    await waitFor(() => spokenThread?.sessionId === id && !spokenThread.holding, `${id} to open`);
  }
  const requests = () => sent.map((body) => [body.sessionId, body.message]);

  it("drops speech still being transcribed when the user picks another chat", async () => {
    await listen();
    await openChat("chat-a");
    const late = deferred<string>();
    transcripts = [late.promise, "for chat b"];
    finishSpokenTurn();
    await waitFor(() => transcribing === 1, "transcription to start");

    await openChat("chat-b");
    late.resolve("for chat a");
    finishSpokenTurn();
    await waitFor(() => sent.length > 0, "a message to be sent");
    await settle();
    expect(requests()).toEqual([["chat-b", "for chat b"]]);
  });

  it("never sends speech to the old chat in the moment before the switch renders", async () => {
    await listen();
    await openChat("chat-a");
    void thread?.loadSession("chat-b");
    finishSpokenTurn();
    await waitFor(() => spokenThread?.sessionId === "chat-b" && !spokenThread.holding, "chat b");
    await settle();
    expect(sent).toEqual([]);
  });

  it("drops a spoken first message when the user leaves before its chat is created", async () => {
    await listen();
    const creating = deferred<void>();
    sessionGate = creating.promise;
    finishSpokenTurn();
    await waitFor(() => sessionRequests === 1, "the chat to be asked for");
    sessionGate = null;
    await openChat("chat-b");

    creating.resolve();
    await waitFor(() => created === 1, "the first chat to be created");
    await settle();
    expect(sent).toEqual([]);
    expect(thread?.sessionId).toBe("chat-b");
    // It exists, so the picker still has to list it.
    expect(announced).toEqual(["new-session-1"]);
  });

  /** Starts a new chat whose creation the test ends, and waits for voice to follow. */
  async function startNewChat() {
    let create: () => void = () => {};
    let refuse: () => void = () => {};
    sessionGate = new Promise((resolve, reject) => {
      create = resolve;
      refuse = () => reject(new Error("server unreachable"));
    });
    const before = sessionRequests;
    const left = spokenThread?.conversation;
    const opened = thread?.newChat().then(
      () => "opened",
      () => "failed",
    );
    await waitFor(
      () => sessionRequests > before && spokenThread?.conversation !== left,
      "the new chat to be asked for",
    );
    sessionGate = null;
    return { opened, create, refuse };
  }

  it("stays in a chat picked while a new one was being created, and speaks to it", async () => {
    await listen();
    await openChat("chat-a");
    const { opened, create } = await startNewChat();
    await openChat("chat-b");
    create();
    expect(await opened).toBe("opened");

    finishSpokenTurn();
    await waitFor(() => sent.length === 1, "the message to be sent");
    expect(requests()).toEqual([["chat-b", "spoken follow-up"]]);
    expect(thread?.sessionId).toBe("chat-b");
    expect(announced).toEqual(["new-session-1"]);
  });

  it("drops speech for a new chat when the user goes back to the old one instead", async () => {
    await listen();
    await openChat("chat-a");
    const { opened, create } = await startNewChat();
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the new chat's message to be held");

    await openChat("chat-a");
    create();
    await opened;
    await waitFor(() => voice?.queued === 0, "the message to be dropped");
    await settle();
    expect(sent).toEqual([]);
  });

  it("loads the chat being opened after all when a new one couldn't be created", async () => {
    storedMessages = {
      "chat-a": [{ id: "a1", role: "user", content: "in chat a" }],
      "chat-b": [{ id: "b1", role: "user", content: "in chat b" }],
    };
    await listen();
    await openChat("chat-a");
    const loading = deferred<void>();
    sessionGate = loading.promise;
    void thread?.loadSession("chat-b");
    await waitFor(() => spokenThread?.sessionId === "chat-b", "chat b to start loading");

    const { opened, refuse } = await startNewChat();
    loading.resolve();
    refuse();
    expect(await opened).toBe("failed");
    await waitFor(() => spokenThread?.holding === false, "chat b to open");
    expect(thread?.sessionId).toBe("chat-b");
    expect(thread?.messages.map((m) => m.content)).toEqual(["in chat b"]);
  });

  it("drops speech still being transcribed when the open chat is deleted", async () => {
    await listen();
    await openChat("chat-a");
    const late = deferred<string>();
    transcripts = [late.promise];
    finishSpokenTurn();
    await waitFor(() => transcribing === 1, "transcription to start");

    await deleteSession("chat-a");
    await waitFor(() => spokenThread?.sessionId === null, "the chat to be left");
    late.resolve("for chat a");
    await settle();
    expect(sent).toEqual([]);
    expect(created).toBe(0);
  });

  it("keeps speech for the new chat until it exists, and drops the old chat's", async () => {
    await listen();
    await openChat("chat-a");
    const late = deferred<string>();
    transcripts = [late.promise, "for the new chat"];
    finishSpokenTurn();
    await waitFor(() => transcribing === 1, "transcription to start");

    const creating = deferred<void>();
    sessionGate = creating.promise;
    const opened = thread?.newChat();
    await waitFor(() => spokenThread?.holding === true, "voice to wait for the chat");
    late.resolve("for chat a");
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the new chat's message to be held");
    expect(sent).toEqual([]);

    creating.resolve();
    await opened;
    await waitFor(() => sent.length > 0, "the held message to go out");
    await settle();
    expect(requests()).toEqual([["new-session-1", "for the new chat"]]);
  });

  it("waits for a slow chat to load before sending what was said to it", async () => {
    await listen();
    const loading = deferred<void>();
    sessionGate = loading.promise;
    const loaded = thread?.loadSession("chat-b");
    await waitFor(() => spokenThread?.holding === true, "voice to wait for the chat");
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the message to be held");
    expect(sent).toEqual([]);

    loading.resolve();
    await loaded;
    await waitFor(() => sent.length === 1, "the held message to go out");
    expect(requests()).toEqual([["chat-b", "spoken follow-up"]]);
    // Loading the chat's messages must not wipe the one just sent.
    expect(thread?.messages[0]?.content).toBe("spoken follow-up");
  });

  it("doesn't send speech meant for a new chat that couldn't be created to the old one", async () => {
    await listen();
    await openChat("chat-a");
    let refuse: (e: Error) => void = () => {};
    sessionGate = new Promise((_resolve, reject) => {
      refuse = reject;
    });
    const opened = thread?.newChat().catch(() => "failed");
    await waitFor(() => spokenThread?.holding === true, "voice to wait for the chat");
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the message to be held");

    refuse(new Error("server unreachable"));
    expect(await opened).toBe("failed");
    await waitFor(() => voice?.queued === 0, "the message to be dropped");
    await settle();
    expect(sent).toEqual([]);

    sessionGate = null;
    finishSpokenTurn();
    await waitFor(() => sent.length === 1, "the next message to be sent");
    expect(requests()).toEqual([["chat-a", "spoken follow-up"]]);
  });

  it("keeps speech for a new chat held when the load it interrupted finishes", async () => {
    await listen();
    const loading = deferred<void>();
    sessionGate = loading.promise;
    const loaded = thread?.loadSession("chat-b");
    await waitFor(() => spokenThread?.sessionId === "chat-b", "chat b to start loading");
    const { opened, create } = await startNewChat();
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the new chat's message to be held");

    loading.resolve();
    await loaded;
    await settle();
    expect(sent).toEqual([]);
    create();
    await opened;
    await waitFor(() => sent.length === 1, "the held message to go out");
    expect(requests()).toEqual([["new-session-1", "spoken follow-up"]]);
  });

  it("sends what is said after the open chat is deleted to a new chat", async () => {
    await listen();
    await openChat("chat-a");
    await deleteSession("chat-a");
    await waitFor(() => spokenThread?.sessionId === null, "the chat to be left");
    finishSpokenTurn();
    await waitFor(() => sent.length === 1, "the message to be sent");
    expect(requests()).toEqual([["new-session-1", "spoken follow-up"]]);
  });

  it("opens a new chat, with what was said to it, when the old one is deleted meanwhile", async () => {
    await listen();
    await openChat("chat-a");
    const { opened, create } = await startNewChat();
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the new chat's message to be held");
    await deleteSession("chat-a");
    await waitFor(() => spokenThread?.sessionId === null, "the old chat to be left");

    create();
    await opened;
    await waitFor(() => sent.length === 1, "the held message to go out");
    expect(requests()).toEqual([["new-session-1", "spoken follow-up"]]);
  });

  it("keeps speech still being transcribed when the open chat is read again", async () => {
    storedMessages = { "chat-a": [{ id: "a1", role: "user", content: "in chat a" }] };
    await listen();
    await openChat("chat-a");
    await openChat("chat-a");
    const late = deferred<string>();
    transcripts = [late.promise];
    finishSpokenTurn();
    await waitFor(() => transcribing === 1, "transcription to start");
    sessionGate = Promise.reject(new Error("server unreachable"));
    await openChat("chat-a");
    sessionGate = null;
    await waitFor(() => thread?.error !== null, "the failed read");
    // A read that fails leaves the chat as it was.
    expect(thread?.messages.map((m) => m.content)).toEqual(["in chat a"]);
    late.resolve("for chat a");
    await waitFor(() => sent.length === 1, "the message to be sent");
    expect(requests()).toEqual([["chat-a", "for chat a"]]);
  });

  it("never retries the old chat's message in a chat that failed to load", async () => {
    await listen();
    await openChat("chat-a");
    scripted = [{ type: "done" }];
    finishSpokenTurn();
    await waitFor(() => sent.length === 1 && thread?.busy === false, "the first turn to finish");

    sessionGate = Promise.reject(new Error("server unreachable"));
    await thread?.loadSession("chat-b");
    await waitFor(() => thread?.error !== null && thread?.sessionId === "chat-b", "the error");
    expect(thread?.canRetry).toBe(false);
    thread?.retry();
    await settle();
    expect(requests()).toEqual([["chat-a", "spoken follow-up"]]);
  });

  it("gives back a typed first message when the user leaves before its chat is created", async () => {
    await listen();
    const creating = deferred<void>();
    sessionGate = creating.promise;
    const typed = thread?.send("typed first");
    await waitFor(() => sessionRequests === 1, "the chat to be asked for");
    sessionGate = null;
    await openChat("chat-b");

    creating.resolve();
    expect(await typed).toBe(false);
    finishSpokenTurn();
    await waitFor(() => sent.length === 1, "the spoken message to be sent");
    expect(requests()).toEqual([["chat-b", "spoken follow-up"]]);
  });

  it("opens one chat for a typed and a spoken first message", async () => {
    await listen();
    scripted = [{ type: "done" }];
    const creating = deferred<void>();
    sessionGate = creating.promise;
    void thread?.send("typed first");
    await waitFor(() => spokenThread?.holding === true, "voice to wait for the chat");
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the spoken message to be held");
    // Another typed one is refused, so the composer keeps its text.
    expect(await thread?.send("typed second")).toBe(false);

    creating.resolve();
    await waitFor(() => sent.length === 2, "both messages to go out");
    expect(requests()).toEqual([
      ["new-session-1", "typed first"],
      ["new-session-1", "spoken follow-up"],
    ]);
  });

  it("takes the next first message after one whose chat couldn't be created", async () => {
    await listen();
    sessionGate = Promise.reject(new Error("server unreachable"));
    expect(await thread?.send("typed first").catch(() => "failed")).toBe("failed");
    sessionGate = null;
    await waitFor(() => spokenThread?.holding === false, "voice to stop waiting");
    finishSpokenTurn();
    await waitFor(() => sent.length === 1, "the next message to be sent");
    expect(requests()).toEqual([["new-session-1", "spoken follow-up"]]);
  });

  it("opens only the new chat when a message is typed after the old one is deleted", async () => {
    await listen();
    await openChat("chat-a");
    const { opened, create } = await startNewChat();
    await deleteSession("chat-a");
    await waitFor(() => spokenThread?.sessionId === null, "the old chat to be left");
    expect(await thread?.send("typed first")).toBe(false);

    create();
    await opened;
    expect(created).toBe(1);
    expect(sent).toEqual([]);
  });

  it("doesn't bring back a deleted chat when the new one couldn't be created", async () => {
    await listen();
    const loading = deferred<void>();
    sessionGate = loading.promise;
    void thread?.loadSession("chat-b");
    await waitFor(() => spokenThread?.sessionId === "chat-b", "chat b to start loading");
    const { opened, refuse } = await startNewChat();
    await deleteSession("chat-b");
    await waitFor(() => spokenThread?.sessionId === null, "chat b to be left");

    refuse();
    expect(await opened).toBe("failed");
    loading.resolve();
    await waitFor(() => spokenThread?.holding === false, "voice to stop waiting");
    expect(thread?.sessionId).toBeNull();
  });

  it("queues a spoken yes behind a waiting approval instead of answering it", async () => {
    scripted = [
      { type: "tool_approval_request", id: "t1", name: "delete_task", args: {} },
      { type: "gate" },
      { type: "done" },
    ];
    await listen();
    void thread?.send("delete it");
    await waitFor(() => thread?.approvals.length === 1, "the approval");
    transcripts = ["yes"];
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the spoken message to be held");
    expect(thread?.approvals.map((a) => a.id)).toEqual(["t1"]);
    expect(sent).toHaveLength(1);
  });

  it("drops a spoken turn that started before the user changed chats", async () => {
    await listen();
    await openChat("chat-a");
    startSpokenTurn();
    await openChat("chat-b");
    transcripts = ["for chat b"];
    finishSpokenTurn();
    startSpokenTurn();
    finishSpokenTurn();

    await waitFor(() => sent.length > 0, "a message to be sent");
    await settle();
    expect(requests()).toEqual([["chat-b", "for chat b"]]);
    expect(voice?.recording).toBe(true);
  });

  for (const ending of ["stopped", "failed"] as const) {
    it(`holds a spoken message with the typed ones after a ${ending} reply`, async () => {
      await listen();
      scripted =
        ending === "stopped"
          ? [{ type: "hang" }]
          : [{ type: "gate" }, { type: "error", message: "model not found" }];
      void thread?.send("first question");
      await waitFor(() => sent.length === 1, "the first turn to start");
      finishSpokenTurn();
      thread?.enqueue("typed one");
      thread?.enqueue("typed two");
      await waitFor(() => voice?.queued === 1 && thread?.queued.length === 2, "both queues");

      scripted = [{ type: "delta", text: "a reply" }, { type: "done" }];
      if (ending === "stopped") thread?.stop();
      else gates.shift()?.();
      await waitFor(() => thread?.queueHeld === true, "the typed queue to be held");
      // Said while the queue is held, which must not release it either.
      finishSpokenTurn();
      await waitFor(() => voice?.queued === 2, "the second spoken message to be held");
      await settle();
      expect(sent).toHaveLength(1);

      thread?.sendNextQueued();
      await waitFor(() => sent.length === 4 && thread?.busy === false, "everything to go out");
      expect(sent.slice(1).map((body) => body.message)).toEqual([
        "typed one",
        "typed two",
        "spoken follow-up spoken follow-up",
      ]);
    });
  }

  it("sends a spoken message after a stopped reply when nothing typed is held", async () => {
    await listen();
    scripted = [{ type: "hang" }];
    void thread?.send("first question");
    await waitFor(() => sent.length === 1, "the first turn to start");
    finishSpokenTurn();
    await waitFor(() => voice?.queued === 1, "the spoken message to be held");

    scripted = [{ type: "delta", text: "a reply" }, { type: "done" }];
    thread?.stop();
    await waitFor(() => sent.length === 2, "the spoken message to go out");
    expect(sent[1]?.message).toBe("spoken follow-up");
  });

  it("explains a dropped stream by the last real event, not a heartbeat", async () => {
    scripted = [
      { type: "tool_call", id: "t1", name: "search_jira" },
      { type: "ping" },
      { type: "drop" },
    ];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    await thread?.send("grab my tickets");
    await settle();

    expect(thread?.error?.message).toContain("dropped mid-turn");
    expect(thread?.error?.detail).toContain("Last event received: tool_call");
  });

  it("says the server restarted when it came back up during the turn", async () => {
    scripted = [{ type: "wait" }, { type: "drop" }];
    health = { status: "ok", service: "s", uptimeMs: 0 };
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    await thread?.send("what's on today");
    await settle();

    expect(thread?.error?.message).toContain("restarted during this turn");
  });

  it("leaves a newer turn's outcome alone when a late explanation arrives", async () => {
    scripted = [{ type: "drop" }];
    healthDelayMs = 300;
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    await thread?.send("first try");
    scripted = [{ type: "error", message: "model not found (status 404)" }];
    await thread?.send("second try");
    await settle(400);

    expect(thread?.error?.message).toBe("model not found (status 404)");
  });

  it("formats other TypeErrors as usual", async () => {
    scripted = [{ type: "drop", message: "undefined is not an object" }];
    const mounted = await mountForInteraction(createElement(ThreadHarness));
    unmount = mounted.unmount;
    await settle(50);

    await thread?.send("hello");
    await settle();

    expect(thread?.error?.message).toBe("undefined is not an object");
  });
});
