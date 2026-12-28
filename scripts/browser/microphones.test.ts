import { afterEach, describe, expect, it } from "bun:test";
import { listMicrophones, microphoneChoices, openMicrophone } from "../../extension/microphones.js";

const saved = Object.getOwnPropertyDescriptor(navigator, "mediaDevices");

function stubMediaDevices(fake: object) {
  Object.defineProperty(navigator, "mediaDevices", { value: fake, configurable: true });
}

afterEach(() => {
  if (saved) Object.defineProperty(navigator, "mediaDevices", saved);
  else Reflect.deleteProperty(navigator, "mediaDevices");
});

describe("listMicrophones", () => {
  it("leaves out other devices, Chrome's repeats and hidden ids", async () => {
    const device = (kind: string, deviceId: string) => ({ kind, deviceId, label: deviceId });
    stubMediaDevices({
      enumerateDevices: async () => [
        device("audioinput", "default"),
        device("audioinput", "communications"),
        device("audioinput", ""),
        device("audioinput", "usb"),
        device("audiooutput", "speaker"),
      ],
    });
    expect(await listMicrophones()).toEqual([{ id: "usb", label: "usb" }]);
  });
});

describe("microphoneChoices", () => {
  const usb = { id: "usb", label: "USB Headset" };

  it("offers Chrome's default first, and names a microphone that has no label", () => {
    expect(microphoneChoices([usb, { id: "b", label: "" }], "usb")).toEqual([
      { id: "", label: "Chrome's default microphone" },
      usb,
      { id: "b", label: "Microphone" },
    ]);
  });

  it("keeps a pick that isn't connected, and says so", () => {
    const gone = microphoneChoices([usb], "gone").find(({ id }) => id === "gone");
    expect(gone?.label).toContain("not connected");
  });

  it("offers nothing until Chrome lists a microphone", () => {
    expect(microphoneChoices([], "usb")).toEqual([]);
  });
});

describe("openMicrophone", () => {
  /** Refuses a request that names a device with `errorName`, and records what was asked. */
  function refuseNamed(errorName: string) {
    const asked: unknown[] = [];
    stubMediaDevices({
      getUserMedia: async ({ audio }: { audio: { deviceId?: { exact: string } } }) => {
        asked.push(audio.deviceId?.exact);
        if (audio.deviceId) throw Object.assign(new Error("refused"), { name: errorName });
        return "default stream";
      },
    });
    return asked;
  }

  it("records from the picked microphone when it is connected", async () => {
    const asked: unknown[] = [];
    stubMediaDevices({
      getUserMedia: async ({ audio }: { audio: { deviceId?: { exact: string } } }) => {
        asked.push(audio.deviceId?.exact);
        return `stream of ${audio.deviceId?.exact}`;
      },
    });
    expect(await openMicrophone("usb")).toBe("stream of usb" as unknown as MediaStream);
    expect(asked).toEqual(["usb"]);
  });

  it("falls back to Chrome's default when the picked one isn't connected", async () => {
    const asked = refuseNamed("OverconstrainedError");
    expect(await openMicrophone("usb")).toBe("default stream" as unknown as MediaStream);
    expect(asked).toEqual(["usb", undefined]);
  });

  it("doesn't hide any other failure", async () => {
    const asked = refuseNamed("NotAllowedError");
    await expect(openMicrophone("usb")).rejects.toThrow("refused");
    expect(asked).toEqual(["usb"]);
  });
});
