import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { clearResourceCache } from "../../lib/resourceCache";
import type { SignedMerge } from "../../lib/securityKeys";
import { saveDeviceToken, signOut } from "../../lib/server";
import { mountForInteraction, waitFor } from "../../test/render";
import { STUB_ASSERTION, stubSecurityKey } from "../../test/securityKey";
import { stubServerRoutes } from "../../test/serverRoutes";
import SignedApproveButton from "./SignedApproveButton";

const HEAD = "a".repeat(40);
const statement = JSON.stringify({ repo: "acme/widget", pr: 7, head: HEAD, base: "main" });
const APPROVE = "POST /api/sidecar/api/signed-approvals";
const CHALLENGE = `${APPROVE}/challenge`;

let keyOrigin = "";
let merge: SignedMerge = { state: "armed" };
let refuse: string | null = null;

const server = stubServerRoutes({
  "GET /api/security-keys/export": () =>
    Response.json({ version: 1, keys: [{ name: "Titan", origin: keyOrigin }] }),
  [CHALLENGE]: () =>
    Response.json({
      challengeId: "c1",
      publicKey: { challenge: "abc" },
      statement,
      pullRequest: { title: "Add a thing", author: "me", url: "", draft: true },
    }),
  [APPROVE]: () =>
    refuse
      ? Response.json({ error: refuse }, { status: 409 })
      : Response.json({ head: HEAD, merge }),
});
let key: ReturnType<typeof stubSecurityKey>;

beforeAll(() => {
  saveDeviceToken("tok-me");
  key = stubSecurityKey();
});
afterAll(() => {
  server.restore();
  key.restore();
  signOut();
});

let unmount = () => {};
let approvals = 0;
beforeEach(() => {
  clearResourceCache();
  server.calls.length = 0;
  key.asked.get.length = 0;
  keyOrigin = window.location.origin;
  merge = { state: "armed" };
  refuse = null;
  approvals = 0;
});
afterEach(() => unmount());

async function mount(reviewedHead: string | undefined = HEAD) {
  const view = await mountForInteraction(
    createElement(SignedApproveButton, {
      prRef: { provider: "github", owner: "acme", repo: "widget", number: 7 },
      reviewedHead,
      disabled: false,
      onApproved: () => {
        approvals += 1;
      },
    }),
  );
  unmount = view.unmount;
  return view.host;
}

const button = (host: HTMLElement, text: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === text);

const routes = () => server.calls.map((c) => c.route);

async function openDialog(host: HTMLElement) {
  await waitFor(() => button(host, "Approve with key") !== undefined, "the button");
  button(host, "Approve with key")?.click();
  await waitFor(() => host.textContent?.includes("acme/widget #7") ?? false, "the statement");
}

describe("SignedApproveButton", () => {
  it("shows what will be signed, then submits the key's signature", async () => {
    const host = await mount();
    await openDialog(host);
    expect(host.textContent).toContain(HEAD);
    expect(host.textContent).toContain("Add a thing");
    expect(key.asked.get).toEqual([]);

    button(host, "Sign and approve")?.click();
    await waitFor(() => host.textContent?.includes("merges once its checks pass") ?? false, "done");
    expect(key.asked.get).toEqual([{ challenge: "abc" }]);
    expect(server.calls.find((c) => c.route === APPROVE)?.body).toEqual({
      challengeId: "c1",
      statement,
      assertion: STUB_ASSERTION,
    });
    expect(approvals).toBe(1);
  });

  it("won't sign a commit other than the one on screen", async () => {
    const host = await mount("b".repeat(40));
    await openDialog(host);
    expect(host.textContent).toContain("has moved past the commit");
    expect(button(host, "Sign and approve")).toBeUndefined();
  });

  it("gets a new challenge to retry with after a refusal", async () => {
    refuse = "the PR has a new commit";
    const host = await mount();
    await openDialog(host);
    button(host, "Sign and approve")?.click();
    await waitFor(() => host.textContent?.includes("the PR has a new commit") ?? false, "why");
    expect(button(host, "Sign and approve")).toBeUndefined();
    expect(approvals).toBe(0);

    button(host, "Try again")?.click();
    await waitFor(() => button(host, "Sign and approve") !== undefined, "the new challenge");
    expect(routes().filter((r) => r === CHALLENGE)).toHaveLength(2);
  });

  it("says when the approval stands but the PR isn't set to merge", async () => {
    merge = { state: "refused", reason: "no ruleset on main" };
    const host = await mount();
    await openDialog(host);
    button(host, "Sign and approve")?.click();
    await waitFor(() => host.textContent?.includes("no ruleset on main") ?? false, "the reason");
    expect(host.textContent).toContain("not set to merge");
  });

  it("is hidden where no registered key can sign", async () => {
    keyOrigin = "https://elsewhere.example";
    const host = await mount();
    await waitFor(() => routes().includes("GET /api/security-keys/export"), "the keys read");
    expect(host.innerHTML).toBe("");
  });
});
