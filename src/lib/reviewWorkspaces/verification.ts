import type { AgentRunStatus } from "../agentRuns";
import { ensureOk, sidecarFetch } from "../api";
import type { PrGuideGraph } from "../pr/flowDiagram";
import type { RunChoice } from "../pr/models";
import { refDisplayRepo, refNumber } from "../pr/ref";
import type { PrRef } from "../pr/types";
import type { RejectedBefore } from "./feedback";

/**
 * Client for a review PR's verification checklist: starting a run for each
 * picked section, and reading each section's latest run and newest result
 * with the report they make. Following a run live goes through
 * `lib/agentRuns`, like any other headless Claude Code run.
 */

export type Severity = "high" | "medium" | "low";

/** What the second opinion made of another check's finding. */
export interface FindingOpinion {
  verdict: "agree" | "disagree" | "unsure";
  reason: string;
  /** The code that backs the verdict. */
  path?: string;
  line?: number;
  /** That line, which the server found in the checkout. Only on a disagreement. */
  quote?: string;
  /** Set when the check that found it ran on the second opinion's model. */
  sameModel?: true;
}

/** Mirrors what the server's `verification/second_opinion.rs` adds to the check. */
export interface SecondOpinionCheck extends VerificationCheck {
  /** Findings it was given and didn't answer on. */
  unjudged: number;
  ranOn: { harness: string; model: string };
  /** The checks it judged that ran on its own model. */
  sameModelSections: ReportSection[];
  /** `outdated` counts verdicts on checks that have run again since. */
  tally: { agree: number; disagree: number; unsure: number; outdated: number };
}

export const OPINION_LABEL: Record<FindingOpinion["verdict"], string> = {
  agree: "Second opinion agrees",
  disagree: "Second opinion disagrees",
  unsure: "Second opinion is unsure",
};

/**
 * What the session that wrote the PR said to a finding before opening it. It
 * only adds to the finding: the reviewer judges the reason.
 */
export interface SessionAnswer {
  answer: "disagree";
  reason: string;
}

export const SESSION_DISAGREES_LABEL = "Coding session disagrees";

export interface VerificationFinding {
  title: string;
  detail: string;
  severity: Severity;
  /** What would put it right. Absent on older reports, which say it in `detail`. */
  fix?: string;
  path?: string;
  line?: number;
  /** The text of the line it cites, as the server found it there. */
  quote?: string;
  /** Set when the server found no line for what it quotes, so it has none. */
  noLine?: true;
  /** The other lists that reported the same problem; see `findingListLabel`. */
  alsoIn?: string[];
  /** Absent when no second opinion judged it. */
  secondOpinion?: FindingOpinion;
  /** Set when the coding session that wrote the PR disagreed with it before opening the PR. */
  sessionAnswer?: SessionAnswer;
  /** Set by the server when the second opinion's disproof or the reviewer's rejection takes it out of view. */
  folded?: true;
  /** Set by the server when the reviewer rejected it, or one like it. */
  rejectedBefore?: RejectedBefore;
}

/**
 * One check's verdict: `issues` when it has findings. With none, `pass`, or
 * `incomplete` when a command it asked for didn't run.
 */
export interface VerificationCheck {
  status: "pass" | "issues" | "incomplete";
  findings: VerificationFinding[];
  /** Why no agent ran, when the change gave the check nothing to look at. */
  notNeeded?: string;
}

/** A step a repo or playbook check's instructions gave that a read-only run couldn't take. */
export interface SkippedStep {
  step: string;
  reason: string;
}

/** A check run from instructions written for the repo, by its maintainers or by the user. */
export interface InstructedCheck extends VerificationCheck {
  skipped?: SkippedStep[];
}

/** Mirrors the server's `RepoCommandResult`: a command the repo's instructions asked for, run by Yarvis. */
export interface RepoCommand {
  argv: string[];
  why: string;
  /**
   * `not-run`: Yarvis didn't start it. `couldnt-run`: a tool or package is
   * missing or it needed the network, going by output the PR's code writes.
   */
  status: "passed" | "failed" | "not-run" | "couldnt-run";
  exitCode: number | null;
  reason: string | null;
  /** Written by the PR's code: shown as text, never as markup. */
  output: string;
}

/** The commands with no result either way, so they say nothing for the PR. */
export const commandsWithoutResult = (commands: readonly RepoCommand[] | undefined) =>
  (commands ?? []).filter((c) => c.status === "not-run" || c.status === "couldnt-run");

/** Mirrors the server's `RepoInstructions`: where the repo check's instructions came from. */
export interface RepoInstructions {
  branch: string;
  commit: string;
  files: string[];
  omitted: number;
}

/** A place in the code backing a claim: the test that proves a change, or the guard that contains it. */
export interface VerificationProof {
  text: string;
  path?: string;
  line?: number;
}

/** `severity` and `fix` are absent on a report from before concerns carried them. */
export interface VerificationConcern {
  title: string;
  detail: string;
  severity?: Severity;
  /** The change that would resolve or contain it; may be empty. */
  fix?: string;
  path?: string;
  line?: number;
  /** The text of the line it cites, as the server found it there. */
  quote?: string;
  /** Set when the server found no line for what it quotes, so it has none. */
  noLine?: true;
  /** The other lists that reported the same problem; see `findingListLabel`. */
  alsoIn?: string[];
  /** Absent when no second opinion judged it. */
  secondOpinion?: FindingOpinion;
  /** Set when the coding session that wrote the PR disagreed with it before opening the PR. */
  sessionAnswer?: SessionAnswer;
  /** Set by the server when the second opinion's disproof or the reviewer's rejection takes it out of view. */
  folded?: true;
  /** Set by the server when the reviewer rejected it, or one like it. */
  rejectedBefore?: RejectedBefore;
}

/**
 * A control that limits a risk. `addresses` is the title of the concern or
 * change it limits, empty when the agent didn't say. A report from before
 * mitigations were tied to a risk stores a bare string.
 */
export interface VerificationMitigation {
  text: string;
  addresses: string;
  path?: string;
  line?: number;
}

export const asMitigation = (m: string | VerificationMitigation): VerificationMitigation =>
  typeof m === "string" ? { text: m, addresses: "" } : m;

export type ChangeKind =
  "passive" | "reorganization" | "addition" | "removal" | "interface" | "logic";

export type ImpactBand = 1 | 2 | 3 | 4 | 5;

/** Mirrors a scored change from the server's `verify/impact.rs`. */
export interface VerificationChange {
  title: string;
  kind: ChangeKind;
  reach: "leaf" | "local" | "shared" | "core";
  evidence: "proven" | "partial" | "unproven";
  sensitive: boolean;
  /** Optional because older stored reports lack it. */
  internal?: boolean;
  count: number;
  /** What a reviewer should confirm; empty below the attention band. */
  check: string;
  /** The test that shows it works. Absent when there is none, and on older reports. */
  proof?: VerificationProof;
  /** What to add to the PR to prove or contain it; empty or absent for a proven change. */
  fix?: string;
  path?: string;
  line?: number;
  band: ImpactBand;
}

/** Mirrors the risk section's `impact`: the score of the agent's classified changes. */
export interface VerificationImpact {
  band: ImpactBand;
  /** The highest band any one change has; below `band` when volume raised it. */
  highestChangeBand: ImpactBand;
  load: number;
  raisedByVolume: number;
  /** The band with no change proven: the risk before the PR's tests count. Absent on older reports. */
  potentialBand?: ImpactBand;
  counts: Record<ChangeKind, number>;
  /** Highest band first. */
  changes: VerificationChange[];
}

/** Something in a must-read file that already looks off or unclear. */
export interface VerificationMustReadFlag {
  note: string;
  line?: number;
}

export interface VerificationMustRead {
  path: string;
  /** What the file's change does or is trying to do. Absent or empty on older reports. */
  purpose?: string;
  /** The question to answer while reading. */
  reason: string;
  /** What goes wrong if a mistake here is missed. Absent or empty on older reports. */
  why?: string;
  lines?: { start: number; end: number };
  /** Absent on a report from before must-reads carried flags. */
  flags?: VerificationMustReadFlag[];
}

/**
 * Which changed files the run's agents read, counted by the server from the
 * run's Read calls (`reviewWorkspaces/coverage.ts`), not taken from them.
 */
export interface VerificationCoverage {
  /** Files at least one check read in full. */
  examined: number;
  total: number;
  /** Lockfiles and generated, vendored or minified files whose first page was read. */
  skimmed: { path: string; kind: string }[];
  notExamined: { path: string; reason: string }[];
  /** Per check: patches it didn't read itself. */
  laneGaps: { check: string; paths: string[] }[];
}

/** Counting the coverage failed: the report stands, what it read is unknown. */
export interface UnknownCoverage {
  unknown: true;
}

export const coverageKnown = (
  c: VerificationCoverage | UnknownCoverage | undefined,
): c is VerificationCoverage => !!c && !("unknown" in c);

/** The flow the change sits in. It has no `graph` and an empty `mermaid` when there was none to draw. */
export interface VerificationFlow {
  title: string;
  explanation: string;
  /** Its steps, the changed ones marked by the server from the diff. */
  graph?: PrGuideGraph;
  /** An older report's drawing, as a Mermaid flowchart. */
  mermaid: string;
  /** An older report's drawing was over the size limit, so it was dropped. */
  tooLarge?: boolean;
}

/**
 * Whether the PR as a whole has a materially simpler way to its goal.
 * `alternative` is empty, and there is no location, unless a simpler way was
 * found. `unrated` means the agent failed to answer.
 */
export interface VerificationApproach {
  rating: "no-simpler" | "simpler" | "much-simpler" | "unrated";
  reason: string;
  alternative: string;
  path?: string;
  line?: number;
}

/** What each approach rating says, in the report and in an exported copy. */
export const APPROACH_LABEL: Record<VerificationApproach["rating"], string> = {
  "much-simpler": "A much simpler way exists",
  simpler: "A simpler way exists",
  "no-simpler": "No simpler way found",
  unrated: "Not rated",
};

export type ThemeCohesion = "core" | "supporting" | "outlier";

/** One theme of the change: a reason the code changed, and the files it touched for it. */
export interface ChangeTheme {
  title: string;
  description: string;
  risk: ThemeRisk;
  /** What breaks, and for whom, if the theme is wrong. Absent on older reports. */
  riskWhy?: string;
  /** What in the PR shows the risk is handled. Absent on older reports. */
  proofs?: VerificationProof[];
  /** What the proofs leave uncovered, as what to add. Absent on older reports. */
  unmitigated?: string;
  /** How it fits what the PR is for; an outlier isn't needed for it. */
  cohesion: ThemeCohesion;
  /** For an outlier, what to ask the author; empty otherwise. */
  question: string;
  files: { path: string; lines?: { start: number; end: number } }[];
}

/** `none` is for a theme no mistake in can hurt anyone: accurate docs, tests, a passive rename. */
export type ThemeRisk = "none" | "low" | "medium" | "high";

/** What a theme's risk is called wherever it is shown. */
export const THEME_RISK_LABEL: Record<ThemeRisk, string> = {
  high: "high risk",
  medium: "medium risk",
  low: "low risk",
  none: "no risk",
};

/** The change grouped into themes. `unmapped` lists changed files no theme names. */
export interface VerificationChangeMap {
  intent: string;
  themes: ChangeTheme[];
  unmapped: string[];
}

/** Most tickets a reviewer can name for one run; mirrors the server's `MAX_NAMED_TICKETS`. */
export const MAX_NAMED_TICKETS = 5;

export type ClaimStatus = "verified" | "partial" | "missing" | "contradicted" | "unverifiable";

/** How well a claim is backed by the code. Whether its test proves it is `proof`'s to say. */
export type ClaimSupport = "tested" | "argued" | "unverified";

export type ProofOutcome =
  "proved" | "weak" | "unchanged" | "not-proved" | "failed" | "flaky" | "couldnt-run" | "not-run";

export const PROOF_LABEL: Record<ProofOutcome, string> = {
  proved: "Proved",
  weak: "Weaker proof",
  unchanged: "Unchanged",
  "not-proved": "Not proved",
  failed: "Test fails",
  flaky: "Flaky test",
  "couldnt-run": "Couldn't run",
  "not-run": "Not run",
};

export interface ClaimProof {
  outcome: ProofOutcome;
  reason: string;
  /** False once the PR has moved past the commit it ran on; it counts for nothing then. */
  current: boolean;
}

export type WrongProof = ClaimProof & { outcome: "not-proved" | "failed" | "flaky" };

/** The proof that counts against a claim: its test ran on this head and didn't show it. */
export function wrongProof({ proof }: { proof?: ClaimProof }): WrongProof | null {
  const wrong = ["not-proved", "failed", "flaky"].includes(proof?.outcome ?? "");
  return proof?.current && wrong ? (proof as WrongProof) : null;
}

export interface VerificationClaim {
  claim: string;
  /** "title", "description", or a ticket's key. */
  source: string;
  status: ClaimStatus;
  /** Absent on a report from before the claim ledger. */
  support?: ClaimSupport;
  evidence: string;
  path?: string;
  line?: number;
  /** The test that checks it, on a `tested` claim. */
  test?: { path: string; line?: number };
  /** The test at `test` whose run could prove it. */
  proofTest?: { name: string; reason: string; slow?: boolean | null; keepsBehaviour: boolean };
  /** What running that test on the base and head showed. */
  proof?: ClaimProof;
  /** What the code does that this claim accounts for. */
  behaviours?: SeenBehaviour[];
  /**
   * For an unmet claim, the list holding a finding about the same problem
   * (see `findingListLabel`). That finding is the one drafted as a comment.
   */
  coveredBy?: string;
  /** Set when the coding session that wrote the PR disagreed with it before opening the PR. */
  sessionAnswer?: SessionAnswer;
}

/** Something the code does, from an agent that hasn't seen what the PR says. */
export interface SeenBehaviour {
  behaviour: string;
  path: string;
  line?: number;
  /** A reviewer wouldn't need to be told. */
  minor?: boolean;
}

/** The claim ledger: the PR's claims matched against what the code does. */
export interface VerificationClaims {
  items: VerificationClaim[];
  /** Unfinished work no claim covers. */
  gaps: VerificationFinding[];
  /**
   * What no claim accounts for: a place to look deeper, not a problem. Absent on
   * a report from before the claim ledger.
   */
  unclaimed?: SeenBehaviour[];
  /** Claims past the limit or passed over, any of which could cover something in `unclaimed`. */
  claimsNotMatched?: number;
  /** What the ledger missed, left out or saw too much of. */
  blindNotes?: string[];
  /** The tickets the claims run read; absent on a run that read none. */
  tickets?: { key: string; title: string; url: string }[];
  /** Tickets named but not read, and why. */
  ticketNotes?: string[];
}

/**
 * Mirrors the `report` of the server's `VerificationChecklist` (`review_workspaces/checklist.rs`):
 * each section's newest result. A section with no result is absent; with no
 * summary result, `mustRead` is empty.
 */
export interface VerificationReport {
  summary?: string;
  mustRead: VerificationMustRead[];
  changeMap?: VerificationChangeMap;
  claims?: VerificationClaims;
  risk?: {
    level: "low" | "medium" | "high";
    clientImpact: string;
    mitigations: (string | VerificationMitigation)[];
    concerns: VerificationConcern[];
    /** Absent on a report from before changes were scored, or one whose agent listed none. */
    impact?: VerificationImpact;
  };
  malice?: VerificationCheck & {
    /** What the server's fixed rules found in the diff, whatever the check decided about each. */
    tripwires?: VerificationTripwire[];
    tripwiresOmitted?: number;
  };
  security?: VerificationCheck;
  rollout?: VerificationCheck;
  externalServices?: VerificationCheck;
  tests?: VerificationCheck;
  complexity?: VerificationCheck;
  performance?: VerificationCheck;
  comments?: VerificationCheck;
  observability?: VerificationCheck;
  quality?: VerificationCheck;
  bugs?: VerificationCheck;
  improvements?: VerificationCheck;
  secondOpinion?: SecondOpinionCheck;
  repoVerify?: InstructedCheck & { instructions?: RepoInstructions; commands?: RepoCommand[] };
  playbookVerify?: InstructedCheck;
  approach?: VerificationApproach;
  flow?: VerificationFlow;
  /** Absent on a report from before coverage was counted. */
  coverage?: VerificationCoverage | UnknownCoverage;
}

/**
 * The part of the server's `VerificationSize` the tab shows: what the
 * agents won't read whole.
 */
export interface VerificationSize {
  /** Changed files with no text diff, so no patch for the agents. */
  binary: string[];
  /** Changed files whose diff is too large, so the agents see only its start. */
  truncated: string[];
  /** Lockfiles and generated, vendored or minified files, which the agents only skim. */
  skimmed: string[];
}

/** Mirrors the server's `Tripwire` (`review_workspaces/tripwires.rs`). */
export interface VerificationTripwire {
  kind: "build" | "binary" | "hidden-text" | "opaque-blob" | "test-tampering";
  path: string;
  line?: number;
  note: string;
}

/** The checks shown as one row each, in the order the report lists them. */
export const VERIFICATION_CHECKS = [
  "malice",
  "security",
  "rollout",
  "externalServices",
  "bugs",
  "tests",
  "complexity",
  "performance",
  "comments",
  "observability",
  "quality",
  "repoVerify",
  "playbookVerify",
  "improvements",
  "secondOpinion",
] as const;
export type VerificationCheckKey = (typeof VERIFICATION_CHECKS)[number];

/** What each check is called, in the report, on the diff and in drafted comments. */
export const CHECK_LABEL: Record<VerificationCheckKey, string> = {
  malice: "Malicious intent",
  security: "Security",
  rollout: "Rollout",
  externalServices: "External services",
  tests: "Test quality",
  complexity: "Complexity",
  performance: "Performance",
  comments: "Comment quality",
  observability: "Observability",
  quality: "Code quality",
  bugs: "Bugs",
  improvements: "Improvements",
  secondOpinion: "Second opinion",
  repoVerify: "Repo verification",
  playbookVerify: "Playbook verification",
};

/**
 * What the report calls each list a problem can be reported in: a check's
 * findings, unfinished work (`gaps`) or risk concerns (`concerns`). Mirrors
 * the server's `FindingList::key`, the names `alsoIn` and `coveredBy` use.
 */
export function findingListLabel(key: string | undefined): string | undefined {
  if (!key) return undefined;
  if (key === "gaps") return "Unfinished work";
  if (key === "concerns") return "Risk";
  return (VERIFICATION_CHECKS as readonly string[]).includes(key)
    ? CHECK_LABEL[key as VerificationCheckKey]
    : undefined;
}

/** Says the second opinion runs on the model of the checks named, or null when it shares none. */
export function sameModelWarning(sections: readonly ReportSection[]): string | null {
  if (sections.length === 0) return null;
  const labels = sections.map((s) => SECTION_LABEL[s]).join(", ");
  return `Same model as ${labels}, so it may share their blind spots.`;
}

/** What the second opinion made of the other checks' findings, and what it ran on, a sentence each. */
export function secondOpinionSummary(second: SecondOpinionCheck): string[] {
  const { tally, unjudged, ranOn, sameModelSections } = second;
  const lines = [
    `Ran on ${ranOn.model} with the ${ranOn.harness} harness. Of the other checks' findings, it agrees with ${tally.agree}, disagrees with ${tally.disagree} and is unsure about ${tally.unsure}.`,
  ];
  const sameModel = sameModelWarning(sameModelSections);
  if (sameModel) lines.push(sameModel);
  if (unjudged > 0) lines.push(`It gave no verdict on ${unjudged} it was given.`);
  if (tally.outdated > 0) {
    lines.push(
      `${tally.outdated} of its verdicts are about results that have been replaced since, so they aren't shown.`,
    );
  }
  return lines;
}

/** The other sections that reported a problem, by name, or "" when none did. */
export function alsoInLabels(alsoIn: string[] | undefined): string {
  return (alsoIn ?? [])
    .map(findingListLabel)
    .filter((l): l is string => !!l)
    .join(", ");
}

/**
 * The sections a reviewer can run, in report order; mirrors the server's
 * `REPORT_SECTIONS`. `summary` is the summary and must-read files.
 */
export const REPORT_SECTIONS = [
  "summary",
  "changeMap",
  "claims",
  "risk",
  ...VERIFICATION_CHECKS,
  "approach",
  "flow",
] as const;
export type ReportSection = (typeof REPORT_SECTIONS)[number];

/** What each section is called in Settings; mirrors the server's checklist labels. */
export const SECTION_LABEL: Record<ReportSection, string> = {
  summary: "Summary and must-read files",
  changeMap: "Change map",
  claims: "Claim ledger",
  risk: "Risk",
  ...CHECK_LABEL,
  approach: "Simpler approach",
  flow: "Flow diagram",
};

/** What a claim, or a report's claims, came from: the claim ledger, or the Claims check it replaced. */
export function claimsLabel(from: { support?: unknown; unclaimed?: unknown }): string {
  return from.support || from.unclaimed ? SECTION_LABEL.claims : "Claims";
}

/** What `unclaimed` can say it is. With claims left unmatched, one of them may cover it. */
export function unclaimedLabel(claims: VerificationClaims | undefined): string {
  return claims?.claimsNotMatched ? "No listed claim covers this" : "Not in the description";
}

/** The checks that follow instructions written for the repo; mirrors the server's `ReportSection::is_repo_section`. */
export const REPO_SECTIONS: readonly ReportSection[] = ["repoVerify", "playbookVerify"];

/**
 * What runs when no sections are picked, for a repo with no checks of its own
 * picked: everything but the diagram, the simpler-approach rating, whose question
 * the complexity check also asks, the second opinion, which judges the others by
 * itself once they have finished, and the repo's own checks.
 */
export const DEFAULT_SECTIONS: readonly ReportSection[] = REPORT_SECTIONS.filter(
  (s) => s !== "flow" && s !== "approach" && s !== "secondOpinion" && !REPO_SECTIONS.includes(s),
);

/**
 * Mentions as plain text: a zero-width space after the `@` keeps GitHub from
 * notifying anyone, or a bot from reading a command addressed to it.
 */
const unmention = (text: string) => text.replace(/@(?=[\w-])/g, "@\u200b");

/**
 * A finding as a review comment's text: its title, then what the report said,
 * quoted. Marked as coming from the report so a reader on the PR doesn't take
 * it for the reviewer's own words. The text is model-written from the PR's
 * code, so it is quoted and stripped of mentions, and the title is kept to one
 * line: posted under the reviewer's account, a `/approve` line or an `@bot` in
 * it would carry their authority.
 */
export function findingCommentBody(
  finding: { title: string; detail: string; severity?: Severity },
  section: string,
): string {
  const tag = finding.severity ? `${section}, ${finding.severity}` : section;
  // Every line break a renderer honours, or a lone CR could end the quote early.
  const quoted = unmention(finding.detail)
    .split(/\r\n?|\n|[\u2028\u2029]/)
    .map((line) => `> ${line}`)
    .join("\n");
  const title = unmention(finding.title).replace(/\s+/g, " ").trim();
  return `**${title}** (verification report: ${tag})\n\n${quoted}`;
}

/**
 * A finding as a comment for a coding workspace. It opens with the PR it was
 * raised on, since a workspace can have several PRs and nothing else its agent
 * reads says which.
 */
export function workspaceFindingBody(
  finding: { title: string; detail: string; severity?: Severity },
  section: string,
  pr: PrRef,
): string {
  return `Raised on PR ${refDisplayRepo(pr)}#${refNumber(pr)}\n\n${findingCommentBody(finding, section)}`;
}

/** Mirrors the server's `ChecklistRun`: a run's state, without its answer. */
export interface ChecklistRun {
  id: string;
  status: AgentRunStatus;
  /** Whether this server is running it, so its events can be followed live. */
  live: boolean;
  /** The commit it ran against. */
  headSha: string | null;
  /** True when that is the PR's head now, or nothing it read has changed since. */
  current: boolean;
  /** The commit it ran against, when nothing it read has changed since. */
  reusedFrom?: string;
  /** Set when it ran before the PR opened and read a description the PR didn't open with. */
  storyOutdated?: true;
  error: string | null;
  costUsd: number | null;
  startedAt: string;
  finishedAt: string | null;
  /** Why its answer covers only part of the change, on a result where it does. */
  incomplete?: string;
}

export type ChecklistThemeId = "understand" | "correctness" | "risk" | "maintainability" | "repo";

export interface ChecklistItem {
  section: ReportSection;
  theme: ChecklistThemeId;
  label: string;
  /** What the section checks, in a sentence. */
  description: string;
  /** The newest run that wrote this section, whatever its outcome. */
  latest: ChecklistRun | null;
  /** The newest run that answered for it: the one the report shows. */
  result: ChecklistRun | null;
}

/** Mirrors the server's `VerificationChecklist`. */
export interface VerificationChecklist {
  /** The PR's head now. */
  headSha: string | null;
  themes: readonly { id: ChecklistThemeId; label: string }[];
  /** In report order. */
  items: ChecklistItem[];
  /** Each section's newest result put together; null until any section has one. */
  report: VerificationReport | null;
  /** What the agents won't read whole. Null until the PR is ready to read. */
  size: VerificationSize | null;
  /** The tickets the reviewer named for the newest run that read tickets, to offer again. */
  namedTickets: string[];
  /** The sections the PR's repo runs when none are picked. */
  defaultSections: ReportSection[];
  /** What would stop a finding in the report from recurring, newest first. */
  prevention?: PreventionSuggestion[];
  /** What looking for those cost at this head, over every run. */
  preventionCostUsd?: number | null;
  /** Set when a session on those would run on an agent whose tools Yarvis can't limit. */
  preventionUnlimitedTools?: true;
  /** Set while the second opinion waits for the checks, or runs. */
  secondOpinionPending?: true;
  /** The newest run of the shown claims' tests. Its results are on the claims. */
  claimProof?: ClaimProofRun;
}

/** Mirrors the server's `PreventionSuggestion` (`review_workspaces/verification/prevention.rs`). */
export interface PreventionSuggestion {
  id: string;
  kind: "lint-rule" | "hook" | "test" | "custom-tool";
  change: string;
  /** The report's findings it would have caught, most severe first. */
  findings: { section: string; title: string; path: string | null; line: number | null }[];
  /** The command it joins, and the line that defines it. */
  check: { name: string; path: string; line: number };
  /** Problems on the repo's other PRs that the reviewer agreed with. */
  pastCases: { pr: PrRef; title: string; path: string | null; line: number | null }[];
  falseAlarms: { path: string; line: number }[];
  /** The reviewer sent it to a session. */
  started: boolean;
  /** The session's workspace, until it is deleted. */
  workspaceId: string | null;
}

/** Dismisses a suggestion for the whole repo: one like it isn't made again. */
export async function dismissPreventionSuggestion(id: string): Promise<void> {
  const res = await sidecarFetch(`/api/prevention-suggestions/${id}/dismiss`, { method: "POST" });
  await ensureOk(res, "dismiss the suggestion");
}

/** Opens a workspace on the PR's repo for the ticked suggestions. */
export async function startPreventionSession(
  workspaceId: string,
  prId: string,
  suggestionIds: string[],
): Promise<void> {
  const url = `/api/review-workspaces/${workspaceId}/prs/${prId}/prevention/start`;
  const res = await sidecarFetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ suggestionIds }),
  });
  await ensureOk(res, "start a session");
}

export interface ClaimProofRun {
  id: string;
  status: "running" | "succeeded" | "failed" | "cancelled";
  /** Why no test ran. */
  error: string | null;
  current: boolean;
}

const path = (workspaceId: string, prId: string) =>
  `/api/review-workspaces/${workspaceId}/prs/${prId}/verification`;

export async function verificationChecklist(
  workspaceId: string,
  prId: string,
): Promise<VerificationChecklist> {
  const res = await sidecarFetch(path(workspaceId, prId));
  await ensureOk(res, "read verification checklist");
  const checklist = (await res.json()) as VerificationChecklist;
  const { report } = checklist;
  // The server omits `mustRead` when no summary result exists; the tab treats that as an empty list.
  return report
    ? { ...checklist, report: { ...report, mustRead: report.mustRead ?? [] } }
    : checklist;
}

/** Runs the shown claims' tests on the PR's base and head. */
export async function startClaimProof(
  workspaceId: string,
  prId: string,
  body: { headSha: string; claimsRunId: string; confirmRunTests: boolean },
): Promise<{ runId: string; existing: boolean }> {
  const res = await sidecarFetch(`/api/review-workspaces/${workspaceId}/prs/${prId}/claim-proofs`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  await ensureOk(res, "run the claims' tests");
  return res.json();
}

export async function cancelClaimProof(workspaceId: string, prId: string): Promise<void> {
  const url = `/api/review-workspaces/${workspaceId}/prs/${prId}/claim-proofs/cancel`;
  await ensureOk(await sidecarFetch(url, { method: "POST" }), "stop the claims' tests");
}

export type EvidenceSeverity = "high" | "medium" | "low" | "info";

/** One thing a CI check, scanner or bot reported. Every string is theirs, so it is shown as plain text. */
export interface EvidenceEntry {
  source: string;
  title: string;
  detail: string;
  severity: EvidenceSeverity;
  path: string | null;
  line: number | null;
  url: string | null;
}

export type EvidenceId =
  "ci-checks" | "code-scanning" | "security-bots" | "coverage-bots" | "other-bots";

/** What other tools said about the PR, shown on the checklist under its theme. */
export interface EvidenceItem {
  id: EvidenceId;
  theme: ChecklistThemeId;
  label: string;
  description: string;
  summary: string;
  tone: "good" | "warn" | "bad" | "muted";
  entries: EvidenceEntry[];
  hiddenEntries: number;
  note: string | null;
}

export interface VerificationEvidence {
  /** The commit the provider reports as the PR's head, which the checks ran on. */
  headSha: string;
  items: EvidenceItem[];
}

/** The PR's CI checks, code scanning alerts and bot comments, read from its provider. */
export async function verificationEvidence(
  workspaceId: string,
  prId: string,
): Promise<VerificationEvidence> {
  const res = await sidecarFetch(`/api/review-workspaces/${workspaceId}/prs/${prId}/evidence`);
  await ensureOk(res, "read CI evidence");
  return (await res.json()) as VerificationEvidence;
}

/** Mirrors the server's `UpstackChanges` (`pr/upstack.rs`). */
export interface VerificationUpstack {
  /** This PR's head as the provider has it, which the layers' line numbers are against. */
  headSha: string | null;
  layers: {
    number: number;
    url: string;
    /** Not built on this PR's current head, so its line numbers don't match. */
    stale: boolean;
    /** `ranges` null: the layer deletes the file or its patch can't be read, so any line may have changed. */
    files: { path: string; ranges: { start: number; end: number }[] | null }[];
  }[];
  note: string | null;
}

/** What the PRs stacked directly on this one change in it. */
export async function verificationUpstack(
  workspaceId: string,
  prId: string,
): Promise<VerificationUpstack> {
  const res = await sidecarFetch(`/api/review-workspaces/${workspaceId}/prs/${prId}/upstack`);
  await ensureOk(res, "read the PRs stacked above");
  return (await res.json()) as VerificationUpstack;
}

/** How close a layer's change must be to a finding's line to count as touching it. */
const UPSTACK_NEARBY_LINES = 3;

/**
 * The layer above that changes the line a finding is on, or null. A layer
 * built on this PR's head diffs against it, so its base-side ranges are this
 * PR's head lines; a stale one's aren't, and is never matched. A finding with
 * no line counts when the layer changes the file at all.
 */
export function changedUpstack(
  upstack: VerificationUpstack | null,
  path: string | undefined,
  line: number | undefined,
): { number: number; url: string } | null {
  if (!upstack || !path) return null;
  for (const layer of upstack.layers) {
    if (layer.stale) continue;
    const file = layer.files.find((f) => f.path === path);
    if (!file) continue;
    if (file.ranges === null || line === undefined) return layer;
    const near = file.ranges.some(
      (r) => line >= r.start - UPSTACK_NEARBY_LINES && line <= r.end + UPSTACK_NEARBY_LINES,
    );
    if (near) return layer;
  }
  return null;
}

export interface StartedCheck {
  section: ReportSection;
  runId: string;
  /** True when nothing new started: a run was already going, or the last result was reused. */
  existing: boolean;
  /** Its last result is shown again, since nothing it read has changed. */
  reused?: boolean;
}

/**
 * Starts a run for each of `sections`; a section with a run already going
 * joins it, and one whose last result still holds keeps it. `failed` names the sections whose run couldn't start; it throws
 * only when none started or joined a run.
 */
export async function startVerification(
  workspaceId: string,
  prId: string,
  sections: readonly ReportSection[],
  /** Tickets for the change map and claims, as keys or links, beside the ones the PR links. */
  namedTickets: readonly string[] = [],
  /** A model or effort for every section started, over each section's setting. */
  override: RunChoice = {},
  /** The harness every section started runs with, over the setting. */
  harness?: string,
  /** Run even where nothing a section read has changed. Unset, true for one section on its own. */
  fresh?: boolean,
): Promise<{ runs: StartedCheck[]; failed: { section: ReportSection; error: string }[] }> {
  const res = await sidecarFetch(path(workspaceId, prId), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      sections,
      ...(fresh !== undefined && { fresh }),
      ...(namedTickets.length > 0 && { namedTickets }),
      ...((override.model || override.effort) && { override }),
      ...(harness && { harness }),
    }),
  });
  await ensureOk(res, "start verification checks");
  return res.json();
}
