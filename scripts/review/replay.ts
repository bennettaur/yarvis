#!/usr/bin/env bun
/**
 * Runs PR verification again on a set of past PRs, so a change to the checks
 * can be compared before and after. The set, the runs and the answers they are
 * compared with stay in the Yarvis database; this only prints them.
 *
 *   bun run review:replay candidates          past PRs to pick from
 *   bun run review:replay add <pr> <head>     put one in the set (remove, list)
 *   bun run review:replay run [--label x]     run the set, once you say yes to the cost
 *   bun run review:replay compare <a> <b>     two runs of the set side by side
 *
 * Everything but `compare` is `yarvis-server replay`, built from this checkout,
 * so the checks that run are this checkout's. A run is labelled with its commit
 * unless told otherwise.
 */

import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import {
  type PageItem,
  reviewPage,
  VERDICT_LABEL,
  type Verdict,
} from "../../src/lib/reviewWorkspaces/reviewPage.ts";
import type {
  ChecklistItem,
  EvidenceItem,
  ReportSection,
  Severity,
  VerificationMustRead,
  VerificationReport,
} from "../../src/lib/reviewWorkspaces/verification.ts";
import { run } from "../verify/exec.ts";

/** A problem the user already judged. Mirrors the server's `Known`. */
export interface Known {
  title: string;
  path: string | null;
  line: number | null;
  agreed: boolean;
}

export interface ReplaySetup {
  sections: ReportSection[];
  secondOpinion: boolean;
  /** A hash of the repo's playbook text, when a section follows it. */
  playbook: string | null;
}

export interface ReplaySide {
  report: VerificationReport | null;
  items: ChecklistItem[];
  costUsd: number;
  runSeconds: number;
  /** The harness, model and effort each answered section ran on. */
  models: Partial<Record<ReportSection, string>>;
  /** The user's settings its runs started with: more than one when they changed partway. */
  setups: ReplaySetup[];
  /** For each known problem, whether this replay reported it. */
  reported: boolean[];
  /** For each known problem, whether the second opinion folded every copy it reported. */
  folded: boolean[];
  unjudged: number;
}

export interface ReplayedPr {
  refKey: string;
  headSha: string;
  known: Known[];
  /** Answers not in `known`: no side ran the check they are about. */
  leftOut: number;
  /** One per label; null when the PR wasn't replayed under it. */
  sides: (ReplaySide | null)[];
}

/** What `yarvis-server replay results` prints. */
export interface ReplayComparison {
  labels: string[];
  prs: ReplayedPr[];
}

export interface SideFacts {
  verdicts: Partial<Record<Verdict, number>>;
  severities: Record<Severity, number>;
  /** Known problems it reported, of those there are. */
  agreed: [number, number];
  rejected: [number, number];
  /** Findings the second opinion folded out of view. They aren't in `severities`. */
  disproved: number;
  /** Known problems the user agreed with that it folded: what says whether folding is safe. */
  foldedWrongly: number;
  unjudged: number;
  /** What the code does that no claim covers; null for a report from before the claim ledger. */
  unclaimed: number | null;
  wordsInView: number;
  wordsFolded: number;
  runSeconds: number;
  costUsd: number;
}

/**
 * A replay has no CI results, and the page can't say ready without them. Both
 * sides count as passed, so only what the checks said moves the verdict.
 */
const CI_PASSED: EvidenceItem = {
  id: "ci-checks",
  theme: "correctness",
  label: "CI checks",
  description: "",
  summary: "passed",
  tone: "good",
  entries: [],
  hiddenEntries: 0,
  note: null,
};

const words = (...texts: (string | null | undefined)[]) =>
  texts.join(" ").split(/\s+/).filter(Boolean).length;

const itemWords = (item: PageItem) =>
  words(
    item.badge,
    item.title,
    ...item.details.flatMap((d) => [d.label, d.text]),
    ...item.claims.map((c) => c.claim),
  );

const readWords = (read: VerificationMustRead) =>
  words(read.purpose, read.reason, ...(read.flags ?? []).map((f) => f.note));

const sum = (values: number[]) => values.reduce((a, b) => a + b, 0);

/** What the review page would show for one side, counted. */
export function factsOf(side: ReplaySide, pr: ReplayedPr): SideFacts {
  const { report } = side;
  const page = reviewPage({
    // The server leaves `mustRead` out when the summary has no answer.
    report: report && { ...report, mustRead: report.mustRead ?? [] },
    evidence: [CI_PASSED],
    items: side.items,
    headSha: pr.headSha,
  });
  const listed = [...page.needsAnswer, ...page.low, ...page.followUps, ...page.rejected];
  const folded = [...page.low, ...page.followUps, ...page.rejected, ...page.disproved];
  const severities = { high: 0, medium: 0, low: 0 };
  for (const item of listed) severities[item.severity]++;
  const known = (agreed: boolean): [number, number] => {
    const all = pr.known.flatMap((k, i) => (k.agreed === agreed ? [side.reported[i]] : []));
    return [all.filter(Boolean).length, all.length];
  };
  return {
    verdicts: { [page.verdict]: 1 },
    severities,
    agreed: known(true),
    rejected: known(false),
    disproved: page.disproved.length,
    foldedWrongly: pr.known.filter((k, i) => k.agreed && side.folded[i]).length,
    unjudged: side.unjudged,
    unclaimed: report?.claims?.unclaimed?.length ?? null,
    wordsInView:
      words(page.intent, ...page.notCovered.map((n) => n.text)) +
      sum(page.needsAnswer.map(itemWords)) +
      sum(page.reads.map(readWords)),
    wordsFolded:
      sum(folded.map(itemWords)) +
      sum(page.moreReads.map((m) => readWords(m.entry))) +
      words(...page.claims.flatMap((c) => [c.claim, c.evidence])) +
      words(...page.unclaimed.map((u) => u.behaviour)),
    runSeconds: side.runSeconds,
    costUsd: side.costUsd,
  };
}

function add(a: SideFacts, b: SideFacts): SideFacts {
  const verdicts = { ...a.verdicts };
  for (const [verdict, n] of Object.entries(b.verdicts) as [Verdict, number][]) {
    verdicts[verdict] = (verdicts[verdict] ?? 0) + n;
  }
  return {
    verdicts,
    severities: {
      high: a.severities.high + b.severities.high,
      medium: a.severities.medium + b.severities.medium,
      low: a.severities.low + b.severities.low,
    },
    agreed: [a.agreed[0] + b.agreed[0], a.agreed[1] + b.agreed[1]],
    rejected: [a.rejected[0] + b.rejected[0], a.rejected[1] + b.rejected[1]],
    disproved: a.disproved + b.disproved,
    foldedWrongly: a.foldedWrongly + b.foldedWrongly,
    unjudged: a.unjudged + b.unjudged,
    unclaimed:
      a.unclaimed === null && b.unclaimed === null ? null : (a.unclaimed ?? 0) + (b.unclaimed ?? 0),
    wordsInView: a.wordsInView + b.wordsInView,
    wordsFolded: a.wordsFolded + b.wordsFolded,
    runSeconds: a.runSeconds + b.runSeconds,
    costUsd: a.costUsd + b.costUsd,
  };
}

function verdictText(verdicts: SideFacts["verdicts"]): string {
  const given = (Object.entries(verdicts) as [Verdict, number][]).map(
    ([verdict, n]) => [VERDICT_LABEL[verdict], n] as const,
  );
  if (given.length === 1 && given[0][1] === 1) return given[0][0];
  return given.map(([label, n]) => `${n} ${label.toLowerCase()}`).join(", ");
}

const ROWS: [string, (f: SideFacts) => string][] = [
  ["Verdict", (f) => verdictText(f.verdicts)],
  ["Problems", ({ severities: s }) => `${s.high} high, ${s.medium} medium, ${s.low} low`],
  ["You agreed, found", (f) => `${f.agreed[0]} of ${f.agreed[1]}`],
  ["You rejected, raised", (f) => `${f.rejected[0]} of ${f.rejected[1]}`],
  ["Folded as disproved", (f) => String(f.disproved)],
  ["You agreed, folded", (f) => String(f.foldedWrongly)],
  ["Not judged yet", (f) => String(f.unjudged)],
  ["Not covered by a claim", (f) => String(f.unclaimed ?? "-")],
  ["Words in view", (f) => `${f.wordsInView} (+${f.wordsFolded} folded)`],
  ["Agent time", (f) => `${Math.round(f.runSeconds / 60)} min`],
  ["Cost", (f) => `$${f.costUsd.toFixed(2)}`],
];

function table(labels: string[], sides: SideFacts[]): string[] {
  const rows = [["", ...labels], ...ROWS.map(([name, text]) => [name, ...sides.map(text)])];
  const widths = rows[0].map((_, column) => Math.max(...rows.map((r) => r[column].length)));
  return rows.map((r) => `  ${r.map((cell, i) => cell.padEnd(widths[i])).join("  ")}`.trimEnd());
}

/** Models and PR authors wrote these, and a terminal acts on control characters. */
const oneLine = (text: string) => text.replace(/\p{C}+/gu, " ");

const place = (k: Known) => (k.path ? ` (${k.path}${k.line ? `:${k.line}` : ""})` : "");

/** What stops a PR's two sides from being like for like. */
function gaps(labels: string[], sides: ReplaySide[]): string[] {
  const answered = sides.map((s) => new Set(s.items.filter((i) => i.result).map((i) => i.section)));
  const every = [...new Set(sides.flatMap((s) => s.items.map((i) => i.section)))];
  return labels.flatMap((label, i) => {
    const missing = every.filter((section) => !answered[i].has(section));
    const partly = sides[i].items.flatMap(({ section, result }) =>
      result?.incomplete ? [`${section} (${result.incomplete})`] : [],
    );
    return [
      ...(missing.length > 0 ? [`  No answer in ${label}: ${missing.join(", ")}`] : []),
      ...(partly.length > 0 ? [`  Incomplete in ${label}: ${partly.join(", ")}`] : []),
    ];
  });
}

/** The user's settings that weren't the same on both sides, so may explain a difference too. */
function setupChanges(labels: string[], sides: ReplaySide[]): string[] {
  const lines: string[] = [];
  const compare = (what: string, values: string[]) => {
    if (new Set(values).size > 1) {
      const each = labels.map((label, i) => `${values[i]} in ${label}`);
      lines.push(`  Also different, ${what}: ${each.join(", ")}`);
    }
  };
  for (const [i, label] of labels.entries()) {
    if (sides[i].setups.length > 1) lines.push(`  Settings changed partway through ${label}`);
  }
  // Newest first, so this is what each side ended on.
  const setups = sides.flatMap((s) => s.setups.slice(0, 1));
  if (setups.length === sides.length) {
    const checks = (s: ReplaySetup) => s.sections.filter((section) => section !== "secondOpinion");
    compare(
      "checks",
      setups.map((s) => checks(s).join(" ") || "none"),
    );
    compare(
      "second opinion",
      setups.map((s) => (s.secondOpinion ? "on" : "off")),
    );
    compare(
      "playbook",
      setups.map((s) => s.playbook?.slice(0, 8) ?? "none"),
    );
  }
  const shared = Object.keys(sides[0].models) as ReportSection[];
  for (const section of shared.filter((key) => sides.every((s) => s.models[key]))) {
    compare(
      `${section} model`,
      sides.map((s) => s.models[section] ?? ""),
    );
  }
  return lines;
}

/** The comparison as plain text: each PR, then every PR both sides ran. */
export function compareText({ labels, prs }: ReplayComparison): string {
  const lines: string[] = [];
  const totals: SideFacts[][] = [];
  const skipped: string[] = [];
  let withGaps = 0;
  for (const pr of prs) {
    const name = `${pr.refKey} at ${pr.headSha.slice(0, 12)}`;
    const sides = pr.sides.filter((s) => s !== null);
    if (sides.length < labels.length) {
      const without = labels.filter((_, i) => !pr.sides[i]);
      skipped.push(`${name}: not run as ${without.join(" or ")}`);
      continue;
    }
    const facts = sides.map((side) => factsOf(side, pr));
    totals.push(facts);
    const missing = gaps(labels, sides);
    if (missing.length > 0) withGaps++;
    lines.push(name, ...table(labels, facts), ...missing, ...setupChanges(labels, sides));
    if (pr.leftOut > 0) {
      lines.push(`  Your answers left out, as neither run could match them: ${pr.leftOut}`);
    }
    for (const [i, label] of labels.entries()) {
      for (const [k, known] of pr.known.entries()) {
        if (known.agreed && !sides[i].reported[k]) {
          lines.push(`  Missed in ${label}: ${oneLine(known.title + place(known))}`);
        }
        if (known.agreed && sides[i].folded[k]) {
          lines.push(`  Folded wrongly in ${label}: ${oneLine(known.title + place(known))}`);
        }
      }
    }
    lines.push("");
  }
  if (totals.length > 1) {
    const total = labels.map((_, i) => totals.map((facts) => facts[i]).reduce(add));
    const incomplete = withGaps > 0 ? `, ${withGaps} with gaps` : "";
    lines.push(`All ${totals.length} PRs${incomplete}`, ...table(labels, total), "");
  }
  if (totals.length === 0) lines.push("No PR in the set was run under both labels.", "");
  if (skipped.length > 0) lines.push("Left out:", ...skipped.map((s) => `  ${s}`), "");
  return lines.join("\n").trimEnd();
}

const ROOT = resolve(import.meta.dir, "../..");

function server(args: string[]): string[] {
  const manifest = resolve(ROOT, "server/Cargo.toml");
  const build = ["run", "--quiet", "--manifest-path", manifest, "-p", "yarvis-server"];
  return [...build, "--bin", "yarvis-server", "--", "replay", ...args];
}

/** The commit the checks are built from, marked when there are changes on top of it. */
function commit(): string {
  const args = ["describe", "--always", "--dirty", "--abbrev=12", "--exclude", "*"];
  return run("git", args, { cwd: ROOT }).stdout.trim();
}

const USAGE = `usage: bun run review:replay candidates
       bun run review:replay list
       bun run review:replay add <pr> <head>
       bun run review:replay remove <pr> <head>
       bun run review:replay run [--label <label>]
       bun run review:replay compare <label> <label>`;

/** The words for `yarvis-server replay`, or null when they aren't a command here. */
export function serverArgs([command, ...rest]: string[], commit: () => string): string[] | null {
  const words = { candidates: 0, list: 0, add: 2, remove: 2, compare: 2 }[command];
  if (command === "run" && rest.length === 0) return ["run", "--label", commit()];
  if (command === "run" && rest.length === 2 && rest[0] === "--label") return [command, ...rest];
  if (words !== rest.length) return null;
  return [command === "compare" ? "results" : command, ...rest];
}

function main(args: string[]): number {
  const words = serverArgs(args, commit);
  if (!words) {
    console.error(USAGE);
    return 2;
  }
  // The server stops its checks and tidies up on either; wait for that.
  process.on("SIGINT", () => {});
  process.on("SIGHUP", () => {});
  if (args[0] === "compare") {
    const child = spawnSync("cargo", server(words), {
      encoding: "utf8",
      maxBuffer: 256 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    });
    if (child.status !== 0) return child.status ?? 1;
    console.log(compareText(JSON.parse(child.stdout) as ReplayComparison));
    return 0;
  }
  return spawnSync("cargo", server(words), { stdio: "inherit" }).status ?? 1;
}

if (import.meta.main) process.exit(main(process.argv.slice(2)));
