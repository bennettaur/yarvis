import { afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { listenToTab } from "../../extension/listen.js";
import { waitFor } from "../../src/test/render";

/** How loud each fake source is, by the label of its track. */
const loudness: Record<string, number> = {};
let pushSamples: (samples: Float32Array) => void = () => {};

function fakeStream(label: string) {
  const track = Object.assign(new EventTarget(), {
    label,
    muted: false,
    enabled: true,
    readyState: "live",
    getSettings: () => ({}),
    stop: () => {},
  });
  return { label, getTracks: () => [track], getAudioTracks: () => [track] };
}

class FakeNode {
  constructor(
    readonly context?: unknown,
    readonly label = "",
  ) {}
  connect(next: FakeNode) {
    if (next instanceof FakeAnalyser) next.source = this.label;
    return next;
  }
}

class FakeAnalyser extends FakeNode {
  fftSize = 32;
  source = "";
  getFloatTimeDomainData(samples: Float32Array) {
    samples.fill(loudness[this.source] ?? 0);
  }
}

class FakeWorkletNode extends FakeNode {
  port = {
    set onmessage(handler: (event: { data: Float32Array }) => void) {
      pushSamples = (data) => handler({ data });
    },
  };
}

class FakeAudioContext {
  state = "running";
  sampleRate = 16_000;
  destination = new FakeNode();
  audioWorklet = { addModule: async () => {} };
  createMediaStreamSource = (stream: { label: string }) => new FakeNode(this, stream.label);
  close = async () => {};
}

const fakes: Record<string, unknown> = {
  AudioContext: FakeAudioContext,
  AudioWorkletNode: FakeWorkletNode,
  AnalyserNode: FakeAnalyser,
  GainNode: FakeNode,
  chrome: { tabCapture: { getMediaStreamId: async () => "stream" } },
};
const g = globalThis as Record<string, unknown>;
let restore: (() => void)[] = [];

function replace(target: object, key: string, value: unknown) {
  const saved = Object.getOwnPropertyDescriptor(target, key);
  Object.defineProperty(target, key, { value, configurable: true, writable: true });
  restore.push(() => {
    if (saved) Object.defineProperty(target, key, saved);
    else Reflect.deleteProperty(target, key);
  });
}

beforeEach(() => {
  for (const [name, fake] of Object.entries(fakes)) replace(g, name, fake);
  replace(navigator, "permissions", { query: async () => ({ state: "granted" }) });
  replace(navigator, "mediaDevices", {
    getUserMedia: async ({ audio }: { audio: { mandatory?: unknown } }) =>
      fakeStream(audio.mandatory ? "tab" : "Desk mic"),
  });
  const info = spyOn(console, "info").mockImplementation(() => {});
  restore.push(() => info.mockRestore());
});

afterEach(() => {
  for (const undo of restore.reverse()) undo();
  restore = [];
  for (const label of Object.keys(loudness)) delete loudness[label];
});

/** Starts a capture against a server that is ready at once and ends when asked to finish. */
async function start() {
  const seen = {
    levels: [] as { tab: number; microphone: number | null }[],
    turns: [] as string[],
    warnings: [] as string[],
    ended: [] as (string | null)[],
  };
  let emit: (event: Record<string, unknown>) => void = () => {};
  let endStream: (value?: unknown) => void = () => {};
  const listener = await listenToTab({
    tabId: 1,
    includeMicrophone: true,
    microphoneId: "",
    ask: (op, _fields, onEvent) => {
      if (op === "listen") {
        emit = onEvent ?? emit;
        return {
          id: op,
          promise: new Promise((resolve) => {
            endStream = resolve;
          }),
        };
      }
      if (op === "finish_listening") endStream();
      return { id: op, promise: Promise.resolve() };
    },
    cancel: () => {},
    onState: () => {},
    onTurn: (text) => seen.turns.push(text),
    onLevels: (levels) => seen.levels.push(levels),
    onWarning: (message) => seen.warnings.push(message),
    onEnd: (message) => seen.ended.push(message),
  });
  emit({ type: "listening", id: "x" });
  pushSamples(new Float32Array(512));
  await waitFor(() => seen.levels.length > 0);
  const stop = async () => {
    await listener.finish();
    await waitFor(() => seen.ended.length > 0);
    return seen.ended[0];
  };
  return { seen, emit: (event: Record<string, unknown>) => emit(event), stop };
}

describe("listenToTab", () => {
  it("reports the tab's and the microphone's levels apart, and names the silent one", async () => {
    loudness.tab = 0.25;
    const { seen, stop } = await start();
    expect(seen.levels[0]).toEqual({ tab: 0.25, microphone: 0 });
    const message = await stop();
    expect(message).toContain("Your microphone (Desk mic) was silent.");
    expect(message).not.toContain("The tab was silent.");
  });

  it("says speech was heard when it came back without words", async () => {
    const { seen, emit, stop } = await start();
    emit({ type: "speech_start" });
    emit({ type: "turn", text: "" });
    expect(await stop()).toContain("no words came back");
    expect(seen.turns).toEqual([]);
  });

  it("ends without a message once a turn had text", async () => {
    const { seen, emit, stop } = await start();
    emit({ type: "turn", text: "add a queue" });
    expect(await stop()).toBeNull();
    expect(seen.turns).toEqual(["add a queue"]);
  });

  it("leaves a warning on screen instead of explaining over it", async () => {
    const { seen, emit, stop } = await start();
    emit({ type: "warning", message: "Speech to text failed." });
    expect(await stop()).toBeNull();
    expect(seen.warnings).toEqual(["Speech to text failed."]);
  });
});
