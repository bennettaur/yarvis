import { afterAll, beforeEach, describe, expect, it, mock } from "bun:test";
import { createElement } from "react";
import type { Settings } from "../lib/settings";
import { nativeInvoke } from "../test/nativeInvoke";
import { renderToHtml } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

/**
 * Covers the four settings fields end to end through `invoke`, rather than
 * stubbing `lib/settings` — the command name and argument shape are the seam
 * that breaks against the Rust side, and stubbing the module would assert
 * them nowhere. `lib/api` is stubbed so nothing reaches a real server.
 */

const invoked: Array<{ command: string; args: unknown }> = [];
let stored: Settings;

function defaultSettings(): Settings {
  return {
    maxPtySessions: null,
    defaultMaxPtySessions: 60,
    maxConfigurablePtySessions: 1000,
    agentName: null,
    agentCommand: null,
    defaultAgentName: "Claude",
    defaultAgentCommand: "claude --permission-mode auto",
    agentCommandOverriddenByEnv: false,
    agentHarnesses: null,
    defaultAgentHarness: null,
    azureDevopsOrgUrl: null,
    jiraBaseUrl: null,
    jiraEmail: null,
    googleClientId: null,
    factoryGithubAppClientId: null,
    telegramOtpWindowMinutes: null,
    defaultTelegramOtpWindowMinutes: 120,
    secretBackend: null,
    configuredSecretBackend: null,
    onePasswordVault: null,
    onePasswordItem: null,
    colorTheme: null,
    terminalFontSize: null,
    attentionAnimation: null,
    allowedSlashCommands: null,
    defaultAllowedSlashCommands: ["compact"],
    channelMessaging: null,
    codeMode: null,
    diskWarningFreeGb: null,
    diskCriticalFreeGb: null,
    defaultDiskWarningFreeGb: 100,
    defaultDiskCriticalFreeGb: 25,
    sharedCargoTargetDir: null,
    factoryLines: null,
    factoryInFlightWarning: null,
  };
}

const SET_COMMANDS: Record<string, keyof Settings> = {
  set_azure_devops_org_url: "azureDevopsOrgUrl",
  set_jira_base_url: "jiraBaseUrl",
  set_jira_email: "jiraEmail",
  set_google_client_id: "googleClientId",
  set_factory_github_app_client_id: "factoryGithubAppClientId",
};

mock.module("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args: unknown) => {
    invoked.push({ command, args });
    const field = SET_COMMANDS[command];
    if (field) {
      const { value } = args as { value: string | null };
      stored = { ...stored, [field]: value };
      return stored;
    }
    if (command === "get_settings") return stored;
    return nativeInvoke(command);
  },
}));

stubSidecarApi({
  sidecarFetch: async () => new Response(null, { status: 200 }),
  getStatus: async () => ({
    service: "sidecar",
    databaseConfigured: true,
    providers: { anthropic: false, gemini: false, cerebras: false, huggingface: false },
  }),
  getDbHealth: async () => ({ configured: true, reachable: true }),
  streamSSE: async function* streamSSE() {},
  getHealth: async () => ({ status: "ok", service: "sidecar", ready: true, uptimeMs: 1000 }),
});

const IntegrationSettingsSection = (await import("./IntegrationSettingsSection")).default;

async function mount(): Promise<{ host: HTMLElement; cleanup: () => void }> {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(host);
  root.render(createElement(IntegrationSettingsSection));
  await new Promise((resolve) => setTimeout(resolve, 50));
  return {
    host,
    cleanup: () => {
      root.unmount();
      host.remove();
    },
  };
}

/** Types into one of the text fields. Goes through the prototype's value setter
 * because React's own value tracker swallows the change event when the property
 * is assigned directly. */
function type(host: HTMLElement, index: number, value: string): void {
  const input = host.querySelectorAll("input")[index] as HTMLInputElement;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

async function clickSave(host: HTMLElement, index: number): Promise<void> {
  const button = host.querySelectorAll("button")[index] as HTMLButtonElement;
  button.click();
  await new Promise((resolve) => setTimeout(resolve, 50));
}

describe("IntegrationSettingsSection", () => {
  beforeEach(() => {
    invoked.length = 0;
    stored = defaultSettings();
  });

  it("shows stored values as the fields' values", async () => {
    stored = {
      ...defaultSettings(),
      azureDevopsOrgUrl: "https://dev.azure.com/acme",
      jiraEmail: "dev@acme.com",
    };
    const html = await renderToHtml(createElement(IntegrationSettingsSection));
    expect(html).toContain('value="https://dev.azure.com/acme"');
    expect(html).toContain('value="dev@acme.com"');
  });

  it("sends a field to the core", async () => {
    const { host, cleanup } = await mount();
    type(host, 0, "https://dev.azure.com/acme");
    await clickSave(host, 0);

    expect(invoked).toContainEqual({
      command: "set_azure_devops_org_url",
      args: { value: "https://dev.azure.com/acme" },
    });
    cleanup();
  });

  it("sends null for a blank field, clearing it", async () => {
    stored = { ...defaultSettings(), jiraBaseUrl: "https://acme.atlassian.net" };
    const { host, cleanup } = await mount();
    type(host, 1, "   ");
    await clickSave(host, 1);

    expect(invoked).toContainEqual({ command: "set_jira_base_url", args: { value: null } });
    cleanup();
  });

  it("saves each field independently", async () => {
    const { host, cleanup } = await mount();
    type(host, 2, "dev@acme.com");
    await clickSave(host, 2);
    type(host, 3, "abc.apps.googleusercontent.com");
    await clickSave(host, 3);

    expect(invoked).toContainEqual({
      command: "set_jira_email",
      args: { value: "dev@acme.com" },
    });
    expect(invoked).toContainEqual({
      command: "set_google_client_id",
      args: { value: "abc.apps.googleusercontent.com" },
    });
    cleanup();
  });

  it("sends the factory's GitHub App client ID to the core", async () => {
    const { host, cleanup } = await mount();
    type(host, 4, "Iv23li-placeholder");
    await clickSave(host, 4);

    expect(invoked).toContainEqual({
      command: "set_factory_github_app_client_id",
      args: { value: "Iv23li-placeholder" },
    });
    cleanup();
  });
});

afterAll(resetSidecarApi);
