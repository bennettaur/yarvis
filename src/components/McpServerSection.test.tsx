import { afterAll, afterEach, describe, expect, it, mock } from "bun:test";
import { createElement } from "react";
import type { McpServer, ServerStatus } from "../lib/mcp";
import { resetCore, stubCore } from "../test/coreApi";
import { mountForInteraction, renderToHtml, typeInto, waitFor } from "../test/render";
import { realSidecarApi, resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import McpServerSection from "./McpServerSection";

/**
 * The OAuth half of the MCP settings section. The server API and the Tauri
 * commands are stubbed, so these cover what the user sees and what pressing
 * Authorize actually asks for — not the flow itself, which lives in the server.
 */

function server(overrides: Partial<McpServer> = {}): McpServer {
  return {
    id: "srv-1",
    name: "locker",
    transport: "http",
    url: "https://mcp.example.com/mcp",
    command: null,
    args: [],
    headerNames: [],
    oauth: true,
    oauthScope: null,
    enabled: true,
    trusted: false,
    endpointHash: "endpoint-v1",
    createdAt: "2026-01-01T00:00:00Z",
    updatedAt: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

let servers: McpServer[] = [];
let status: ServerStatus = { connected: false, toolCount: 0, oauth: null };
let authorizeCalls: string[] = [];
let opened: string[] = [];
let refreshCalls: string[] = [];
let refreshStatus = 200;
let coreCalls: string[] = [];

const json = (body: unknown) =>
  new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });

// A path this file doesn't care about goes to the real `sidecarFetch` rather
// than to a catch-all. Answering everything with `{}` once fed an empty object
// to unrelated components that expected a list.
stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if (path === "/api/mcp/servers") return json(servers);
    if (path === "/api/mcp/servers/srv-1" && init?.method === "PATCH") {
      const patch = JSON.parse(String(init.body));
      const [before] = servers;
      const endpointHash = patch.url === before?.url ? "endpoint-v1" : "endpoint-v2";
      servers = [server({ ...before, ...patch, endpointHash })];
      return json(servers[0]);
    }
    if (path.startsWith("/api/mcp/servers/") && path.endsWith("/status")) return json(status);
    if (path.endsWith("/authorize") && init?.method === "POST") {
      authorizeCalls.push(path);
      return json({ authorizationUrl: "https://as.example.com/authorize?client_id=cl" });
    }
    if (path.endsWith("/refresh") && init?.method === "POST") {
      refreshCalls.push(path);
      return refreshStatus === 200
        ? json({ connected: true, toolCount: 3 })
        : new Response("upstream down", { status: refreshStatus });
    }
    return realSidecarApi.sidecarFetch(path, init);
  },
});

mock.module("@tauri-apps/api/core", () => ({ invoke: async () => [] }));
mock.module("@tauri-apps/plugin-opener", () => ({
  openUrl: async (url: string) => {
    opened.push(url);
  },
}));

let unmount: (() => void) | null = null;

// Clear the overrides, so nothing after this file runs against them.
afterAll(() => {
  resetSidecarApi();
  resetCore();
});

afterEach(() => {
  unmount?.();
  unmount = null;
  servers = [];
  status = { connected: false, toolCount: 0, oauth: null };
  authorizeCalls = [];
  opened = [];
  refreshCalls = [];
  refreshStatus = 200;
  coreCalls = [];
});

describe("McpServerSection OAuth", () => {
  it("offers Authorize for a server that hasn't signed in", async () => {
    servers = [server()];
    status = {
      connected: false,
      toolCount: 0,
      oauth: { registered: false, authorized: false, scope: null },
    };
    const html = await renderToHtml(createElement(McpServerSection));
    expect(html).toContain("not signed in");
    expect(html).toContain("Authorize");
  });

  it("shows the granted scopes once signed in", async () => {
    servers = [server()];
    status = {
      connected: true,
      toolCount: 3,
      oauth: { registered: true, authorized: true, scope: "api:read tools:execute" },
    };
    const html = await renderToHtml(createElement(McpServerSection));
    expect(html).toContain("signed in");
    expect(html).toContain("api:read tools:execute");
    expect(html).toContain("Re-authorize");
  });

  it("shows no OAuth block for a server using header credentials", async () => {
    servers = [server({ oauth: false, headerNames: ["Authorization"] })];
    const html = await renderToHtml(createElement(McpServerSection));
    expect(html).not.toContain("not signed in");
    expect(html).toContain("Authorization");
  });

  it("opens the browser at the url the server hands back", async () => {
    servers = [server()];
    status = {
      connected: false,
      toolCount: 0,
      oauth: { registered: false, authorized: false, scope: null },
    };
    const mounted = await mountForInteraction(createElement(McpServerSection));
    unmount = mounted.unmount;

    const authorize = [...mounted.host.querySelectorAll("button")].find(
      (b) => b.textContent === "Authorize",
    );
    authorize?.click();
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(authorizeCalls).toEqual(["/api/mcp/servers/srv-1/authorize"]);
    expect(opened).toEqual(["https://as.example.com/authorize?client_id=cl"]);
  });
});

describe("McpServerSection connection badge", () => {
  it("goes once the address is edited, and stays when only the name is", async () => {
    servers = [server({ oauth: false })];
    stubCore({ core: async () => [] });
    const { host, unmount: end } = await mountForInteraction(createElement(McpServerSection));
    unmount = end;
    const press = (name: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === name)?.click();
    const shows = (text: string) => () => host.textContent?.includes(text) ?? false;
    const edit = async (placeholder: string, value: string) => {
      press("Edit");
      const field = () =>
        host.querySelector<HTMLInputElement>(`input[placeholder="${placeholder}"]`);
      await waitFor(() => field() !== null, "the editor");
      typeInto(field() as HTMLInputElement, value);
      await waitFor(() => field()?.value === value, "the new value");
      press("Save");
      await waitFor(() => field() === null && shows(value)(), "the saved server");
    };

    await waitFor(shows("locker"), "the server");
    press("Connect");
    await waitFor(shows("Connected · 3 tools"), "the badge");
    await edit("filesystem", "renamed");
    expect(host.textContent).toContain("Connected · 3 tools");
    await edit("https://mcp.example.com/sse", "https://other.example.com/mcp");
    expect(host.textContent).not.toContain("3 tools");
  });
});

describe("McpServerSection secrets", () => {
  async function mountWithHeaderSecret(present: boolean) {
    servers = [server({ oauth: false, headerNames: ["Authorization"] })];
    stubCore({
      core: async (command: string) => {
        coreCalls.push(command);
        if (command === "list_mcp_secret_status") {
          return [{ serverId: "srv-1", headers: { Authorization: present }, env: {} }];
        }
        return undefined;
      },
    });
    const mounted = await mountForInteraction(createElement(McpServerSection));
    unmount = mounted.unmount;
    return mounted.host;
  }

  const buttonNamed = (host: HTMLElement, name: string) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent === name);

  const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

  it("refreshes that server's connection after saving a secret", async () => {
    const host = await mountWithHeaderSecret(false);
    const input = host.querySelector<HTMLInputElement>('input[type="password"]');
    expect(input).not.toBeNull();
    if (input) typeInto(input, "Bearer abc");
    await settle();
    buttonNamed(host, "Save")?.click();
    await settle();

    expect(coreCalls).toContain("set_mcp_secret");
    expect(refreshCalls).toEqual(["/api/mcp/servers/srv-1/refresh"]);
  });

  it("refreshes that server's connection after clearing a secret", async () => {
    const host = await mountWithHeaderSecret(true);
    buttonNamed(host, "Clear")?.click();
    await settle();

    expect(coreCalls).toContain("delete_mcp_secret");
    expect(refreshCalls).toEqual(["/api/mcp/servers/srv-1/refresh"]);
  });

  it("shows a failed refresh in the error notice", async () => {
    refreshStatus = 502;
    const host = await mountWithHeaderSecret(true);
    buttonNamed(host, "Clear")?.click();
    await settle();

    expect(host.querySelector("p.text-red-400")?.textContent).toContain("refresh mcp server");
  });
});
