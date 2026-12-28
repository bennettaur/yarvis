export interface CaptureStats {
  samples: number;
  tabPeak: number;
  microphone: string | null;
  microphonePeak: number;
  speechStarts: number;
  turns: number;
}
export function loudness(samples: Float32Array): number;
export function createCaptureStats(): CaptureStats;
export function explainNoText(stats: CaptureStats): string | null;
