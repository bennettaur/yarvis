import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { savedMicrophoneId, saveMicrophoneId } from "../../lib/microphone";
import { type FakeMicrophone, installFakeMicrophone } from "../../test/fakeMicrophone";
import { mountForInteraction, waitFor } from "../../test/render";
import MicrophoneSettings from "./MicrophoneSettings";

const DEVICES = [
  { kind: "audioinput", deviceId: "default", label: "Default - Built-in" },
  { kind: "audioinput", deviceId: "built-in", label: "Built-in" },
  { kind: "audioinput", deviceId: "desk", label: "Desk mic" },
  { kind: "audiooutput", deviceId: "speakers", label: "Speakers" },
] as const;

let mic: FakeMicrophone | null = null;
let unmount: (() => void) | null = null;
const realAudio = globalThis.Audio;

afterEach(() => {
  unmount?.();
  unmount = null;
  mic?.restore();
  mic = null;
  globalThis.Audio = realAudio;
  saveMicrophoneId("");
});

async function mount(options: { amplitude?: number } = {}): Promise<HTMLElement> {
  mic = installFakeMicrophone({ devices: [...DEVICES], ...options });
  const mounted = await mountForInteraction(createElement(MicrophoneSettings));
  unmount = mounted.unmount;
  await waitFor(() => mounted.host.textContent?.includes("Desk mic") ?? false, "the microphones");
  return mounted.host;
}

const optionsOf = (host: HTMLElement) =>
  [...host.querySelectorAll("option")].map((o) => o.textContent);

async function clickWhenShown(host: HTMLElement, label: string): Promise<void> {
  const find = () => [...host.querySelectorAll("button")].find((b) => b.textContent === label);
  await waitFor(() => find() !== undefined, `the ${label} button`);
  find()?.click();
}

describe("MicrophoneSettings", () => {
  it("lists each real microphone once and remembers the one picked", async () => {
    const host = await mount();
    expect(optionsOf(host)).toEqual(["Browser default", "Built-in", "Desk mic"]);

    const select = host.querySelector("select") as HTMLSelectElement;
    select.value = "desk";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    expect(savedMicrophoneId()).toBe("desk");
  });

  it("says when the saved microphone isn't there", async () => {
    saveMicrophoneId("unplugged");
    const host = await mount();
    expect(optionsOf(host)).toContain("Saved microphone (not found)");
  });

  it("names the microphone in use, then plays the recording back until stopped", async () => {
    let playing = false;
    globalThis.Audio = class {
      play() {
        playing = true;
        return Promise.resolve();
      }
      pause() {
        playing = false;
      }
    } as unknown as typeof Audio;
    const host = await mount();

    await clickWhenShown(host, "Test microphone");
    await waitFor(
      () => host.textContent?.includes("Listening to Desk mic") ?? false,
      "the microphone's name",
    );
    expect(host.querySelector("meter")).not.toBeNull();

    await clickWhenShown(host, "Stop and play back");
    await waitFor(() => playing, "the recording to play back");
    await clickWhenShown(host, "Stop playback");
    await waitFor(() => !playing, "the playback to stop");
  });

  it("says it heard nothing when the microphone delivers silence", async () => {
    const host = await mount({ amplitude: 0 });
    await clickWhenShown(host, "Test microphone");
    await clickWhenShown(host, "Stop and play back");
    await waitFor(
      () => host.textContent?.includes("Didn't hear anything") ?? false,
      "the silence message",
    );
  });
});
