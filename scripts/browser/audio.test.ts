import { describe, expect, it } from "bun:test";
import { createAudioSender, SPEECH_SAMPLE_RATE, toPcmBase64 } from "../../extension/audio.js";

function decode(pcm: string): number[] {
  const bytes = Uint8Array.from(atob(pcm), (c) => c.charCodeAt(0));
  return [...new Int16Array(bytes.buffer)];
}

describe("toPcmBase64", () => {
  it("writes 16-bit samples and clamps what is past full scale", () => {
    expect(decode(toPcmBase64(Float32Array.of(0, 1, -1, 1.7, -3)))).toEqual([
      0, 32767, -32768, 32767, -32768,
    ]);
  });

  it("encodes more samples than one call can take as arguments", () => {
    expect(decode(toPcmBase64(new Float32Array(200_000)))).toHaveLength(200_000);
  });
});

describe("createAudioSender", () => {
  const quarter = SPEECH_SAMPLE_RATE / 4;
  const neverLost = () => {
    throw new Error("audio was dropped");
  };
  /** Samples whose values count up from `from`, so order is visible. */
  const ramp = (from: number, length: number) =>
    Float32Array.from({ length }, (_, i) => (from + i) / 0x7fff);

  it("waits for a quarter second before posting, and drains the rest", async () => {
    const posts: number[][] = [];
    const sender = createAudioSender(async (pcm) => posts.push(decode(pcm)), neverLost);
    sender.push(ramp(0, 100));
    expect(posts).toHaveLength(0);
    await sender.drain();
    expect(posts).toHaveLength(1);
    expect(posts[0]).toHaveLength(100);
  });

  it("keeps one post in flight and sends what came in meanwhile, in order", async () => {
    const posts: number[][] = [];
    const releases: (() => void)[] = [];
    const sender = createAudioSender((pcm) => {
      posts.push(decode(pcm));
      return new Promise<void>((resolve) => releases.push(resolve));
    }, neverLost);
    sender.push(ramp(0, quarter));
    sender.push(ramp(quarter, quarter));
    sender.push(ramp(quarter * 2, 10));
    expect(posts).toHaveLength(1);

    const drained = sender.drain();
    releases[0]?.();
    while (posts.length < 2) await Promise.resolve();
    releases[1]?.();
    await drained;
    expect(posts.flat()).toHaveLength(quarter * 2 + 10);
    expect(posts.flat().every((value, i) => Math.abs(value - i) <= 1)).toBe(true);
  });

  it("splits a backlog so no post is over the server's limit", async () => {
    const sizes: number[] = [];
    const sender = createAudioSender(async (pcm) => sizes.push(pcm.length), neverLost);
    sender.push(new Float32Array(SPEECH_SAMPLE_RATE * 25));
    await sender.drain();
    expect(sizes).toHaveLength(3);
    expect(Math.max(...sizes)).toBeLessThan(1024 * 1024);
  });

  it("drops what is waiting, and says so, when the server stops keeping up", () => {
    let lost = 0;
    const sender = createAudioSender(
      () => new Promise(() => {}),
      () => lost++,
    );
    for (let second = 0; second < 90; second++) sender.push(new Float32Array(SPEECH_SAMPLE_RATE));
    expect(lost).toBe(1);
  });

  it("drops the backlog and says so when a post fails", async () => {
    let posts = 0;
    let lost = 0;
    const sender = createAudioSender(
      async () => {
        posts++;
        throw new Error("gone");
      },
      () => lost++,
    );
    sender.push(new Float32Array(quarter));
    await sender.drain();
    expect(posts).toBe(1);
    expect(lost).toBe(1);
  });
});
