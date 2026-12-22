/**
 * Fakes the browser's microphone and audio APIs, none of which happy-dom has,
 * for component tests that record. Call `restore` when the test ends.
 */
export interface FakeMicrophone {
  /** The recorder failing partway through, as when the device goes away. */
  fail: () => void;
  restore: () => void;
}

export function installFakeMicrophone({
  devices = [],
  /** Every sample a decoded recording holds: 0 is a microphone delivering nothing. */
  amplitude = 0.1,
}: {
  devices?: Pick<MediaDeviceInfo, "kind" | "deviceId" | "label">[];
  amplitude?: number;
} = {}): FakeMicrophone {
  const g = globalThis as Record<string, unknown>;
  const saved = { MediaRecorder: g.MediaRecorder, AudioContext: g.AudioContext };
  const savedDevices = Object.getOwnPropertyDescriptor(navigator, "mediaDevices");
  let current: FakeRecorder | null = null;

  class FakeRecorder {
    static isTypeSupported = () => true;
    state = "inactive";
    mimeType = "audio/webm";
    ondataavailable: ((event: { data: Blob }) => void) | null = null;
    onstop: (() => void) | null = null;
    onerror: (() => void) | null = null;
    constructor() {
      current = this;
    }
    start() {
      this.state = "recording";
      this.ondataavailable?.({ data: new Blob(["audio"]) });
    }
    stop() {
      this.state = "inactive";
      this.onstop?.();
    }
  }

  g.MediaRecorder = FakeRecorder;
  g.AudioContext = class {
    createAnalyser() {
      return { fftSize: 1024, getByteTimeDomainData: (t: Uint8Array) => t.fill(180) };
    }
    createMediaStreamSource() {
      return { connect: () => {} };
    }
    async decodeAudioData() {
      const samples = new Float32Array(1600).fill(amplitude);
      return {
        numberOfChannels: 1,
        length: samples.length,
        sampleRate: 16_000,
        getChannelData: () => samples,
      };
    }
    async close() {}
  };
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: {
      enumerateDevices: async () => devices,
      getUserMedia: async () => ({ getTracks: () => [{ label: "Desk mic", stop: () => {} }] }),
    },
  });

  return {
    fail: () => current?.onerror?.(),
    restore: () => {
      Object.assign(g, saved);
      if (savedDevices) Object.defineProperty(navigator, "mediaDevices", savedDevices);
      else Reflect.deleteProperty(navigator, "mediaDevices");
    },
  };
}
