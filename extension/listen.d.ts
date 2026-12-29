export interface ListenOptions {
  tabId: number;
  includeMicrophone: boolean;
  microphoneId: string;
  ask: (
    op: string,
    fields: Record<string, unknown>,
    onEvent?: (event: Record<string, unknown>) => void,
  ) => { id: string; promise: Promise<unknown> };
  cancel: (id: string) => void;
  onState: (state: "listening" | "hearing" | "finishing") => void;
  onTurn: (text: string) => void;
  onLevels: (levels: { tab: number; microphone: number | null }) => void;
  onWarning: (message: string) => void;
  onEnd: (message: string | null) => void;
}
export function listenToTab(options: ListenOptions): Promise<{ finish: () => Promise<void> }>;
