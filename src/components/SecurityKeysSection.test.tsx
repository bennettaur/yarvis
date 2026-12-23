import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { type Device, setCodePrompter } from "../lib/auth";
import { clearResourceCache } from "../lib/resourceCache";
import type { SecurityKey } from "../lib/securityKeys";
import { saveDeviceToken, signOut } from "../lib/server";
import { clipboardWrites, resetClipboardWrites } from "../test/clipboard";
import { mountForInteraction, typeInto, waitFor } from "../test/render";
import { stubSecurityKey } from "../test/securityKey";
import { stubServerRoutes } from "../test/serverRoutes";
import SecurityKeysSection from "./SecurityKeysSection";

const titan: SecurityKey = {
  id: "k1",
  name: "Titan",
  vendor: "Google Titan",
  rpId: "localhost",
  createdBy: "d-me",
  createdAt: 1,
  lastUsedAt: null,
  revokedAt: null,
};
const exported = { version: 1, keys: [] };
let scopes: Device["scopes"] = [];
let keys: SecurityKey[] = [];
let codeIsFresh = true;

const server = stubServerRoutes({
  "GET /api/devices/me": () => Response.json({ deviceId: "d-me", name: "Chrome", scopes }),
  "GET /api/security-keys": () => Response.json(keys),
  "GET /api/security-keys/export": () => Response.json(exported),
  "POST /api/security-keys/registration": () =>
    Response.json({ challengeId: "c1", publicKey: { challenge: "abc" } }),
  "POST /api/security-keys": (body) => {
    const added = { ...titan, id: "k2", name: (body as { name: string }).name };
    keys = [...keys, added];
    return Response.json(added);
  },
  "POST /api/auth/reverify": () => {
    codeIsFresh = true;
    return Response.json({});
  },
  "DELETE /api/security-keys/k1": () => {
    if (!codeIsFresh) return Response.json({ error: "reauth_required" }, { status: 403 });
    keys = keys.map((k) => (k.id === "k1" ? { ...k, revokedAt: 2 } : k));
    return Response.json({ revokedAt: 2 });
  },
});

let key: ReturnType<typeof stubSecurityKey>;
const confirmed = spyOn(globalThis, "confirm").mockImplementation(() => true);

beforeAll(() => {
  saveDeviceToken("tok-me");
  key = stubSecurityKey();
});
afterAll(() => {
  server.restore();
  key.restore();
  confirmed.mockRestore();
  signOut();
});

let unmount = () => {};
beforeEach(() => {
  clearResourceCache();
  resetClipboardWrites();
  server.calls.length = 0;
  key.asked.create.length = 0;
  scopes = ["read", "approve", "admin"];
  keys = [titan];
  codeIsFresh = true;
  confirmed.mockImplementation(() => true);
});
afterEach(() => unmount());

async function mount() {
  const view = await mountForInteraction(createElement(SecurityKeysSection));
  unmount = view.unmount;
  return view.host;
}

const button = (host: HTMLElement, text: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === text);

const rows = (host: HTMLElement) => [...host.querySelectorAll("li")].map((li) => li.textContent);

describe("SecurityKeysSection", () => {
  it("registers the key the browser answers with, under the name typed", async () => {
    const host = await mount();
    await waitFor(() => button(host, "Add key") !== undefined, "the form");
    typeInto(host.querySelector("input") as HTMLInputElement, " Work YubiKey ");
    await waitFor(() => button(host, "Add key")?.disabled === false, "the button enabled");
    button(host, "Add key")?.click();

    await waitFor(() => rows(host).some((r) => r?.includes("Work YubiKey")), "the new key");
    expect(key.asked.create).toEqual([{ challenge: "abc" }]);
    expect(server.calls.find((c) => c.route === "POST /api/security-keys")?.body).toEqual({
      challengeId: "c1",
      name: "Work YubiKey",
      clientDataJson: "client",
      attestationObject: "attestation",
    });
  });

  it("says so when the prompt is cancelled, and registers nothing", async () => {
    const host = await mount();
    await waitFor(() => button(host, "Add key") !== undefined, "the form");
    typeInto(host.querySelector("input") as HTMLInputElement, "Key");
    await waitFor(() => button(host, "Add key")?.disabled === false, "the button enabled");
    key.refuseWith("NotAllowedError");
    button(host, "Add key")?.click();

    await waitFor(() => host.textContent?.includes("cancelled or timed out") ?? false, "the error");
    expect(server.calls.map((c) => c.route)).not.toContain("POST /api/security-keys");
  });

  it("revokes a key and drops it from the list", async () => {
    const host = await mount();
    await waitFor(() => button(host, "Revoke") !== undefined, "the key");
    button(host, "Revoke")?.click();
    await waitFor(() => host.textContent?.includes("No security keys.") ?? false, "the key gone");
  });

  it("keeps the key when the user declines to revoke it", async () => {
    confirmed.mockImplementation(() => false);
    const host = await mount();
    await waitFor(() => button(host, "Revoke") !== undefined, "the key");
    button(host, "Revoke")?.click();
    expect(server.calls.map((c) => c.route)).not.toContain("DELETE /api/security-keys/k1");
  });

  it("asks for a code and tries again when the last one is too old", async () => {
    codeIsFresh = false;
    const stop = setCodePrompter(async () => "123456");
    const host = await mount();
    await waitFor(() => button(host, "Revoke") !== undefined, "the key");
    button(host, "Revoke")?.click();
    await waitFor(() => host.textContent?.includes("No security keys.") ?? false, "the key gone");
    stop();
  });

  it("copies the public keys as the key file", async () => {
    const host = await mount();
    await waitFor(() => button(host, "Copy public keys") !== undefined, "the copy button");
    button(host, "Copy public keys")?.click();
    await waitFor(() => button(host, "Copied") !== undefined, "the copy");
    expect(clipboardWrites()).toEqual([`${JSON.stringify(exported, null, 2)}\n`]);
  });

  it("shows nothing to a device without the admin scope", async () => {
    scopes = ["read", "approve"];
    const host = await mount();
    await waitFor(
      () => server.calls.some((c) => c.route === "GET /api/devices/me"),
      "the device read",
    );
    expect(host.innerHTML).toBe("");
    expect(server.calls.map((c) => c.route)).not.toContain("GET /api/security-keys");
  });
});
