import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { clearResourceCache } from "../../lib/resourceCache";
import type { LocalModelStatus, SpeechServerStatus } from "../../lib/speechServer";
import { DEFAULT_VOICE_CONFIG, type VoiceConfig } from "../../lib/voiceConfig";
import type { VoiceProfile } from "../../lib/voiceProfiles";
import { installFakeMicrophone } from "../../test/fakeMicrophone";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import SpeechServerSection from "./SpeechServerSection";
import VoicePanel from "./VoicePanel";
import VoiceStudio from "./VoiceStudio";

const NARRATOR: VoiceProfile = {
  id: "0b5f3c8e-1d2a-4c3b-9e8f-7a6b5c4d3e2f",
  name: "Narrator",
  provider: "gemini",
  model: "tts-model",
  voice: "",
  hasClip: false,
  refAudioMode: "path",
  extras: {},
  createdAt: "2026-11-01T09:00:00.000Z",
  updatedAt: "2026-11-01T09:00:00.000Z",
};

const CLIP_BYTES = new Uint8Array([82, 73, 70, 70]);

/** What the fake server holds; each test sets its own. */
let config: VoiceConfig;
/** When set, saving the voice config fails with this status. */
let configSaveStatus: number | null = null;
let voices: VoiceProfile[];
let server: SpeechServerStatus;
let models: LocalModelStatus[];
const requests: { method: string; path: string; body: unknown }[] = [];

function json(body: unknown, status = 200): Response {
  return new Response(status === 204 ? null : JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

/** Answers the Voice page's requests from the state above, recording each one. */
async function fakeSidecar(path: string, init: RequestInit = {}): Promise<Response> {
  const method = init.method ?? "GET";
  const body = typeof init.body === "string" ? JSON.parse(init.body) : undefined;
  requests.push({ method, path, body });
  if (path === "/api/voice/config") {
    if (method === "PATCH") {
      if (configSaveStatus) return json({ error: "settings are read-only" }, configSaveStatus);
      config = { ...config, ...body };
    }
    return json(config);
  }
  if (path === "/api/voice/voices") return json(voices);
  const voice = /^\/api\/voice\/voices\/([^/]+)$/.exec(path);
  if (voice && method === "DELETE") {
    // The real route also clears the active voice; this one leaves that to the
    // page, so the test sees what the page itself does.
    voices = voices.filter((v) => v.id !== voice[1]);
    return json(null, 204);
  }
  if (/^\/api\/voice\/voices\/[^/]+\/clip$/.test(path) && method === "PUT") {
    return json({ ...NARRATOR, hasClip: true });
  }
  if (/^\/api\/voice\/voices\/[^/]+\/clip$/.test(path) && method === "GET") {
    return new Response(CLIP_BYTES, { headers: { "content-type": "audio/wav" } });
  }
  if (path === "/api/voice/server") {
    if (method === "PATCH") server = { ...server, ...body };
    return json(server);
  }
  if (path === "/api/voice/server/models") return json(models);
  if (path === "/api/voice/server/stop") {
    server = stoppedServer();
    return json(server);
  }
  if (path === "/api/voice/studio/takes") return json([]);
  if (path === "/api/voice/studio/generate") {
    return json({
      takes: [
        {
          file: "take-1762000000000-default-0a1b2c3d.wav",
          voiceId: "default",
          voiceName: "Default",
          text: body.text,
          contentType: "audio/wav",
          savedPath: null,
          createdAt: "2026-11-01T09:00:00.000Z",
        },
      ],
      failures: [],
      translation: null,
    });
  }
  if (path.startsWith("/api/voice/studio/takes/")) {
    return new Response(new Uint8Array([1]), { headers: { "content-type": "audio/wav" } });
  }
  return json([]);
}

function stoppedServer(): SpeechServerStatus {
  return {
    state: "stopped",
    owner: null,
    port: 8000,
    baseUrl: "http://127.0.0.1:8000/v1",
    log: [],
    error: null,
    autoStart: false,
    notice: null,
  };
}

function button(host: HTMLElement, label: string, within?: string): HTMLButtonElement {
  const scope = within
    ? [...host.querySelectorAll("li")].find((li) => li.textContent?.includes(within))
    : host;
  const found = [...(scope?.querySelectorAll("button") ?? [])].find(
    (b) => b.textContent?.trim() === label,
  );
  if (!found) throw new Error(`no ${label} button`);
  return found as HTMLButtonElement;
}

function type(field: HTMLTextAreaElement | HTMLInputElement, value: string) {
  const proto =
    field instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(proto, "value")?.set?.call(field, value);
  field.dispatchEvent(new Event("input", { bubbles: true }));
}

let unmount: (() => void) | null = null;

beforeEach(() => {
  clearResourceCache();
  config = { ...DEFAULT_VOICE_CONFIG };
  voices = [NARRATOR];
  server = stoppedServer();
  models = [];
  configSaveStatus = null;
  requests.length = 0;
  stubSidecarApi({ sidecarFetch: fakeSidecar });
});

afterEach(() => {
  unmount?.();
  unmount = null;
});

afterAll(() => {
  resetSidecarApi();
  clearResourceCache();
});

describe("Voices section", () => {
  it("activates a saved voice so replies are spoken in it", async () => {
    const mounted = await mountForInteraction(createElement(VoicePanel));
    unmount = mounted.unmount;
    expect(mounted.host.textContent).not.toContain("Active");

    button(mounted.host, "Activate", "Narrator").click();
    await waitFor(() => mounted.host.textContent?.includes("Deactivate") ?? false, "Deactivate");

    expect(requests).toContainEqual({
      method: "PATCH",
      path: "/api/voice/config",
      body: { activeVoiceId: NARRATOR.id },
    });
    expect(mounted.host.textContent).toContain("Active");
  });

  it("clears the active voice when that voice is deleted", async () => {
    config = { ...config, activeVoiceId: NARRATOR.id };
    const mounted = await mountForInteraction(createElement(VoicePanel));
    unmount = mounted.unmount;
    expect(mounted.host.textContent).toContain("Active");

    button(mounted.host, "Delete", "Narrator").click();
    await waitFor(
      () => mounted.host.textContent?.includes("No saved voices yet.") ?? false,
      "the empty list",
    );

    expect(requests.some((r) => r.method === "DELETE")).toBe(true);
    await waitFor(() => config.activeVoiceId === "", "the page to clear the active voice");
  });

  it("plays back a voice's saved clip", async () => {
    voices = [{ ...NARRATOR, hasClip: true }];
    const played: string[] = [];
    const realAudio = globalThis.Audio;
    // happy-dom's Audio never plays, so this one records what it was given and ends at once.
    globalThis.Audio = class {
      onended: (() => void) | null = null;
      onerror: (() => void) | null = null;
      constructor(readonly src: string) {}
      play() {
        played.push(this.src);
        queueMicrotask(() => this.onended?.());
        return Promise.resolve();
      }
    } as unknown as typeof Audio;
    try {
      const mounted = await mountForInteraction(createElement(VoicePanel));
      unmount = mounted.unmount;

      button(mounted.host, "Play clip", "Narrator").click();
      await waitFor(() => played.length === 1, "the clip to play");

      expect(requests).toContainEqual({
        method: "GET",
        path: `/api/voice/voices/${NARRATOR.id}/clip`,
        body: undefined,
      });
      expect(played[0]).toStartWith("blob:");
    } finally {
      globalThis.Audio = realAudio;
    }
  });

  /** An Audio that plays until something stops it. */
  function installEndlessAudio() {
    const realAudio = globalThis.Audio;
    const audio = { playing: false, restore: () => {} };
    audio.restore = () => {
      globalThis.Audio = realAudio;
    };
    globalThis.Audio = class {
      play() {
        audio.playing = true;
        return Promise.resolve();
      }
      pause() {
        audio.playing = false;
      }
    } as unknown as typeof Audio;
    return audio;
  }

  for (const action of ["Stop clip", "Delete", "Record clip"]) {
    it(`${action} silences a clip that is playing`, async () => {
      voices = [{ ...NARRATOR, hasClip: true }];
      const audio = installEndlessAudio();
      const mic = installFakeMicrophone();
      try {
        const mounted = await mountForInteraction(createElement(VoicePanel));
        unmount = mounted.unmount;

        button(mounted.host, "Play clip", "Narrator").click();
        await waitFor(() => audio.playing, "the clip to play");
        button(mounted.host, action, "Narrator").click();
        await waitFor(() => !audio.playing, "the clip to stop");
        await waitFor(
          () => !mounted.host.textContent?.includes("Stop clip"),
          "the Stop clip button to go",
        );
        // Recording starts after the clip stops, and needs the fake microphone until then.
        if (action === "Record clip") {
          await waitFor(
            () => mounted.host.textContent?.includes("Stop recording") ?? false,
            "the recording to start",
          );
        }
      } finally {
        mic.restore();
        audio.restore();
      }
    });
  }

  it("silences a clip when the page goes away", async () => {
    voices = [{ ...NARRATOR, hasClip: true }];
    const audio = installEndlessAudio();
    try {
      const mounted = await mountForInteraction(createElement(VoicePanel));
      unmount = mounted.unmount;
      button(mounted.host, "Play clip", "Narrator").click();
      await waitFor(() => audio.playing, "the clip to play");

      mounted.unmount();
      unmount = null;
      await waitFor(() => !audio.playing, "the clip to stop");
    } finally {
      audio.restore();
    }
  });

  /** Records a clip for Narrator and stops it, with the microphone hearing `amplitude`. */
  async function recordClip(amplitude: number, outcome: string): Promise<void> {
    const mic = installFakeMicrophone({ amplitude });
    try {
      const mounted = await mountForInteraction(createElement(VoicePanel));
      unmount = mounted.unmount;
      const shows = (text: string) =>
        waitFor(() => mounted.host.textContent?.includes(text) ?? false, text);
      button(mounted.host, "Record clip", "Narrator").click();
      await shows("Stop recording");
      button(mounted.host, "Stop recording", "Narrator").click();
      await shows(outcome);
    } finally {
      mic.restore();
    }
  }

  const clipUploads = () => requests.filter((r) => r.method === "PUT" && r.path.endsWith("/clip"));

  it("saves a recorded clip to the voice it was recorded for", async () => {
    await recordClip(0.1, "Saved the clip.");
    expect(clipUploads().map((r) => r.path)).toEqual([`/api/voice/voices/${NARRATOR.id}/clip`]);
  });

  it("says so instead of saving a silent clip", async () => {
    await recordClip(0, "Didn't hear anything");
    expect(clipUploads()).toHaveLength(0);
  });

  it("offers Record clip again when a recording ends without a clip", async () => {
    const mic = installFakeMicrophone();
    try {
      const mounted = await mountForInteraction(createElement(VoicePanel));
      unmount = mounted.unmount;

      button(mounted.host, "Record clip", "Narrator").click();
      await waitFor(
        () => mounted.host.textContent?.includes("Stop recording") ?? false,
        "the Stop recording button",
      );

      mic.fail();
      await waitFor(
        () => mounted.host.textContent?.includes("Record clip") ?? false,
        "the Record clip button",
      );
      expect(mounted.host.textContent).toContain("recording failed");
      expect(button(mounted.host, "Record clip", "Narrator").disabled).toBe(false);
    } finally {
      mic.restore();
    }
  });

  it("offers no playback for a voice without a clip", async () => {
    const mounted = await mountForInteraction(createElement(VoicePanel));
    unmount = mounted.unmount;
    expect(() => button(mounted.host, "Play clip", "Narrator")).toThrow("no Play clip button");
  });

  it("says so when activating a voice can't be saved", async () => {
    configSaveStatus = 500;
    const mounted = await mountForInteraction(createElement(VoicePanel));
    unmount = mounted.unmount;

    button(mounted.host, "Activate", "Narrator").click();
    await waitFor(
      () => mounted.host.textContent?.includes("settings are read-only") ?? false,
      "the save error",
    );
    expect(mounted.host.textContent).not.toContain("Deactivate");
  });
});

describe("Studio", () => {
  async function mountStudio() {
    const mounted = await mountForInteraction(
      createElement(VoiceStudio, {
        voices,
        takes: [],
        chatProviders: [],
        config,
        onConfigChange: async () => {},
      }),
    );
    unmount = mounted.unmount;
    return mounted;
  }

  it("enables Generate only with text and at least one voice ticked", async () => {
    const { host } = await mountStudio();
    const generate = button(host, "Generate");
    expect(generate.disabled).toBe(true);

    type(host.querySelector("textarea") as HTMLTextAreaElement, "Your build finished.");
    await waitFor(() => !generate.disabled, "Generate to enable");

    for (const box of host.querySelectorAll<HTMLInputElement>("input[type=checkbox]")) {
      if (box.checked) box.click();
    }
    await waitFor(() => generate.disabled, "Generate to disable with no voice ticked");
  });

  it("asks for a take in each ticked voice, with the language trimmed, and lists what comes back", async () => {
    config = { ...config, translationProvider: "anthropic", translationModel: "m" };
    const mounted = await mountForInteraction(createElement(VoicePanel));
    unmount = mounted.unmount;
    const { host } = mounted;
    await waitFor(() => host.querySelector("textarea") !== null, "the studio");

    type(host.querySelector("textarea") as HTMLTextAreaElement, "Your build finished.");
    type(host.querySelector('input[placeholder="e.g. French"]') as HTMLInputElement, "  French ");
    const narrator = [...host.querySelectorAll("label")].find((l) =>
      l.textContent?.includes("Narrator"),
    );
    narrator?.querySelector("input")?.click();
    const generate = button(host, "Generate");
    await waitFor(() => !generate.disabled, "Generate to enable");
    generate.click();

    await waitFor(
      () => requests.some((r) => r.path === "/api/voice/studio/generate"),
      "the generate request",
    );
    expect(requests.find((r) => r.path === "/api/voice/studio/generate")?.body).toEqual({
      text: "Your build finished.",
      voiceIds: ["default", NARRATOR.id],
      language: "French",
    });
    await waitFor(() => host.querySelector("audio") !== null, "the take to load");
    expect(button(host, "Save").disabled).toBe(false);
  });
});

describe("Speech server section", () => {
  async function serverReadsOver(ms: number): Promise<number> {
    const mounted = await mountForInteraction(
      createElement(SpeechServerSection, { onProviderReady: () => {} }),
    );
    unmount = mounted.unmount;
    const before = requests.filter((r) => r.path === "/api/voice/server").length;
    await new Promise((resolve) => setTimeout(resolve, ms));
    return requests.filter((r) => r.path === "/api/voice/server").length - before;
  }

  // One poll interval (2 s) plus room for a slow runner.
  const POLL_WINDOW_MS = 2_800;

  it("polls the status while the server is starting", async () => {
    server = { ...stoppedServer(), state: "starting" };
    expect(await serverReadsOver(POLL_WINDOW_MS)).toBeGreaterThan(0);
  });

  it("polls a running server that restarts after a crash", async () => {
    server = { ...stoppedServer(), state: "running", autoStart: true };
    expect(await serverReadsOver(POLL_WINDOW_MS)).toBeGreaterThan(0);
  });

  it("doesn't poll a server that isn't changing", async () => {
    expect(await serverReadsOver(POLL_WINDOW_MS)).toBe(0);
  });

  async function mountServer() {
    const mounted = await mountForInteraction(
      createElement(SpeechServerSection, { onProviderReady: () => {} }),
    );
    unmount = mounted.unmount;
    return mounted.host;
  }

  it("polls while a model downloads", async () => {
    models = [
      {
        id: "mlx-community/Kokoro-82M-bf16",
        kind: "tts",
        cloning: false,
        note: "",
        state: "downloading",
        error: null,
      },
    ];
    expect(await serverReadsOver(POLL_WINDOW_MS)).toBeGreaterThan(0);
  });

  it("offers Stop while the server is starting", async () => {
    server = { ...stoppedServer(), state: "starting" };
    const host = await mountServer();
    expect(host.textContent).toContain("Starting…");
    expect(button(host, "Stop").disabled).toBe(false);
    expect(() => button(host, "Start")).toThrow();
  });

  it("shows the saved port, and stops the server when asked", async () => {
    server = { ...stoppedServer(), state: "running", port: 8123 };
    const host = await mountServer();
    expect((host.querySelector("input") as HTMLInputElement).value).toBe("8123");

    button(host, "Stop").click();
    await waitFor(
      () => requests.some((r) => r.method === "POST" && r.path === "/api/voice/server/stop"),
      "the stop request",
    );
    await waitFor(() => host.textContent?.includes("Stopped") ?? false, "the stopped state");
  });

  it("offers Stop and Use for voice for the server this instance runs, and locks the port", async () => {
    server = { ...stoppedServer(), state: "running" };
    const host = await mountServer();
    expect(button(host, "Stop").disabled).toBe(false);
    expect(() => button(host, "Start")).toThrow();
    expect(button(host, "Use for voice").disabled).toBe(false);
    expect((host.querySelector("input") as HTMLInputElement).disabled).toBe(true);
  });

  it("uses an mlx-audio server the user started, without offering to stop it", async () => {
    server = { ...stoppedServer(), state: "external" };
    const host = await mountServer();
    expect(host.textContent).toContain("Running (started elsewhere)");
    expect(button(host, "Use for voice").disabled).toBe(false);
    expect(() => button(host, "Stop")).toThrow();
  });

  it("turns on automatic start, and shows why the server didn't start", async () => {
    server = { ...stoppedServer(), notice: "Not started automatically: no model." };
    const host = await mountServer();
    expect(host.textContent).toContain("Not started automatically: no model.");
    const box = host.querySelector('input[type="checkbox"]') as HTMLInputElement;
    expect(box.checked).toBe(false);
    box.click();
    await waitFor(() => server.autoStart, "the setting to save");
    expect(requests).toContainEqual({
      method: "PATCH",
      path: "/api/voice/server",
      body: { autoStart: true },
    });
    await waitFor(() => box.checked && !box.disabled, "the box to show it");
  });

  it("won't use a port another program answers on", async () => {
    server = { ...stoppedServer(), state: "occupied" };
    const host = await mountServer();
    expect(host.textContent).toContain("Port in use");
    expect(button(host, "Start").disabled).toBe(true);
    expect(button(host, "Use for voice").disabled).toBe(true);
  });

  it("names the instance that started a server it can't stop", async () => {
    server = { ...stoppedServer(), state: "external", owner: "work" };
    const mounted = await mountForInteraction(
      createElement(SpeechServerSection, { onProviderReady: () => {} }),
    );
    unmount = mounted.unmount;
    expect(mounted.host.textContent).toContain("started by the work instance");
    expect(button(mounted.host, "Start").disabled).toBe(true);
  });
});
