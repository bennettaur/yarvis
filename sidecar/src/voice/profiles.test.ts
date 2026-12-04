import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { existsSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";
import {
  clipPath,
  createVoiceProfile,
  getVoiceProfile,
  MAX_VOICE_PROFILES,
  refAudioFor,
  wavSampleRate,
} from "./profiles.ts";
import { createVoiceRoutes } from "./routes.ts";

/**
 * Saved voices and the Voice Studio against a fake OpenAI-audio server, so the
 * clip handling is checked on what actually reaches the wire.
 */

const config: Config = {
  port: 0,
  token: "test-token",
  tokenGenerated: false,
  attentionToken: "test-attention-token",
  mcpToken: "test-mcp-token",
  allowedOrigins: null,
  databaseUrl: undefined,
  workspacesRoot: "/tmp/yarvis-test-workspaces",
  secrets: {},
  customProviderSecrets: {},
  mcpSecrets: {},
  embeddingsSecrets: { headers: {} },
  telegram: { allowedChatIds: [], otpWindowMinutes: 120 },
};
const app = createApp(config);
const auth = { Authorization: "Bearer test-token" };
const jsonAuth = { ...auth, "Content-Type": "application/json" };

/** A canonical 44-byte PCM WAV header followed by a little silence. */
function wav(sampleRate: number): Uint8Array {
  const bytes = new Uint8Array(44 + 32);
  const view = new DataView(bytes.buffer);
  const ascii = (offset: number, text: string) => {
    for (let i = 0; i < text.length; i++) bytes[offset + i] = text.charCodeAt(i);
  };
  ascii(0, "RIFF");
  view.setUint32(4, bytes.length - 8, true);
  ascii(8, "WAVE");
  ascii(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  ascii(36, "data");
  view.setUint32(40, 32, true);
  return bytes;
}

interface SeenSpeech {
  model: string;
  input: string;
  voice: string;
  ref_audio?: string;
}

function startSpeechServer() {
  const seen: SeenSpeech[] = [];
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(req) {
      if (new URL(req.url).pathname !== "/v1/audio/speech") {
        return new Response("not found", { status: 404 });
      }
      const body = (await req.json()) as SeenSpeech;
      seen.push(body);
      if (body.model === "broken/model") return new Response("nope", { status: 500 });
      return new Response(wav(24_000), { headers: { "Content-Type": "audio/wav" } });
    },
  });
  return { server, seen, baseUrl: `http://127.0.0.1:${server.port}/v1` };
}

async function registerProvider(baseUrl: string): Promise<string> {
  const res = await app.request("/api/custom-providers", {
    method: "POST",
    headers: jsonAuth,
    body: JSON.stringify({
      name: "local speech",
      baseUrl,
      apiKind: "openai",
      models: [],
      headerNames: [],
    }),
  });
  const { id } = (await res.json()) as { id: string };
  return `custom:${id}`;
}

async function createVoice(body: Record<string, unknown>): Promise<{ id: string }> {
  const res = await app.request("/api/voice/voices", {
    method: "POST",
    headers: jsonAuth,
    body: JSON.stringify(body),
  });
  expect(res.status).toBe(201);
  return (await res.json()) as { id: string };
}

function putClip(id: string, bytes: Uint8Array, contentType = "audio/wav") {
  return app.request(`/api/voice/voices/${id}/clip`, {
    method: "PUT",
    headers: { ...auth, "Content-Type": contentType },
    body: bytes,
  });
}

let dir: string;
let originalSettings: string | undefined;
let originalDownloads: string | undefined;

beforeEach(async () => {
  dir = await mkdtemp(join(tmpdir(), "yarvis-voice-profiles-"));
  originalSettings = process.env.YARVIS_SETTINGS_PATH;
  originalDownloads = process.env.YARVIS_DOWNLOADS_DIR;
  process.env.YARVIS_SETTINGS_PATH = join(dir, "settings.json");
  process.env.YARVIS_DOWNLOADS_DIR = join(dir, "Downloads");
});

afterEach(async () => {
  if (originalSettings === undefined) delete process.env.YARVIS_SETTINGS_PATH;
  else process.env.YARVIS_SETTINGS_PATH = originalSettings;
  if (originalDownloads === undefined) delete process.env.YARVIS_DOWNLOADS_DIR;
  else process.env.YARVIS_DOWNLOADS_DIR = originalDownloads;
  await rm(dir, { recursive: true, force: true });
});

describe("wavSampleRate", () => {
  it("reads the rate from a canonical header", () => {
    expect(wavSampleRate(wav(16_000))).toBe(16_000);
  });

  it("refuses bytes that are not a WAV file", () => {
    expect(() => wavSampleRate(new Uint8Array(64))).toThrow("must be a WAV file");
  });

  it("refuses a RIFF file of another kind, and a header cut short", () => {
    const avi = wav(16_000);
    avi.set(
      [..."AVI "].map((c) => c.charCodeAt(0)),
      8,
    );
    expect(() => wavSampleRate(avi)).toThrow("must be a WAV file");
    expect(() => wavSampleRate(wav(16_000).subarray(0, 30))).toThrow("must be a WAV file");
  });
});

describe("clipPath", () => {
  const id = "0b5f3c8e-1d2a-4c3b-9e8f-7a6b5c4d3e2f";

  it("maps a voice id to a file in the voices folder", () => {
    expect(clipPath(id)).toBe(join(dir, "voices", `${id}.wav`));
  });

  it("refuses anything but a bare id, so a request can't name another path", () => {
    expect(() => clipPath(`../${id}`)).toThrow("invalid voice id");
    expect(() => clipPath(`${id}/../../settings`)).toThrow("invalid voice id");
    expect(() => clipPath(`x${id}`)).toThrow("invalid voice id");
  });
});

describe("saved voices", () => {
  it("sends a path-mode clip as its location on disk", async () => {
    const { server, seen, baseUrl } = startSpeechServer();
    try {
      const provider = await registerProvider(baseUrl);
      const { id } = await createVoice({
        name: "Me",
        provider,
        model: "mlx-community/MOSS-TTS-Nano-100M",
      });
      expect((await putClip(id, wav(16_000))).status).toBe(200);

      const res = await app.request(`/api/voice/voices/${id}/speak`, {
        method: "POST",
        headers: jsonAuth,
        body: JSON.stringify({ text: "hello" }),
      });
      expect(res.status).toBe(200);
      expect(seen[0]?.ref_audio).toBe(clipPath(id));
    } finally {
      server.stop(true);
    }
  });

  it("sends an inline-mode clip as a data URI", async () => {
    const { server, seen, baseUrl } = startSpeechServer();
    try {
      const provider = await registerProvider(baseUrl);
      const { id } = await createVoice({
        name: "Me",
        provider,
        model: "OpenMOSS-Team/MOSS-TTS-Nano",
        refAudioMode: "inline",
      });
      await putClip(id, wav(16_000));
      await app.request(`/api/voice/voices/${id}/speak`, {
        method: "POST",
        headers: jsonAuth,
        body: JSON.stringify({ text: "hello" }),
      });
      expect(seen[0]?.ref_audio?.startsWith("data:audio/wav;base64,")).toBe(true);
    } finally {
      server.stop(true);
    }
  });

  it("sends no reference audio for a voice without a clip", async () => {
    const { server, seen, baseUrl } = startSpeechServer();
    try {
      const provider = await registerProvider(baseUrl);
      const { id } = await createVoice({
        name: "Plain",
        provider,
        model: "good/model",
        voice: "Kore",
      });
      const blank = await createVoice({ name: "Blank", provider, model: "good/model" });
      const res = await app.request(`/api/voice/voices/${id}/speak`, {
        method: "POST",
        headers: jsonAuth,
        body: JSON.stringify({ text: "hello" }),
      });
      expect(res.status).toBe(200);
      expect(seen[0]?.ref_audio).toBeUndefined();
      expect(seen[0]?.voice).toBe("Kore");

      // A blank voice id is left to the client's default, never sent as "".
      await app.request(`/api/voice/voices/${blank.id}/speak`, {
        method: "POST",
        headers: jsonAuth,
        body: JSON.stringify({ text: "hello" }),
      });
      expect(seen[1]?.voice).not.toBe("");
    } finally {
      server.stop(true);
    }
  });

  it("sends a path-mode clip to a remote provider as audio, never as a path", async () => {
    const provider = await registerProvider("https://speech.example.com/v1");
    const { id } = await createVoice({ name: "Me", provider, model: "x" });
    expect((await putClip(id, wav(16_000))).status).toBe(200);
    const profile = await getVoiceProfile(id);
    const refAudio = profile ? await refAudioFor(profile) : undefined;
    expect(refAudio?.startsWith("data:audio/wav;base64,")).toBe(true);
    expect(refAudio).not.toContain(dir);
  });

  it("answers 404 for a well-formed id no voice has", async () => {
    const unknown = "0b5f3c8e-1d2a-4c3b-9e8f-7a6b5c4d3e2f";
    const patch = await app.request(`/api/voice/voices/${unknown}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ name: "x" }),
    });
    expect(patch.status).toBe(404);
    const del = await app.request(`/api/voice/voices/${unknown}`, {
      method: "DELETE",
      headers: auth,
    });
    expect(del.status).toBe(404);
    const speak = await app.request(`/api/voice/voices/${unknown}/speak`, {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ text: "hello" }),
    });
    expect(speak.status).toBe(404);
  });

  it("refuses a 44.1 kHz clip, which cloning models ramble on", async () => {
    const { id } = await createVoice({ name: "Me", provider: "gemini", model: "x" });
    const res = await putClip(id, wav(44_100));
    expect(res.status).toBe(400);
    expect(((await res.json()) as { error: string }).error).toContain("44100 Hz");
  });

  it("serves the stored clip back for playback", async () => {
    const { id } = await createVoice({ name: "Me", provider: "gemini", model: "x" });
    const clip = (id: string) => app.request(`/api/voice/voices/${id}/clip`, { headers: auth });
    expect((await clip(id)).status).toBe(404);

    const bytes = wav(16_000);
    expect((await putClip(id, bytes)).status).toBe(200);
    const res = await clip(id);
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toBe("audio/wav");
    expect(Buffer.from(await res.arrayBuffer()).equals(Buffer.from(bytes))).toBe(true);

    await rm(clipPath(id));
    expect((await clip(id)).status).toBe(404);

    expect((await putClip(id, bytes)).status).toBe(200);
    await app.request(`/api/voice/voices/${id}/clip`, { method: "DELETE", headers: auth });
    expect((await clip(id)).status).toBe(404);
    expect((await clip(crypto.randomUUID())).status).toBe(404);
  });

  it("refuses a clip that isn't sent as WAV", async () => {
    const { id } = await createVoice({ name: "Me", provider: "gemini", model: "x" });
    expect((await putClip(id, wav(16_000), "audio/webm")).status).toBe(415);
  });

  it("removes the clip and clears the active voice when the voice is deleted", async () => {
    const { id } = await createVoice({ name: "Me", provider: "gemini", model: "x" });
    expect((await putClip(id, wav(16_000))).status).toBe(200);
    expect(existsSync(clipPath(id))).toBe(true);
    await app.request("/api/voice/config", {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ activeVoiceId: id }),
    });

    const res = await app.request(`/api/voice/voices/${id}`, { method: "DELETE", headers: auth });
    expect(res.status).toBe(204);
    expect(existsSync(clipPath(id))).toBe(false);
    const voiceConfig = (await (
      await app.request("/api/voice/config", { headers: auth })
    ).json()) as {
      activeVoiceId: string;
    };
    expect(voiceConfig.activeVoiceId).toBe("");
  });
});

describe("voice edits", () => {
  it("keeps the fields a rename didn't send", async () => {
    const { id } = await createVoice({
      name: "Me",
      provider: "gemini",
      model: "x",
      voice: "Kore",
      refAudioMode: "inline",
    });
    const res = await app.request(`/api/voice/voices/${id}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ name: "Renamed" }),
    });
    expect(await res.json()).toMatchObject({
      name: "Renamed",
      voice: "Kore",
      refAudioMode: "inline",
    });
  });

  it("refuses a voice past the saved-voice cap", async () => {
    for (let i = 0; i < MAX_VOICE_PROFILES; i++) {
      await createVoiceProfile({
        name: `Voice ${i}`,
        provider: "gemini",
        model: "x",
        voice: "",
        refAudioMode: "path",
        extras: {},
      });
    }
    const res = await app.request("/api/voice/voices", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "One more", provider: "gemini", model: "x" }),
    });
    expect(res.status).toBe(400);
    expect(((await res.json()) as { error: string }).error).toContain("at most 100");
  });

  it("treats an inherited key as an unknown voice rather than storing it", async () => {
    await createVoice({ name: "A", provider: "gemini", model: "x" });
    await createVoice({ name: "B", provider: "gemini", model: "x" });
    const res = await app.request("/api/voice/voices/constructor", {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ name: "x" }),
    });
    expect(res.status).toBe(404);
    const list = await app.request("/api/voice/voices", { headers: auth });
    expect(list.status).toBe(200);
    expect((await list.json()) as unknown[]).toHaveLength(2);
  });

  it("refuses a clip larger than the cap", async () => {
    const { id } = await createVoice({ name: "Me", provider: "gemini", model: "x" });
    const res = await putClip(id, new Uint8Array(3 * 1024 * 1024 + 1));
    expect(res.status).toBe(413);
  });
});

describe("voice listing and config", () => {
  it("lists saved voices oldest first", async () => {
    const first = await createVoice({ name: "Zed", provider: "gemini", model: "x" });
    await Bun.sleep(5);
    const second = await createVoice({ name: "Abe", provider: "gemini", model: "x" });
    const res = await app.request("/api/voice/voices", { headers: auth });
    const rows = (await res.json()) as { id: string; hasClip: boolean; extras: unknown }[];
    expect(rows.map((r) => r.id)).toEqual([first.id, second.id]);
    expect(rows[0]).toMatchObject({ hasClip: false, extras: {}, voice: "", refAudioMode: "path" });
  });

  it("answers a PATCH of the config with the whole merged config", async () => {
    const res = await app.request("/api/voice/config", {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ ttsVoice: "Kore" }),
    });
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({ ttsVoice: "Kore", speakReplies: true, sttModel: "" });
  });
});

describe("voice studio takes", () => {
  it("lists the last batch and serves each take's audio", async () => {
    const { server, baseUrl } = startSpeechServer();
    try {
      const provider = await registerProvider(baseUrl);
      const voice = await createVoice({ name: "Narrator", provider, model: "good/model" });
      await app.request("/api/voice/studio/generate", {
        method: "POST",
        headers: jsonAuth,
        body: JSON.stringify({ text: "Hello", voiceIds: [voice.id] }),
      });
      const takes = (await (
        await app.request("/api/voice/studio/takes", { headers: auth })
      ).json()) as { file: string; contentType: string; savedPath: null }[];
      expect(takes).toHaveLength(1);
      expect(takes[0]?.file).toMatch(/^take-\d{13}-narrator-[0-9a-f]{8}\.wav$/);
      expect(takes[0]?.savedPath).toBeNull();

      const res = await app.request(`/api/voice/studio/takes/${takes[0]?.file}`, {
        headers: auth,
      });
      expect(res.status).toBe(200);
      expect(res.headers.get("content-type")).toBe("audio/wav");
      expect(Buffer.from(await res.arrayBuffer()).equals(Buffer.from(wav(24_000)))).toBe(true);
    } finally {
      server.stop(true);
    }
  });

  it("lists no takes before anything is generated", async () => {
    const res = await app.request("/api/voice/studio/takes", { headers: auth });
    expect(await res.json()).toEqual([]);
  });
});

describe("voice studio", () => {
  it("speaks the text in each voice, reports a failing one, and clears the last batch", async () => {
    const { server, baseUrl } = startSpeechServer();
    try {
      const provider = await registerProvider(baseUrl);
      const good = await createVoice({ name: "Narrator", provider, model: "good/model" });
      const bad = await createVoice({ name: "Broken", provider, model: "broken/model" });

      const generate = async () => {
        const res = await app.request("/api/voice/studio/generate", {
          method: "POST",
          headers: jsonAuth,
          body: JSON.stringify({ text: "Hello there", voiceIds: [good.id, bad.id] }),
        });
        expect(res.status).toBe(200);
        return (await res.json()) as {
          takes: { file: string; voiceName: string }[];
          failures: { voiceName: string }[];
        };
      };

      const first = await generate();
      expect(first.takes.map((t) => t.voiceName)).toEqual(["Narrator"]);
      expect(first.failures.map((f) => f.voiceName)).toEqual(["Broken"]);
      const firstFile = first.takes[0]?.file ?? "";

      const saved = await app.request(`/api/voice/studio/takes/${firstFile}/save`, {
        method: "POST",
        headers: auth,
      });
      const { savedPath } = (await saved.json()) as { savedPath: string };
      expect(savedPath).toBe(join(dir, "Downloads", "Yarvis Voice", firstFile));

      await generate();
      const stale = await app.request(`/api/voice/studio/takes/${firstFile}`, { headers: auth });
      expect(stale.status).toBe(404);
      expect(existsSync(savedPath)).toBe(true);
    } finally {
      server.stop(true);
    }
  });

  it("refuses a take name outside the studio's own pattern", async () => {
    const res = await app.request("/api/voice/studio/takes/..%2Fsettings.json", { headers: auth });
    expect(res.status).toBe(404);
  });

  it("speaks the translation, and keeps the last batch when translating fails", async () => {
    const { server, seen, baseUrl } = startSpeechServer();
    let failTranslation = false;
    const routes = createVoiceRoutes(config, {
      studio: {
        translate: async (_config, input) => {
          if (failTranslation) throw new Error("model unavailable");
          return `[${input.language}] Bonjour`;
        },
      },
    });
    const generate = (language?: string) =>
      routes.request("/studio/generate", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ text: "Hello", voiceIds: [voice.id], language }),
      });
    let voice: { id: string };
    try {
      const provider = await registerProvider(baseUrl);
      voice = await createVoice({ name: "Narrator", provider, model: "good/model" });
      await routes.request("/config", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ translationProvider: "anthropic", translationModel: "m" }),
      });

      const res = await generate("French");
      const body = (await res.json()) as { translation: string; takes: { text: string }[] };
      expect(body.translation).toBe("[French] Bonjour");
      expect(body.takes[0]?.text).toBe("[French] Bonjour");
      expect(seen[0]?.input).toBe("[French] Bonjour");

      failTranslation = true;
      expect((await generate("French")).status).toBe(502);
      const takes = (await (await routes.request("/studio/takes")).json()) as unknown[];
      expect(takes).toHaveLength(1);
    } finally {
      server.stop(true);
    }
  });

  it("refuses a language that isn't a plain name", async () => {
    const res = await app.request("/api/voice/studio/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ text: "Hello", voiceIds: ["default"], language: "French. Then {x}" }),
    });
    expect(res.status).toBe(400);
  });

  it("reports the Settings voice as a failure when no TTS is configured", async () => {
    const res = await app.request("/api/voice/studio/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ text: "Hello", voiceIds: ["default"] }),
    });
    const body = (await res.json()) as { failures: { voiceName: string; error: string }[] };
    expect(body.failures[0]?.voiceName).toBe("Default");
    expect(body.failures[0]?.error).toContain("Settings → Voice");
  });

  it("asks for a translation model before translating", async () => {
    const res = await app.request("/api/voice/studio/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ text: "Hello", voiceIds: ["default"], language: "French" }),
    });
    expect(res.status).toBe(400);
    expect(((await res.json()) as { error: string }).error).toContain("translation model");
  });
});

describe("speech server routes", () => {
  it("refuses a privileged port", async () => {
    const res = await app.request("/api/voice/server", {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ port: 80 }),
    });
    expect(res.status).toBe(400);
  });

  it("refuses to download something that isn't a Hub model id", async () => {
    const res = await app.request("/api/voice/server/models/download", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ model: "whisper:latest" }),
    });
    expect(res.status).toBe(400);
  });
});
