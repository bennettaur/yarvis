import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { waitFor } from "../test/render";
import { saveMicrophoneId } from "./microphone";
import { MAX_UTTERANCE_MS, useVoiceRecorder } from "./useVoiceRecorder";

/**
 * happy-dom has none of MediaRecorder, AudioContext or mediaDevices, so these
 * install fakes as globals and drive them by hand. Globals rather than a
 * `mock.module` deliberately: a module stub would leak into every test file
 * that runs after this one (see `src/test/setup.ts`), and the fakes here need
 * to be driveable anyway — loudness has to be steered sample by sample to
 * exercise the speech check behind the length cap.
 */

let currentRecorder: FakeMediaRecorder | null = null;
let openStreams = 0;
/** Loudness the analyser reports, 0..1. Tests move this to simulate speech. */
let amplitude = 0;
/** Resolves the pending getUserMedia, so a test can act mid-permission-prompt. */
let grantPermission: (() => void) | null = null;
let permissionMode: "grant" | "deny" | "hold" = "grant";

/** The audio constraints of the last getUserMedia call. */
let askedFor: MediaTrackConstraints | null = null;
/** The picked microphone isn't connected, so asking for it by id fails. */
let unplugged = false;

class FakeTrack {
  label = "Desk mic";
  stopped = false;
  stop() {
    this.stopped = true;
    openStreams--;
  }
}

class FakeStream {
  tracks = [new FakeTrack()];
  getTracks() {
    return this.tracks;
  }
}

class FakeMediaRecorder {
  static isTypeSupported = () => true;
  state: "recording" | "inactive" = "inactive";
  mimeType = "audio/webm";
  ondataavailable: ((event: { data: Blob }) => void) | null = null;
  onstop: (() => void) | null = null;
  onerror: (() => void) | null = null;

  constructor(
    public stream: FakeStream,
    public options?: { mimeType?: string },
  ) {
    currentRecorder = this;
  }

  start() {
    this.state = "recording";
    // One chunk of audio, so the finished blob is non-empty.
    this.ondataavailable?.({ data: new Blob(["audio"]) });
  }

  stop() {
    this.state = "inactive";
    this.onstop?.();
  }
}

class FakeAnalyser {
  fftSize = 1024;
  getByteTimeDomainData(target: Uint8Array) {
    // 128 is silence; the hook computes RMS around that midpoint.
    target.fill(Math.round(128 + amplitude * 128));
  }
}

class FakeAudioContext {
  closed = false;
  createAnalyser() {
    return new FakeAnalyser();
  }
  createMediaStreamSource() {
    return { connect: () => {} };
  }
  async close() {
    this.closed = true;
  }
}

function installFakes(): void {
  currentRecorder = null;
  openStreams = 0;
  amplitude = 0;
  grantPermission = null;
  permissionMode = "grant";
  unplugged = false;

  const g = globalThis as Record<string, unknown>;
  g.MediaRecorder = FakeMediaRecorder;
  g.AudioContext = FakeAudioContext;
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: {
      getUserMedia: async (constraints: { audio: MediaTrackConstraints }) => {
        askedFor = constraints.audio;
        if (unplugged && constraints.audio.deviceId) {
          throw Object.assign(new Error("no such device"), { name: "OverconstrainedError" });
        }
        if (permissionMode === "deny") throw new Error("Permission denied");
        if (permissionMode === "hold") {
          await new Promise<void>((resolve) => {
            grantPermission = resolve;
          });
        }
        openStreams++;
        return new FakeStream();
      },
    },
  });
}

interface Harness {
  recorder: ReturnType<typeof useVoiceRecorder>;
  utterances: Blob[];
  /** How many recordings have ended, kept or not. */
  ended: number;
  unmount: () => void;
}

/** Lets React flush and pending promises settle. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

function Probe({ harness, options }: { harness: Harness; options: { maxUtteranceMs?: number } }) {
  harness.recorder = useVoiceRecorder({
    onUtterance: (audio) => harness.utterances.push(audio),
    onEnd: () => harness.ended++,
    ...options,
  });
  return null;
}

/**
 * Mounts the hook and exposes its latest return value plus what it delivered.
 * Async because React commits the first render on a later tick, so `recorder`
 * isn't populated until after one.
 */
async function mountRecorder(options: { maxUtteranceMs?: number } = {}): Promise<Harness> {
  installFakes();
  const utterances: Blob[] = [];
  const harness = { utterances, ended: 0 } as Harness;

  const host = document.createElement("div");
  document.body.appendChild(host);
  const root: Root = createRoot(host);
  root.render(createElement(Probe, { harness, options }));
  harness.unmount = () => {
    root.unmount();
    host.remove();
  };
  await settle();
  return harness;
}

/** Advances the hook's 100ms sampling loop by `steps` ticks at `level` loudness. */
async function tick(steps: number, level: number): Promise<void> {
  amplitude = level;
  for (let i = 0; i < steps; i++) await new Promise((resolve) => setTimeout(resolve, 100));
}

const SPEAKING = 0.2;
const SILENT = 0;

let active: Harness | null = null;

afterEach(() => {
  active?.unmount();
  active = null;
  saveMicrophoneId("");
});

describe("useVoiceRecorder", () => {
  it("keeps recording through silence until the user stops it", async () => {
    active = await mountRecorder();
    await active.recorder.start();
    await settle();

    await tick(3, SPEAKING);
    // Longer than a pause that would end a continuous-mode turn.
    await tick(15, SILENT);
    expect(active.utterances).toHaveLength(0);

    active.recorder.stop();
    await settle();
    expect(active.utterances).toHaveLength(1);
  });

  it("discards the recording when the user stops it explicitly", async () => {
    active = await mountRecorder();
    await active.recorder.start();
    await settle();
    await tick(3, SPEAKING);

    active.recorder.stop({ discard: true });
    await settle();

    expect(active.utterances).toHaveLength(0);
    expect(openStreams).toBe(0);
  });

  it("throws away a capped recording that never heard speech", async () => {
    active = await mountRecorder({ maxUtteranceMs: 500 });
    await active.recorder.start();
    await settle();

    // Not loud enough to count as speech: a noisy room nobody is talking to.
    await tick(7, 0.03);

    expect(currentRecorder?.state).toBe("inactive");
    // A minute of ambient audio must not be uploaded to a third party.
    expect(active.utterances).toHaveLength(0);
    // The surface still hears that it ended, and the user hears why.
    expect(active.ended).toBe(1);
    expect(active.recorder.error).toMatch(/Didn't hear anything/);
  });

  it("still delivers a capped recording that did hear speech", async () => {
    active = await mountRecorder({ maxUtteranceMs: 500 });
    await active.recorder.start();
    await settle();

    await tick(1, SPEAKING);
    await tick(7, 0.03);

    expect(active.utterances).toHaveLength(1);
  });

  it("opens only one stream when start is called twice in the permission window", async () => {
    active = await mountRecorder();
    permissionMode = "hold";

    const first = active.recorder.start();
    const second = active.recorder.start();
    grantPermission?.();
    const [firstOk, secondOk] = await Promise.all([first, second]);
    await settle();

    expect(firstOk).toBe(true);
    expect(secondOk).toBe(false);
    expect(openStreams).toBe(1);
  });

  it("releases a stream granted after the component went away", async () => {
    active = await mountRecorder();
    permissionMode = "hold";

    const starting = active.recorder.start();
    // The permission prompt is still up when the user switches tabs.
    active.unmount();
    active.unmount = () => {};
    grantPermission?.();

    expect(await starting).toBe(false);
    await settle();
    // The mic must not stay live with no component left to stop it.
    expect(openStreams).toBe(0);
  });

  it("cancels a start when stopped before the permission prompt is answered", async () => {
    active = await mountRecorder();
    permissionMode = "hold";
    const starting = active.recorder.start();
    await settle();
    expect(active.recorder.starting).toBe(true);

    active.recorder.stop();
    // Settles now, not once the prompt is answered.
    expect(await starting).toBe(false);
    await settle();
    expect(active.recorder.starting).toBe(false);

    grantPermission?.();
    await settle();
    expect(openStreams).toBe(0);
    expect(currentRecorder).toBeNull();
    expect(active.recorder.recording).toBe(false);
  });

  it("keeps a new recording when a cancelled start's stream arrives during it", async () => {
    active = await mountRecorder();
    permissionMode = "hold";
    const first = active.recorder.start();
    const grantFirst = grantPermission;
    active.recorder.stop({ discard: true });
    expect(await first).toBe(false);

    permissionMode = "grant";
    expect(await active.recorder.start()).toBe(true);
    grantFirst?.();
    await settle();

    expect(openStreams).toBe(1);
    active.recorder.stop();
    await settle();
    expect(active.utterances).toHaveLength(1);
    expect(openStreams).toBe(0);
  });

  it("records from the picked microphone, and says which one it is using", async () => {
    saveMicrophoneId("desk-mic-id");
    active = await mountRecorder();
    await active.recorder.start();
    await settle();

    expect(askedFor?.deviceId).toEqual({ exact: "desk-mic-id" });
    expect(active.recorder.microphone).toBe("Desk mic");
  });

  it("falls back to the browser's microphone when the picked one isn't connected", async () => {
    saveMicrophoneId("desk-mic-id");
    active = await mountRecorder();
    unplugged = true;

    expect(await active.recorder.start()).toBe(true);
    expect(askedFor).not.toHaveProperty("deviceId");
  });

  it("leaves the choice to the browser when no microphone is picked", async () => {
    active = await mountRecorder();
    await active.recorder.start();
    expect(askedFor).not.toHaveProperty("deviceId");
  });

  it("reports a refused microphone and stays stopped", async () => {
    active = await mountRecorder();
    permissionMode = "deny";

    expect(await active.recorder.start()).toBe(false);
    await settle();

    expect(active.recorder.recording).toBe(false);
    expect(active.recorder.error).toMatch(/microphone unavailable/);
  });

  for (const broken of ["MediaRecorder", "AudioContext"] as const) {
    it(`releases the microphone and says why when ${broken} can't start`, async () => {
      active = await mountRecorder();
      const g = globalThis as Record<string, unknown>;
      const working = g[broken];
      g[broken] = class {
        static isTypeSupported = () => true;
        constructor() {
          throw new Error("not supported here");
        }
      };

      expect(await active.recorder.start()).toBe(false);
      await settle();
      expect(openStreams).toBe(0);
      expect(active.recorder.starting).toBe(false);
      expect(active.recorder.error).toBe("could not start audio capture: not supported here");

      g[broken] = working;
      expect(await active.recorder.start()).toBe(true);
    });
  }

  it("releases the microphone and says so when a recording fails partway", async () => {
    active = await mountRecorder();
    await active.recorder.start();
    currentRecorder?.onerror?.();
    await waitFor(() => active?.recorder.error === "recording failed", "the error");
    expect(openStreams).toBe(0);
    expect(active.ended).toBe(1);
    expect(active.utterances).toHaveLength(0);
    expect(await active.recorder.start()).toBe(true);
  });

  it("drops a recording discarded before the browser finished ending it", async () => {
    active = await mountRecorder();
    await active.recorder.start();
    await settle();
    const recorder = currentRecorder as FakeMediaRecorder;
    // A real recorder reports its end a moment after `stop`.
    recorder.stop = () => {
      recorder.state = "inactive";
    };
    active.recorder.stop();
    active.recorder.stop({ discard: true });
    recorder.onstop?.();
    await settle();

    expect(active.utterances).toHaveLength(0);
    expect(openStreams).toBe(0);
  });

  it("stops the microphone when unmounted mid-recording", async () => {
    active = await mountRecorder();
    await active.recorder.start();
    await settle();
    await tick(2, SPEAKING);
    expect(openStreams).toBe(1);

    active.unmount();
    active.unmount = () => {};
    // A browser ends a recorder on its own once its tracks have stopped.
    currentRecorder?.onstop?.();

    expect(openStreams).toBe(0);
    // Releasing the mic matters more than delivering a half-utterance.
    expect(active.utterances).toHaveLength(0);
  });

  it("caps a recording at a minute by default", () => {
    // The tests above shorten it; production uses this value, and
    // docs/features/voice.md tells the user about it.
    expect(MAX_UTTERANCE_MS).toBe(60_000);
  });
});
