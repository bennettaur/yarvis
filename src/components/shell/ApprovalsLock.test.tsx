import { afterAll, afterEach, beforeAll, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { Approval } from "../../lib/auth";
import { clearResourceCache } from "../../lib/resourceCache";
import { saveDeviceToken, signOut } from "../../lib/server";
import { fakeSockets, installFakeSockets } from "../../test/fakeSocket";
import { mountForInteraction, waitFor } from "../../test/render";
import { stubServerRoutes } from "../../test/serverRoutes";
import ApprovalsLock from "./ApprovalsLock";

let approvals: Approval[] = [];
let grantExpiresAt: number | undefined;
let agentOff = false;

const server = stubServerRoutes({
  "GET /api/approvals": () => Response.json(approvals),
  "GET /api/devices/me": () =>
    Response.json({ deviceId: "dev-me", name: "This Mac", scopes: ["read", "approve"] }),
  "POST /api/approvals/ap-1": (body) => {
    approvals = [];
    const allowFor = (body as { allowForSecs?: number }).allowForSecs;
    if (allowFor !== undefined) grantExpiresAt = Date.now() + allowFor * 1000;
    return new Response(null, { status: 204 });
  },
  "GET /api/vault/ssh-agent": () => {
    if (agentOff) return Response.json({ error: "not found" }, { status: 404 });
    const left = grantExpiresAt === undefined ? 0 : grantExpiresAt - Date.now();
    return Response.json(
      left > 0
        ? { enabled: true, vault: "unlocked", grantExpiresAt, grantRemainingMs: left }
        : { enabled: true, vault: "unlocked" },
    );
  },
  "DELETE /api/vault/ssh-agent/grant": () => {
    grantExpiresAt = undefined;
    return new Response(null, { status: 204 });
  },
});

beforeAll(() => saveDeviceToken("tok-me"));
afterAll(() => {
  server.restore();
  signOut();
});

let unmount: (() => void) | undefined;
afterEach(() => {
  unmount?.();
  unmount = undefined;
  server.calls.length = 0;
  approvals = [];
  grantExpiresAt = undefined;
  agentOff = false;
  clearResourceCache();
});

const signing: Approval = {
  id: "ap-1",
  kind: "git.sign",
  summary: "Sign with SHA256:abc (sha512)",
  data: { keyFingerprint: "SHA256:abc", hashAlgorithm: "sha512" },
  createdAt: 1_763_600_000_000,
  expiresAt: 1_763_600_060_000,
  maxAllowForSecs: 3600,
};

const padlock = (host: HTMLElement) =>
  host.querySelector<HTMLButtonElement>("button[aria-expanded]");
const popoverOpen = (host: HTMLElement) => padlock(host)?.getAttribute("aria-expanded") === "true";
const buttonNamed = (host: HTMLElement, text: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === text);

const mount = async () => {
  const mounted = await mountForInteraction(createElement(ApprovalsLock));
  unmount = mounted.unmount;
  return mounted.host;
};

describe("ApprovalsLock", () => {
  it("shows nothing on a server without the signing agent and nothing waiting", async () => {
    agentOff = true;
    const host = await mount();
    await waitFor(
      () => server.calls.some((c) => c.route === "GET /api/vault/ssh-agent"),
      "the signing status",
    );
    await waitFor(
      () => server.calls.some((c) => c.route === "GET /api/approvals"),
      "the approvals",
    );
    expect(padlock(host)).toBeNull();
  });

  it("stays closed and locked while nothing waits", async () => {
    const host = await mount();
    await waitFor(() => padlock(host) !== null, "the padlock");
    expect(padlock(host)?.getAttribute("aria-label")).toBe("Commit signing asks every time");
    expect(popoverOpen(host)).toBe(false);
  });

  it("opens the approvals for a waiting request, and closes once it's answered for a while", async () => {
    approvals = [signing];
    const host = await mount();
    await waitFor(() => popoverOpen(host), "the popover to open for the request");
    expect(padlock(host)?.getAttribute("aria-label")).toBe("1 approval waiting");

    buttonNamed(host, "15 min")?.click();

    await waitFor(() => !popoverOpen(host), "the popover to close once answered");
    expect(server.calls.find((c) => c.route === "POST /api/approvals/ap-1")?.body).toEqual({
      approve: true,
      allowForSecs: 900,
    });
    await waitFor(
      () =>
        padlock(host)?.getAttribute("aria-label")?.startsWith("Signing commits without asking") ??
        false,
      "the padlock to show open",
    );
  });

  it("opens when the server announces a request", async () => {
    const restoreSockets = installFakeSockets();
    try {
      const host = await mount();
      await waitFor(() => fakeSockets().length > 0, "the events socket");
      await waitFor(() => padlock(host) !== null, "the padlock");
      const socket = fakeSockets()[0];
      socket?.open();

      approvals = [signing];
      socket?.sendJson({
        type: "event",
        seq: 1,
        at: 1,
        deviceId: null,
        kind: "approval.requested",
        data: {},
      });

      await waitFor(() => popoverOpen(host), "the popover to open");
      expect(host.textContent).toContain("Sign with SHA256:abc");
    } finally {
      unmount?.();
      unmount = undefined;
      restoreSockets();
    }
  });

  it("locks an open padlock with one click", async () => {
    grantExpiresAt = Date.now() + 600_000;
    const host = await mount();
    await waitFor(
      () => padlock(host)?.getAttribute("aria-label")?.endsWith("Click to lock.") ?? false,
      "the padlock to show open",
    );

    padlock(host)?.click();

    await waitFor(
      () => padlock(host)?.getAttribute("aria-label") === "Commit signing asks every time",
      "the padlock to lock",
    );
    expect(server.calls.some((c) => c.route === "DELETE /api/vault/ssh-agent/grant")).toBe(true);
    expect(popoverOpen(host)).toBe(false);
  });

  it("toggles the approvals with a click while locked", async () => {
    const host = await mount();
    await waitFor(() => padlock(host) !== null, "the padlock");

    padlock(host)?.click();
    await waitFor(() => popoverOpen(host), "the popover to open");
    expect(host.textContent).toContain("Nothing is waiting.");

    padlock(host)?.click();
    await waitFor(() => !popoverOpen(host), "the popover to close");
  });
});
