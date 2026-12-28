import type { McpServer, ToolWithServer } from "../lib/mcp";

/** The server of `promptTool`, untrusted. */
export const PROMPT_SERVER: McpServer = {
  id: "server-uuid",
  name: "Notion",
  transport: "http",
  url: "https://mcp.example.com/mcp",
  command: null,
  args: [],
  headerNames: [],
  oauth: false,
  oauthScope: null,
  enabled: true,
  trusted: false,
  endpointHash: "endpoint-v1",
  createdAt: "",
  updatedAt: "",
};

/** An MCP tool as an approval prompt reads it: nobody has rated it. */
export function promptTool(id: string, over: Partial<ToolWithServer> = {}): ToolWithServer {
  return {
    id,
    source: "mcp",
    serverId: PROMPT_SERVER.id,
    name: id.split(":").slice(2).join(":"),
    description: "",
    inputSchema: {},
    policy: "always",
    approval: "ask",
    headsDown: false,
    resetChat: false,
    resetHeadsDown: false,
    suggestedRisk: "write",
    confirmedRisk: null,
    contentHash: "tool-v1",
    createdAt: "",
    updatedAt: "",
    server: PROMPT_SERVER,
    ...over,
  };
}

/**
 * Answers what an approval prompt asks about its tool, keeping what is saved,
 * and records the writes.
 */
export class PromptToolApi {
  tool: ToolWithServer;
  /** The tool changed on its server, so nothing seen before can be saved. */
  refuses = false;
  readonly writes: { path: string; body: unknown }[] = [];

  constructor(tool: ToolWithServer) {
    this.tool = tool;
  }

  /** Null for a request that isn't about the tool. */
  answer(path: string, init?: RequestInit): Response | null {
    const json = (body: unknown) =>
      new Response(JSON.stringify(body), { headers: { "Content-Type": "application/json" } });
    if (!init?.method || init.method === "GET") {
      return path === `/api/mcp/tools/${encodeURIComponent(this.tool.id)}` ? json(this.tool) : null;
    }
    if (!path.startsWith("/api/mcp/")) return null;
    const body = JSON.parse(String(init.body));
    this.writes.push({ path, body });
    if (path.endsWith("/trust")) {
      const server = { ...PROMPT_SERVER, trusted: body.trusted };
      this.tool = { ...this.tool, server };
      return json(server);
    }
    const ids = body.tools.map((t: { id: string }) => t.id);
    if (this.refuses) return json({ updated: [], changed: ids, missing: [] });
    if (path === "/api/mcp/tools/risk") {
      this.tool = { ...this.tool, confirmedRisk: body.tools[0].risk };
    }
    return json({ updated: ids, changed: [], missing: [] });
  }
}
