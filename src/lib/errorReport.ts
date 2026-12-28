// A named import, so the bundle carries the version and not the whole manifest.
import { version } from "../../package.json";
import { type DisplayError, formatError } from "./errors";
import { formatEntry, getLogs } from "./logs";
import { inTauri } from "./server";

// "Report this error": a failure written up as a GitHub issue on Yarvis's own
// repo, with the view it happened on, the error and its detail, the app
// version, the OS and the server's recent log. The issue is public, so every
// piece passes through `redactSecrets`, and the user reads and edits the
// result before anything is filed. `ErrorReport.swift` in the Mac app is a
// twin of this file: keep the rules and caps in step.

/** Where reports go; the server's create route accepts it unconfigured (`YARVIS_REPO`). */
export const ERROR_REPORT_REPO = { owner: "bennettaur", repo: "yarvis" } as const;

/** How many of the server's newest log lines a report carries. */
const REPORT_LOG_LINES = 40;
/** Caps that keep a report well under GitHub's 65,536-character body limit. */
const MESSAGE_CHARS = 4000;
const DETAIL_CHARS = 8000;
const LOG_LINE_CHARS = 500;
const TITLE_CHARS = 100;

const REDACTED = "[redacted]";

/**
 * Each pattern and what replaces it, applied in order. Private keys and URL
 * passwords go first, so the generic `key=value` rule can't half-match them.
 *
 * A pattern that can start at every character of a long run, then scan the
 * rest of it, takes minutes on a 100,000-character error with no spaces.
 *
 * An engine can also give up partway through a very long run, and then the rest
 * of the text keeps its secrets. A repeated group does that here. The Mac's
 * engine does it on `X{8,}` too, so a minimum length is written `X{8}X*`.
 */
const REDACTIONS: [RegExp, string][] = [
  // With no END line, everything after BEGIN may be the key.
  [
    /-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)/g,
    "[redacted private key]",
  ],
  // An END line still here has no BEGIN, so everything before it may be the key.
  [/^[\s\S]*-----END [A-Z ]*PRIVATE KEY-----/g, "[redacted private key]"],
  // A password in a URL: scheme://user:password@host. It matches from the `://`,
  // since a scheme could start at any letter.
  [/(:\/\/)[^\s/:@]+:[^\s/@]+@/g, `$1${REDACTED}@`],
  [/\b(Bearer|Basic|token)\s+[A-Za-z0-9._~+/=-]{8}[A-Za-z0-9._~+/=-]*/gi, `$1 ${REDACTED}`],
  // Tokens recognizable by their prefix: GitHub, OpenAI/Anthropic-style keys,
  // Slack, AWS access key ids, Google API keys, GitLab.
  [
    /\b(?:gh[pousr]_[A-Za-z0-9]{20}[A-Za-z0-9]*|github_pat_[A-Za-z0-9_]{20}[A-Za-z0-9_]*|sk-[A-Za-z0-9_-]{16}[A-Za-z0-9_-]*|xox[abposr]-[A-Za-z0-9-]{10}[A-Za-z0-9-]*|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|glpat-[A-Za-z0-9_-]{20}[A-Za-z0-9_-]*)/g,
    REDACTED,
  ],
  // A JSON web token: three base64url segments, the first a JSON header. It
  // starts at the front of a run and first checks that two more segments follow.
  [
    /(?<![A-Za-z0-9_-])(?=[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*\.[A-Za-z0-9_-]{8})([A-Za-z0-9_-]*?)\beyJ[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*\.[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*\.[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*/g,
    `$1${REDACTED}`,
  ],
  // A cookie header carries a session: drop the rest of the line.
  [/\b((?:set-)?cookie\s*:\s*)[^\n]+/gi, `$1${REDACTED}`],
  // A credential in a query string, such as an Azure SAS `sig`.
  [
    /([?&](?:sig|signature|key|api[_-]?key|access[_-]?token|token|code|session|auth)=)[^&\s#"']+/gi,
    `$1${REDACTED}`,
  ],
  // A value named like a secret, as `name=value`, `name: value` or JSON.
  // The end of a longer name (`OPENAI_API_KEY`, `x-api-key`) counts too, so it
  // can start after anything but a letter or digit.
  [
    /(?<![A-Za-z0-9])((?:api[_-]?key|apikey|access[_-]?token|refresh[_-]?token|id[_-]?token|token|secret|secret[_-]?access[_-]?key|client[_-]?secret|password|passwd|pwd|otp|totp)["']?\s*[:=]\s*["']?)[^\s"'&,;}]+/gi,
    `$1${REDACTED}`,
  ],
  // An email address, but not a git remote's `git@host`. It starts only at the
  // front of a run of address characters, and repeats because an address can
  // follow another in the same run. The letter check keeps the git exception off
  // `andré.git@host`, whose run starts after the `é`.
  [
    /(?<![A-Za-z0-9._%+-])(?!(?<![\p{L}\p{M}\p{N}_])[.%+-]*git@)(?:[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2}[A-Za-z]*\b)+/gu,
    "[email]",
  ],
  // The user's name in a home directory path.
  [/(\/Users\/|\/home\/|[A-Z]:\\Users\\)[^/\\\s]+/g, "$1[user]"],
];

/**
 * Removes what a public issue mustn't carry: tokens, keys, passwords, email
 * addresses and the user's name in home directory paths. It works by pattern,
 * so it can miss a secret with no recognizable shape — which is why the report
 * is shown for review before it is filed.
 */
export function redactSecrets(text: string): string {
  return REDACTIONS.reduce(
    (out, [pattern, replacement]) => out.replace(pattern, replacement),
    text,
  );
}

export interface ErrorReportInput {
  /** Where in the app the error was shown, as the nav names it. */
  view: string;
  error: DisplayError;
  appVersion: string;
  os: string;
  /** Formatted server log lines, oldest first. */
  logLines: string[];
  /** Why the log is missing, when it couldn't be read. */
  logError?: string;
}

function clip(text: string, max: number): string {
  return text.length > max ? `${text.slice(0, max)}…` : text;
}

/** A code block whose fence no backtick run inside `text` can close early. */
function fenced(text: string): string {
  const longest = Math.max(0, ...(text.match(/`+/g) ?? []).map((run) => run.length));
  const fence = "`".repeat(Math.max(3, longest + 1));
  return `${fence}\n${text}\n${fence}`;
}

/**
 * Redacted, then clipped: clipping first could cut a token below the length
 * its pattern needs and leave its start in a public issue.
 */
const safe = (text: string, max: number) => clip(redactSecrets(text), max);

const KEY_START = "-----BEGIN PRIVATE KEY-----";

const keyMarkers = (text: string) =>
  text.match(/-----(?:BEGIN|END) [A-Z ]*PRIVATE KEY-----/g) ?? [];

/** Whether a private key starts in `text` and hasn't ended by the end of it. */
function endsInsideKey(text: string): boolean {
  const markers = keyMarkers(text);
  return markers[markers.length - 1]?.startsWith("-----BEGIN") ?? false;
}

/**
 * Consecutive pieces of the report, each redacted and clipped to its own cap. A
 * private key can run over several log lines, and only the first says BEGIN, so
 * a piece that starts inside a key is redacted as if it said so too.
 */
function safeParts(parts: { text: string; max: number }[]): string[] {
  let insideKey = false;
  return parts.map(({ text, max }) => {
    const whole = insideKey ? KEY_START + text : text;
    insideKey = endsInsideKey(whole);
    return safe(whole, max);
  });
}

/**
 * The log lines, with a BEGIN put back when they open inside a private key. The
 * report holds only the newest lines, so a key's BEGIN can be older than them.
 */
function withKeyStart(logLines: string[]): string[] {
  const opensInsideKey = keyMarkers(logLines.join("\n"))[0]?.startsWith("-----END");
  return opensInsideKey ? [KEY_START + logLines[0], ...logLines.slice(1)] : logLines;
}

/** The issue's title and Markdown body, redacted. */
export function buildErrorReport(input: ErrorReportInput): { title: string; body: string } {
  // Redacted whole, since only a later line may show that the first is in a key.
  const firstLine = redactSecrets(input.error.message).split("\n")[0].trim() || "Unknown error";
  const title = safe(`Error report: ${firstLine}`, TITLE_CHARS);

  const [message, detail, ...log] = safeParts([
    { text: input.error.message, max: MESSAGE_CHARS },
    { text: input.error.detail ?? "", max: DETAIL_CHARS },
    ...withKeyStart(input.logLines).map((text) => ({ text, max: LOG_LINE_CHARS })),
  ]);

  const sections = [
    "## What happened",
    "",
    "_Describe what you were doing when the error appeared._",
    "",
    "## Error",
    "",
    `- **View:** ${input.view}`,
    `- **App version:** ${input.appVersion}`,
    `- **OS:** ${input.os}`,
    "",
    "### Message",
    "",
    fenced(message),
  ];
  if (input.error.detail) {
    sections.push("", "### Details", "", fenced(detail));
  }
  sections.push("", "### Recent server log", "");
  if (input.logError) {
    sections.push(`_Couldn't read the server log: ${input.logError}_`);
  } else if (input.logLines.length === 0) {
    sections.push("_The server logged nothing at info level or above._");
  } else {
    sections.push(fenced(log.join("\n")));
  }
  sections.push("", "_Filed from Yarvis's Report this error._");

  return { title, body: redactSecrets(sections.join("\n")) };
}

/**
 * The part of the user agent that names the platform, such as
 * "Macintosh; Intel Mac OS X 10_15_7". The whole string when it has none.
 */
export function describeOs(userAgent: string): string {
  return userAgent.match(/\(([^)]+)\)/)?.[1] ?? (userAgent || "unknown");
}

/** Collects the version, OS and recent log for a report on `error`. */
export async function gatherErrorReport(
  view: string,
  error: DisplayError,
): Promise<{ title: string; body: string }> {
  let logLines: string[] = [];
  let logError: string | undefined;
  try {
    const page = await getLogs({ minLevel: "info", limit: REPORT_LOG_LINES });
    logLines = page.entries.map(formatEntry);
  } catch (e) {
    logError = formatError(e).message;
  }
  return buildErrorReport({
    view,
    error,
    appVersion: `${version} (${inTauri() ? "desktop app" : "browser"})`,
    os: describeOs(navigator.userAgent),
    logLines,
    logError,
  });
}
