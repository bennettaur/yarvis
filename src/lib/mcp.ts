import { ensureOk, sidecarFetch } from "./api";
import { core } from "./core";
import { HEADS_DOWN_CACHE_KEYS } from "./headsDown";
import { invalidate } from "./resourceCache";

/**
 * Two sides of MCP. Most of this file is the client: the servers Yarvis connects
 * out to, plus the unified tool registry. It mirrors the custom-providers split
 * — structural data goes through the server HTTP API (Postgres-backed), while
 * credential values (HTTP auth headers, stdio env vars) are managed via Tauri
 * commands and live in the macOS Keychain. OAuth is the exception on both
 * counts: the server drives the flow and writes the resulting tokens to the
 * Keychain itself, so the frontend only starts it and opens the browser. The
 * last section is the other side: where outside clients connect to the endpoint
 * Yarvis itself serves.
 */

export type McpTransport = "http" | "stdio";
export type ToolPolicy = "always" | "search" | "disabled";
/**
 * Whether an MCP tool call pauses for the user. Mirrors the server's
 * `agentTools.approval`; only meaningful for MCP tools, since a built-in's
 * confirmation is decided by how the turn was composed, not stored.
 */
export type ToolApproval = "ask" | "auto";
export type ToolSource = "builtin" | "mcp";
/**
 * How much harm an MCP tool can do, least first. `high` is deleting, deploying,
 * merging, running commands and messaging people.
 */
export type ToolRisk = "read" | "write" | "high";

/** Structural fields for a configured MCP server (no secrets). */
export interface McpServer {
  id: string;
  name: string;
  transport: McpTransport;
  url: string | null;
  command: string | null;
  args: string[];
  headerNames: string[];
  oauth: boolean;
  oauthScope: string | null;
  enabled: boolean;
  /** The user trusts it, so its tools confirmed as `read` run without asking. */
  trusted: boolean;
  /** Changes with the address or command, which takes the trust away. */
  endpointHash: string;
  createdAt: string;
  updatedAt: string;
}

export interface McpServerInput {
  name: string;
  transport: McpTransport;
  url?: string | null;
  command?: string | null;
  args?: string[];
  headerNames?: string[];
  oauth?: boolean;
  oauthScope?: string | null;
  enabled?: boolean;
}

export type McpServerUpdate = Partial<McpServerInput>;

/** A row in the unified tool registry (built-in or MCP-sourced). */
export interface RegistryTool {
  id: string;
  source: ToolSource;
  serverId: string | null;
  name: string;
  description: string;
  inputSchema: unknown;
  policy: ToolPolicy;
  approval: ToolApproval;
  /** Heads-down mode may call it without asking. */
  headsDown: boolean;
  /** It was allowed in chat until its server changed it, and the user hasn't decided since. */
  resetChat: boolean;
  /** The same, for heads-down mode. */
  resetHeadsDown: boolean;
  /** The app's own rating of an MCP tool; null for a built-in. */
  suggestedRisk: ToolRisk | null;
  /** The rating the user gave it, which replaces the suggested one. */
  confirmedRisk: ToolRisk | null;
  /** Changes with the name, description, schema or annotations. */
  contentHash: string;
  createdAt: string;
  updatedAt: string;
}

export interface ToolSearchHit {
  id: string;
  name: string;
  source: ToolSource;
  serverId: string | null;
  description: string;
  score: number;
}

export interface RefreshResult {
  connected: boolean;
  toolCount: number;
  error?: string;
  /** The server answered 401 and needs the user to authorize at the URL below. */
  needsAuthorization?: boolean;
  authorizationUrl?: string;
}

/** How far through the OAuth flow a server is. Null when it doesn't use OAuth. */
export interface McpOAuthStatus {
  registered: boolean;
  authorized: boolean;
  scope: string | null;
}

export interface ServerStatus {
  connected: boolean;
  toolCount: number;
  oauth: McpOAuthStatus | null;
}

export type McpSecretSlot = `header:${string}` | `env:${string}`;

export interface McpSecretStatus {
  serverId: string;
  /** Header name → whether a value is stored. */
  headers: Record<string, boolean>;
  /** Env var name → whether a value is stored. */
  env: Record<string, boolean>;
}

/* ---------- Structure (server HTTP, Postgres-backed) ---------- */

export async function listMcpServers(): Promise<McpServer[]> {
  const res = await sidecarFetch("/api/mcp/servers");
  await ensureOk(res, "list mcp servers");
  return res.json();
}

export async function createMcpServer(input: McpServerInput): Promise<McpServer> {
  const res = await sidecarFetch("/api/mcp/servers", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  await ensureOk(res, "create mcp server");
  return res.json();
}

export async function updateMcpServer(id: string, patch: McpServerUpdate): Promise<McpServer> {
  const res = await sidecarFetch(`/api/mcp/servers/${id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await ensureOk(res, "update mcp server");
  return res.json();
}

export async function deleteMcpServer(id: string): Promise<void> {
  const res = await sidecarFetch(`/api/mcp/servers/${id}`, { method: "DELETE" });
  if (res.status !== 204) await ensureOk(res, "delete mcp server");
}

export async function refreshMcpServer(id: string): Promise<RefreshResult> {
  const res = await sidecarFetch(`/api/mcp/servers/${id}/refresh`, { method: "POST" });
  await ensureOk(res, "refresh mcp server");
  return res.json();
}

export async function getMcpServerStatus(id: string): Promise<ServerStatus> {
  const res = await sidecarFetch(`/api/mcp/servers/${id}/status`);
  await ensureOk(res, "mcp server status");
  return res.json();
}

/**
 * Starts the MCP authorization flow and returns the URL the user must open in a
 * browser. Safe to call again for a flow already in progress — the same URL
 * comes back, since the PKCE verifier behind it is only valid for that one.
 */
export async function authorizeMcpServer(id: string): Promise<{ authorizationUrl: string }> {
  const res = await sidecarFetch(`/api/mcp/servers/${id}/authorize`, { method: "POST" });
  await ensureOk(res, "authorize mcp server");
  return res.json();
}

/** Forgets a server's OAuth tokens and client registration. */
export async function disconnectMcpOAuth(id: string): Promise<void> {
  const res = await sidecarFetch(`/api/mcp/servers/${id}/oauth/disconnect`, { method: "POST" });
  await ensureOk(res, "disconnect mcp oauth");
}

/** Whether the user trusts a server, as it was when `server` was read. */
export async function setServerTrust(
  server: Pick<McpServer, "id" | "endpointHash">,
  trusted: boolean,
): Promise<McpServer> {
  const res = await sidecarFetch(`/api/mcp/servers/${server.id}/trust`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ trusted, endpointHash: server.endpointHash }),
  });
  await ensureOk(res, "set server trust");
  return res.json();
}

/** The rating a tool is held to: the user's, or until there is one, the suggested one. */
export const effectiveRisk = (tool: Pick<RegistryTool, "confirmedRisk" | "suggestedRisk">) =>
  tool.confirmedRisk ?? tool.suggestedRisk;

/** Every risk as the app shows it, least harm first. */
export const TOOL_RISKS: { value: ToolRisk; label: string; hint: string }[] = [
  {
    value: "read",
    label: "Read",
    hint: "It only looks things up in its own service. Once you confirm this and trust its server, it runs without asking.",
  },
  {
    value: "write",
    label: "Write",
    hint: "It changes something, fetches any web address, searches the web, or nothing says what it does. It asks unless you allow it.",
  },
  {
    value: "high",
    label: "High risk",
    hint: "It deletes, deploys, merges, runs commands or messages people. Heads-down mode always asks, even if you allowed it there.",
  },
];

/** The suggested rating when it is riskier than the one the user confirmed. */
export function riskierSuggestion(
  tool: Pick<RegistryTool, "confirmedRisk" | "suggestedRisk">,
): (typeof TOOL_RISKS)[number] | null {
  const rank = (risk: ToolRisk) => TOOL_RISKS.findIndex((r) => r.value === risk);
  const { confirmedRisk, suggestedRisk } = tool;
  if (!confirmedRisk || !suggestedRisk || rank(suggestedRisk) <= rank(confirmedRisk)) return null;
  return TOOL_RISKS[rank(suggestedRisk)] ?? null;
}

/** Whether the tool runs without asking because of its rating. */
export const runsByRating = (
  tool: Pick<RegistryTool, "confirmedRisk">,
  server: Pick<McpServer, "trusted"> | null | undefined,
) => tool.confirmedRisk === "read" && server?.trusted === true;

/** A tool with the server it belongs to, null for a built-in. */
export type ToolWithServer = RegistryTool & { server: McpServer | null };

/** Null when the tool is no longer listed. */
export async function getAgentTool(id: string): Promise<ToolWithServer | null> {
  const res = await sidecarFetch(`/api/mcp/tools/${encodeURIComponent(id)}`);
  if (res.status === 404) return null;
  await ensureOk(res, "read agent tool");
  return res.json();
}

/** Why something set from a prompt was refused. */
export const toolChangedMessage = (name: string) =>
  `Nothing was saved: ${name} or its suggested risk changed after this prompt was shown. Check it and try again. The call still waits for your answer.`;

/** A rating to save, with the tool as the user saw it. */
export type ToolRating = Pick<RegistryTool, "id" | "contentHash" | "suggestedRisk"> & {
  risk: ToolRisk;
};

/** Saves ratings as the user's own. It never answers a call waiting for approval. */
export async function setToolsRisk(ratings: ToolRating[]): Promise<ToolConsentOutcome> {
  const res = await sidecarFetch("/api/mcp/tools/risk", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      tools: ratings.map(({ id, contentHash, suggestedRisk, risk }) => ({
        id,
        contentHash,
        suggestedRisk,
        risk,
      })),
    }),
  });
  await ensureOk(res, "set tool risk");
  return res.json();
}

export async function listAgentTools(): Promise<RegistryTool[]> {
  const res = await sidecarFetch("/api/mcp/tools");
  await ensureOk(res, "list agent tools");
  return res.json();
}

/** The consent to set on MCP tools. Fields left out are unchanged. */
export interface ToolConsent {
  chat?: ToolApproval;
  headsDown?: boolean;
}

/** What came of a change to consent or ratings, as tool ids. */
export interface ToolConsentOutcome {
  updated: string[];
  /** Skipped, since the server changed them after the user saw them. */
  changed: string[];
  missing: string[];
}

/**
 * Sets consent for the MCP tools the user picked. `contentHash` is the one the
 * user was shown, so a tool redefined since is skipped rather than allowed unseen.
 */
export async function setToolsConsent(
  tools: Pick<RegistryTool, "id" | "contentHash">[],
  consent: ToolConsent,
): Promise<ToolConsentOutcome> {
  const res = await sidecarFetch("/api/mcp/tools/consent", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      tools: tools.map(({ id, contentHash }) => ({ id, contentHash })),
      ...consent,
    }),
  });
  await ensureOk(res, "set tool consent");
  if (consent.headsDown !== undefined) invalidate(HEADS_DOWN_CACHE_KEYS.allowedTools);
  return res.json();
}

/** What a settings update returns, which leaves out heads-down consent and resets. */
export type UpdatedTool = Omit<RegistryTool, "headsDown" | "resetChat" | "resetHeadsDown">;

/**
 * Updates how a tool is exposed to the model. Consent goes through
 * `setToolsConsent`, which names the definition the user saw.
 */
export async function setToolSettings(
  id: string,
  settings: { policy?: ToolPolicy },
): Promise<UpdatedTool> {
  const res = await sidecarFetch(`/api/mcp/tools/${encodeURIComponent(id)}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(settings),
  });
  await ensureOk(res, "set tool settings");
  return res.json();
}

export async function searchTools(query: string, limit?: number): Promise<ToolSearchHit[]> {
  const res = await sidecarFetch("/api/mcp/tools/search", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ query, limit }),
  });
  await ensureOk(res, "tool search");
  return res.json();
}

/* ---------- The endpoint Yarvis serves (process config, not stored) ---------- */

/** Where an outside MCP client connects to Yarvis, and with what token. */
export interface McpEndpoint {
  url: string;
  token: string;
}

/**
 * Connection details for the MCP endpoint Yarvis *serves* (the memory tools), as
 * opposed to the servers it connects out to above. Sessions Yarvis launches are
 * wired up automatically; this is for a client it didn't spawn.
 */
export async function getMcpEndpoint(): Promise<McpEndpoint> {
  const res = await sidecarFetch("/api/mcp-endpoint/connection");
  await ensureOk(res, "mcp endpoint");
  return res.json();
}

/* ---------- Secrets (core commands, kept in the server's secret store) ---------- */

export function listMcpSecretStatus(): Promise<McpSecretStatus[]> {
  return core<McpSecretStatus[]>("list_mcp_secret_status");
}

export function setMcpSecret(serverId: string, slot: McpSecretSlot, value: string): Promise<void> {
  return core("set_mcp_secret", { serverId, slot, value });
}

export function deleteMcpSecret(serverId: string, slot: McpSecretSlot): Promise<void> {
  return core("delete_mcp_secret", { serverId, slot });
}

export function deleteAllMcpSecrets(serverId: string): Promise<void> {
  return core("delete_mcp_all_secrets", { serverId });
}
