import { type FactoryConfig, saveFactoryConfig, type TextToScan } from "./factory";
import { showInvisible } from "./hiddenText";
import {
  PLAYBOOK_FIELDS,
  parseRepoRemote,
  type Repo,
  type RepoPlaybooks,
  updateRepo,
} from "./repos";
import {
  BUILTIN_HARNESS_ID,
  type BuilderIsolation,
  type FactoryLine,
  newFactoryLine,
  type Settings,
  setFactoryInFlightWarning,
  setFactoryLines,
} from "./settings";

/** The factory's setup as one file, to move it to another machine. */
export interface FactoryConfigFile {
  yarvisFactory: 1;
  /** As in Settings, with each repo as its [`repoKey`]: ids differ per machine. */
  lines: FactoryLine[];
  inFlightWarning: number | null;
  buildTimeoutMinutes: number;
  repos: { repo: string; playbooks: RepoPlaybooks; protectedPaths: string[] }[];
}

/** What an import is compared with, and changes. */
export interface CurrentConfig {
  settings: Settings;
  repos: Repo[];
  factory: FactoryConfig;
  /** The harnesses a line may name. */
  harnessIds: string[];
}

/** A repo by its place at its provider, which is the same on every machine. */
export function repoKey(repo: Repo): string {
  const remote = parseRepoRemote(repo.cloneUrl);
  return remote?.provider === "azure"
    ? `${remote.org}/${remote.project}/${remote.repo}`
    : `${repo.owner}/${repo.repo}`;
}

/** The file, with the playbooks and protected paths of the `picked` repo ids. */
export function buildConfigFile(
  { settings, repos, factory }: Omit<CurrentConfig, "harnessIds">,
  picked: ReadonlySet<string>,
): FactoryConfigFile {
  const keys = new Map(repos.map((r) => [r.id, repoKey(r)]));
  return {
    yarvisFactory: 1,
    lines: (settings.factoryLines ?? []).map((line) => {
      const feederRepo = line.feeder && keys.get(line.feeder.repo);
      return {
        ...line,
        repos: line.repos.flatMap((id) => keys.get(id) ?? []),
        feeder: line.feeder && feederRepo ? { ...line.feeder, repo: feederRepo } : null,
      };
    }),
    inFlightWarning: settings.factoryInFlightWarning,
    buildTimeoutMinutes: factory.buildTimeoutMinutes,
    repos: repos
      .filter((r) => picked.has(r.id))
      .map((r) => ({
        repo: repoKey(r),
        playbooks: r.playbooks,
        protectedPaths: r.protectedPaths,
      })),
  };
}

/** What to look for credentials in: each playbook as the user wrote it, since
 *  JSON escapes its line breaks, then the file for everything else. */
export function textsToScan(file: FactoryConfigFile, text: string): TextToScan[] {
  const playbooks = file.repos.flatMap(({ repo, playbooks }) =>
    PLAYBOOK_FIELDS.flatMap(({ key, label }) => {
      const written = playbooks[key];
      return written ? [{ place: `the ${label} playbook of ${repo}`, text: written }] : [];
    }),
  );
  return [...playbooks, { place: "the file", text }];
}

const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v);
const isStrings = (v: unknown): v is string[] =>
  Array.isArray(v) && v.every((s) => typeof s === "string");

/** Two entries for one thing would both be shown, but only one saved. */
const isUnique = (keys: string[]) => new Set(keys).size === keys.length;

const PLAYBOOK_KEYS: ReadonlySet<string> = new Set(PLAYBOOK_FIELDS.map((f) => f.key));

/** Settings the server takes as one word. It also reads `{"auto": null}` as
 *  `auto`, which the comparison wouldn't, so only the word itself is let in. */
const ONE_WORD: (keyof FactoryLine)[] = [
  "priority",
  "merge",
  "onVague",
  "gateA",
  "breakdown",
  "gateB",
  "criteriaReview",
  "finalCheck",
  "gateC",
  "builderIsolation",
  "containerCredential",
  "localModelUrl",
];

function isLine(v: unknown): boolean {
  if (!isRecord(v) || !isStrings(v.repos)) return false;
  if (![v.id, v.name, v.harness].every((s) => typeof s === "string")) return false;
  if (!ONE_WORD.every((key) => (v[key] ?? null) === null || typeof v[key] === "string")) {
    return false;
  }
  if (!isRecord(v.inFlight) || typeof v.inFlight.mode !== "string") return false;
  if (v.confirmFed !== undefined && typeof v.confirmFed !== "boolean") return false;
  const feeder = v.feeder ?? null;
  return (
    feeder === null ||
    (isRecord(feeder) &&
      typeof feeder.repo === "string" &&
      Array.isArray(feeder.authorIds) &&
      (feeder.labels === undefined || isStrings(feeder.labels)))
  );
}

function isRepoEntry(v: unknown): boolean {
  return (
    isRecord(v) &&
    typeof v.repo === "string" &&
    isStrings(v.protectedPaths) &&
    isRecord(v.playbooks) &&
    Object.entries(v.playbooks).every(
      ([key, text]) => PLAYBOOK_KEYS.has(key) && typeof text === "string",
    )
  );
}

/**
 * Reads a file someone may have handed the user. The core checks each line's
 * values when it is saved, so this checks only what the comparison reads. It
 * refuses invisible characters anywhere, since the user has to see what a
 * playbook tells their builders.
 */
export function parseConfigFile(text: string): FactoryConfigFile {
  let hidden: string | null = null;
  let file: unknown;
  try {
    file = JSON.parse(text, (key, value) => {
      for (const s of [key, value]) {
        if (typeof s === "string" && showInvisible(s) !== s) hidden ??= key;
      }
      return value;
    });
  } catch {
    throw new Error("This isn't a factory config file: it isn't valid JSON.");
  }
  if (hidden !== null) {
    throw new Error(
      `"${showInvisible(hidden)}" holds invisible characters, so what you see isn't all it says. Nothing was imported.`,
    );
  }
  if (
    !isRecord(file) ||
    file.yarvisFactory !== 1 ||
    !Array.isArray(file.lines) ||
    !file.lines.every(isLine) ||
    !Array.isArray(file.repos) ||
    !file.repos.every(isRepoEntry) ||
    !isUnique(file.lines.map((l) => l.id)) ||
    !isUnique(file.repos.map((r) => r.repo.toLowerCase())) ||
    typeof file.buildTimeoutMinutes !== "number" ||
    !(file.inFlightWarning === null || typeof file.inFlightWarning === "number")
  ) {
    throw new Error("This isn't a factory config file this version of Yarvis can read.");
  }
  return file as unknown as FactoryConfigFile;
}

export interface LineImport {
  line: FactoryLine;
  isNew: boolean;
  /** Each setting that differs, as "setting: before → after", named as in Settings. */
  changes: string[];
  /** What the change lets the factory do that it couldn't, each to be confirmed. */
  loosens: string[];
}

export interface RepoImport {
  repo: Repo;
  /** The prompts that differ, in full. */
  playbooks: { key: string; label: string; text: string; replaces: boolean }[];
  addedPaths: string[];
}

export interface ConfigImport {
  lines: LineImport[];
  repos: RepoImport[];
  inFlightWarning: number | null;
  buildTimeoutMinutes: number | null;
  /** What the file has that can't be imported here as it is, and why. */
  notes: string[];
}

/** A line with the server's defaults for what it leaves out, so leaving a
 *  gate out of the file reads as what it does. */
function withDefaults(line: FactoryLine) {
  return {
    ...line,
    breakdown: line.breakdown ?? "whenTooBig",
    gateA: line.gateA ?? "auto",
    gateB: line.gateB ?? line.gateA ?? "auto",
    gateC: line.gateC ?? "auto",
    criteriaReview: line.criteriaReview ?? "on",
    finalCheck: line.finalCheck ?? "on",
    confirmFed: line.confirmFed ?? true,
    onVague: line.onVague ?? "stop",
    maxQuestionRounds: line.maxQuestionRounds ?? 3,
    criteriaReviewRounds: line.criteriaReviewRounds ?? 2,
    fixRounds: line.fixRounds ?? 2,
    builderIsolation: line.builderIsolation ?? "host",
    containerCredential: line.containerCredential ?? "apiKey",
    feeder: line.feeder ?? null,
    tracker: line.tracker ?? null,
    localModelUrl: line.localModelUrl ?? null,
  };
}

const ISOLATION_ORDER: BuilderIsolation[] = ["host", "locked", "container"];

function loosened(beforeLine: FactoryLine, afterLine: FactoryLine): string[] {
  const before = withDefaults(beforeLine);
  const after = withDefaults(afterLine);
  const found: string[] = [];
  const drops = <K extends keyof typeof before>(key: K, to: (typeof before)[K], says: string) => {
    if (before[key] !== to && after[key] === to) found.push(says);
  };
  drops("merge", "auto", "Merges its own PRs without asking you");
  drops("gateA", "auto", "Builds without you approving the criteria (gate A)");
  drops("gateB", "auto", "Builds a split into tickets without you approving it (gate B)");
  drops("gateC", "auto", "Ends a run with several tickets without your sign-off (gate C)");
  drops("criteriaReview", "skip", "Skips the criteria checker");
  drops("finalCheck", "skip", "Skips the final check of the merged code");
  drops("confirmFed", false, "Builds issues it was fed without asking you first");
  if (after.harness !== before.harness) {
    found.push(`Starts its builders with the "${after.harness}" harness`);
  }
  if (
    ISOLATION_ORDER.indexOf(after.builderIsolation) <
    ISOLATION_ORDER.indexOf(before.builderIsolation)
  ) {
    found.push(`Isolates its builders less: ${after.builderIsolation}`);
  }
  if (after.localModelUrl && after.localModelUrl !== before.localModelUrl) {
    found.push(`Sends its builders' model calls to ${after.localModelUrl}`);
  }
  if (after.feeder) {
    const was = before.feeder?.repo === after.feeder.repo ? before.feeder : null;
    for (const id of after.feeder.authorIds) {
      if (!was?.authorIds.includes(id)) found.push(`Is fed issues by GitHub user ${id}`);
    }
    for (const label of was?.labels ?? []) {
      if (!after.feeder.labels?.includes(label)) {
        found.push(`Is fed issues without the "${label}" label`);
      }
    }
  }
  return found;
}

const LINE_LABELS: Record<string, string> = {
  name: "Name",
  priority: "Priority",
  repos: "Repos",
  harness: "Harness",
  merge: "Merge",
  maxQuestionRounds: "Questions the planner may ask",
  onVague: "Too vague to build",
  gateA: "Criteria approval",
  breakdown: "Split into tickets",
  gateB: "Ticket approval",
  finalCheck: "Final check",
  gateC: "Sign-off",
  tracker: "File tickets in",
  criteriaReview: "Criteria checker",
  criteriaReviewRounds: "Checker rounds",
  fixRounds: "PR fix rounds",
  confirmFed: "Ask before building a fed ticket",
  builderIsolation: "Builder isolation",
  containerCredential: "Container model credential",
  localModelUrl: "Local model URL",
};

function showValue(value: unknown): string {
  if (value === null || value === undefined || value === "") return "none";
  if (Array.isArray(value)) return value.map(showValue).join(", ") || "none";
  if (isRecord(value)) {
    return Object.keys(value)
      .sort()
      .map((key) => `${key} ${showValue(value[key])}`)
      .join(", ");
  }
  return String(value);
}

/** A line's settings under the names the user knows. A setting this version
 *  doesn't know keeps the file's name for it, so nothing is left unshown. */
function describeLine(line: FactoryLine, repoName: (id: string) => string): Map<string, string> {
  const { inFlight, feeder, repos, id: _, ...rest } = withDefaults(line);
  const settings: [string, unknown][] = [
    ["Repos", repos.map(repoName)],
    ["Builds at once", inFlight?.limit],
    ["At the limit", inFlight?.mode],
    ["Fed issues from", feeder && repoName(feeder.repo)],
    ["Fed issues by GitHub users", feeder?.authorIds],
    ["Fed issues labelled", feeder?.labels],
    ["Fed issues kept queued", feeder?.keepQueued],
    ...Object.entries(rest).map(([key, v]): [string, unknown] => [LINE_LABELS[key] ?? key, v]),
  ];
  return new Map(settings.map(([label, value]) => [label, showValue(value)]));
}

/** What importing `file` would change here. Lines and playbooks the file
 *  doesn't mention stay as they are, and no protected path is removed. */
export function planImport(file: FactoryConfigFile, current: CurrentConfig): ConfigImport {
  const notes: string[] = [];
  const byKey = new Map(current.repos.map((r) => [repoKey(r).toLowerCase(), r]));
  const find = (key: string) => byKey.get(key.toLowerCase());
  const nameOf = new Map(current.repos.map((r) => [r.id, repoKey(r)]));
  const missing = new Set<string>();
  const saved = current.settings.factoryLines ?? [];

  const lines: LineImport[] = [];
  for (const raw of file.lines) {
    const repos = raw.repos.flatMap((key) => {
      const repo = find(key);
      if (!repo) missing.add(key);
      return repo ? [repo.id] : [];
    });
    if (repos.length === 0) {
      notes.push(`The line "${raw.name}" is left out: none of its repos are registered here.`);
      continue;
    }
    const feederRepo = raw.feeder ? find(raw.feeder.repo) : undefined;
    if (raw.feeder && !feederRepo) {
      notes.push(
        `The line "${raw.name}" gets no feeder: ${raw.feeder.repo} isn't registered here.`,
      );
    }
    const known = current.harnessIds.includes(raw.harness);
    if (!known) {
      notes.push(
        `The line "${raw.name}" gets the built-in harness: "${raw.harness}" isn't set up here, or the assistant may not start it.`,
      );
    }
    const line: FactoryLine = {
      ...raw,
      repos,
      harness: known ? raw.harness : BUILTIN_HARNESS_ID,
      feeder: raw.feeder && feederRepo ? { ...raw.feeder, repo: feederRepo.id } : null,
    };
    const before = saved.find((l) => l.id === line.id);
    const from = before ?? { ...newFactoryLine([]), id: line.id };
    const repoName = (id: string) => nameOf.get(id) ?? id;
    const was = describeLine(from, repoName);
    const now = describeLine(line, repoName);
    const changes = [...new Set([...was.keys(), ...now.keys()])].flatMap((label) => {
      const [a, b] = [was.get(label) ?? "none", now.get(label) ?? "none"];
      return a === b ? [] : [before ? `${label}: ${a} → ${b}` : `${label}: ${b}`];
    });
    if (before && changes.length === 0) continue;
    const added = before ? repos.filter((id) => !before.repos.includes(id)) : [];
    const loosens = [
      ...added.map((id) => `Also builds in ${repoName(id)}`),
      ...loosened(from, line),
    ];
    lines.push({ line, isNew: !before, changes, loosens });
  }

  const repos: RepoImport[] = [];
  for (const entry of file.repos) {
    const repo = find(entry.repo);
    if (!repo) {
      missing.add(entry.repo);
      continue;
    }
    const playbooks = PLAYBOOK_FIELDS.flatMap(({ key, label }) => {
      const text = entry.playbooks[key];
      const had = repo.playbooks[key];
      return text?.trim() && text !== had ? [{ key, label, text, replaces: Boolean(had) }] : [];
    });
    const addedPaths = entry.protectedPaths.filter((p) => !repo.protectedPaths.includes(p));
    if (playbooks.length || addedPaths.length) repos.push({ repo, playbooks, addedPaths });
  }
  for (const key of missing) {
    notes.push(`${key} isn't registered here. Add it under Repositories, then import again.`);
  }

  const differs = (next: number | null, now: number | null) => (next === now ? null : next);
  return {
    lines,
    repos,
    inFlightWarning: differs(file.inFlightWarning, current.settings.factoryInFlightWarning),
    buildTimeoutMinutes: differs(file.buildTimeoutMinutes, current.factory.buildTimeoutMinutes),
    notes,
  };
}

/**
 * Saves what the user confirmed. Lines go first: the core checks them most
 * strictly, and refuses the whole list before anything else is written. A
 * failure after that leaves part of it saved, and importing again saves the rest.
 */
export async function applyImport(plan: ConfigImport, current: CurrentConfig): Promise<void> {
  if (plan.lines.length) {
    const next = new Map(plan.lines.map((l) => [l.line.id, l.line]));
    const kept = (current.settings.factoryLines ?? []).map((l) => {
      const replacement = next.get(l.id) ?? l;
      next.delete(l.id);
      return replacement;
    });
    await setFactoryLines([...kept, ...next.values()]);
  }
  if (plan.inFlightWarning !== null) {
    await setFactoryInFlightWarning(plan.inFlightWarning);
  }
  if (plan.buildTimeoutMinutes !== null) {
    await saveFactoryConfig({ ...current.factory, buildTimeoutMinutes: plan.buildTimeoutMinutes });
  }
  for (const { repo, playbooks, addedPaths } of plan.repos) {
    await updateRepo(repo.id, {
      playbooks: {
        ...repo.playbooks,
        ...Object.fromEntries(playbooks.map((p) => [p.key, p.text])),
      },
      protectedPaths: [...repo.protectedPaths, ...addedPaths],
    });
  }
}
