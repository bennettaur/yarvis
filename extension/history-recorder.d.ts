import type { Page } from "./history.js";

export interface Visit {
  id: string;
  url: string;
  title: string;
  startedAt: number;
  lastSeen: number;
}
export interface RecorderState {
  current: (Visit & { tabId: number }) | null;
  waiting: Visit[];
}
export interface Recorder {
  observe(): Promise<void>;
  onReply(reply: { id: string; ok: boolean }): Promise<void>;
}
export const STATE_KEY: string;
export const MIN_VISIT_MS: number;
export const MAX_GAP_MS: number;
export const MAX_WAITING: number;
export function advance(
  state: RecorderState,
  page: Page | null,
  now: number,
  newId: () => string,
): RecorderState;
export function createRecorder(options: {
  post: (message: unknown) => boolean;
  now?: () => number;
  newId?: () => string;
}): Recorder;
export function watch(recorder: Recorder): void;
