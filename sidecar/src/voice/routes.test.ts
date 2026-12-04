import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";

function app(secrets: Partial<Config["secrets"]> = {}): ReturnType<typeof createApp> {
  return createApp({
    port: 0,
    token: "test-token",
    tokenGenerated: false,
    attentionToken: "test-attention-token",
    mcpToken: "test-mcp-token",
    allowedOrigins: null,
    // No database: the voice routes fall back to the built-in providers, which
    // is all these tests need and keeps them off Postgres.
    databaseUrl: undefined,
    workspacesRoot: "/tmp/yarvis-test-workspaces",
    secrets,
    customProviderSecrets: {},
    mcpSecrets: {},
    embeddingsSecrets: { headers: {} },
    telegram: { allowedChatIds: [], otpWindowMinutes: 120 },
  });
}

const auth = { Authorization: "Bearer test-token" };

// The speech config now lives in ~/.yarvis/settings.json — isolate every test
// from the developer's real one.
let settingsDir: string;
let originalSettingsPath: string | undefined;

beforeEach(async () => {
  settingsDir = await mkdtemp(join(tmpdir(), "yarvis-voice-routes-"));
  originalSettingsPath = process.env.YARVIS_SETTINGS_PATH;
  process.env.YARVIS_SETTINGS_PATH = join(settingsDir, "settings.json");
});

afterEach(async () => {
  if (originalSettingsPath === undefined) delete process.env.YARVIS_SETTINGS_PATH;
  else process.env.YARVIS_SETTINGS_PATH = originalSettingsPath;
  await rm(settingsDir, { recursive: true, force: true });
});

function audioRequest(
  query: string,
  body: string | Uint8Array,
  contentType = "audio/webm",
): Request {
  return new Request(`http://localhost/api/voice/transcribe?${query}`, {
    method: "POST",
    headers: { ...auth, "Content-Type": contentType },
    body,
  });
}

describe("GET /api/voice/providers", () => {
  it("requires the bearer token", async () => {
    const res = await app().request("/api/voice/providers");
    expect(res.status).toBe(401);
  });

  it("lists the built-in speech providers", async () => {
    const res = await app({ huggingFaceApiKey: "hf_x" }).request("/api/voice/providers", {
      headers: auth,
    });
    expect(res.status).toBe(200);
    const providers = (await res.json()) as { id: string; available: boolean }[];
    expect(providers.map((p) => p.id)).toContain("huggingface");
    expect(providers.find((p) => p.id === "huggingface")?.available).toBe(true);
  });
});

describe("GET/PATCH /api/voice/config", () => {
  it("requires the bearer token", async () => {
    expect((await app().request("/api/voice/config")).status).toBe(401);
    expect(
      (
        await app().request("/api/voice/config", {
          method: "PATCH",
          headers: { "Content-Type": "application/json" },
          body: "{}",
        })
      ).status,
    ).toBe(401);
  });

  it("saves and reads a field back", async () => {
    const res = await app().request("/api/voice/config", {
      method: "PATCH",
      headers: { ...auth, "Content-Type": "application/json" },
      body: JSON.stringify({ sttProvider: "huggingface" }),
    });
    expect(res.status).toBe(200);

    const read = await app().request("/api/voice/config", { headers: auth });
    expect(await read.json()).toMatchObject({ sttProvider: "huggingface" });
  });

  it("rejects a malformed language", async () => {
    const res = await app().request("/api/voice/config", {
      method: "PATCH",
      headers: { ...auth, "Content-Type": "application/json" },
      body: JSON.stringify({ sttLanguage: "english" }),
    });
    expect(res.status).toBe(400);
  });

  it("rejects a reference clip that is not an audio data URI", async () => {
    const res = await app().request("/api/voice/config", {
      method: "PATCH",
      headers: { ...auth, "Content-Type": "application/json" },
      body: JSON.stringify({ ttsRefAudio: "https://example.com/clip.wav" }),
    });
    expect(res.status).toBe(400);
  });

  it("refuses extras that would rewrite the model or the text", async () => {
    const res = await app().request("/api/voice/config", {
      method: "PATCH",
      headers: { ...auth, "Content-Type": "application/json" },
      body: JSON.stringify({ ttsExtras: { model: "other" } }),
    });
    expect(res.status).toBe(400);
  });
});

describe("POST /api/voice/transcribe", () => {
  it("rejects a missing provider or model", async () => {
    const res = await app().request(audioRequest("provider=huggingface", new Uint8Array([1])));
    expect(res.status).toBe(400);
  });

  it("rejects a content type that is not audio", async () => {
    const res = await app({ huggingFaceApiKey: "hf_x" }).request(
      audioRequest("provider=huggingface&model=openai/whisper-large-v3", "{}", "application/json"),
    );
    expect(res.status).toBe(415);
  });

  it("rejects an empty recording before calling a provider", async () => {
    const res = await app({ huggingFaceApiKey: "hf_x" }).request(
      audioRequest("provider=huggingface&model=openai/whisper-large-v3", new Uint8Array()),
    );
    expect(res.status).toBe(400);
    expect(await res.json()).toEqual({ error: "empty audio" });
  });

  it("explains an unconfigured provider rather than failing at the provider", async () => {
    const res = await app().request(
      audioRequest("provider=huggingface&model=openai/whisper-large-v3", new Uint8Array([1, 2])),
    );
    expect(res.status).toBe(400);
    expect(await res.text()).toContain("Hugging Face API key not configured");
  });

  it("rejects a malformed language hint", async () => {
    const res = await app({ huggingFaceApiKey: "hf_x" }).request(
      audioRequest(
        "provider=huggingface&model=openai/whisper-large-v3&language=english",
        new Uint8Array([1]),
      ),
    );
    expect(res.status).toBe(400);
  });
});

describe("POST /api/voice/speak", () => {
  const speak = (body: unknown) =>
    app({ huggingFaceApiKey: "hf_x" }).request("/api/voice/speak", {
      method: "POST",
      headers: { ...auth, "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });

  /**
   * Same request with no key configured, so a body that passes validation stops
   * at provider resolution instead of reaching out to the real Hugging Face.
   * "Rejected at the door" and "accepted and then unconfigured" are different
   * messages, which is what lets these assert acceptance without a network call.
   */
  const speakUnconfigured = (body: unknown) =>
    app().request("/api/voice/speak", {
      method: "POST",
      headers: { ...auth, "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });

  it("rejects an empty body", async () => {
    expect((await speak({})).status).toBe(400);
  });

  it("rejects text past the per-call limit", async () => {
    const res = await speak({
      provider: "huggingface",
      model: "hexgrad/Kokoro-82M",
      text: "a".repeat(5000),
    });
    expect(res.status).toBe(400);
  });

  it("explains an unconfigured provider", async () => {
    const res = await app().request("/api/voice/speak", {
      method: "POST",
      headers: { ...auth, "Content-Type": "application/json" },
      body: JSON.stringify({ provider: "huggingface", model: "hexgrad/Kokoro-82M", text: "hi" }),
    });
    expect(res.status).toBe(400);
    expect(await res.text()).toContain("Hugging Face API key not configured");
  });

  const speakBody = (extra: Record<string, unknown>) => ({
    provider: "huggingface",
    model: "some-model",
    text: "hi",
    ...extra,
  });

  it("rejects a reference clip that is not an audio data URI", async () => {
    // A bare URL here would make the sidecar fetch on the model's behalf.
    expect((await speak(speakBody({ refAudio: "https://example.com/clip.wav" }))).status).toBe(400);
    expect((await speak(speakBody({ refAudio: "data:text/html;base64,AAAA" }))).status).toBe(400);
  });

  it("accepts a well-formed reference clip", async () => {
    // Reaches provider resolution rather than failing validation.
    const res = await speakUnconfigured(speakBody({ refAudio: "data:audio/wav;base64,AAAA" }));
    expect(res.status).toBe(400);
    expect(await res.text()).toContain("Hugging Face API key not configured");
  });

  it("refuses extras that would rewrite the model or the text", async () => {
    expect((await speak(speakBody({ extras: { model: "other" } }))).status).toBe(400);
    expect((await speak(speakBody({ extras: { input: "other" } }))).status).toBe(400);
  });

  it("refuses extras that would set the reference clip", async () => {
    const extras = { ref_audio: "/Users/someone/clip.wav" };
    expect((await speak(speakBody({ extras }))).status).toBe(400);
  });

  it("refuses more than 32 extras fields", async () => {
    const extras = Object.fromEntries(Array.from({ length: 33 }, (_, i) => [`field${i}`, i]));
    expect((await speak(speakBody({ extras }))).status).toBe(400);
  });

  it("refuses a nested extras value", async () => {
    expect((await speak(speakBody({ extras: { opts: { nested: true } } }))).status).toBe(400);
  });

  it("accepts scalar extras", async () => {
    const res = await speakUnconfigured(
      speakBody({ extras: { response_format: "wav", temperature: 0.5, stream: false } }),
    );
    expect(res.status).toBe(400);
    expect(await res.text()).toContain("Hugging Face API key not configured");
  });
});

describe("the turn detector routes", () => {
  it("require the bearer token", async () => {
    expect((await app().request("/api/voice/turn-detector")).status).toBe(401);
    expect((await app().request("/api/voice/turn-detector/start", { method: "POST" })).status).toBe(
      401,
    );
    const status = await app().request("/api/voice/turn-detector", { headers: auth });
    expect(((await status.json()) as { state: string }).state).toBe("stopped");
  });

  it("start the detector and report its status", async () => {
    const { EventEmitter } = await import("node:events");
    const { createVoiceRoutes } = await import("./routes.ts");
    const { TurnDetector } = await import("./turnDetector.ts");
    const stdout = new EventEmitter();
    let spawns = 0;
    const turnDetector = new TurnDetector({
      spawn: () => {
        spawns++;
        return Object.assign(new EventEmitter(), {
          pid: 1,
          stdout,
          stderr: new EventEmitter(),
        }) as never;
      },
      writeScript: () => "/tmp/turn_server.py",
      newToken: () => "token",
      kill: () => {},
      startTimeoutMs: 60_000,
    });
    const routes = createVoiceRoutes({} as Config, { turnDetector });

    const started = await routes.request("/turn-detector/start", { method: "POST" });
    expect(((await started.json()) as { state: string }).state).toBe("starting");
    expect(spawns).toBe(1);

    stdout.emit("data", "YARVIS_TURN_READY 5123\n");
    const status = await routes.request("/turn-detector");
    const body = (await status.json()) as Record<string, unknown>;
    expect(body.state).toBe("running");
    // The address carries the detector's token, so only the server's route has it.
    expect(body).not.toHaveProperty("url");
    const upstream = await routes.request("/turn-detector/upstream");
    expect(await upstream.json()).toEqual({ url: "ws://127.0.0.1:5123/?token=token" });
  });
});
