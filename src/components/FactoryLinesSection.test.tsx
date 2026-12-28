import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { Repo, UpdateRepoInput } from "../lib/repos";
import type { FactoryLine, Settings } from "../lib/settings";
import { resetCore, stubCore } from "../test/coreApi";
import { mountForInteraction, typeInto, waitFor } from "../test/render";
import { resetReposApi, stubReposApi } from "../test/reposApi";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import FactoryLinesSection from "./FactoryLinesSection";

const REPOS = [
  { id: "r1", owner: "acme", repo: "widget" },
  { id: "r2", owner: "acme", repo: "gadget" },
].map((r) => ({
  ...r,
  cloneUrl: `https://github.com/acme/${r.repo}.git`,
  playbooks: { ci: "Wait for CI." },
  protectedPaths: ["infra"],
})) as Repo[];

const SAVED: FactoryLine = {
  id: "main",
  name: "Main",
  priority: "normal",
  repos: ["r1"],
  harness: "claude",
  merge: "ask",
  inFlight: { limit: 1, mode: "hold" },
  maxQuestionRounds: 3,
  onVague: "stop",
  gateA: "auto",
  criteriaReview: "on",
  criteriaReviewRounds: 2,
  fixRounds: 2,
};

let stored: Partial<Settings>;
const calls: { command: string; args: unknown }[] = [];
let rejectWith: string | null = null;

let repoRejects: string | null = null;
const repoPatches: { id: string; patch: UpdateRepoInput }[] = [];
stubReposApi({
  listRepos: async () => REPOS,
  updateRepo: async (id: string, patch: UpdateRepoInput) => {
    if (repoRejects) throw new Error(repoRejects);
    repoPatches.push({ id, patch });
    return REPOS[0] as Repo;
  },
});
const lookups: string[] = [];
// Set to hold a lookup's answer until the test releases it.
let lookupGate: Promise<void> | null = null;
let scanFound: string | null = null;
stubSidecarApi({
  sidecarFetch: async (path: string) => {
    lookups.push(path);
    if (lookupGate) await lookupGate;
    if (path === "/api/factory/config") {
      return Response.json({ paused: false, buildTimeoutMinutes: 120 });
    }
    if (path === "/api/factory/config-file/scan") return Response.json({ found: scanFound });
    const login = new URL(path, "http://x").searchParams.get("login");
    if (login !== "octocat") {
      return new Response(JSON.stringify({ error: "Not Found" }), {
        status: 400,
        headers: { "content-type": "application/json" },
      });
    }
    return new Response(JSON.stringify({ id: 583231 }), {
      headers: { "content-type": "application/json" },
    });
  },
});
stubCore({
  core: (async (command: string, args?: Record<string, unknown>) => {
    calls.push({ command, args });
    if (command === "set_factory_lines") {
      if (rejectWith) throw new Error(rejectWith);
      const lines = (args?.lines ?? []) as FactoryLine[];
      stored = { ...stored, factoryLines: lines.length ? lines : null };
    }
    if (command === "set_factory_in_flight_warning") {
      stored = { ...stored, factoryInFlightWarning: (args?.value as number | null) ?? null };
    }
    return stored;
  }) as never,
});

afterAll(() => {
  resetCore();
  resetReposApi();
  resetSidecarApi();
});

beforeEach(() => {
  calls.length = 0;
  lookups.length = 0;
  lookupGate = null;
  scanFound = null;
  repoRejects = null;
  repoPatches.length = 0;
  rejectWith = null;
  stored = {
    agentName: null,
    defaultAgentName: "Claude",
    agentHarnesses: [
      {
        id: "allowed",
        name: "Allowed",
        kind: "custom",
        command: "allowed",
        promptArgs: null,
        env: {},
        secretEnv: [],
        assistantMayUse: true,
      },
      {
        id: "unticked",
        name: "Unticked",
        kind: "custom",
        command: "unticked",
        promptArgs: null,
        env: {},
        secretEnv: [],
        assistantMayUse: false,
      },
    ],
    defaultAgentHarness: null,
    factoryLines: [SAVED],
    factoryInFlightWarning: null,
  };
});

function button(host: HTMLElement, text: string): HTMLButtonElement {
  const found = [...host.querySelectorAll("button")].find((b) => b.textContent === text);
  if (!found) throw new Error(`no ${text} button`);
  return found;
}

function type(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("FactoryLinesSection", () => {
  it("offers only harnesses the assistant may start", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[aria-label='Harness']") !== null, "the line");
    const options = [
      ...(host.querySelector<HTMLSelectElement>("[aria-label='Harness']")?.options ?? []),
    ].map((o) => o.value);
    expect(options).toEqual(["claude", "allowed"]);
    unmount();
  });

  it("adds a line and saves the whole list through the core", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[aria-label='Line name']") !== null, "the line");
    button(host, "Add line").click();
    await waitFor(() => host.querySelectorAll("[data-line]").length === 2, "the new line");
    const added = host.querySelectorAll<HTMLElement>("[data-line]")[1];
    const name = added?.querySelector<HTMLInputElement>("[aria-label='Line name']");
    if (!added || !name) throw new Error("no new line");
    type(name, "Gadgets");
    await waitFor(() => name.value === "Gadgets", "the typed name");
    const gadget = [...added.querySelectorAll("label")]
      .find((l) => l.textContent?.includes("acme/gadget"))
      ?.querySelector("input");
    gadget?.click();
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = calls.find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines).toEqual([
      SAVED,
      {
        id: "line-2",
        name: "Gadgets",
        priority: "normal",
        repos: ["r2"],
        harness: "claude",
        merge: "ask",
        inFlight: { limit: 1, mode: "hold" },
        maxQuestionRounds: 3,
        onVague: "stop",
        gateA: "auto",
        criteriaReview: "on",
        criteriaReviewRounds: 2,
        fixRounds: 2,
        feeder: null,
        confirmFed: true,
        builderIsolation: "host",
        containerCredential: "apiKey",
      },
    ]);
    unmount();
  });

  const requireField = (host: HTMLElement, label: string) => {
    const found = host.querySelector<HTMLInputElement>(`[aria-label='${label}']`);
    if (!found) throw new Error(`no ${label}`);
    return found;
  };

  it("keeps unsaved lines when the warning is saved, and the other way round", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[aria-label='Line name']") !== null, "the line");
    type(requireField(host, "Line name"), "Renamed");
    type(requireField(host, "In-flight warning"), "4");
    await waitFor(() => requireField(host, "In-flight warning").value === "4", "the typed warning");
    button(host, "Save warning").click();
    await waitFor(() => host.textContent?.includes("Warning saved.") ?? false, "the save");
    expect(host.textContent).not.toContain("later edits");
    expect(stored.factoryInFlightWarning).toBe(4);
    expect(requireField(host, "Line name").value).toBe("Renamed");

    type(requireField(host, "In-flight warning"), "5");
    await waitFor(() => requireField(host, "In-flight warning").value === "5", "the new warning");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the lines' save");
    expect(host.textContent).not.toContain("later edits");
    expect(stored.factoryLines?.[0]?.name).toBe("Renamed");
    expect(requireField(host, "In-flight warning").value).toBe("5");
    unmount();
  });

  it("keeps a line edited while its save is running", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[aria-label='Line name']") !== null, "the line");
    type(requireField(host, "Line name"), "First");
    await waitFor(() => requireField(host, "Line name").value === "First", "the typed name");
    button(host, "Save lines").click();
    // Typed in the same tick as the click, so before the save can answer.
    type(requireField(host, "Line name"), "Second");
    await waitFor(
      () => host.textContent?.includes("Lines saved. Your later edits aren't saved yet.") ?? false,
      "the save",
    );
    expect(stored.factoryLines?.[0]?.name).toBe("First");
    expect(requireField(host, "Line name").value).toBe("Second");

    button(host, "Add line").click();
    await waitFor(
      () => !(host.textContent?.includes("Lines saved.") ?? true),
      "the notice to go, as the new line isn't saved",
    );
    unmount();
  });

  it("keeps a warning edited while its save is running", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[aria-label='In-flight warning']") !== null, "the box");
    const warning = () => requireField(host, "In-flight warning");
    type(warning(), "4");
    await waitFor(() => warning().value === "4", "the typed warning");
    button(host, "Save warning").click();
    // Typed in the same tick as the click, so before the save can answer.
    type(warning(), "5");
    await waitFor(
      () =>
        host.textContent?.includes("Warning saved. Your later edits aren't saved yet.") ?? false,
      "the save",
    );
    expect(stored.factoryInFlightWarning).toBe(4);
    expect(warning().value).toBe("5");
    unmount();
  });

  it("sends a container builder's model calls to a local server when the line says so", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const credential = () =>
      host.querySelector<HTMLSelectElement>("[aria-label='Container model credential']");
    await waitFor(() => credential() !== null, "the credential picker");
    expect(host.querySelector("[aria-label='Local model URL']")).toBeNull();
    const select = credential();
    if (!select) throw new Error("no credential picker");
    select.value = "local";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(
      () => host.querySelector("[aria-label='Local model URL']") !== null,
      "the URL field",
    );
    const url = host.querySelector<HTMLInputElement>("[aria-label='Local model URL']");
    if (!url) throw new Error("no URL field");
    type(url, "http://127.0.0.1:11434");
    await waitFor(() => url.value === "http://127.0.0.1:11434", "the typed URL");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = [...calls].reverse().find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]).toEqual({
      ...SAVED,
      containerCredential: "local",
      localModelUrl: "http://127.0.0.1:11434",
    });
    unmount();
  });

  it("saves when to split work into tickets and who approves them", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const select = (label: string) =>
      host.querySelector<HTMLSelectElement>(`[aria-label='${label}']`);
    await waitFor(() => select("Split into tickets") !== null, "the line");
    // None of these is set on the saved line.
    expect(select("Split into tickets")?.value).toBe("whenTooBig");
    expect(select("Ticket approval")?.value).toBe(SAVED.gateA);
    expect(select("Final check")?.value).toBe("on");
    expect(select("Sign-off")?.value).toBe("auto");
    for (const [label, value] of [
      ["Split into tickets", "always"],
      ["Ticket approval", "ask"],
      ["Final check", "skip"],
      ["Sign-off", "ask"],
    ] as const) {
      const field = select(label);
      if (!field) throw new Error(`no ${label}`);
      field.value = value;
      field.dispatchEvent(new Event("change", { bubbles: true }));
      await waitFor(() => select(label)?.value === value, label);
    }
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = [...calls].reverse().find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]).toEqual({
      ...SAVED,
      breakdown: "always",
      gateB: "ask",
      finalCheck: "skip",
      gateC: "ask",
    });
    unmount();
  });

  it("files tickets in Azure Boards with the project and type the user gives", async () => {
    stored.factoryLines = [SAVED];
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const field = (label: string) =>
      host.querySelector<HTMLInputElement | HTMLSelectElement>(`[aria-label='${label}']`);
    await waitFor(() => field("File tickets in") !== null, "the line");
    expect(field("File tickets in")?.value).toBe("");
    expect(field("Boards project")).toBeNull();
    const kind = field("File tickets in") as HTMLSelectElement;
    kind.value = "azureBoards";
    kind.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => field("Boards project") !== null, "the project field");
    typeInto(field("Boards project") as HTMLInputElement, "Portal");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = [...calls].reverse().find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0].tracker).toEqual({
      kind: "azureBoards",
      project: "Portal",
      itemType: "Task",
    });
    unmount();
  });

  it("shows a saved local line's URL, and drops it when the credential changes", async () => {
    stored.factoryLines = [
      { ...SAVED, containerCredential: "local", localModelUrl: "http://localhost:1234" },
    ];
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const url = () => host.querySelector<HTMLInputElement>("[aria-label='Local model URL']");
    await waitFor(() => url()?.value === "http://localhost:1234", "the saved URL");
    const select = host.querySelector<HTMLSelectElement>(
      "[aria-label='Container model credential']",
    );
    if (!select) throw new Error("no credential picker");
    select.value = "apiKey";
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => url() === null, "the URL field to go");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = [...calls].reverse().find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]?.containerCredential).toBe("apiKey");
    expect(saved.lines[0]?.localModelUrl ?? null).toBeNull();
    unmount();
  });

  it("offers host and locked builders, but not container until it can build", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(
      () => host.querySelector("[aria-label='Builder isolation']") !== null,
      "the isolation picker",
    );
    const options = [
      ...(host.querySelector<HTMLSelectElement>("[aria-label='Builder isolation']")?.options ?? []),
    ].map((o) => [o.value, o.disabled]);
    expect(options).toEqual([
      ["host", false],
      ["locked", false],
      ["container", true],
    ]);
    unmount();
  });

  it("sets up a feeder, looking a login up to its id, and saves it with the line", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const field = <T extends HTMLElement>(label: string) =>
      host.querySelector<T>(`[aria-label='${label}']`);
    await waitFor(() => field("Feed from GitHub issues") !== null, "the feeder toggle");
    field<HTMLInputElement>("Feed from GitHub issues")?.click();
    await waitFor(() => field("Author ids") !== null, "the feeder fields");
    const authors = field<HTMLInputElement>("Author ids");
    const labels = field<HTMLInputElement>("Feeder labels");
    const login = field<HTMLInputElement>("GitHub login");
    if (!authors || !labels || !login) throw new Error("no feeder fields");
    type(authors, "7, ");
    await waitFor(() => authors.value === "7, ", "the half-typed list kept as typed");
    type(labels, "factory, small");
    await waitFor(() => labels.value === "factory, small", "the labels");
    type(login, "octocat");
    await waitFor(() => login.value === "octocat", "the login");
    button(host, "Look up").click();
    await waitFor(() => authors.value === "7, 583231", "the looked-up id");
    expect(lookups).toEqual(["/api/factory/github-user-id?login=octocat"]);
    type(login, "nobody");
    await waitFor(() => login.value === "nobody", "the second login");
    button(host, "Look up").click();
    await waitFor(() => host.textContent?.includes("Not Found") ?? false, "the refusal");
    field<HTMLInputElement>("Ask before building a fed ticket")?.click();
    await waitFor(
      () => host.textContent?.includes("built without you reading them") ?? false,
      "the warning when fed tickets start on their own",
    );

    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = calls.find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]?.feeder).toEqual({
      kind: "github-issues",
      repo: "r1",
      authorIds: [7, 583231],
      keepQueued: 1,
      labels: ["factory", "small"],
    });
    expect(saved.lines[0]?.confirmFed).toBe(false);
    unmount();
  });

  it("adds a looked-up id to what was typed while the lookup ran", async () => {
    stored = {
      ...stored,
      factoryLines: [
        {
          ...SAVED,
          feeder: { kind: "github-issues", repo: "r1", authorIds: [7], keepQueued: 1, labels: [] },
        },
      ],
    };
    let release = () => {};
    lookupGate = new Promise((resolve) => {
      release = resolve;
    });
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const field = (label: string) =>
      host.querySelector<HTMLInputElement>(`[aria-label='${label}']`);
    await waitFor(() => field("Author ids")?.value === "7", "the saved feeder");
    const authors = field("Author ids");
    const login = field("GitHub login");
    if (!authors || !login) throw new Error("no feeder fields");
    type(login, "octocat");
    await waitFor(() => login.value === "octocat", "the login");
    button(host, "Look up").click();
    await waitFor(() => lookups.length === 1, "the lookup asked");
    type(authors, "7, 9");
    await waitFor(() => authors.value === "7, 9", "the id typed meanwhile");
    release();
    await waitFor(() => authors.value === "7, 9, 583231", "the looked-up id added");

    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = calls.find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]?.feeder?.authorIds).toEqual([7, 9, 583231]);
    unmount();
  });

  it("picks the feeder's repo from the line's repos and keeps queued through a cleared field", async () => {
    stored = {
      ...stored,
      factoryLines: [
        {
          ...SAVED,
          repos: ["r1", "r2"],
          feeder: { kind: "github-issues", repo: "r1", authorIds: [7], keepQueued: 2, labels: [] },
        },
      ],
    };
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const picker = () => host.querySelector<HTMLSelectElement>("[aria-label='Feeder repo']");
    await waitFor(() => (picker()?.options.length ?? 0) === 2, "both repos offered");
    const select = picker();
    if (!select) throw new Error("no picker");
    expect([...select.options].map((o) => o.textContent)).toEqual(["acme/widget", "acme/gadget"]);
    Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.call(select, "r2");
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => picker()?.value === "r2", "the second repo picked");
    const keep = host.querySelector<HTMLInputElement>("[aria-label='Keep queued']");
    if (!keep) throw new Error("no keep queued field");
    type(keep, "");
    await waitFor(() => keep.value === "", "the cleared field");

    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = calls.find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]?.feeder?.repo).toBe("r2");
    expect(saved.lines[0]?.feeder?.keepQueued).toBe(2);
    unmount();
  });

  it("asks for a repo before a line with none can feed", async () => {
    stored = { ...stored, factoryLines: [{ ...SAVED, repos: [] }] };
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(
      () => host.querySelector("[aria-label='Feed from GitHub issues']") !== null,
      "the feeder toggle",
    );
    const toggle = host.querySelector<HTMLInputElement>("[aria-label='Feed from GitHub issues']");
    expect(toggle?.disabled).toBe(true);
    expect(host.textContent).toContain("Add a repo to this line first");
    unmount();
  });

  it("turning the feeder off saves the line without one", async () => {
    stored = {
      ...stored,
      factoryLines: [
        {
          ...SAVED,
          feeder: { kind: "github-issues", repo: "r1", authorIds: [7], keepQueued: 2, labels: [] },
        },
      ],
    };
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(
      () => host.querySelector<HTMLInputElement>("[aria-label='Author ids']")?.value === "7",
      "the saved feeder",
    );
    host.querySelector<HTMLInputElement>("[aria-label='Feed from GitHub issues']")?.click();
    await waitFor(() => host.querySelector("[aria-label='Author ids']") === null, "feeder off");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = calls.find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]?.feeder).toBeNull();
    unmount();
  });

  it("deletes a line and shows the core's refusal", async () => {
    rejectWith = 'line "main" names repo r9, which isn\'t registered';
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[data-line]") !== null, "the line");
    button(host, "Delete line").click();
    await waitFor(() => host.querySelector("[data-line]") === null, "the line gone");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("isn't registered") ?? false, "the refusal");
    expect(calls.find((c) => c.command === "set_factory_lines")?.args).toEqual({ lines: [] });
    unmount();
  });

  it("saves the warning threshold, and clears it when emptied", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const field = () => host.querySelector<HTMLInputElement>("[aria-label='In-flight warning']");
    await waitFor(() => field() !== null, "the warning field");
    const input = field();
    if (!input) throw new Error("no warning field");
    type(input, "5");
    await waitFor(() => input.value === "5", "the typed threshold");
    button(host, "Save warning").click();
    await waitFor(() => host.textContent?.includes("Warning saved.") ?? false, "the save");
    expect(calls.find((c) => c.command === "set_factory_in_flight_warning")?.args).toEqual({
      value: 5,
    });
    calls.length = 0;
    type(input, "");
    await waitFor(() => input.value === "", "the emptied threshold");
    button(host, "Save warning").click();
    await waitFor(
      () => calls.some((c) => c.command === "set_factory_in_flight_warning"),
      "the clearing save",
    );
    expect(calls.find((c) => c.command === "set_factory_in_flight_warning")?.args).toEqual({
      value: null,
    });
    unmount();
  });

  it("lists a deleted repo so it can be unticked before saving", async () => {
    stored = { ...stored, factoryLines: [{ ...SAVED, repos: ["r1", "gone-repo-id"] }] };
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.textContent?.includes("missing repo") ?? false, "the missing repo");
    const missing = [...host.querySelectorAll("label")]
      .find((l) => l.textContent?.includes("missing repo"))
      ?.querySelector("input");
    missing?.click();
    await waitFor(() => !(host.textContent?.includes("missing repo") ?? true), "the untick");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = calls.find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]?.repos).toEqual(["r1"]);
    unmount();
  });

  it("warns when the checker is off and gate A is automatic", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const select = () => host.querySelector<HTMLSelectElement>("[aria-label='Criteria checker']");
    await waitFor(() => select() !== null, "the line");
    expect(host.textContent).not.toContain("whoever writes the ticket defines the spec");
    const checker = select();
    if (!checker) throw new Error("no checker select");
    checker.value = "skip";
    checker.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(
      () => host.textContent?.includes("whoever writes the ticket defines the spec") ?? false,
      "the warning",
    );
    unmount();
  });

  it("saves a line that merges its own PRs", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    const select = () => host.querySelector<HTMLSelectElement>("[aria-label='Merge']");
    await waitFor(() => select() !== null, "the line");
    const merge = select();
    if (!merge) throw new Error("no merge select");
    expect(merge.value).toBe("ask");
    merge.value = "auto";
    merge.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => host.textContent?.includes("merges it as you") ?? false, "the note");
    button(host, "Save lines").click();
    await waitFor(() => host.textContent?.includes("Lines saved.") ?? false, "the save");
    const saved = [...calls].reverse().find((c) => c.command === "set_factory_lines")?.args as {
      lines: FactoryLine[];
    };
    expect(saved.lines[0]?.merge).toBe("auto");
    unmount();
  });

  it("keeps a saved harness that is no longer offered, marked unavailable", async () => {
    stored = { ...stored, factoryLines: [{ ...SAVED, harness: "unticked" }] };
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[aria-label='Harness']") !== null, "the line");
    const select = host.querySelector<HTMLSelectElement>("[aria-label='Harness']");
    expect(select?.value).toBe("unticked");
    expect(select?.selectedOptions[0]?.textContent).toBe("unticked (unavailable)");
    unmount();
  });
});

describe("moving the factory's setup", () => {
  const CONFIG = "[aria-label='Factory config file']";
  const TO_IMPORT = "[aria-label='Factory config to import']";

  it("exports the saved lines and the picked repos, and warns about a credential", async () => {
    scanFound = "a GitHub token on line 9 of the file";
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[data-line]") !== null, "the line");
    button(host, "Export factory config").click();
    await waitFor(() => host.textContent?.includes("Make the file") ?? false, "the repos");
    button(host, "Make the file").click();
    await waitFor(() => host.querySelector(CONFIG) !== null, "the file");
    const file = JSON.parse(host.querySelector<HTMLTextAreaElement>(CONFIG)?.value ?? "");
    expect(file.lines[0].repos).toEqual(["acme/widget"]);
    expect(file.repos).toEqual([
      { repo: "acme/widget", playbooks: { ci: "Wait for CI." }, protectedPaths: ["infra"] },
    ]);
    expect(host.textContent).toContain("looks like a GitHub token on line 9 of the file");
    unmount();
  });

  it("shows what an import changes, and saves it once each loosening is ticked", async () => {
    const other = { ...SAVED, id: "other", name: "Other" };
    stored = { ...stored, factoryLines: [SAVED, other] };
    let reposChanged = 0;
    const { host, unmount } = await mountForInteraction(
      createElement(FactoryLinesSection, {
        onReposChanged: () => {
          reposChanged += 1;
        },
      }),
    );
    await waitFor(() => host.querySelector("[data-line]") !== null, "the line");
    button(host, "Import factory config").click();
    await waitFor(() => host.querySelector(TO_IMPORT) !== null, "the import form");
    typeInto(
      host.querySelector<HTMLTextAreaElement>(TO_IMPORT) as HTMLTextAreaElement,
      JSON.stringify({
        yarvisFactory: 1,
        lines: [{ ...SAVED, repos: ["acme/widget"], merge: "auto" }],
        inFlightWarning: 4,
        buildTimeoutMinutes: 120,
        repos: [
          { repo: "acme/gadget", playbooks: { tooling: "Use mise." }, protectedPaths: ["ci"] },
        ],
      }),
    );
    await waitFor(() => !button(host, "See what it changes").disabled, "the text to be read");
    button(host, "See what it changes").click();
    await waitFor(() => host.textContent?.includes("Changed line: Main") ?? false, "the changes");
    expect(host.textContent).toContain("Merge: ask → auto");
    expect(host.textContent).toContain("Use mise.");
    expect(button(host, "Import").disabled).toBe(true);
    expect(calls.some((c) => c.command.startsWith("set_factory"))).toBe(false);

    const allow = [...host.querySelectorAll("label")].find((l) =>
      l.textContent?.includes("Merges its own PRs without asking you"),
    );
    allow?.querySelector("input")?.click();
    await waitFor(() => !button(host, "Import").disabled, "the import to be allowed");
    button(host, "Import").click();
    await waitFor(() => host.textContent?.includes("Imported.") ?? false, "the import");
    expect(stored.factoryLines?.map((l) => [l.id, l.merge, l.repos])).toEqual([
      ["main", "auto", ["r1"]],
      ["other", "ask", ["r1"]],
    ]);
    expect(stored.factoryInFlightWarning).toBe(4);
    expect(repoPatches).toEqual([
      {
        id: "r2",
        patch: {
          playbooks: { ci: "Wait for CI.", tooling: "Use mise." },
          protectedPaths: ["infra", "ci"],
        },
      },
    ]);
    expect(reposChanged).toBe(1);
    unmount();
  });

  async function checkImport(host: HTMLElement, over: Record<string, unknown>) {
    await waitFor(() => host.querySelector("[data-line]") !== null, "the line");
    button(host, "Import factory config").click();
    await waitFor(() => host.querySelector(TO_IMPORT) !== null, "the import form");
    typeInto(
      host.querySelector<HTMLTextAreaElement>(TO_IMPORT) as HTMLTextAreaElement,
      JSON.stringify({
        yarvisFactory: 1,
        lines: [{ ...SAVED, name: "Renamed", repos: ["acme/widget"] }],
        inFlightWarning: null,
        buildTimeoutMinutes: 120,
        repos: [],
        ...over,
      }),
    );
    await waitFor(() => !button(host, "See what it changes").disabled, "the text to be read");
    button(host, "See what it changes").click();
    await waitFor(() => host.textContent?.includes("Changed line: Renamed") ?? false, "the plan");
  }

  it("saves nothing when something changed after it was shown", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await checkImport(host, {});
    stored = { ...stored, factoryLines: [{ ...SAVED, fixRounds: 5 }] };
    button(host, "Import").click();
    await waitFor(() => host.textContent?.includes("nothing was saved") ?? false, "the refusal");
    expect(host.textContent).toContain("PR fix rounds: 5 → 2");
    expect(calls.some((c) => c.command === "set_factory_lines")).toBe(false);
    unmount();
  });

  it("shows the lines it saved when a playbook is then refused", async () => {
    repoRejects = "too long";
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await checkImport(host, {
      repos: [{ repo: "acme/widget", playbooks: { tooling: "Use mise." }, protectedPaths: [] }],
    });
    button(host, "Import").click();
    await waitFor(() => host.textContent?.includes("too long") ?? false, "the error");
    expect(host.textContent).toContain("some of it may be saved");
    await waitFor(
      () => host.querySelector<HTMLInputElement>("[aria-label='Line name']")?.value === "Renamed",
      "the saved line",
    );
    unmount();
  });

  it("won't import over unsaved edits", async () => {
    const { host, unmount } = await mountForInteraction(createElement(FactoryLinesSection));
    await waitFor(() => host.querySelector("[data-line]") !== null, "the line");
    expect(button(host, "Import factory config").disabled).toBe(false);
    button(host, "Add line").click();
    await waitFor(() => button(host, "Import factory config").disabled, "the import to close");
    unmount();
  });
});
