import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { SidecarError } from "../lib/api";
import type { DecisionCheck, Repo, UpdateRepoInput } from "../lib/repos";
import { mountForInteraction, typeInto, waitFor } from "../test/render";
import { resetReposApi, stubReposApi } from "../test/reposApi";
import ReposSection from "./ReposSection";

const BUILT_IN = [
  {
    id: "malicious-intent",
    name: "Malicious intent",
    description: "Looks for harm.",
    definition: null,
  },
  {
    id: "low-value-tests",
    name: "Low-value tests",
    description: "Looks for weak tests.",
    definition: { label: "What counts as low value", text: "Yarvis's definition." },
  },
  {
    id: "claims-match-code",
    name: "Claims match the code",
    description: "Looks at claims.",
    definition: null,
  },
];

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

let checkFails = false;
const updates: { id: string; input: UpdateRepoInput }[] = [];
let listed: Repo = REPO;

stubReposApi({
  checkEnvTemplate: async (template: string) => {
    if (checkFails) throw new Error("offline");
    return template
      .split("\n")
      .flatMap((text, i) =>
        text.startsWith("DB_PASSWORD=") ? [{ line: i + 1, message: "looks like a secret" }] : [],
      );
  },
});

afterAll(resetReposApi);

let unmount = () => {};

beforeEach(() => {
  // Some tests replace these, so each test starts with them back in place.
  stubReposApi({
    listRepos: async () => [listed],
    listBuiltInDecisionChecks: async () => BUILT_IN,
    updateRepo: async (id: string, input: UpdateRepoInput) => {
      updates.push({ id, input });
      return REPO;
    },
  });
  updates.length = 0;
  checkFails = false;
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
  /** What each save asked for. A setting it left out isn't there at all. */
  const asked = () =>
    updates.map(({ input: { githubIdentity: identity, ...input } }) =>
      "requireSignedApproval" in input
        ? { identity, required: input.requireSignedApproval }
        : { identity },
    );

  /** Has every save fail with `error`, telling the form whether it may be stored. */
  const failSaves = (error: Error, stored = false) =>
    stubReposApi({
      updateRepo: async (id: string, input: UpdateRepoInput, maybeStored?: () => void) => {
        updates.push({ id, input });
        if (stored) maybeStored?.();
        throw error;
      },
    });
  const letSavesThrough = () =>
    stubReposApi({
      updateRepo: async (id: string, input: UpdateRepoInput) => {
        updates.push({ id, input });
        return REPO;
      },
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

  it("turns the requirement on in the save that moves the repo to the app", async () => {
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => identitySelect(host) !== undefined, "the edit form");
    expect(signedBox(host)).toBeUndefined();
    pick(host, "app");
    await waitFor(() => !!signedBox(host), "the checkbox");
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the box ticked");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([{ identity: "app", required: true }]);
  });

  it("turns the requirement off in the save that takes the repo off the app", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    pick(host, "user");
    await waitFor(() => !signedBox(host), "the box gone");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([{ identity: "user", required: false }]);
  });

  /** Unticks the box in a save that fails with `error`, then ticks it again
   *  in one that goes through. */
  async function putBackAfter(error: Error, stored: boolean) {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    failSaves(error, stored);
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === false, "the box unticked");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes(error.message) ?? false, "the error");

    letSavesThrough();
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the box ticked again");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
  }

  it.each([
    ["an error on the server", new SidecarError("update repo failed: 500", 500)],
    ["a lost connection", new TypeError("Load failed")],
  ])("sends the setting again after %s, since it may have been saved", async (_, error) => {
    await putBackAfter(error, true);
    expect(asked()).toEqual([
      { identity: "app", required: false },
      { identity: "app", required: true },
    ]);
  });

  it("forgets a setting the server refused to save", async () => {
    await putBackAfter(new SidecarError("update repo failed: reauth_required", 403), false);
    expect(asked()).toEqual([{ identity: "app", required: false }, { identity: "app" }]);
  });

  it("keeps the edits in the form when the code prompt is cancelled", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    failSaves(new SidecarError("update repo failed: reauth_required", 403));
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    signedBox(host)?.click();
    await waitFor(() => signedBox(host)?.checked === false, "the box unticked");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("reauth_required") ?? false, "the error");
    expect(signedBox(host)?.checked).toBe(false);
    expect(asked()).toEqual([{ identity: "app", required: false }]);
  });

  it("leaves alone a requirement on a repo that builds as the user", async () => {
    // Another row naming the same repo can turn it on for this one too.
    listed = { ...REPO, githubIdentity: "user", requireSignedApproval: true };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => identitySelect(host) !== undefined, "the edit form");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([{ identity: "user" }]);
  });

  it("asks for signatures again when the repo goes back to the app after a lost answer", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    failSaves(new TypeError("Load failed"), true);
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box");
    pick(host, "user");
    await waitFor(() => !signedBox(host), "the box gone");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("Load failed") ?? false, "the error");
    letSavesThrough();
    pick(host, "app");
    await waitFor(() => signedBox(host)?.checked === true, "the ticked box back");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([
      { identity: "user", required: false },
      { identity: "app", required: true },
    ]);
  });

  it("holds the form still while a save runs", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    stubReposApi({
      updateRepo: async (id: string, input: UpdateRepoInput) => {
        updates.push({ id, input });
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
    expect(asked()).toEqual([{ identity: "app", required: false }]);
    expect(button(host, "Edit")?.closest("fieldset")?.disabled).toBe(false);
  });

  it("leaves the setting alone when it didn't change", async () => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: true };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => signedBox(host)?.checked === true, "the edit form");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([{ identity: "app" }]);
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
    letSavesThrough();
    return host;
  }

  it("doesn't turn off a requirement turned on elsewhere while the form was open", async () => {
    const host = await openFormWithStaleSetting({ from: false, to: true });
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([{ identity: "app" }]);
  });

  it("doesn't turn on a requirement turned off elsewhere while the form was open", async () => {
    const host = await openFormWithStaleSetting({ from: true, to: false });
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([{ identity: "app" }]);
  });

  it("leaves a requirement the form never showed for the server to refuse", async () => {
    const host = await openFormWithStaleSetting({ from: false, to: true });
    pick(host, "user");
    await waitFor(() => !signedBox(host), "the box gone");
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(asked()).toEqual([{ identity: "user" }]);
  });
});

describe("ReposSection clone URL", () => {
  const urlField = (host: HTMLElement) =>
    host.querySelector<HTMLInputElement>('input[placeholder="git@github.com:owner/repo.git"]');

  async function typeUrl(host: HTMLElement, url: string) {
    const field = urlField(host);
    if (!field) throw new Error("no clone URL field");
    typeInto(field, url);
    await waitFor(() => urlField(host)?.value === url, "the URL typed");
  }

  async function openForm() {
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => !!urlField(host), "the edit form");
    return host;
  }

  const sentUrls = () => updates.map((u) => JSON.parse(JSON.stringify(u.input)).cloneUrl);

  it("leaves the URL out unless the user changed it, since the repo may have moved", async () => {
    const host = await openForm();
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(sentUrls()).toEqual([undefined]);
  });

  it("sends a changed URL, and one put back after a lost answer", async () => {
    stubReposApi({
      updateRepo: async (id: string, input: UpdateRepoInput, maybeStored?: () => void) => {
        updates.push({ id, input });
        if (updates.length > 1) return REPO;
        maybeStored?.();
        throw new TypeError("Load failed");
      },
    });
    const host = await openForm();
    await typeUrl(host, "git@github.com:acme/other.git");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("Load failed") ?? false, "the error");
    await typeUrl(host, REPO.cloneUrl);
    button(host, "Save")?.click();
    await waitFor(() => button(host, "Save") === undefined, "the form closed");
    expect(sentUrls()).toEqual(["git@github.com:acme/other.git", REPO.cloneUrl]);
  });

  /** Has the server refuse a new URL, with the setting at `now` by then. */
  async function refuseUrl(opened: boolean, now: boolean, status = 400) {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: opened };
    stubReposApi({
      updateRepo: async () => {
        listed = { ...listed, requireSignedApproval: now };
        throw new SidecarError("update repo failed: turn that off first", status);
      },
    });
    const host = await openForm();
    await typeUrl(host, "git@github.com:acme/other.git");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("turn that off first") ?? false, "the error");
    return host;
  }

  it("says when signed approvals were turned on elsewhere since the form opened", async () => {
    const host = await refuseUrl(false, true);
    expect(host.textContent).toContain("was turned on somewhere else after you opened this form");
    expect(urlField(host)?.value).toBe("git@github.com:acme/other.git");
  });

  it.each([
    ["the setting was on when the form opened", true, true, 400],
    ["the setting is still off", false, false, 400],
    ["the server failed rather than refused", false, true, 500],
  ])("shows the error alone when %s", async (_, opened, now, status) => {
    const host = await refuseUrl(opened, now, status);
    expect(host.textContent).not.toContain("somewhere else");
  });

  it.each([
    [
      "only another repo requires signing",
      async () => [{ ...listed, id: "other", requireSignedApproval: true }, listed],
    ],
    [
      "the list can't be read again",
      async () => {
        throw new TypeError("Load failed");
      },
    ],
  ])("keeps the refusal as it is when %s", async (_, relist) => {
    listed = { ...REPO, githubIdentity: "app", requireSignedApproval: false };
    const host = await openForm();
    stubReposApi({
      listRepos: relist,
      updateRepo: async () => {
        throw new SidecarError("update repo failed: turn that off first", 400);
      },
    });
    await typeUrl(host, "git@github.com:acme/other.git");
    button(host, "Save")?.click();
    await waitFor(() => host.textContent?.includes("turn that off first") ?? false, "the refusal");
    expect(host.textContent).not.toContain("somewhere else");
  });
});

describe("ReposSection protected paths", () => {
  it("shows the saved paths and saves one per line", async () => {
    listed = { ...REPO, protectedPaths: ["src/billing", "db/schema.sql"] };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    const field = () => host.querySelector<HTMLTextAreaElement>("[aria-label='Protected paths']");
    await waitFor(() => field()?.value === "src/billing\ndb/schema.sql", "the saved paths");
    typeInto(field() as HTMLTextAreaElement, "src/billing\ninfra");
    await waitFor(() => field()?.value.endsWith("infra") ?? false, "the edit");
    button(host, "Save")?.click();
    await waitFor(() => updates.length === 1, "the save");
    expect(updates[0]?.input.protectedPaths).toEqual(["src/billing", "infra"]);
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

describe("ReposSection env template", () => {
  it("saves the template, and blanks as null", async () => {
    listed = {
      ...REPO,
      envTemplate: "A=op://v/i/f",
      envPath: "app/.env",
      envTtlMinutes: 30,
    } as unknown as Repo;
    const { host } = await mountWithRepo();
    expect(host.textContent).toContain("env ✓");
    button(host, "Edit")?.click();
    await waitFor(() => button(host, "Save") !== undefined, "the edit form");
    button(host, "Save")?.click();
    await waitFor(() => updates.length === 1, "the update call");
    expect(updates[0]?.input).toMatchObject({
      envTemplate: "A=op://v/i/f",
      envPath: "app/.env",
      envTtlMinutes: 30,
    });
    unmount();

    listed = REPO;
    const blank = await mountWithRepo();
    button(blank.host, "Edit")?.click();
    await waitFor(() => button(blank.host, "Save") !== undefined, "the edit form");
    button(blank.host, "Save")?.click();
    await waitFor(() => updates.length === 2, "the second update");
    expect(updates[1]?.input).toMatchObject({
      envTemplate: null,
      envPath: null,
      envTtlMinutes: null,
    });
  });

  it("warns about a line that looks like a secret, and still saves it", async () => {
    const envTemplate = "PORT=3000\nDB_PASSWORD=x";
    listed = { ...REPO, envTemplate } as unknown as Repo;
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(
      () => host.textContent?.includes("Line 2: looks like a secret") ?? false,
      "the warning",
    );
    button(host, "Save")?.click();
    await waitFor(() => updates.length === 1, "the update call");
    expect(updates[0]?.input).toMatchObject({ envTemplate });
  });

  it("still saves when the check fails", async () => {
    checkFails = true;
    listed = { ...REPO, envTemplate: "DB_PASSWORD=x" } as unknown as Repo;
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => button(host, "Save") !== undefined, "the edit form");
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(host.querySelector('[role="status"]')).toBeNull();
    button(host, "Save")?.click();
    await waitFor(() => updates.length === 1, "the update call");
  });

  it("edits, adds and removes the repo's decision checks", async () => {
    const saved = (name: string) => ({ name, question: "Any?" });
    listed = { ...REPO, decisionChecks: [saved("Logs"), saved("Old")] };
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => button(host, "Add check") !== undefined, "the edit form");
    const fields = (label: string) =>
      [...host.querySelectorAll(`[aria-label="${label}"]`)] as HTMLTextAreaElement[];

    [...host.querySelectorAll("button")].filter((b) => b.textContent === "Remove")[1]?.click();
    await waitFor(() => fields("Check name").length === 1, "the check removed");
    button(host, "Add check")?.click();
    await waitFor(() => fields("Check name").length === 2, "the new check");
    const type = async (label: string, text: string) => {
      const field = fields(label)[1];
      if (!field) throw new Error(`no second ${label}`);
      typeInto(field, text);
      await waitFor(() => fields(label)[1]?.value === text, `the ${label} typed`);
    };
    await type("Check name", "Flags");
    await type("Question", "Does it add a flag?");
    button(host, "Save")?.click();

    await waitFor(() => updates.length === 1, "the update call");
    expect(updates[0]?.input.decisionChecks).toEqual([
      saved("Logs"),
      { name: "Flags", question: "Does it add a flag?" },
    ]);
  });

  describe("built-in decision checks", () => {
    const field = (host: HTMLElement, label: string) =>
      host.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${label}"]`);
    const toggle = (host: HTMLElement, name: string) =>
      host.querySelector<HTMLInputElement>(`input[role="switch"][aria-label="${name}"]`);
    const openForm = async (decisionChecks: DecisionCheck[]) => {
      listed = { ...REPO, decisionChecks };
      const { host } = await mountWithRepo();
      button(host, "Edit")?.click();
      await waitFor(() => toggle(host, "Low-value tests") !== null, "the built-in checks");
      return host;
    };
    const save = async (host: HTMLElement) => {
      button(host, "Save")?.click();
      await waitFor(() => updates.length === 1, "the update call");
      return updates[0]?.input.decisionChecks;
    };
    const edited: DecisionCheck = {
      name: "Low-value tests",
      question: "Whole question?",
      builtin: "low-value-tests",
      definition: "Mine.",
    };
    const own = { name: "Logs", question: "Any?" };

    it("are off until switched on, and switching one on saves no copy of its text", async () => {
      const host = await openForm([own]);
      expect(toggle(host, "Malicious intent")?.checked).toBe(false);
      expect(field(host, "Low-value tests: What counts as low value")).toBeNull();

      toggle(host, "Low-value tests")?.click();
      await waitFor(
        () => field(host, "Low-value tests: What counts as low value") !== null,
        "its fields",
      );
      expect(field(host, "Low-value tests: What counts as low value")?.value).toBe(
        "Yarvis's definition.",
      );
      toggle(host, "Malicious intent")?.click();
      await waitFor(() => toggle(host, "Malicious intent")?.checked === true, "the other one on");
      expect(field(host, "Malicious intent: What counts as low value")).toBeNull();
      // Neither is listed among the repo's own checks.
      expect(host.querySelectorAll('[aria-label="Check name"]')).toHaveLength(1);

      const blank = { question: "" };
      expect(await save(host)).toEqual([
        own,
        { ...blank, name: "Low-value tests", builtin: "low-value-tests" },
        { ...blank, name: "Malicious intent", builtin: "malicious-intent" },
      ]);
    });

    it("save an edited definition", async () => {
      const { definition: _, ...unedited } = edited;
      const host = await openForm([own, unedited]);
      expect(field(host, "Low-value tests: What counts as low value")?.value).toBe(
        "Yarvis's definition.",
      );
      expect(button(host, "Use Yarvis's definition")).toBeUndefined();
      const label = "Low-value tests: What counts as low value";
      const text = "Any test that sleeps.";
      const input = field(host, label);
      if (!input) throw new Error(`no ${label}`);
      typeInto(input, text);
      await waitFor(() => field(host, label)?.value === text, "the definition typed");
      expect(await save(host)).toEqual([own, { ...edited, definition: text }]);
    });

    it("go back to Yarvis's definition", async () => {
      const host = await openForm([edited]);
      expect(field(host, "Low-value tests: What counts as low value")?.value).toBe("Mine.");
      button(host, "Use Yarvis's definition")?.click();
      await waitFor(
        () =>
          field(host, "Low-value tests: What counts as low value")?.value ===
          "Yarvis's definition.",
        "the shipped definition",
      );
      const [saved] = (await save(host)) ?? [];
      expect(saved?.definition).toBeUndefined();
      expect(saved?.builtin).toBe("low-value-tests");
    });

    it("keep an edit when switched off and on again, and are dropped when saved off", async () => {
      const host = await openForm([own, edited]);
      const flip = async (on: boolean) => {
        toggle(host, "Low-value tests")?.click();
        await waitFor(() => toggle(host, "Low-value tests")?.checked === on, `it switched ${on}`);
      };
      await flip(false);
      await flip(true);
      expect(field(host, "Low-value tests: What counts as low value")?.value).toBe("Mine.");
      expect(host.textContent).not.toContain("removes your edits");
      await flip(false);
      expect(host.textContent).toContain("Saving with this off removes your edits to it.");
      expect(await save(host)).toEqual([own]);
    });

    it("say nothing about edits when one without any is switched off", async () => {
      const { definition: _, ...unedited } = edited;
      const host = await openForm([unedited]);
      toggle(host, "Low-value tests")?.click();
      await waitFor(() => toggle(host, "Low-value tests")?.checked === false, "it switched off");
      expect(host.textContent).not.toContain("removes your edits");
    });

    it("come before the repo's own checks, each with its description", async () => {
      const host = await openForm([{ name: "Logs", question: "Any?" }, edited]);
      const own = host.querySelector('[aria-label="Check name"]');
      for (const { name, description } of BUILT_IN) {
        const builtIn = toggle(host, name);
        expect(builtIn?.closest("label")?.textContent).toContain(description);
        const order = own ? builtIn?.compareDocumentPosition(own) : 0;
        expect(order).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
      }
    });

    it("show and keep one from a newer version", async () => {
      const later = { name: "Claims", question: "Any?", builtin: "later" };
      const host = await openForm([own, edited, later]);
      expect(toggle(host, "Claims")?.checked).toBe(true);
      // The three shipped ones aren't listed a second time, and nor is the repo's own.
      expect(host.querySelectorAll('input[role="switch"]')).toHaveLength(4);
      expect(await save(host)).toEqual([own, edited, later]);
    });

    it("list a newer version's until it is saved off", async () => {
      const later = { name: "Claims", question: "Any?", builtin: "later" };
      const host = await openForm([later]);
      toggle(host, "Claims")?.click();
      await waitFor(() => toggle(host, "Claims")?.checked === false, "it switched off");
      expect(host.textContent).toContain("this version of Yarvis can't turn it back on");
      expect(await save(host)).toEqual([]);
    });

    it("are kept by a save when the list of them can't be loaded", async () => {
      stubReposApi({
        listBuiltInDecisionChecks: async () => {
          throw new Error("offline");
        },
      });
      listed = { ...REPO, decisionChecks: [edited] };
      const { host } = await mountWithRepo();
      button(host, "Edit")?.click();
      await waitFor(
        () => host.textContent?.includes("Couldn't load the built-in checks: offline") ?? false,
        "the error",
      );
      expect(await save(host)).toEqual([edited]);
    });
  });

  it("refuses a time limit that isn't a whole number of minutes", async () => {
    listed = { ...REPO, envTtlMinutes: 1.5 } as unknown as Repo;
    const { host } = await mountWithRepo();
    button(host, "Edit")?.click();
    await waitFor(() => button(host, "Save") !== undefined, "the edit form");
    button(host, "Save")?.click();
    await waitFor(
      () => host.textContent?.includes("whole number of minutes") ?? false,
      "the error",
    );
    expect(updates).toEqual([]);
  });
});
