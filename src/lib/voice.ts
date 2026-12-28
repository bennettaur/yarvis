import { ensureOk, sidecarFetch } from "./api";

/**
 * Speech-to-text / text-to-speech client. The chat half of the voice loop goes
 * through `lib/chat.ts` as usual — only the speech calls live here.
 */

/** Built-ins use their bare name; user-configured proxies are `custom:<id>`. */
export type VoiceProviderId = string;

/** Which half of the voice loop a provider can serve. */
export type SpeechCapability = "stt" | "tts";

export interface VoiceProviderInfo {
  id: VoiceProviderId;
  label: string;
  available: boolean;
  /** What this backend can do; Hugging Face transcribes but cannot speak. */
  capabilities: SpeechCapability[];
  /** Suggested models. Any model the backend serves may be named instead. */
  sttModels: string[];
  ttsModels: string[];
  custom?: boolean;
}

export interface TranscribeRequest {
  provider: VoiceProviderId;
  model: string;
  audio: Blob;
  /** ISO-639-1 hint, e.g. "en". */
  language?: string;
}

/** Speech in a saved voice; the server holds its provider, model and clip. */
export interface SavedVoiceSpeakRequest {
  voiceId: string;
  text: string;
}

export type SpeakRequest = SavedVoiceSpeakRequest | DirectSpeakRequest;

export interface DirectSpeakRequest {
  voiceId?: undefined;
  provider: VoiceProviderId;
  model: string;
  text: string;
  voice?: string;
  /**
   * Reference clip for a voice-cloning model, as a base64 audio data URI. Sent
   * as `ref_audio`; MOSS-TTS-Nano and similar require it on every call.
   */
  refAudio?: string;
  /** Server-specific body fields, merged into the request as-is. */
  extras?: Record<string, string | number | boolean>;
}

export async function listVoiceProviders(): Promise<VoiceProviderInfo[]> {
  const res = await sidecarFetch("/api/voice/providers");
  await ensureOk(res, "voice providers");
  return res.json();
}

export async function transcribe({
  provider,
  model,
  audio,
  language,
}: TranscribeRequest): Promise<string> {
  const params = new URLSearchParams({ provider, model });
  if (language) params.set("language", language);
  const res = await sidecarFetch(`/api/voice/transcribe?${params}`, {
    method: "POST",
    // The recorder's own MIME type; the server passes it to the provider so
    // the container is identified without re-encoding.
    headers: { "Content-Type": audio.type || "audio/webm" },
    body: audio,
  });
  await ensureOk(res, "transcribe");
  const body = (await res.json()) as { text: string };
  return body.text;
}

/** Synthesizes one chunk of speech, returning audio ready to hand to an `Audio`. */
export async function speak(request: SpeakRequest): Promise<Blob> {
  const res =
    request.voiceId !== undefined
      ? await sidecarFetch(`/api/voice/voices/${encodeURIComponent(request.voiceId)}/speak`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ text: request.text }),
        })
      : await sidecarFetch("/api/voice/speak", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            provider: request.provider,
            model: request.model,
            text: request.text,
            voice: request.voice,
            refAudio: request.refAudio,
            extras: request.extras,
          }),
        });
  await ensureOk(res, "speak");
  return res.blob();
}

export type TurnDetectorState = "stopped" | "starting" | "running" | "failed";

/** The server's turn detector for continuous mode and auto-stop (`server/crates/yarvis-server/src/features/voice/turn_detector.rs`). */
export interface TurnDetectorStatus {
  state: TurnDetectorState;
  log: string[];
  error: string | null;
}

/**
 * The server's socket for the detector. The server relays it to the detector on
 * the server's machine, so both modes work from any browser.
 */
export const TURN_DETECTOR_SOCKET = "/api/voice/turn-detector/socket";

export async function getTurnDetector(): Promise<TurnDetectorStatus> {
  const res = await sidecarFetch("/api/voice/turn-detector");
  await ensureOk(res, "turn detector");
  return res.json();
}

/** Starts the detector if it isn't running. Answers before it is ready. */
export async function startTurnDetector(): Promise<TurnDetectorStatus> {
  const res = await sidecarFetch("/api/voice/turn-detector/start", { method: "POST" });
  await ensureOk(res, "start turn detector");
  return res.json();
}
