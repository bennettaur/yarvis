import { afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { listenToTab } from "../../extension/listen.js";
import { waitFor } from "../../src/test/render";

/** How loud each fake source is, by the label of its track. */
const loudness: Record<string, number> = {};
/** The microphone each capture asked Chrome for. */
let askedMicrophones: (string | undefined)[] = [];
let pushSamples: (samples: Float32Array) => void = () => {};

function fakeStream(label: string) {
  const track = Object.assign(new EventTarget(), {
    label,
    muted: false,
    enabled: true,
    readyState: "live",
    getSettings: () => ({ deviceId: "secret-device", groupId: "secret-group", sampleRate: 48_000 }),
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
let logged: unknown[] = [];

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
    getUserMedia: async ({
      audio,
    }: {
      audio: { mandatory?: unknown; deviceId?: { exact: string } };
    }) => {
      if (audio.mandatory) return fakeStream("tab");
      askedMicrophones.push(audio.deviceId?.exact);
      return fakeStream("Desk mic");
    },
  });
  const info = spyOn(console, "info").mockImplementation((...line) => {
    logged.push(line);
  });
  restore.push(() => info.mockRestore());
});

afterEach(() => {
  for (const undo of restore.reverse()) undo();
  restore = [];
  askedMicrophones = [];
  logged = [];
  for (const label of Object.keys(loudness)) delete loudness[label];
});

/**
 * Starts a capture against a server that ends when asked to finish. It is ready
 * at once unless `ready` is false.
 */
async function start({ includeMicrophone = true, ready = true } = {}) {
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
    includeMicrophone,
    microphoneId: "usb",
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
  if (ready) {
    emit({ type: "listening", id: "x" });
    pushSamples(new Float32Array(512));
    await waitFor(() => seen.levels.length > 0);
  }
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

  it("keeps an earlier warning in front of the explanation", async () => {
    const { seen, emit, stop } = await start();
    emit({ type: "warning", message: "Some was missed." });
    expect(seen.warnings).toEqual(["Some was missed."]);
    expect(await stop()).toStartWith("Some was missed. Only silence came in.");
  });

  it("records from the picked microphone", async () => {
    const { stop } = await start();
    await stop();
    expect(askedMicrophones).toEqual(["usb"]);
  });

  it("logs the settings that help debugging, but no device ids", async () => {
    const { stop } = await start();
    await stop();
    const log = JSON.stringify(logged);
    expect(log).toContain("48000");
    expect(log).not.toContain("secret");
  });

  it("opens no microphone, and doesn't mention one, when it is left out", async () => {
    const { seen, stop } = await start({ includeMicrophone: false });
    expect(seen.levels[0]).toEqual({ tab: 0, microphone: null });
    expect(await stop()).not.toContain("microphone");
    expect(askedMicrophones).toEqual([]);
  });

  it("passes on the server's error rather than explaining the silence", async () => {
    const { seen, emit } = await start();
    emit({ type: "error", message: "Lost the connection to turn detection." });
    expect(seen.ended).toEqual(["Lost the connection to turn detection."]);
  });

  it("says nothing when it is stopped before listening began", async () => {
    const { stop } = await start({ ready: false });
    expect(await stop()).toBeNull();
  });
});
