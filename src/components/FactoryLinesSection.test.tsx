import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { Repo } from "../lib/repos";
import type { FactoryLine, Settings } from "../lib/settings";
import { resetCore, stubCore } from "../test/coreApi";
import { mountForInteraction, waitFor } from "../test/render";
import { resetReposApi, stubReposApi } from "../test/reposApi";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import FactoryLinesSection from "./FactoryLinesSection";

const REPOS = [
  { id: "r1", owner: "acme", repo: "widget" },
  { id: "r2", owner: "acme", repo: "gadget" },
] as Repo[];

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

stubReposApi({ listRepos: async () => REPOS });
const lookups: string[] = [];
stubSidecarApi({
  sidecarFetch: async (path: string) => {
    lookups.push(path);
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
      },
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
