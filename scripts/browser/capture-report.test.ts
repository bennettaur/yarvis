import { describe, expect, it } from "bun:test";
import {
  type CaptureStats,
  createCaptureStats,
  explainNoText,
  loudness,
} from "../../extension/capture-report.js";

describe("loudness", () => {
  it("is the RMS of the samples, and 0 for none", () => {
    expect(loudness(Float32Array.of(0.5, -0.5, 0.5, -0.5))).toBeCloseTo(0.5);
    expect(loudness(new Float32Array(8))).toBe(0);
    expect(loudness(new Float32Array(0))).toBe(0);
  });
});

describe("explainNoText", () => {
  const stats = (fields: Partial<CaptureStats>) => ({
    ...createCaptureStats(),
    samples: 16_000,
    microphoneLabel: "Studio Display",
    ...fields,
  });

  it("says nothing when the capture produced text", () => {
    expect(explainNoText(stats({ textTurns: 1, speechStarts: 1 }))).toBeNull();
  });

  it("tells no samples apart from silent ones", () => {
    expect(explainNoText(stats({ samples: 0 }))).toContain("didn't pass on any sound");
    expect(explainNoText(stats({}))).toContain("Only silence came in");
  });

  it("names the silent microphone, even when the tab had sound", () => {
    const note = "Your microphone (Studio Display) was silent.";
    expect(explainNoText(stats({}))).toContain(note);
    const tabOnly = explainNoText(stats({ tabPeak: 0.2 }));
    expect(tabOnly).toContain("no speech was detected");
    expect(tabOnly).toContain(note);
  });

  it("says the tab was silent when only the microphone was heard", () => {
    const micOnly = explainNoText(stats({ microphonePeak: 0.2 }));
    expect(micOnly).toContain("no speech was detected");
    expect(micOnly).toContain("The tab was silent.");
    expect(micOnly).not.toContain("Your microphone");
  });

  it("doesn't blame a microphone that was heard or left out", () => {
    expect(explainNoText(stats({ microphonePeak: 0.2, tabPeak: 0.2 }))).toBe(
      "Sound came in, but no speech was detected in it.",
    );
    const leftOut = explainNoText(stats({ microphoneLabel: null }));
    expect(leftOut).toContain("Only silence came in. The tab was silent.");
    expect(leftOut).not.toContain("microphone");
  });

  it("still names a silent microphone when something sounded like speech", () => {
    const message = explainNoText(stats({ speechStarts: 1, tabPeak: 0.2 }));
    expect(message).toContain("no words came back");
    expect(message).toContain("Your microphone (Studio Display) was silent.");
  });

  it("points at speech to text when speech was heard", () => {
    expect(explainNoText(stats({ speechStarts: 2, microphonePeak: 0.2 }))).toContain(
      "no words came back",
    );
  });
});
