import type { ToolActivity } from "./chat";

const LABELS = {
  injection: "Possible prompt injection",
  malicious: "Possibly malicious page",
} as const;

/** The server writes the verdict first, so it survives the cut a stored result gets. */
const VERDICT = /^\{"check":"(injection|malicious)"/;

/**
 * What the decision model flagged on a page this call read, or null. An MCP
 * server's tool may share the name, so only the built-in one counts.
 */
export function pageFlag(call: ToolActivity): string | null {
  if (call.name !== "read_web_page" || call.server || call.status !== "ok") return null;
  const verdict = call.result?.match(VERDICT)?.[1] as keyof typeof LABELS | undefined;
  return verdict ? LABELS[verdict] : null;
}
