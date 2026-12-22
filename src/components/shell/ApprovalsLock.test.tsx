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
let scopes = ["read", "approve"];
let endGrantFails = false;

const server = stubServerRoutes({
  "GET /api/approvals": () => Response.json(approvals),
  "GET /api/devices/me": () => Response.json({ deviceId: "dev-me", name: "This Mac", scopes }),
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
    if (endGrantFails) return Response.json({ error: "vault unreachable" }, { status: 500 });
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
  scopes = ["read", "approve"];
  endGrantFails = false;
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
// The popover is portalled onto the body, outside the component's host.
const popover = () => document.querySelector<HTMLElement>('[role="dialog"]');
const buttonNamed = (text: string) =>
  [...(popover()?.querySelectorAll("button") ?? [])].find((b) => b.textContent === text);
const label = (host: HTMLElement) => padlock(host)?.getAttribute("aria-label") ?? "";
const pressEscapeOn = (target: Element | null | undefined) =>
  target?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
const mouseDownOn = (target: Element | null | undefined) =>
  target?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));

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

  it("shows a waiting request even on a server without the signing agent", async () => {
    agentOff = true;
    approvals = [signing];
    const host = await mount();
    await waitFor(() => popoverOpen(host), "the popover to open for the request");
    expect(label(host)).toBe("1 approval waiting");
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

    // Held at first, since it opened under wherever the pointer was.
    expect(buttonNamed("1 hour")?.disabled).toBe(true);
    await waitFor(() => buttonNamed("1 hour")?.disabled === false, "the buttons to arm");
    buttonNamed("1 hour")?.click();

    await waitFor(() => !popoverOpen(host), "the popover to close once answered");
    expect(server.calls.find((c) => c.route === "POST /api/approvals/ap-1")?.body).toEqual({
      approve: true,
      allowForSecs: 60 * 60,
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
      expect(popover()?.textContent).toContain("Sign with SHA256:abc");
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
    expect(popover()?.textContent).toContain("Nothing is waiting.");

    padlock(host)?.click();
    await waitFor(() => !popoverOpen(host), "the popover to close");
  });

  it("stays closed after the user dismisses it, and reopens for a new request", async () => {
    const restoreSockets = installFakeSockets();
    try {
      approvals = [signing];
      const host = await mount();
      await waitFor(() => popoverOpen(host), "the popover to open");
      await waitFor(() => fakeSockets().length > 0, "the events socket");
      const socket = fakeSockets()[0];
      socket?.open();

      // Escape outside the popover, as in a terminal, leaves it up.
      pressEscapeOn(document.body);
      expect(popoverOpen(host)).toBe(true);
      pressEscapeOn(buttonNamed("Deny"));
      await waitFor(() => !popoverOpen(host), "the popover to close");

      // Past the seq the earlier socket test used, which the event stream remembers.
      const announce = (seq: number) =>
        socket?.sendJson({
          type: "event",
          seq,
          at: seq,
          deviceId: null,
          kind: "approval.requested",
          data: {},
        });
      const fetches = () => server.calls.filter((c) => c.route === "GET /api/approvals").length;
      const before = fetches();
      announce(101);
      await waitFor(() => fetches() > before, "the refetch");
      await waitFor(() => label(host) === "1 approval waiting", "the same request");
      expect(popoverOpen(host)).toBe(false);

      approvals = [signing, { ...signing, id: "ap-2" }];
      announce(102);
      await waitFor(() => popoverOpen(host), "the popover to reopen for the new request");
      expect(label(host)).toBe("2 approvals waiting");
    } finally {
      unmount?.();
      unmount = undefined;
      restoreSockets();
    }
  });

  it("closes on a click outside, but not on one inside", async () => {
    approvals = [signing];
    const host = await mount();
    await waitFor(() => popoverOpen(host), "the popover to open");

    mouseDownOn(buttonNamed("Deny"));
    expect(popoverOpen(host)).toBe(true);

    // It opened by itself, so a click already under way doesn't hide it.
    mouseDownOn(document.body);
    expect(popoverOpen(host)).toBe(true);

    await waitFor(
      () => {
        mouseDownOn(document.body);
        return !popoverOpen(host);
      },
      "the popover to close once armed",
      4_000,
    );
  });

  it("says why the grant didn't end, and keeps the padlock open", async () => {
    grantExpiresAt = Date.now() + 600_000;
    endGrantFails = true;
    const host = await mount();
    await waitFor(() => label(host).endsWith("Click to lock."), "the padlock to show open");

    padlock(host)?.click();

    await waitFor(() => (popover()?.querySelector('[role="alert"]') ?? null) !== null, "the error");
    expect(popover()?.querySelector('[role="alert"]')?.textContent).toContain("vault unreachable");
    expect(popoverOpen(host)).toBe(true);
    expect(label(host).endsWith("Click to lock.")).toBe(true);
  });

  it("opens the approvals instead of ending the grant on a device that can't approve", async () => {
    grantExpiresAt = Date.now() + 600_000;
    scopes = ["read"];
    const host = await mount();
    await waitFor(
      () => label(host).startsWith("Signing commits without asking"),
      "the padlock to show open",
    );
    await waitFor(
      () => server.calls.some((c) => c.route === "GET /api/devices/me"),
      "this device's scopes",
    );
    expect(label(host)).not.toContain("Click to lock.");

    padlock(host)?.click();

    await waitFor(() => popoverOpen(host), "the popover to open");
    expect(server.calls.some((c) => c.route === "DELETE /api/vault/ssh-agent/grant")).toBe(false);
  });

  it("shows a waiting request rather than ending the grant", async () => {
    grantExpiresAt = Date.now() + 600_000;
    approvals = [signing];
    const host = await mount();
    await waitFor(() => popoverOpen(host), "the popover to open");
    padlock(host)?.click();
    await waitFor(() => !popoverOpen(host), "the popover to close");

    padlock(host)?.click();

    await waitFor(() => popoverOpen(host), "the popover to open again");
    expect(server.calls.some((c) => c.route === "DELETE /api/vault/ssh-agent/grant")).toBe(false);
  });
});
