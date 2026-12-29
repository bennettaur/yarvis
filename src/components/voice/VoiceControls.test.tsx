import { describe, expect, it } from "bun:test";
import { createElement } from "react";
import { createLevelMeter } from "../../lib/levelMeter";
import type { UseVoiceResult } from "../../lib/useVoice";
import { DEFAULT_VOICE_CONFIG } from "../../lib/voiceConfig";
import { mountForInteraction, renderToHtml, textOf } from "../../test/render";
import VoiceControls from "./VoiceControls";

function voice(overrides: Partial<UseVoiceResult> = {}): UseVoiceResult {
  return {
    config: { ...DEFAULT_VOICE_CONFIG },
    updateConfig: async () => {},
    ready: { stt: true, tts: true },
    opening: false,
    recording: false,
    starting: false,
    startingDetail: null,
    hearing: false,
    queued: 0,
    level: createLevelMeter(),
    phase: "idle",
    error: null,
    startListening: () => {},
    stopListening: () => {},
    cancel: () => {},
    ...overrides,
  };
}

async function render(state: UseVoiceResult) {
  const html = await renderToHtml(createElement(VoiceControls, { voice: state }), 10);
  const host = document.createElement("div");
  host.innerHTML = html;
  return {
    text: textOf(html),
    mic: host.querySelector("button[aria-label]") as HTMLButtonElement,
    stop: [...host.querySelectorAll("button")].find((b) => b.textContent === "Stop"),
  };
}

describe("VoiceControls", () => {
  it("offers Stop while turn detection is still starting", async () => {
    const { text, stop } = await render(voice({ starting: true }));
    expect(text).toContain("Starting turn detection…");
    expect(stop).toBeDefined();
  });

  it("shows the detector's latest output while it starts", async () => {
    const { text } = await render(
      voice({ starting: true, startingDetail: "Installed 22 packages in 1.2s" }),
    );
    expect(text).toContain("Installed 22 packages in 1.2s");
  });

  it("offers no Stop when nothing is in progress", async () => {
    const { stop } = await render(voice());
    expect(stop).toBeUndefined();
  });

  it("offers Stop while recording or speaking", async () => {
    expect((await render(voice({ recording: true }))).stop).toBeDefined();
    expect((await render(voice({ phase: "speaking" }))).stop).toBeDefined();
  });

  it("offers Stop while the browser asks for the microphone", async () => {
    expect((await render(voice({ opening: true }))).stop).toBeDefined();
  });

  it("offers Stop while a turn is queued, so it can be taken back", async () => {
    expect((await render(voice({ queued: 1 }))).stop).toBeDefined();
  });

  it("enables the mic only once speech-to-text is set up", async () => {
    expect((await render(voice())).mic.disabled).toBe(false);
    expect((await render(voice({ ready: { stt: false, tts: true } }))).mic.disabled).toBe(true);
  });

  it("saves the Continuous toggle", async () => {
    const saved: unknown[] = [];
    const mounted = await mountForInteraction(
      createElement(VoiceControls, {
        voice: voice({ updateConfig: async (patch) => void saved.push(patch) }),
      }),
      10,
    );
    try {
      const continuous = [...mounted.host.querySelectorAll("label")].find((l) =>
        l.textContent?.includes("Continuous"),
      );
      continuous?.querySelector("input")?.click();
      expect(saved).toEqual([{ continuous: true }]);
    } finally {
      mounted.unmount();
    }
  });

  it("saves the Auto-stop toggle, and disables it in continuous mode", async () => {
    const saved: unknown[] = [];
    const autoStop = async (config: UseVoiceResult["config"], click: boolean) => {
      const mounted = await mountForInteraction(
        createElement(VoiceControls, {
          voice: voice({ config, updateConfig: async (patch) => void saved.push(patch) }),
        }),
        10,
      );
      try {
        const input = [...mounted.host.querySelectorAll("label")]
          .find((l) => l.textContent?.includes("Auto-stop"))
          ?.querySelector("input");
        if (click) input?.click();
        return input?.disabled;
      } finally {
        mounted.unmount();
      }
    };
    expect(await autoStop({ ...DEFAULT_VOICE_CONFIG }, true)).toBe(false);
    expect(saved).toEqual([{ autoStop: true }]);
    expect(await autoStop({ ...DEFAULT_VOICE_CONFIG, continuous: true }, false)).toBe(true);
  });

  it("shows how many turns are waiting for the reply to end", async () => {
    expect((await render(voice({ queued: 2 }))).text).toContain("2 queued");
    expect((await render(voice({ queued: 0 }))).text).not.toContain("queued");
  });

  it("keeps the mic usable while transcribing in continuous mode only", async () => {
    const continuous = await render(
      voice({
        phase: "transcribing",
        recording: true,
        config: { ...DEFAULT_VOICE_CONFIG, continuous: true },
      }),
    );
    expect(continuous.mic.disabled).toBe(false);
    expect(continuous.text).toContain("Transcribing…");

    const pushToTalk = await render(voice({ phase: "transcribing" }));
    expect(pushToTalk.mic.disabled).toBe(true);
  });

  it("says when it hears the user", async () => {
    expect((await render(voice({ recording: true, hearing: true }))).text).toContain(
      "Hearing you…",
    );
    expect((await render(voice({ recording: true }))).text).toContain("Listening…");
    expect((await render(voice())).text).not.toContain("Listening…");
  });
});
