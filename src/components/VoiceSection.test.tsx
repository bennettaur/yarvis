import { afterAll, describe, expect, it } from "bun:test";
import { DEFAULT_VOICE_CONFIG } from "../lib/voiceConfig";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import VoiceSection from "./VoiceSection";

afterAll(resetSidecarApi);

describe("VoiceSection", () => {
  it("saves the auto-stop default, leaving the other settings out of the patch", async () => {
    let stored = { ...DEFAULT_VOICE_CONFIG, speakReplies: false };
    const patches: unknown[] = [];
    stubSidecarApi({
      sidecarFetch: async (path, init) => {
        if (path === "/api/voice/providers") return Response.json([]);
        if (init?.method === "PATCH") {
          const patch = JSON.parse(String(init.body));
          patches.push(patch);
          stored = { ...stored, ...patch };
        }
        return Response.json(stored);
      },
    });
    const { host, unmount } = await mountForInteraction(<VoiceSection />, 0);
    const box = (label: string) =>
      [...host.querySelectorAll("label")]
        .find((l) => l.textContent?.includes(label))
        ?.querySelector("input") as HTMLInputElement;
    await waitFor(() => !box("Speak replies by default").checked, "the saved settings to load");
    expect(box("Auto-stop by default").checked).toBe(false);

    box("Auto-stop by default").click();
    await waitFor(() => box("Auto-stop by default").checked, "the box to be ticked");
    await waitFor(() => stored.autoStop, "the setting to be saved");
    expect(patches).toEqual([{ autoStop: true }]);
    unmount();
  });
});
