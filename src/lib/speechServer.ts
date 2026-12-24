import { ensureOk, sidecarFetch } from "./api";

/** The local speech server, which the Yarvis server runs, under `/api/voice/server`. */

const JSON_HEADERS = { "Content-Type": "application/json" };

export type SpeechServerState =
  | "stopped"
  | "starting"
  | "running"
  | "external"
  | "occupied"
  | "failed";

export interface SpeechServerStatus {
  state: SpeechServerState;
  /** The Yarvis instance that started an `external` server, or null when Yarvis didn't. */
  owner: string | null;
  port: number;
  baseUrl: string;
  log: string[];
  error: string | null;
  /** Start with Yarvis and restart after a crash. */
  autoStart: boolean;
  /** Why a server set to start automatically isn't running. */
  notice: string | null;
}

export interface LocalModelStatus {
  id: string;
  kind: "stt" | "tts";
  cloning: boolean;
  note: string;
  state: "absent" | "downloading" | "downloaded" | "failed";
  error: string | null;
}

export async function getSpeechServer(): Promise<SpeechServerStatus> {
  const res = await sidecarFetch("/api/voice/server");
  await ensureOk(res, "speech server");
  return res.json();
}

export async function setSpeechServerPort(port: number): Promise<SpeechServerStatus> {
  const res = await sidecarFetch("/api/voice/server", {
    method: "PATCH",
    headers: JSON_HEADERS,
    body: JSON.stringify({ port }),
  });
  await ensureOk(res, "speech server port");
  return res.json();
}

export async function setSpeechServerAutoStart(autoStart: boolean): Promise<SpeechServerStatus> {
  const res = await sidecarFetch("/api/voice/server", {
    method: "PATCH",
    headers: JSON_HEADERS,
    body: JSON.stringify({ autoStart }),
  });
  await ensureOk(res, "speech server auto start");
  return res.json();
}

export async function startSpeechServer(): Promise<SpeechServerStatus> {
  const res = await sidecarFetch("/api/voice/server/start", { method: "POST" });
  await ensureOk(res, "start speech server");
  return res.json();
}

export async function stopSpeechServer(): Promise<SpeechServerStatus> {
  const res = await sidecarFetch("/api/voice/server/stop", { method: "POST" });
  await ensureOk(res, "stop speech server");
  return res.json();
}

export async function listLocalModels(): Promise<LocalModelStatus[]> {
  const res = await sidecarFetch("/api/voice/server/models");
  await ensureOk(res, "local speech models");
  return res.json();
}

export async function downloadLocalModel(model: string): Promise<void> {
  const res = await sidecarFetch("/api/voice/server/models/download", {
    method: "POST",
    headers: JSON_HEADERS,
    body: JSON.stringify({ model }),
  });
  await ensureOk(res, "download model");
}

/** Registers the local server as a speech provider and returns its id. */
export async function registerSpeechServerProvider(): Promise<string> {
  const res = await sidecarFetch("/api/voice/server/provider", { method: "POST" });
  await ensureOk(res, "register speech provider");
  const body = (await res.json()) as { providerId: string };
  return body.providerId;
}
