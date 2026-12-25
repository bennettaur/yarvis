import { describe, expect, it } from "bun:test";
import type { FactoryConfig } from "./factory";
import {
  buildConfigFile,
  type CurrentConfig,
  type FactoryConfigFile,
  parseConfigFile,
  planImport,
  textsToScan,
} from "./factoryConfigFile";
import type { Repo } from "./repos";
import { type FactoryLine, newFactoryLine, type Settings } from "./settings";

const repo = (id: string, name: string, over: Partial<Repo> = {}) =>
  ({
    id,
    owner: "acme",
    repo: name,
    cloneUrl: `https://github.com/acme/${name}.git`,
    playbooks: {},
    protectedPaths: [],
    ...over,
  }) as Repo;

const line = (over: Partial<FactoryLine> = {}): FactoryLine => ({
  ...newFactoryLine([]),
  id: "main",
  name: "Main",
  repos: ["r1"],
  gateA: "ask",
  ...over,
});

const current = (over: { lines?: FactoryLine[]; repos?: Repo[] } = {}): CurrentConfig => ({
  settings: {
    factoryLines: over.lines ?? [line()],
    factoryInFlightWarning: null,
  } as Settings,
  repos: over.repos ?? [repo("r1", "widget"), repo("r2", "gadget")],
  factory: { paused: false, buildTimeoutMinutes: 120 } as FactoryConfig,
  harnessIds: ["claude"],
});

const file = (over: Partial<FactoryConfigFile> = {}): FactoryConfigFile => ({
  yarvisFactory: 1,
  lines: [],
  inFlightWarning: null,
  buildTimeoutMinutes: 120,
  repos: [],
  ...over,
});

const changed = (over: Partial<FactoryLine>, from = current()) =>
  planImport(file({ lines: [line({ repos: ["acme/widget"], ...over })] }), from);

describe("factory config file", () => {
  it("comes back unchanged on a machine whose repos have other ids", () => {
    const feeder = {
      kind: "github-issues" as const,
      repo: "r1",
      authorIds: [7],
      keepQueued: 1,
      labels: [],
    };
    const here = current({
      lines: [line({ feeder })],
      repos: [
        repo("r1", "widget", { playbooks: { tooling: "Use mise." }, protectedPaths: ["ci"] }),
        repo("r2", "gadget", { playbooks: { ci: "Not picked." } }),
      ],
    });
    const text = JSON.stringify(buildConfigFile(here, new Set(["r1"])));
    expect(text).not.toContain("Not picked.");
    const plan = planImport(
      parseConfigFile(text),
      current({ lines: [], repos: [repo("other", "widget")] }),
    );
    expect(plan.notes).toEqual([]);
    expect(plan.lines.map((l) => [l.isNew, l.line.repos, l.line.feeder?.repo])).toEqual([
      [true, ["other"], "other"],
    ]);
    expect(plan.repos.map((r) => [r.repo.id, r.playbooks, r.addedPaths])).toEqual([
      ["other", [{ key: "tooling", label: "Tooling", text: "Use mise.", replaces: false }], ["ci"]],
    ]);
  });

  it("has each playbook checked for credentials as it was written", () => {
    const here = current({ repos: [repo("r1", "widget", { playbooks: { ci: "One\nTwo" } })] });
    const built = buildConfigFile(here, new Set(["r1"]));
    expect(textsToScan(built, "{}")).toEqual([
      { place: "the CI playbook of acme/widget", text: "One\nTwo" },
      { place: "the file", text: "{}" },
    ]);
  });

  it("names an Azure repo by its organization and project too", () => {
    const azure = repo("r1", "widget", { cloneUrl: "https://dev.azure.com/org/team/_git/widget" });
    expect(buildConfigFile(current({ repos: [azure] }), new Set()).lines[0]?.repos).toEqual([
      "org/team/widget",
    ]);
  });

  it("finds nothing to do in what is already saved, whatever order its settings are in", () => {
    const { lines, repos } = changed({ inFlight: { mode: "hold", limit: 1 } });
    expect([lines, repos]).toEqual([[], []]);
  });

  it("asks about each thing that lets the factory do more", () => {
    const strict = line({
      gateB: "ask",
      gateC: "ask",
      builderIsolation: "locked",
      feeder: {
        kind: "github-issues",
        repo: "r1",
        authorIds: [7],
        keepQueued: 1,
        labels: ["ready"],
      },
    });
    const loose = {
      merge: "auto" as const,
      gateA: "auto" as const,
      gateB: "auto" as const,
      gateC: "auto" as const,
      criteriaReview: "skip" as const,
      finalCheck: "skip" as const,
      confirmFed: false,
      builderIsolation: "host" as const,
      harness: "other",
      feeder: {
        kind: "github-issues" as const,
        repo: "acme/widget",
        authorIds: [7, 9],
        keepQueued: 1,
        labels: [],
      },
    };
    const from = { ...current({ lines: [strict] }), harnessIds: ["claude", "other"] };
    expect(changed(loose, from).lines[0]?.loosens).toEqual([
      "Merges its own PRs without asking you",
      "Builds without you approving the criteria (gate A)",
      "Builds a split into tickets without you approving it (gate B)",
      "Ends a run with several tickets without your sign-off (gate C)",
      "Skips the criteria checker",
      "Skips the final check of the merged code",
      "Builds issues it was fed without asking you first",
      'Starts its builders with the "other" harness',
      "Isolates its builders less: host",
      "Is fed issues by GitHub user 9",
      'Is fed issues without the "ready" label',
    ]);
  });

  it("asks before a line builds in another repo or sends its model calls elsewhere", () => {
    const plan = changed({
      repos: ["acme/widget", "acme/gadget"],
      localModelUrl: "http://127.0.0.1:11434",
    });
    expect(plan.lines[0]?.loosens).toEqual([
      "Also builds in acme/gadget",
      "Sends its builders' model calls to http://127.0.0.1:11434",
    ]);
  });

  it("asks about a gate the file leaves out, since that turns it off", () => {
    const bare = { ...line({ repos: ["acme/widget"] }), gateA: undefined } as unknown;
    const plan = planImport(file({ lines: [bare as FactoryLine] }), current());
    expect(plan.lines[0]?.loosens).toEqual([
      "Builds without you approving the criteria (gate A)",
      "Builds a split into tickets without you approving it (gate B)",
    ]);
  });

  it("doesn't ask about a change that only tightens a line", () => {
    const plan = changed({ gateC: "ask", inFlight: { limit: 2, mode: "hold" } });
    expect(plan.lines[0]?.loosens).toEqual([]);
    expect(plan.lines[0]?.changes).toEqual(["Builds at once: 1 → 2", "Sign-off: auto → ask"]);
  });

  it("says what it can't bring over", () => {
    const plan = planImport(
      file({
        lines: [
          line({ id: "a", name: "A", repos: ["acme/gone"] }),
          line({ id: "b", name: "B", repos: ["acme/widget", "acme/gone"], harness: "pi" }),
        ],
        repos: [{ repo: "acme/gone", playbooks: {}, protectedPaths: [] }],
      }),
      current(),
    );
    expect(plan.lines.map((l) => [l.line.id, l.line.repos, l.line.harness])).toEqual([
      ["b", ["r1"], "claude"],
    ]);
    expect(plan.notes).toEqual([
      'The line "A" is left out: none of its repos are registered here.',
      'The line "B" gets the built-in harness: "pi" isn\'t set up here, or the assistant may not start it.',
      "acme/gone isn't registered here. Add it under Repositories, then import again.",
    ]);
  });

  it("refuses invisible characters and files it can't read", () => {
    const withText = (text: string) =>
      JSON.stringify(
        file({ repos: [{ repo: "acme/widget", playbooks: { ci: text }, protectedPaths: [] }] }),
      );
    expect(() => parseConfigFile(withText("Run\u200B it"))).toThrow('"ci" holds invisible');
    expect(parseConfigFile(withText("Run it\n\tthen stop")).repos).toHaveLength(1);
    expect(() => parseConfigFile("{")).toThrow("isn't valid JSON");
    const twice = [line({ repos: [] }), line({ repos: [] })];
    for (const wrong of [
      {},
      { ...file(), yarvisFactory: 2 },
      { ...file(), lines: [{ id: "a" }] },
      { ...file(), lines: twice },
      { ...file(), lines: [{ ...line({ repos: [] }), merge: { auto: null } }] },
      { ...file(), lines: [{ ...line({ repos: [] }), confirmFed: 0 }] },
      { ...file(), repos: [{ repo: "a/b", playbooks: { nope: "x" }, protectedPaths: [] }] },
    ]) {
      expect(() => parseConfigFile(JSON.stringify(wrong))).toThrow("can read");
    }
  });
});
