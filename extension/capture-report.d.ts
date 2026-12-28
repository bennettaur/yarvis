export interface CaptureStats {
  samples: number;
  tabPeak: number;
  microphoneLabel: string | null;
  microphonePeak: number;
  speechStarts: number;
  textTurns: number;
}
export function loudness(samples: Float32Array): number;
export function createCaptureStats(): CaptureStats;
export function explainNoText(stats: CaptureStats): string | null;
