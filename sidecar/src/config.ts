/**
 * Sidecar configuration, sourced entirely from environment variables.
 *
 * In production the Rust core generates the auth token, picks a free loopback
 * port, and injects secrets + DATABASE_URL when it spawns this process. When the
 * sidecar is run standalone (tests, local development), sensible fallbacks apply
 * and a generated token is logged so it can be used by a client.
 */

import { homedir } from "node:os";
import { join } from "node:path";

const TOKEN_BYTES = 32;

function randomToken(): string {
  const bytes = new Uint8Array(TOKEN_BYTES);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export interface ProviderSecrets {
  anthropicApiKey?: string;
  geminiApiKey?: string;
  cerebrasApiKey?: string;
  // Hugging Face Inference token, used by the voice loop for speech-to-text and
  // text-to-speech. Unrelated to the chat providers above.
  huggingFaceApiKey?: string;
  githubToken?: string;
  // Azure DevOps personal access token + organization base URL (e.g.
  // https://dev.azure.com/your-org) for the PR dashboard. The org URL is
  // configuration rather than a secret, but rides the same Keychain blob to
  // keep the injection path uniform with the other provider credentials.
  azureDevopsToken?: string;
  azureDevopsOrgUrl?: string;
  // JIRA Cloud credentials for the Issues integration. `jiraBaseUrl` is the
  // Atlassian site (e.g. https://your-org.atlassian.net) and, like the Azure
  // org URL, is configuration rather than a secret but rides the same Keychain
  // blob. JIRA Cloud REST auth is HTTP Basic with `email:apiToken`, so both the
  // account email and the API token are needed alongside the base URL.
  jiraBaseUrl?: string;
  jiraEmail?: string;
  jiraApiToken?: string;
  // Google Cloud OAuth app credentials for the calendar integration. Created by
  // the user in Google Cloud Console (Desktop app client) and injected by the
  // Rust core from the Keychain, like the other secrets.
  googleClientId?: string;
  googleClientSecret?: string;
  // Ed25519 key (PKCS8) the merge reviewer signs its approvals with, so a
  // repo's verification gate can tell them from a comment anyone with the
  // GitHub token could post.
  verifyAgentSigningKey?: string;
  // AWS Bedrock relies on the standard AWS credential chain (env vars / SSO),
  // so no explicit key is read here.
}

/**
 * Secret bundle for a single user-configured provider. The structural fields
 * (name, baseURL, apiKind, models, headerNames) live in Postgres; this is
 * just the matching credentials, pulled from the macOS Keychain and injected
 * by the Rust core via the YARVIS_CUSTOM_PROVIDER_SECRETS env var.
 */
export interface CustomProviderSecrets {
  apiKey?: string;
  headers: Record<string, string>;
}

/**
 * Everything the MCP authorization flow needs to survive a restart: the client
 * this Yarvis instance registered with the authorization server, which
 * authorization server that was, and the tokens it issued.
 *
 * `redirectUri` is stored alongside the registration because the sidecar's
 * loopback port is chosen fresh each app launch. A registration is only usable
 * while its redirect URI still matches the port we are listening on, so the
 * mismatch is what triggers re-registration.
 */
export interface McpOAuthCredentials {
  clientId?: string;
  clientSecret?: string;
  redirectUri?: string;
  /**
   * Scopes the registration was made with. Like `redirectUri`, a registration is
   * only usable while this still matches what we would ask for now — a token
   * issued for narrower scopes than the server needs is refused per request
   * rather than at authorization time, so the mismatch has to be caught here.
   */
  scope?: string;
  authorizationServerUrl?: string;
  tokenEndpoint?: string;
  /** The raw OAuth token response, as the MCP client library models it. */
  tokens?: Record<string, unknown>;
}

/**
 * Secret bundle for a single configured MCP server. Like a custom provider, the
 * structural fields (name, transport, url/command, header names) live in
 * Postgres; this is just the matching credentials, pulled from the macOS
 * Keychain and injected by the Rust core via the YARVIS_MCP_SECRETS env var,
 * keyed by the server's database id.
 *
 * `headers` are auth header values for HTTP transports; `env` are sensitive
 * environment variables for stdio (subprocess) transports; `oauth` is the
 * OAuth state for HTTP transports that authorize instead of carrying a
 * hand-entered token. Unlike the other two, `oauth` is written back at runtime
 * (see `mcp/oauth.ts`) because tokens refresh on their own schedule.
 */
export interface McpServerSecrets {
  headers: Record<string, string>;
  env: Record<string, string>;
  oauth?: McpOAuthCredentials;
}

/**
 * Telegram remote-control settings. The bot lets the user chat with Yarvis (and
 * issue control commands) from Telegram. Absent a bot token the bot stays off.
 * Access is locked to `allowedChatIds`; an empty list means "not yet paired" —
 * the bot then answers only identity commands so the user can learn their id.
 */
export interface TelegramConfig {
  botToken?: string;
  allowedChatIds: number[];
  /**
   * Optional second factor. When `otpSecret` is set, an allowlisted chat must
   * submit a TOTP code (`/unlock`) to open a window of `otpWindowMinutes` before
   * the bot will act on its messages. Absent a secret, OTP is off.
   */
  otpSecret?: string;
  otpWindowMinutes: number;
}

/**
 * What this process is, as opposed to what it serves. Several Yarvis instances
 * can run side by side (see `src-tauri/src/instance.rs`), and these two values
 * decide how this one behaves at startup — nothing that handles a request reads
 * them, which is why they are separate from [`Config`].
 */
export interface InstanceConfig {
  /** Name of the instance this sidecar belongs to. */
  name: string;
  /**
   * Whether this process owns the recurring background work — the Telegram bot,
   * the workspace poller, resuming interrupted kick-offs, and the stale-guide
   * sweep. Two instances sharing a database must not all run these: the bot's
   * long poll rejects a second consumer of the same token, and a kick-off
   * resumed twice launches two agent sessions in one workspace.
   */
  backgroundWorkers: boolean;
}

export interface Config {
  /** Loopback port to bind. The Rust core supplies this; defaults for standalone use. */
  port: number;
  /** Bearer token required on every non-health request. */
  token: string;
  /** Whether the token was generated here (standalone) vs supplied by the host. */
  tokenGenerated: boolean;
  /**
   * A scoped token authorizing only the attention-ingest endpoint. Injected into
   * Yarvis-launched Claude Code session shells (via the Rust core), so a session's
   * hooks can POST an attention item without holding the full-access bearer above.
   */
  attentionToken: string;
  /**
   * A scoped token authorizing only the MCP server endpoint. Injected into
   * Yarvis-launched Claude Code session shells (via the Rust core) and shown in
   * Settings for outside clients, so a tool can call the Yarvis memory tools
   * without holding the full-access bearer above.
   */
  mcpToken: string;
  /** Allowed values for the Origin header, or null to skip the check (dev). */
  allowedOrigins: string[] | null;
  /**
   * The https origin yarvis-server is reached on from other machines, when it
   * has one. OAuth redirects go there, and the server forwards them here.
   */
  publicOrigin?: string;
  /** Postgres connection string. May be undefined until the user configures it. */
  databaseUrl: string | undefined;
  /** Base directory holding managed repo clones + per-workspace worktrees. */
  workspacesRoot: string;
  secrets: ProviderSecrets;
  /** Keyed by custom provider id from the database. */
  customProviderSecrets: Record<string, CustomProviderSecrets>;
  /** Keyed by MCP server id from the database. */
  mcpSecrets: Record<string, McpServerSecrets>;
  /**
   * Credentials for the active embeddings provider. Same shape as a custom
   * provider's secrets (the embeddings proxy may need an API key and/or custom
   * headers; a local Ollama server needs neither). Injected via the
   * YARVIS_EMBEDDINGS_SECRETS env var.
   */
  embeddingsSecrets: CustomProviderSecrets;
  telegram: TelegramConfig;
  /**
   * Local stand-ins for GitHub, Google and JIRA, which the demo recordings
   * point the clients at. Absent means the real services. See `parseEndpoints`.
   */
  endpoints?: ServiceEndpoints;
}

export interface ServiceEndpoints {
  /** GitHub REST base in place of `https://api.github.com`. */
  githubApi?: string;
  /** GitHub GraphQL endpoint in place of `https://api.github.com/graphql`. */
  githubGraphql?: string;
  /** Google Calendar API base in place of `https://www.googleapis.com/calendar/v3`. */
  googleCalendar?: string;
  /** Google OAuth token endpoint in place of `https://oauth2.googleapis.com/token`. */
  googleToken?: string;
  /**
   * Where JIRA REST requests go in place of the `JIRA_BASE_URL` site. Links
   * into JIRA still use the site, so they point where a real one would.
   */
  jiraApi?: string;
}

const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]"]);

/**
 * Reads one endpoint override. A service's credentials go wherever this
 * points, so it must be a plain base URL on this machine: loopback only, with
 * no username, password, query or fragment to smuggle into the requests
 * built from it. Anything else is ignored with a warning, which leaves the
 * real service in use.
 */
export function parseEndpointOverride(name: string, raw: string | undefined): string | undefined {
  const value = raw?.trim();
  if (!value) return undefined;
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    console.warn(`[config] ignoring ${name}: not a URL`);
    return undefined;
  }
  const isLoopback = ["http:", "https:"].includes(url.protocol) && LOOPBACK_HOSTS.has(url.hostname);
  if (!isLoopback) {
    console.warn(`[config] ignoring ${name}: must point at localhost`);
    return undefined;
  }
  if (url.username || url.password || url.search || url.hash) {
    console.warn(`[config] ignoring ${name}: must be a base URL with no credentials or query`);
    return undefined;
  }
  // Rebuilt from the parsed URL, so what's used is exactly what was checked.
  return `${url.origin}${url.pathname.replace(/\/+$/, "")}`;
}

/**
 * GitHub and Google overrides come in pairs, and a pair is used whole or not
 * at all: with only one half set, the other would keep sending the same
 * credentials to the real service. JIRA has a single endpoint. The Rust core
 * strips these variables before it starts the sidecar, so only a sidecar
 * started by hand (the demo) ever sees them.
 */
export function parseEndpoints(env: NodeJS.ProcessEnv): ServiceEndpoints {
  const pair = (service: string, names: [string, string]): [string, string] | undefined => {
    const [a, b] = names.map((n) => parseEndpointOverride(n, env[n]));
    if (!a && !b) return undefined;
    if (!a || !b) {
      console.warn(`[config] ignoring the ${service} overrides: set both ${names.join(" and ")}`);
      return undefined;
    }
    console.log(`[config] ${service} requests go to ${new URL(a).host}`);
    return [a, b];
  };
  const github = pair("GitHub", ["YARVIS_GITHUB_API_URL", "YARVIS_GITHUB_GRAPHQL_URL"]);
  const google = pair("Google", ["YARVIS_GOOGLE_CALENDAR_API_URL", "YARVIS_GOOGLE_TOKEN_URL"]);
  const jira = parseEndpointOverride("YARVIS_JIRA_API_URL", env.YARVIS_JIRA_API_URL);
  if (jira) console.log(`[config] JIRA requests go to ${new URL(jira).host}`);
  return {
    githubApi: github?.[0],
    githubGraphql: github?.[1],
    googleCalendar: google?.[0],
    googleToken: google?.[1],
    jiraApi: jira,
  };
}

/** Parses one `{ apiKey?, headers }` secret bundle from untrusted JSON. */
function parseSecretEntry(entry: unknown): CustomProviderSecrets {
  if (!entry || typeof entry !== "object") return { headers: {} };
  const obj = entry as Record<string, unknown>;
  const headers: Record<string, string> =
    obj.headers && typeof obj.headers === "object"
      ? Object.fromEntries(
          Object.entries(obj.headers as Record<string, unknown>).filter(
            (kv): kv is [string, string] => typeof kv[1] === "string",
          ),
        )
      : {};
  return {
    apiKey: typeof obj.apiKey === "string" ? obj.apiKey : undefined,
    headers,
  };
}

function parseCustomProviderSecrets(
  raw: string | undefined,
): Record<string, CustomProviderSecrets> {
  if (!raw) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (e) {
    // Log only the error name — a JSON.parse message can echo a fragment of the
    // offending input, which here is secret material.
    console.warn(
      "[config] YARVIS_CUSTOM_PROVIDER_SECRETS is not valid JSON:",
      e instanceof Error ? e.name : "parse error",
    );
    return {};
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
  const out: Record<string, CustomProviderSecrets> = {};
  for (const [id, entry] of Object.entries(parsed as Record<string, unknown>)) {
    if (!entry || typeof entry !== "object") continue;
    out[id] = parseSecretEntry(entry);
  }
  return out;
}

/** Parses a single `{ headers, env, oauth? }` MCP secret bundle from untrusted JSON. */
function parseMcpSecretEntry(entry: unknown): McpServerSecrets {
  const empty: McpServerSecrets = { headers: {}, env: {} };
  if (!entry || typeof entry !== "object") return empty;
  const obj = entry as Record<string, unknown>;
  const stringMap = (value: unknown): Record<string, string> =>
    value && typeof value === "object"
      ? Object.fromEntries(
          Object.entries(value as Record<string, unknown>).filter(
            (kv): kv is [string, string] => typeof kv[1] === "string",
          ),
        )
      : {};
  const parsed: McpServerSecrets = { headers: stringMap(obj.headers), env: stringMap(obj.env) };
  const oauth = parseMcpOAuth(obj.oauth);
  if (oauth) parsed.oauth = oauth;
  return parsed;
}

/**
 * Parses the OAuth subtree. Every field is optional because the flow fills them
 * in stages — registration first, tokens only once the user has consented — so a
 * half-populated entry is normal rather than corrupt.
 */
function parseMcpOAuth(value: unknown): McpOAuthCredentials | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const obj = value as Record<string, unknown>;
  const str = (v: unknown): string | undefined => (typeof v === "string" ? v : undefined);
  const out: McpOAuthCredentials = {
    clientId: str(obj.clientId),
    clientSecret: str(obj.clientSecret),
    redirectUri: str(obj.redirectUri),
    scope: str(obj.scope),
    authorizationServerUrl: str(obj.authorizationServerUrl),
    tokenEndpoint: str(obj.tokenEndpoint),
  };
  if (obj.tokens && typeof obj.tokens === "object" && !Array.isArray(obj.tokens)) {
    out.tokens = obj.tokens as Record<string, unknown>;
  }
  return out;
}

function parseMcpSecrets(raw: string | undefined): Record<string, McpServerSecrets> {
  if (!raw) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (e) {
    // Log only the error name — a JSON.parse message can echo a fragment of the
    // offending input, which here is secret material.
    console.warn(
      "[config] YARVIS_MCP_SECRETS is not valid JSON:",
      e instanceof Error ? e.name : "parse error",
    );
    return {};
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
  const out: Record<string, McpServerSecrets> = {};
  for (const [id, entry] of Object.entries(parsed as Record<string, unknown>)) {
    if (!entry || typeof entry !== "object") continue;
    out[id] = parseMcpSecretEntry(entry);
  }
  return out;
}

/** Parses the single `{ apiKey?, headers }` bundle for the embeddings provider. */
function parseEmbeddingsSecrets(raw: string | undefined): CustomProviderSecrets {
  if (!raw) return { headers: {} };
  try {
    return parseSecretEntry(JSON.parse(raw));
  } catch (e) {
    // Log only the error name; the parse message can echo secret material.
    console.warn(
      "[config] YARVIS_EMBEDDINGS_SECRETS is not valid JSON:",
      e instanceof Error ? e.name : "parse error",
    );
    return { headers: {} };
  }
}

/**
 * Parses the comma-separated Telegram chat-id allowlist. Non-numeric or
 * non-integer entries are dropped rather than throwing, so a malformed entry
 * can't take the whole list — and thus the bot's access control — down with it.
 *
 * Ids are parsed as JS numbers, exact only up to 2^53. The bot serves private
 * chats, whose ids (the user's id) sit comfortably within that range; very large
 * supergroup/channel ids are not supported (and the bot ignores non-private
 * chats anyway).
 */
export function parseAllowedChatIds(raw: string | undefined): number[] {
  if (!raw) return [];
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean)
    .map((s) => Number(s))
    .filter((n) => Number.isInteger(n));
}

/** Default OTP re-auth window when none is configured (2 hours). */
const DEFAULT_OTP_WINDOW_MINUTES = 120;

/**
 * Parses the OTP window in minutes, clamped to a sane range. A malformed or
 * out-of-range value falls back to the default rather than disabling the gate or
 * leaving it open forever.
 */
export function parseOtpWindowMinutes(raw: string | undefined): number {
  const n = raw ? Number(raw) : Number.NaN;
  if (!Number.isFinite(n) || n < 1) return DEFAULT_OTP_WINDOW_MINUTES;
  // Cap at a week so a fat-fingered value can't effectively disable re-auth.
  return Math.min(Math.floor(n), 7 * 24 * 60);
}

/** Instance name used when none is supplied; matches `instance::PRIMARY`. */
const PRIMARY_INSTANCE = "main";

export function parseInstanceName(raw: string | undefined): string {
  const name = raw?.trim();
  return name ? name : PRIMARY_INSTANCE;
}

/**
 * Parses the background-worker switch, using the same `1`/`true`/`0`/`false`
 * vocabulary as the Rust core's `parse_flag`.
 *
 * An absent switch falls back to the instance name rather than to "on". The core
 * always sets both variables, so this only decides a standalone run
 * (`sidecar:dev`, tests) — which, unnamed, is the primary and keeps running the
 * workers as it always has. Falling back to the name matters when the switch
 * goes missing some other way: defaulting to "on" would put a second poller and
 * a second Telegram long-poll on the primary's data, which is the exact
 * duplication this switch exists to prevent, and it would do it silently.
 */
export function parseBackgroundWorkers(raw: string | undefined, instanceName: string): boolean {
  const value = raw?.trim().toLowerCase();
  if (value === "1" || value === "true") return true;
  if (value) return false;
  return instanceName === PRIMARY_INSTANCE;
}

function parseOrigins(raw: string | undefined): string[] | null {
  if (!raw) return null;
  const origins = raw
    .split(",")
    .map((o) => o.trim())
    .filter(Boolean);
  return origins.length > 0 ? origins : null;
}

/** An https origin with no path, or undefined for anything else. */
export function parsePublicOrigin(raw: string | undefined): string | undefined {
  if (!raw) return undefined;
  try {
    const url = new URL(raw);
    return url.protocol === "https:" ? url.origin : undefined;
  } catch {
    return undefined;
  }
}

export function loadConfig(): Config {
  const env = process.env;

  const suppliedToken = env.YARVIS_SIDECAR_TOKEN;
  const token = suppliedToken ?? randomToken();

  return {
    port: env.YARVIS_SIDECAR_PORT ? Number(env.YARVIS_SIDECAR_PORT) : 8765,
    token,
    tokenGenerated: suppliedToken === undefined,
    attentionToken: env.YARVIS_ATTENTION_TOKEN ?? randomToken(),
    mcpToken: env.YARVIS_MCP_TOKEN ?? randomToken(),
    allowedOrigins: parseOrigins(env.YARVIS_ALLOWED_ORIGINS),
    publicOrigin: parsePublicOrigin(env.YARVIS_PUBLIC_ORIGIN),
    databaseUrl: env.DATABASE_URL,
    workspacesRoot: env.YARVIS_WORKSPACES_ROOT ?? join(homedir(), "dev", "yarvis-workspaces"),
    secrets: {
      anthropicApiKey: env.ANTHROPIC_API_KEY,
      geminiApiKey: env.GEMINI_API_KEY,
      cerebrasApiKey: env.CEREBRAS_API_KEY,
      huggingFaceApiKey: env.HUGGINGFACE_API_KEY,
      githubToken: env.GITHUB_TOKEN,
      azureDevopsToken: env.AZURE_DEVOPS_TOKEN,
      azureDevopsOrgUrl: env.AZURE_DEVOPS_ORG_URL,
      jiraBaseUrl: env.JIRA_BASE_URL,
      jiraEmail: env.JIRA_EMAIL,
      jiraApiToken: env.JIRA_API_TOKEN,
      googleClientId: env.GOOGLE_CLIENT_ID,
      googleClientSecret: env.GOOGLE_CLIENT_SECRET,
      verifyAgentSigningKey: env.VERIFY_AGENT_SIGNING_KEY,
    },
    customProviderSecrets: parseCustomProviderSecrets(env.YARVIS_CUSTOM_PROVIDER_SECRETS),
    mcpSecrets: parseMcpSecrets(env.YARVIS_MCP_SECRETS),
    embeddingsSecrets: parseEmbeddingsSecrets(env.YARVIS_EMBEDDINGS_SECRETS),
    telegram: {
      botToken: env.TELEGRAM_BOT_TOKEN || undefined,
      allowedChatIds: parseAllowedChatIds(env.TELEGRAM_ALLOWED_CHAT_IDS),
      otpSecret: env.TELEGRAM_OTP_SECRET || undefined,
      otpWindowMinutes: parseOtpWindowMinutes(env.TELEGRAM_OTP_WINDOW_MINUTES),
    },
    endpoints: parseEndpoints(env),
  };
}

export function loadInstanceConfig(): InstanceConfig {
  const name = parseInstanceName(process.env.YARVIS_INSTANCE);
  return {
    name,
    backgroundWorkers: parseBackgroundWorkers(process.env.YARVIS_BACKGROUND_WORKERS, name),
  };
}
