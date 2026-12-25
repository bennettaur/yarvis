import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { Repo, UpdateRepoInput } from "../lib/repos";
import { mountForInteraction, waitFor } from "../test/render";
import { resetReposApi, stubReposApi } from "../test/reposApi";
import { stubServerRoutes } from "../test/serverRoutes";
import ReposSection from "./ReposSection";

const REPO = {
  id: "r1",
  name: "widget",
  owner: "acme",
  repo: "widget",
  cloneUrl: "git@github.com:acme/widget.git",
  defaultBranch: "main",
  setupScript: null,
  runScript: null,
  pullIssues: false,
  tracker: null,
  playbooks: {},
  verificationChecks: null,
  githubIdentity: "user",
} as unknown as Repo;

const updates: { id: string; input: UpdateRepoInput }[] = [];
let listed: Repo = REPO;

stubReposApi({
  listRepos: async () => [listed],
  updateRepo: async (id: string, input: UpdateRepoInput) => {
    updates.push({ id, input });
    return REPO;
  },
});

afterAll(resetReposApi);

let unmount = () => {};

beforeEach(() => {
  updates.length = 0;
  listed = REPO;
});

afterEach(() => unmount());

const button = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

const identitySelect = (host: HTMLElement) =>
  [...host.querySelectorAll("select")].find((s) => [...s.options].some((o) => o.value === "app"));

async function mountWithRepo() {
  const view = await mountForInteraction(createElement(ReposSection));
  unmount = view.unmount;
  await waitFor(() => button(view.host, "Edit") !== undefined, "the repo card");
  return view;
}

describe("ReposSection factory identity", () => {
  it("offers the identity choice only when editing an existing repo", async () => {
    const { host } = await mountWithRepo();

    button(host, "Add repo")?.click();
    await waitFor(() => button(host, "Save") !== undefined, "the new-repo form");
    expect(identitySelect(host)).toBeUndefined();

    button(host, "Cancel")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    button(host, "Edit")?.click();
    await waitFor(() => identitySelect(host) !== undefined, "the identity select");
    expect(host.textContent).toContain("Factory builds as");
  });

  it("saves the app identity chosen for the repo", async () => {
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => identitySelect(host) !== undefined, "the identity select");
    const select = identitySelect(host);
    if (!select) throw new Error("no identity select");
    expect(select.value).toBe("user");

    const choice = [...select.options].find((o) => o.textContent === "The yarvis GitHub App");
    if (!choice) throw new Error("no app option");
    select.value = choice.value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => select.value === "app", "the app option picked");
    button(host, "Save")?.click();

    await waitFor(() => updates.length === 1, "the update call");
    expect(updates[0]?.id).toBe("r1");
    expect(updates[0]?.input.githubIdentity).toBe("app");
  });
});

describe("ReposSection signed approvals", () => {
  const order: string[] = [];
  /** Set to have the server make a signing change but answer with an error. */
  let signingFails = false;
  const server = stubServerRoutes({
    "PUT /api/sidecar/api/repos/r1/signed-approval": (body) => {
      order.push(`required: ${(body as { required: boolean }).required}`);
      if (signingFails) return Response.json({ error: "signing change failed" }, { status: 500 });
      return Response.json(REPO);
    },
  });
  afterAll(server.restore);
  beforeEach(() => {
    order.length = 0;
    signingFails = false;
    stubReposApi({
      updateRepo: async (id: string, input: UpdateRepoInput) => {
        updates.push({ id, input });
        order.push(`identity: ${input.githubIdentity}`);
        return REPO;
      },
    });
  });

  const signedBox = (host: HTMLElement) =>
    [...host.querySelectorAll("label")]
      .find((l) => l.textContent?.includes("Require a signed approval"))
      ?.querySelector("input");

  const pick = (host: HTMLElement, value: string) => {
    const select = identitySelect(host);
    if (!select) throw new Error("no identity select");
    select.value = value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
  };

  it("turns the requirement on after the repo is on the app identity", async () => {
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => identitySelect(host) !== undefined, "the edit form");
    expect(signedBox(host)).toBeUndefined();
    pick(host, "app");
    await waitFor(() => !!signedBox(host), "the checkbox");
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the box ticked");
    button(host, "Save")?.click();
    await waitFor(() => order.length === 2, "both saves");
    expect(order).toEqual(["identity: app", "required: true"]);
  });

  it("turns the requirement off before the repo leaves the app identity", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    pick(host, "user");
    await waitFor(() => !signedBox(host), "the box gone");
    button(host, "Save")?.click();
    await waitFor(() => order.length === 2, "both saves");
    expect(order).toEqual(["required: false", "identity: user"]);
  });

  it("keeps the requirement when another part of the save fails", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    stubReposApi({
      updateRepo: async () => {
        throw new Error("update repo failed");
      },
    });
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === false, "the box unticked");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("update repo failed") ?? false, "the error");
    expect(order).toEqual([]);
  });

  it("asks for signatures again after a failed save that had turned them off", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    stubReposApi({
      updateRepo: async () => {
        // The server took the change made before this one.
        listed = { ...listed, requireSignedApproval: false };
        throw new Error("update repo failed");
      },
    });
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    pick(host, "user");
    await waitFor(() => !signedBox(host), "the box gone");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("update repo failed") ?? false, "the error");

    stubReposApi({ updateRepo: async () => REPO });
    pick(host, "app");
    await waitFor(() => signedBox(host)?.checked === true, "the box still ticked");
    button(host, "Save")?.click();
    await waitFor(() => order.length === 2, "the requirement back on");
    expect(order).toEqual(["required: false", "required: true"]);
  });

  it("sends the setting again after a change that answered with an error", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === false, "the box unticked");
    signingFails = true;
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("signing change failed") ?? false, "the error");

    // The server may have turned it off, so ticking the box again has to be sent.
    signingFails = false;
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the box ticked again");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(order).toEqual(["identity: app", "required: false", "identity: app", "required: true"]);
  });

  it("asks for signatures again after turning them off answered with an error", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    pick(host, "user");
    await waitFor(() => !signedBox(host), "the box gone");
    signingFails = true;
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("signing change failed") ?? false, "the error");

    signingFails = false;
    pick(host, "app");
    await waitFor(() => signedBox(host)?.checked === true, "the box still ticked");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(order).toEqual(["required: false", "identity: app", "required: true"]);
  });

  it("holds the form still while a save runs", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    stubReposApi({
      updateRepo: async (_id: string, input: UpdateRepoInput) => {
        order.push(`identity: ${input.githubIdentity}`);
        await held;
        return REPO;
      },
    });
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === false, "the box unticked");
    // Clicked twice in one tick, before the form can be disabled.
    button(host, "Save")?.click();
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save")?.closest("fieldset")?.disabled === true, "the hold");
    expect(button(host, "Cancel")?.closest("fieldset")?.disabled).toBe(true);
    release();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(order).toEqual(["identity: app", "required: false"]);
    expect(button(host, "Edit")?.closest("fieldset")?.disabled).toBe(false);
  });

  it("leaves the setting alone when it didn't change", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the edit form");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(order).toEqual(["identity: app"]);
  });

  /** Opens the form, then changes the setting behind it. The first save fails,
   *  so the page re-reads the repos and sees the change. The next goes through. */
  async function openFormWithStaleSetting(change: { from: boolean; to: boolean }) {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: change.from };
    stubReposApi({
      updateRepo: async () => {
        listed = { ...listed, requireSignedApproval: change.to };
        throw new Error("update repo failed");
      },
    });
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === change.from, "the edit form");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("update repo failed") ?? false, "the error");
    stubReposApi({
      updateRepo: async (_id: string, input: UpdateRepoInput) => {
        order.push(`identity: ${input.githubIdentity}`);
        return REPO;
      },
    });
    return host;
  }

  it("doesn't turn off a requirement turned on elsewhere while the form was open", async () => {
    const host = await openFormWithStaleSetting({ from: false, to: true });
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(order).toEqual(["identity: app"]);
  });

  it("doesn't turn on a requirement turned off elsewhere while the form was open", async () => {
    const host = await openFormWithStaleSetting({ from: true, to: false });
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(order).toEqual(["identity: app"]);
  });

  it("leaves a requirement the form never showed for the server to refuse", async () => {
    const host = await openFormWithStaleSetting({ from: false, to: true });
    pick(host, "user");
    await waitFor(() => !signedBox(host), "the box gone");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(order).toEqual(["identity: user"]);
  });
});

describe("ReposSection container setup", () => {
  it("shows the container setup script only for a repo that builds in a container", async () => {
    const first = await mountWithRepo();
    button(first.host, "Edit")?.click();
    await waitFor(() => button(first.host, "Save") !== undefined, "the edit form");
    expect(first.host.textContent).not.toContain("Container setup");
    unmount();

    listed = {
      ...REPO,
      containerBuilds: true,
      playbooks: { containerSetup: "apt-get install -y jq" },
    } as unknown as Repo;
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => host.textContent?.includes("Container setup") ?? false, "the field");
    const script = [...host.querySelectorAll("textarea")].find(
      (t) => t.value === "apt-get install -y jq",
    );
    expect(script).toBeDefined();
  });

  it("shows the container setup script once Builds on Linux is ticked", async () => {
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => button(host, "Save") !== undefined, "the edit form");
    expect(host.textContent).not.toContain("Container setup");
    const linux = [...host.querySelectorAll("label")]
      .find((l) => l.textContent?.includes("Builds on Linux"))
      ?.querySelector("input");
    if (!linux) throw new Error("no Builds on Linux checkbox");
    linux.click();
    await waitFor(() => host.textContent?.includes("Container setup") ?? false, "the field");
  });
});
