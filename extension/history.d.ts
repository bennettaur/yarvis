export interface HistoryConfig {
  enabled: boolean;
  paused: boolean;
  /** The user's own list, or null while they use the default one. */
  excluded: string | null;
}
export interface Rule {
  host: string;
  path: string[];
}
export interface Page {
  tabId: number;
  url: string;
  title: string;
}
export const HISTORY_KEY: string;
export const DEFAULT_EXCLUDED: string;
export function loadHistoryConfig(): Promise<HistoryConfig>;
export function changeHistoryConfig(change: Partial<HistoryConfig>): Promise<HistoryConfig>;
export function isRecording(config: HistoryConfig): boolean;
export function parseExcluded(text: string): { rules: Rule[]; invalid: string[] };
export function isExcluded(url: string, rules: Rule[]): boolean;
export function cleanAddress(raw: string): string | null;
export function cleanTitle(title: string | undefined, address: string): string;
export function recordable(
  tab: { id?: number; url?: string; title?: string; incognito?: boolean } | undefined,
  rules: Rule[],
): Page | null;
