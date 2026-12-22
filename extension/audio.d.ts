export const SPEECH_SAMPLE_RATE: number;
export function toPcmBase64(samples: Float32Array): string;
export interface AudioSender {
  push(samples: Float32Array): void;
  drain(): Promise<void>;
}
export function createAudioSender(
  post: (pcm: string) => Promise<unknown>,
  onLost: () => void,
): AudioSender;
