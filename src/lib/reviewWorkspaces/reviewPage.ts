/**
 * What the review page shows and in what order, from the verification report,
 * the checklist and CI. Every problem lands in one place: "Needs an answer",
 * or one counted fold. The Mac app is to follow the same rules, so they live
 * here, apart from the components.
 *
 * What may be folded is a safety rule. Malicious-intent and security findings,
 * and anything that keeps the verdict from being ready, always stay in view,
 * and a rejection doesn't change that. The one exception is what the server
 * marked `folded`: a low or medium finding the second opinion disproved or the
 * reviewer rejected, on this run or an earlier one.
 */

import {
  type Assessment,
  assessReview,
  FOLLOW_UP_CHECKS,
  HIGH_IMPACT_BAND,
  isRequiredCheck,
  type Suggestion,
  withFix,
} from "./decision";
import type {
  FeedbackItem,
  FeedbackKind,
  FeedbackRating,
  FeedbackVerdict,
  RejectedBefore,
} from "./feedback";
import { currentMutationSummary, type MutationRun } from "./mutation";
import {
  APPROACH_LABEL,
  CHECK_LABEL,
  type ChangeTheme,
  type ChecklistItem,
  type ClaimStatus,
  type ClaimSupport,
  claimsLabel,
  commandsWithoutResult,
  coverageKnown,
  type EvidenceEntry,
  type EvidenceItem,
  type FindingOpinion,
  findingListLabel,
  type ImpactBand,
  PROOF_LABEL,
  type PreventionSuggestion,
  type RepoCommand,
  type ReportSection,
  SECTION_LABEL,
  type SeenBehaviour,
  type SessionAnswer,
  type Severity,
  unclaimedLabel,
  VERIFICATION_CHECKS,
  type VerificationApproach,
  type VerificationChange,
  type VerificationClaim,
  type VerificationConcern,
  type VerificationFinding,
  type VerificationImpact,
  type VerificationMustRead,
  type VerificationReport,
  type VerificationUpstack,
  wrongProof,
} from "./verification";

/** Most must-reads shown before the rest fold away. */
const MAX_READS = 4;

/** How close two lines must be to be about the same place; the server's `NEARBY_LINES`. */
const NEARBY_LINES = 3;

/** The server's note on a provider that never has alerts; every other note is a gap. */
const NO_SCANNING_NOTE = "This provider has no code scanning alerts.";

/** The title the server gives a check whose agent never answered (`CHECK_FAILED_TITLE`). */
const CHECK_FAILED_TITLE = "Check did not complete";

export type Verdict = "changes_needed" | "ready" | "read_first" | "unknown";

export const VERDICT_LABEL: Record<Verdict, string> = {
  changes_needed: "Changes needed",
  ready: "Ready",
  read_first: "No issues, worth a read",
  unknown: "Can't tell yet",
};

const VERDICT_FOR: Record<Suggestion, Verdict> = {
  request_changes: "changes_needed",
  approve: "ready",
  read_first: "read_first",
  review_deeper: "unknown",
  run_checks: "unknown",
};

export const CLAIM_LABEL: Record<ClaimStatus, string> = {
  verified: "Verified",
  partial: "Partial",
  missing: "Missing",
  contradicted: "Contradicted",
  unverifiable: "Can't tell",
};

const SUPPORT_LABEL: Record<ClaimSupport, string> = {
  tested: "Tested",
  argued: "Argued",
  unverified: "Unverified",
};

/** What a claim's test showed on this commit. */
export const proofOutcome = ({ proof }: VerificationClaim) =>
  proof?.current ? proof.outcome : undefined;

/** What a claim's badge says: how well it is backed when it holds, else what is wrong with it. */
export function claimBadge(claim: VerificationClaim): string {
  const { status, support } = claim;
  const outcome = proofOutcome(claim);
  if (outcome === "proved" || outcome === "weak" || outcome === "unchanged") {
    return PROOF_LABEL[outcome];
  }
  if (!support || status === "missing") return CLAIM_LABEL[status];
  if (status === "partial" || (status === "contradicted" && support === "unverified")) {
    return `${CLAIM_LABEL[status]}, ${SUPPORT_LABEL[support].toLowerCase()}`;
  }
  return status === "contradicted" ? CLAIM_LABEL.contradicted : SUPPORT_LABEL[support];
}

/** How many claims there are of each kind, as in "2 tested, 1 partial". */
export function claimCounts(claims: readonly VerificationClaim[]): string {
  const counts = new Map<string, number>();
  for (const c of claims) {
    const label = (isUnmetClaim(c.status) ? CLAIM_LABEL[c.status] : claimBadge(c)).toLowerCase();
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
  return [...counts].map(([label, n]) => `${n} ${label}`).join(", ");
}

/** Claims a reviewer may want to raise with the author: the code doesn't do what was said. */
export const isUnmetClaim = (status: ClaimStatus) =>
  status === "partial" || status === "missing" || status === "contradicted";

const isSimplerWay = (rating: VerificationApproach["rating"]) =>
  rating === "simpler" || rating === "much-simpler";

/** What the reviewer's feedback, posts and follow-up questions on an item are about. */
export interface ItemTarget {
  section: ReportSection;
  /** The run it came from, when that isn't the one that wrote `section`. */
  runId?: string;
  /** How the section is named on a posted comment and in a follow-up question. */
  sectionLabel: string;
  kind: FeedbackKind;
  /** Its title, path and line key the saved feedback, so they must not change. */
  item: FeedbackItem & { severity?: Severity };
  /** Where a comment or question goes, when that isn't the item's own line. */
  place?: { path: string; line?: number };
  lines?: { start: number; end: number };
  canPost: boolean;
  /** A risk the reviewer accepts, rather than a finding they agree with. */
  risk?: boolean;
  ratings?: readonly FeedbackRating[];
}

/** What an item was made from, for the parts only that kind has. */
export type ItemSource =
  | { kind: "finding" }
  | { kind: "concern"; concern: VerificationConcern }
  | { kind: "claim" }
  | { kind: "theme"; theme: ChangeTheme }
  | { kind: "approach" }
  | { kind: "evidence"; from: EvidenceItem["id"]; entry: EvidenceEntry | null }
  | { kind: "risk"; changes: VerificationChange[] }
  | { kind: "mutation"; run: MutationRun };

export interface PageItem {
  id: string;
  /** Drives the order and the colour; `badge` is what is shown. */
  severity: Severity;
  badge: string;
  title: string;
  /** What goes wrong, then the fix. */
  details: { label?: string; text: string }[];
  path?: string;
  line?: number;
  /** The server didn't find the code it quotes, so it names no line. */
  noLine?: true;
  /** The checks that reported it, by name. */
  foundBy: string[];
  /** False when its check last answered at an older commit, whose lines may have moved. */
  current: boolean;
  opinion?: FindingOpinion;
  /** Why the coding session that wrote the PR disagreed. */
  sessionAnswer?: SessionAnswer;
  /** The second opinion's disproof or the reviewer's rejection took it out of view. */
  folded?: true;
  rejectedBefore?: RejectedBefore;
  /** Whether tests cover the place, where the risk check scored a change there. */
  tests?: string;
  /** Unmet claims about this same problem. */
  claims: VerificationClaim[];
  source: ItemSource;
  /** What would stop this kind of problem from recurring. */
  prevention?: PreventionSuggestion;
  /** Absent for what CI, a scanner or mutation testing said. */
  target?: ItemTarget;
}

/** Something the checks didn't look at, or an answer that doesn't hold for this commit. */
export interface NotCovered {
  id: string;
  text: string;
  /** Files it is about, each with why when known. */
  files?: { path: string; reason?: string }[];
}

/** One thing keeping the verdict from ready: something found, or what checks or CI didn't clear. */
export interface VerdictReason {
  kind: "found" | "checks" | "ci";
  /** Counts, or what CI said: the section names each one. */
  text: string;
  /** The section that lists what it counts; absent when the text already says it all. */
  listedIn?: "needsAnswer" | "notCovered";
}

export interface ReviewPage {
  verdict: Verdict;
  /** Why the verdict isn't ready; empty when it is. */
  reasons: VerdictReason[];
  assessment: Assessment;
  ci: { text: string; tone: EvidenceItem["tone"] };
  /** Which commit the checks ran at; empty when `reasons` says it all. */
  ranAt: string;
  intent?: string;
  /** Whether any check has a result, whatever its commit. */
  anyResult: boolean;
  /** Checks with a result for the PR's head, of the ones that can run. */
  ran: number;
  total: number;
  /** The checks whose answer is for the PR's head; only these can post or be asked about. */
  currentSections: ReadonlySet<ReportSection>;
  /** The checks that are out of date only because the PR's description changed. */
  storyOutdatedSections: ReadonlySet<ReportSection>;
  /** Problems to settle before approving, worst first. */
  needsAnswer: PageItem[];
  /** Those with something that looks off come first. */
  reads: VerificationMustRead[];
  /** Past the first few, then those whose lines a problem above is already about. */
  moreReads: { entry: VerificationMustRead; raisedAbove: boolean }[];
  notCovered: NotCovered[];
  low: PageItem[];
  followUps: PageItem[];
  /** Disproved by the second opinion: they don't count towards the verdict. */
  disproved: PageItem[];
  /** Rejected by the reviewer, on this run or an earlier one, where that may fold them. */
  rejected: PageItem[];
  /** The rest of the claims: verified, can't tell, and unmet ones shown on a problem above. */
  claims: VerificationClaim[];
  /** What the code does that no claim covers, and what to call it. It never affects the verdict. */
  unclaimed: SeenBehaviour[];
  unclaimedLabel: string;
  /** Every theme but the outliers, which are problems above. */
  themes: ChangeTheme[];
}

export interface ReviewPageInput {
  report: VerificationReport | null;
  /** CI and scanner results for the PR's head; null when there are none for it. */
  evidence: readonly EvidenceItem[] | null;
  /** Why `evidence` is null, or what else to say about reading it. */
  evidenceNote?: string | null;
  items: readonly ChecklistItem[];
  /** The checks the repo runs by default. */
  defaultSections?: readonly ReportSection[];
  headSha: string | null;
  mutation?: MutationRun | null;
  upstack?: VerificationUpstack | null;
  prevention?: readonly PreventionSuggestion[];
  /** The reviewer's saved verdict on an item. */
  verdictOn?: (target: ItemTarget) => FeedbackVerdict | null | undefined;
}

const SEVERITY_RATINGS = ["low", "medium", "high"] as const;
const RISK_RATINGS = ["none", "low", "medium", "high"] as const;

type Risk = NonNullable<VerificationReport["risk"]>;

/** The risk level a band alone implies; copies the server's (`review_workspaces/verification/report.rs`). */
export const LEVEL_FOR_BAND: Record<ImpactBand, Risk["level"]> = {
  1: "low",
  2: "low",
  3: "medium",
  4: "high",
  5: "high",
};
const RANK: Record<Severity, number> = { high: 0, medium: 1, low: 2 };

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
const short = (sha: string | null | undefined) => (sha ? sha.slice(0, 7) : "an unknown commit");

const near = (a: { path?: string; line?: number }, b: { path?: string; line?: number }) =>
  !!a.path &&
  a.path === b.path &&
  !!a.line &&
  !!b.line &&
  Math.abs(a.line - b.line) <= NEARBY_LINES;

/** The one of `places` nearest `at`, among those about the same place. */
function nearest<T extends { path?: string; line?: number }>(
  places: readonly T[],
  at: { path?: string; line?: number },
): T | undefined {
  const distance = (p: T) => Math.abs((p.line ?? 0) - (at.line ?? 0));
  return places
    .filter((p) => near(p, at))
    .reduce<T | undefined>(
      (best, p) => (best && distance(best) <= distance(p) ? best : p),
      undefined,
    );
}

/** What a theme's post says: the question for an outlier, else what the proofs leave uncovered. */
function themePostText(theme: ChangeTheme): string {
  if (theme.question) return theme.question;
  if (theme.unmitigated) {
    return [theme.riskWhy, `Not covered: ${theme.unmitigated}`].filter(Boolean).join("\n");
  }
  return theme.riskWhy || theme.description;
}

export function themeTarget(theme: ChangeTheme): ItemTarget {
  const first = theme.files[0];
  return {
    section: "changeMap",
    sectionLabel: SECTION_LABEL.changeMap,
    kind: "theme",
    item: {
      title: theme.title,
      detail: themePostText(theme),
      rating: theme.risk,
      path: first?.path,
      line: first ? (first.lines?.start ?? 1) : undefined,
    },
    lines: first?.lines,
    // Worth posting only when there is something to ask or add. The page shows
    // what's not covered only for a theme with a risk.
    canPost: !!theme.question || (theme.risk !== "none" && !!theme.unmitigated),
    risk: theme.risk !== "none",
    ratings: RISK_RATINGS,
  };
}

export function claimTarget(c: VerificationClaim): ItemTarget {
  const wrong = wrongProof(c);
  return {
    section: "claims",
    sectionLabel: `${claimsLabel(c)}: ${(wrong ? PROOF_LABEL[wrong.outcome] : CLAIM_LABEL[c.status]).toLowerCase()}`,
    kind: "claim",
    item: {
      title: c.claim,
      detail: wrong?.reason ?? c.evidence,
      rating: c.status,
      path: c.path,
      line: c.line,
    },
    place: wrong ? c.test : undefined,
    canPost: isUnmetClaim(c.status) || !!wrong,
  };
}

/** `label` is what the report calls it ({@link unclaimedLabel}). */
export function unclaimedTarget(u: SeenBehaviour, label: string): ItemTarget {
  return {
    section: "claims",
    sectionLabel: label,
    kind: "unclaimed",
    item: {
      title: u.behaviour,
      detail: `${label}.`,
      path: u.path,
      line: u.line,
    },
    canPost: true,
  };
}

export function changeTarget(c: VerificationChange): ItemTarget {
  return {
    section: "risk",
    sectionLabel: "Impact",
    kind: "change",
    item: {
      title: c.title,
      detail: [c.check, c.fix ? `To prove it: ${c.fix}` : ""].filter(Boolean).join("\n"),
      rating: `${c.band}/5`,
      path: c.path,
      line: c.line,
    },
    // Worth posting only when it says what to add.
    canPost: !!c.fix,
    risk: true,
  };
}

export function approachTarget(approach: VerificationApproach): ItemTarget {
  return {
    section: "approach",
    sectionLabel: SECTION_LABEL.approach,
    kind: "approach",
    item: {
      title: APPROACH_LABEL[approach.rating],
      detail: [approach.reason, approach.alternative].filter(Boolean).join(" "),
      path: approach.path,
      line: approach.line,
    },
    canPost: isSimplerWay(approach.rating),
  };
}

/** The titles below key saved feedback, so the level, score or result goes in `rating` instead. */
export function riskLevelTarget(risk: Risk): ItemTarget {
  return {
    section: "risk",
    sectionLabel: SECTION_LABEL.risk,
    kind: "riskLevel",
    item: { title: "Overall risk level", detail: risk.clientImpact, rating: risk.level },
    canPost: false,
    ratings: SEVERITY_RATINGS,
  };
}

export function impactTarget(risk: Risk, impact: VerificationImpact): ItemTarget {
  return {
    section: "risk",
    sectionLabel: "Impact",
    kind: "impact",
    item: { title: "Impact score", detail: risk.clientImpact, rating: `${impact.band}/5` },
    canPost: false,
    ratings: SEVERITY_RATINGS.filter((r) => r !== LEVEL_FOR_BAND[impact.band]),
  };
}

/** Null until a pass has a result for the PR's head. */
export function mutationTarget(run: MutationRun | null): ItemTarget | null {
  const summary = currentMutationSummary(run);
  if (!run || !summary) return null;
  const { verdict, killed, survived, uncovered, valid } = summary;
  return {
    section: "tests",
    runId: run.id,
    sectionLabel: "Mutation testing",
    kind: "mutation",
    item: {
      title: "Mutation testing",
      detail: `Of ${valid} mutants scored, ${killed} caught and ${survived} missed; ${uncovered} in code no test runs.`,
      rating: verdict,
    },
    canPost: false,
  };
}

/**
 * The suggested verdict. The label is in its title, and so its key, so what
 * was said about one verdict doesn't show beside another. No single run writes
 * it, so the caller picks which current `section` to file it under.
 */
export function verdictTarget(
  { verdict, reasons, assessment }: Pick<ReviewPage, "verdict" | "reasons" | "assessment">,
  section: ReportSection,
): ItemTarget {
  const { blockers, concerns, notRun } = assessment;
  const said: [string, readonly string[]][] = [
    // Counts and names first, since claims run long.
    ["Why", reasons.map((r) => r.text)],
    ["Not run on this commit", notRun],
    ["Needs changes for", blockers],
    ["Needs a closer look for", concerns],
  ];
  return {
    section,
    sectionLabel: "Suggested verdict",
    kind: "verdict",
    item: {
      title: VERDICT_LABEL[verdict],
      detail: said
        .filter(([, list]) => list.length > 0)
        .map(([label, list]) => `${label}: ${list.join("; ")}.`)
        .join(" "),
      rating: verdict,
    },
    canPost: false,
  };
}

const SAFETY_CHECKS: ReadonlySet<string> = new Set(["malice", "security"]);

/** Whether a malicious-intent or security check reported it, itself or as the same problem. */
const isSafety = (section: ReportSection, alsoIn?: string[]) =>
  SAFETY_CHECKS.has(section) || (alsoIn ?? []).some((key) => SAFETY_CHECKS.has(key));

/** The server's own note that part of a check never answered, not a claim about the code. */
const isFailedCheck = (f: { title: string; severity?: Severity; path?: string }) =>
  f.title === CHECK_FAILED_TITLE && !f.path && (f.severity ?? "low") === "low";

type UnplacedItem = Omit<PageItem, "id" | "claims">;
type Fold = "low" | "followUps" | "disproved" | "rejected";

/** A finding, gap or concern: the same shape on the page whichever list it was in. */
function problem(
  f: (VerificationFinding | VerificationConcern) & { severity?: Severity },
  target: ItemTarget,
  foundBy: string,
  current: boolean,
  source: ItemSource,
): UnplacedItem {
  return {
    // A concern from before they carried a severity reads as medium, as in `draftComments`.
    severity: f.severity ?? "medium",
    badge: f.severity ?? "unrated",
    title: f.title,
    details: [
      ...(f.detail ? [{ text: f.detail }] : []),
      ...("fix" in f && f.fix ? [{ label: "Suggested fix:", text: f.fix }] : []),
    ],
    path: f.path,
    line: f.line,
    noLine: f.noLine,
    foundBy: [foundBy, ...(f.alsoIn ?? []).map(findingListLabel).filter((l): l is string => !!l)],
    current,
    opinion: f.secondOpinion,
    sessionAnswer: f.sessionAnswer,
    folded: f.folded,
    rejectedBefore: f.rejectedBefore,
    source,
    target,
  };
}

const TESTS_TEXT: Record<VerificationChange["evidence"], string> = {
  unproven: "No test runs these lines.",
  partial: "Tests run only part of this.",
  proven: "A test covers this change.",
};

/** What CI, a scanner or a bot reported that needs an answer, and what it left out. */
function evidenceProblems(evidence: readonly EvidenceItem[]): UnplacedItem[] {
  const drafts: UnplacedItem[] = [];
  const add = (item: EvidenceItem, entry: EvidenceEntry | null, draft: Partial<UnplacedItem>) =>
    drafts.push({
      severity: entry?.severity === "info" ? "low" : (entry?.severity ?? "medium"),
      badge: entry?.severity ?? "unread",
      title: entry?.title ?? "",
      details: entry?.detail ? [{ text: entry.detail }] : [],
      path: entry?.path ?? undefined,
      line: entry?.line ?? undefined,
      foundBy: [entry && !entry.title.startsWith(entry.source) ? entry.source : item.label],
      current: true,
      source: { kind: "evidence", from: item.id, entry },
      ...draft,
    });
  for (const item of evidence) {
    if (item.id === "ci-checks") {
      const failing = item.entries.filter((e) => e.severity === "high" && !e.path);
      const annotated = (severity: EvidenceEntry["severity"]) =>
        item.entries.filter((e) => e.severity === severity && e.path);
      if (item.tone === "bad") {
        // A failing check's annotations are left out: they are on the PR's lines.
        const shown = failing.length > 0 ? failing : annotated("high");
        for (const e of shown) add(item, e, { badge: "failing" });
        if (shown.length === 0) {
          add(item, null, { severity: "high", badge: "failing", title: `CI: ${item.summary}` });
        }
      } else if (item.tone === "warn") {
        const warnings = annotated("medium");
        add(item, null, {
          badge: "warnings",
          title:
            warnings.length > 0
              ? `CI left ${plural(warnings.length, "warning", "warnings")}, listed under Checks and scores`
              : `CI: ${item.summary}`,
          path: warnings[0]?.path ?? undefined,
          line: warnings[0]?.line ?? undefined,
        });
      }
      if (item.tone !== "bad") continue;
    } else if (item.id === "code-scanning" || item.id === "security-bots") {
      for (const e of item.entries) add(item, e, {});
    } else continue;
    if (item.hiddenEntries > 0) {
      add(item, null, {
        title: `${item.label}: ${item.hiddenEntries} more not shown here; read them on the PR.`,
      });
    }
  }
  return drafts;
}

/** Sections by the reason they share, so ten failed checks read as one line. */
function grouped(items: readonly ChecklistItem[], reason: (i: ChecklistItem) => string) {
  const groups = new Map<string, string[]>();
  for (const i of items) {
    const key = reason(i);
    groups.set(key, [...(groups.get(key) ?? []), i.label]);
  }
  return [...groups].map(([why, labels]) => ({ why, labels: labels.join(", ") }));
}

/** CI checks without a result: still running, cancelled or unknown. */
const unfinishedCi = (ci: EvidenceItem) =>
  ci.entries.filter((e) => !e.path && (e.severity === "low" || e.severity === "info"));

/** What CI and the scanners couldn't say, which a clean tally would hide. */
function evidenceGaps(evidence: readonly EvidenceItem[]): string[] {
  const gaps: string[] = [];
  for (const item of evidence) {
    if (item.note && item.note !== NO_SCANNING_NOTE) gaps.push(`${item.label}: ${item.note}`);
    if (item.id !== "ci-checks") continue;
    const unfinished = unfinishedCi(item);
    if (unfinished.length > 0) {
      gaps.push(`CI checks without a result: ${unfinished.map((e) => e.title).join(", ")}.`);
    } else if (item.tone === "muted" && item.entries.length > 0) {
      gaps.push("CI left notices, so it isn't counted as clean; see Checks and scores.");
    }
    if (item.tone !== "bad" && item.hiddenEntries > 0) {
      gaps.push(`CI checks: ${item.hiddenEntries} more not shown here; read them on the PR.`);
    }
  }
  return gaps;
}

/** Why a check's own answer is incomplete, naming the commands that gave no result. */
function incompleteWhy(report: VerificationReport | null, section: ReportSection): string | null {
  const key = VERIFICATION_CHECKS.find((k) => k === section);
  if (!key) return null;
  const unrun = key === "repoVerify" ? commandsWithoutResult(report?.repoVerify?.commands) : [];
  if (unrun.length === 0) {
    // With every command run, one failed, and what it found shows under another check.
    return report?.[key]?.status === "incomplete"
      ? " Not every command passed; see Checks and scores."
      : null;
  }
  const named = (status: RepoCommand["status"], label: string) => {
    const commands = unrun.filter((c) => c.status === status).map((c) => c.argv.join(" "));
    return commands.length > 0 ? ` ${label}: ${commands.join(", ")}.` : "";
  };
  return `${named("couldnt-run", "Couldn't run")}${named("not-run", "Not run")} See why under Checks and scores.`;
}

function notCoveredBy(
  input: ReviewPageInput,
  assessment: Assessment,
  failedSections: ReadonlySet<ReportSection>,
) {
  const { report, evidence, items, mutation, evidenceNote, headSha, defaultSections = [] } = input;
  const gaps: NotCovered[] = [];
  const add = (text: string, files?: NotCovered["files"]) =>
    gaps.push({ id: `${gaps.length}:${text}`, text, ...(files && { files }) });

  const running = items.filter((i) => i.latest?.status === "running");
  const failed = items.filter(
    (i) => i.latest?.status === "failed" || i.latest?.status === "cancelled",
  );
  const missing = items.filter(
    (i) =>
      // The verdict waits on some checks a repo may not have picked.
      (defaultSections.includes(i.section) || assessment.notRun.includes(i.label)) &&
      !i.result &&
      !running.includes(i) &&
      !failed.includes(i),
  );
  if (running.length > 0) add(`Still running: ${running.map((i) => i.label).join(", ")}.`);
  if (items.length > 0 && items.every((i) => !i.latest && !i.result)) {
    add("No check has run on this PR yet.");
  } else if (missing.length > 0) {
    add(`Never run: ${missing.map((i) => i.label).join(", ")}.`);
  }
  for (const { why, labels } of grouped(failed, (i) =>
    i.latest?.status === "failed"
      ? `Last run failed${i.latest.error ? ` (${i.latest.error})` : ""}`
      : "Last run cancelled",
  )) {
    add(`${why}: ${labels}.`);
  }
  const outdated = items.filter((i) => i.result && !i.result.current);
  const readOlderDescription = outdated.filter((i) => i.result?.storyOutdated);
  if (readOlderDescription.length > 0) {
    add(
      `Read an older description of the PR: ${readOlderDescription.map((i) => i.label).join(", ")}.`,
    );
  }
  const older = outdated.filter((i) => !i.result?.storyOutdated);
  for (const { why, labels } of grouped(older, (i) => short(i.result?.headSha))) {
    add(`Checked at ${why}, but the PR is now at ${short(headSha)}: ${labels}.`);
  }

  const coverage = report?.coverage;
  const laneGaps = coverageKnown(coverage) ? [...coverage.laneGaps] : [];
  // Checks whose unrun commands are named with their other gap, so neither repeats.
  const saidWith = new Set<ReportSection>();
  for (const i of items) {
    const reason =
      i.result?.incomplete ?? (failedSections.has(i.section) ? "part of it failed" : null);
    if (!reason) continue;
    const at = laneGaps.findIndex((g) => g.check === i.label);
    const [gap] = at < 0 ? [] : laneGaps.splice(at, 1);
    saidWith.add(i.section);
    add(
      `${i.label} is incomplete: ${reason}.${incompleteWhy(report, i.section) ?? ""}`,
      gap?.paths.map((path) => ({ path })),
    );
  }
  if (coverageKnown(coverage)) {
    if (coverage.notExamined.length > 0) {
      add(
        `No check read ${coverage.notExamined.length} of the ${plural(coverage.total, "changed file", "changed files")}. Review ${coverage.notExamined.length === 1 ? "it" : "them"} yourself.`,
        coverage.notExamined,
      );
    }
    for (const gap of laneGaps) {
      add(
        `Not examined by ${gap.check}: ${plural(gap.paths.length, "file", "files")}.`,
        gap.paths.map((path) => ({ path })),
      );
    }
  } else if (coverage) {
    add(
      "Yarvis couldn't count which files the checks read, so this report may not cover every changed file.",
    );
  } else if (report) {
    add("This report doesn't record which files its checks read. Re-run it to find out.");
  }
  const map = report?.changeMap;
  if (map && map.themes.length === 0 && map.unmapped.length > 0) {
    add("The change map grouped no files, so it says nothing about unrelated changes.");
  }
  if (report?.approach?.rating === "unrated") {
    add(`Simpler approach not rated: ${report.approach.reason}`);
  }
  for (const key of ["repoVerify", "playbookVerify"] as const) {
    const skipped = report?.[key]?.skipped?.length ?? 0;
    if (skipped > 0) {
      add(
        `${CHECK_LABEL[key]}: ${plural(skipped, "step", "steps")} left for you, listed under Checks and scores.`,
      );
    }
  }
  for (const key of VERIFICATION_CHECKS) {
    const why = saidWith.has(key) ? null : incompleteWhy(report, key);
    if (why) add(`${CHECK_LABEL[key]} is incomplete.${why}`);
  }
  if (mutation?.isCurrentHead && mutation.status === "failed") {
    add("Mutation testing: the last pass failed.");
  }
  for (const note of report?.claims?.ticketNotes ?? []) add(note);
  for (const note of report?.claims?.blindNotes ?? []) add(note);
  if (evidenceNote) add(evidenceNote);
  for (const gap of evidenceGaps(evidence ?? [])) add(gap);
  return gaps;
}

/** Whether a listed problem keeps the verdict from ready, by `assessReview`'s rules. CI's are in `ciVerdictReasons`. */
function holdsVerdict({ source, severity, target, claims }: PageItem): boolean {
  if (claims.length > 0) return true;
  switch (source.kind) {
    case "finding":
      return severity !== "low" && !!target && !FOLLOW_UP_CHECKS.has(target.section);
    case "concern":
      return severity === "high";
    // How risky a change is isn't a problem with it.
    case "risk":
      return false;
    case "evidence":
      return source.from === "code-scanning"
        ? source.entry?.severity === "high"
        : source.from === "security-bots" && !!source.entry;
    default:
      return true;
  }
}

/** Why a required check doesn't count yet, or null when it does. */
function unfinishedState({ latest, result }: ChecklistItem): string | null {
  if (result?.current) return result.incomplete ? "incomplete" : null;
  if (latest?.status === "running") return "still running";
  if (latest?.status === "failed" || latest?.status === "cancelled") return latest.status;
  return result ? "out of date" : "not run";
}

/** Why CI holds the verdict. Its summary counts only failed and running checks, so it can say all passed. */
function ciVerdictReasons(
  item: EvidenceItem | undefined,
  text: string,
  evidenceNote: ReviewPageInput["evidenceNote"],
): VerdictReason[] {
  if (!item) return [{ kind: "ci", text, ...(evidenceNote && { listedIn: "notCovered" }) }];
  if (item.tone === "good") return [];
  const reasons: VerdictReason[] = [];
  if (item.tone !== "muted") {
    const level = item.tone === "bad" ? "high" : "medium";
    const onlyAnnotated =
      item.entries.some((e) => e.severity === level) &&
      !item.entries.some((e) => e.severity === level && !e.path);
    const left = `CI left ${item.tone === "bad" ? "errors" : "warnings"}`;
    reasons.push({ kind: "ci", text: onlyAnnotated ? left : text, listedIn: "needsAnswer" });
  }
  const unfinished = unfinishedCi(item).length;
  if (unfinished > 0) {
    const count = `CI: ${plural(unfinished, "check", "checks")} without a result`;
    reasons.push({ kind: "ci", text: count, listedIn: "notCovered" });
  } else if (reasons.length === 0) {
    const listed = evidenceGaps([item]).length > 0;
    reasons.push({
      kind: "ci",
      text: item.entries.length > 0 ? "CI left notices" : text,
      ...(listed && { listedIn: "notCovered" }),
    });
  }
  return reasons;
}

/** Why the verdict isn't ready. Every reason in `assessReview` has to be counted in one of these. */
function verdictReasons(
  { report, items, evidence, evidenceNote }: ReviewPageInput,
  needs: readonly PageItem[],
  ci: ReviewPage["ci"],
): VerdictReason[] {
  const reasons: VerdictReason[] = [];
  const found = needs.filter(holdsVerdict).length;
  if (found > 0) {
    const text = `${plural(found, "finding", "findings")} to answer`;
    reasons.push({ kind: "found", text, listedIn: "needsAnswer" });
  }

  const states = new Map<string, number>();
  for (const i of items) {
    const state = isRequiredCheck(i.section) && unfinishedState(i);
    if (state) states.set(state, (states.get(state) ?? 0) + 1);
  }
  if (states.size > 0) {
    const text = [...states]
      .map(([state, n], at) => `${at === 0 ? plural(n, "check", "checks") : n} ${state}`)
      .join(", ");
    reasons.push({ kind: "checks", text, listedIn: "notCovered" });
  }
  // It holds the verdict without being a required check.
  if (incompleteWhy(report, "repoVerify")) {
    const unrun = commandsWithoutResult(report?.repoVerify?.commands).length;
    const text =
      unrun > 0
        ? `${plural(unrun, "repo command", "repo commands")} without a result`
        : "Repo verification is incomplete";
    reasons.push({ kind: "checks", text, listedIn: "notCovered" });
  }

  const ciChecks = evidence?.find((e) => e.id === "ci-checks");
  reasons.push(...ciVerdictReasons(ciChecks, ci.text, evidenceNote));
  // Being risky isn't a problem to answer, so it is said only when nothing else is.
  if (reasons.length === 0 && needs.some((i) => i.source.kind === "risk")) {
    reasons.push({ kind: "found", text: "High risk or impact", listedIn: "needsAnswer" });
  }
  return reasons;
}

/** Empty when no check ran at the head and the reasons already say why. */
function ranAt(
  items: readonly ChecklistItem[],
  headSha: string | null,
  reasons: readonly VerdictReason[],
): string {
  const results = items.filter((i) => i.result);
  const current = results.filter((i) => i.result?.current).length;
  const saidAbove = reasons.some((r) => r.kind === "checks");
  if (saidAbove && current === 0) return "";
  if (results.length === 0) return "No check has run";
  const readOlderDescription = results.some((i) => i.result?.storyOutdated);
  if (current === 0) {
    return readOlderDescription
      ? "Every check is out of date"
      : `Every check ran at an older commit than ${short(headSha)}`;
  }
  const reusedFrom = results.flatMap((i) => i.result?.reusedFrom ?? []);
  const commits = [...new Set(reusedFrom)];
  const said =
    reusedFrom.length > 0
      ? `Checks hold at ${short(headSha)}, ${reusedFrom.length} reused from ${commits.length === 1 ? short(commits[0]) : "earlier commits"}`
      : `Checks ran at ${short(headSha)}`;
  if (saidAbove || current === results.length) return said;
  return `${said}, ${plural(results.length - current, "check", "checks")} ${readOlderDescription ? "out of date" : "at an older commit"}`;
}

export function reviewPage(input: ReviewPageInput): ReviewPage {
  const { report, evidence, items, headSha, mutation = null, upstack = null, verdictOn } = input;
  const assessment = assessReview(report, evidence, items, mutation, upstack);
  const currentSections = new Set(items.filter((i) => i.result?.current).map((i) => i.section));
  const isCurrent = (section: ReportSection) => currentSections.has(section);

  const ids = new Set<string>();
  const place = (list: PageItem[], draft: UnplacedItem) => {
    const at = [draft.target?.kind ?? draft.source.kind, draft.foundBy[0], draft.title];
    const base = [...at, draft.path ?? "", draft.line ?? ""].join(":");
    let id = base;
    for (let n = 2; ids.has(id); n++) id = `${base}#${n}`;
    ids.add(id);
    list.push({ ...draft, id, claims: [] });
  };
  const needs: PageItem[] = [];
  const folds: Record<Fold, PageItem[]> = {
    low: [],
    followUps: [],
    disproved: [],
    rejected: [],
  };
  const failedSections = new Set<ReportSection>();

  /** The fold a finding, gap or concern may go in, or null when it has to stay in view. */
  const foldFor = (draft: UnplacedItem, section: ReportSection, alsoIn?: string[]): Fold | null => {
    if (isSafety(section, alsoIn)) return null;
    if (draft.folded) return draft.rejectedBefore?.folds ? "rejected" : "disproved";
    if (FOLLOW_UP_CHECKS.has(section)) return "followUps";
    return draft.severity === "low" ? "low" : null;
  };
  const route = (draft: UnplacedItem, section: ReportSection, alsoIn?: string[]) => {
    const fold = foldFor(draft, section, alsoIn);
    place(fold ? folds[fold] : needs, draft);
  };

  const impact = report?.risk?.impact;
  const testsAt = (draft: UnplacedItem): UnplacedItem => {
    const change = nearest(impact?.changes ?? [], draft);
    if (!change || draft.target?.section === "tests" || draft.current !== isCurrent("risk")) {
      return draft;
    }
    return { ...draft, tests: TESTS_TEXT[change.evidence] };
  };

  for (const key of VERIFICATION_CHECKS) {
    for (const f of report?.[key]?.findings ?? []) {
      if (isFailedCheck(f)) {
        failedSections.add(key);
        continue;
      }
      const target: ItemTarget = {
        section: key,
        sectionLabel: CHECK_LABEL[key],
        kind: "finding",
        item: { ...f, detail: withFix(f), rating: f.severity },
        canPost: true,
        ratings: SEVERITY_RATINGS,
      };
      const draft = problem(f, target, CHECK_LABEL[key], isCurrent(key), { kind: "finding" });
      route(testsAt(draft), key, f.alsoIn);
    }
  }
  for (const g of report?.claims?.gaps ?? []) {
    const target: ItemTarget = {
      section: "claims",
      sectionLabel: "Unfinished work",
      kind: "gap",
      item: { ...g, detail: withFix(g), rating: g.severity },
      canPost: true,
      ratings: SEVERITY_RATINGS,
    };
    const draft = problem(g, target, "Unfinished work", isCurrent("claims"), { kind: "finding" });
    route(testsAt(draft), "claims", g.alsoIn);
  }
  for (const c of report?.risk?.concerns ?? []) {
    if (isFailedCheck(c)) {
      failedSections.add("risk");
      continue;
    }
    const target: ItemTarget = {
      section: "risk",
      sectionLabel: "Risk",
      kind: "concern",
      item: {
        title: c.title,
        detail: withFix(c),
        rating: c.severity,
        path: c.path,
        line: c.line,
      },
      canPost: true,
      risk: true,
      ratings: SEVERITY_RATINGS,
    };
    const draft = problem(c, target, "Risk", isCurrent("risk"), { kind: "concern", concern: c });
    route(testsAt(draft), "risk", c.alsoIn);
  }

  const foldedClaims: VerificationClaim[] = [];
  for (const claim of report?.claims?.items ?? []) {
    const wrong = wrongProof(claim);
    if (wrong) {
      place(needs, {
        severity: "medium",
        badge: `claim ${PROOF_LABEL[wrong.outcome].toLowerCase()}`,
        title: claim.claim,
        details: [{ text: wrong.reason }],
        path: claim.test?.path,
        line: claim.test?.line,
        foundBy: [`${claimsLabel(claim)}, from ${claim.source}`],
        current: isCurrent("claims"),
        sessionAnswer: claim.sessionAnswer,
        source: { kind: "claim" },
        target: claimTarget(claim),
      });
      continue;
    }
    if (!isUnmetClaim(claim.status)) {
      foldedClaims.push(claim);
      continue;
    }
    // Listed on the finding about the same problem, when that finding is in view.
    const label = findingListLabel(claim.coveredBy);
    const sameProblem = nearest(
      needs.filter((n) => n.foundBy[0] === label && n.current === isCurrent("claims")),
      claim,
    );
    if (label && sameProblem) {
      sameProblem.claims.push(claim);
      foldedClaims.push(claim);
      continue;
    }
    place(needs, {
      severity: claim.status === "partial" ? "medium" : "high",
      badge: `claim ${claimBadge(claim).toLowerCase()}`,
      title: claim.claim,
      details: [
        ...(claim.evidence ? [{ text: claim.evidence }] : []),
        ...(claim.behaviours?.length
          ? [{ label: "Covers:", text: claim.behaviours.map((b) => b.behaviour).join("; ") }]
          : []),
      ],
      path: claim.path,
      line: claim.line,
      foundBy: [`${claimsLabel(claim)}, from ${claim.source}`],
      current: isCurrent("claims"),
      sessionAnswer: claim.sessionAnswer,
      source: { kind: "claim" },
      target: claimTarget(claim),
    });
  }

  const themes = report?.changeMap?.themes ?? [];
  for (const theme of themes.filter((t) => t.cohesion === "outlier")) {
    const first = theme.files[0];
    place(needs, {
      severity: "medium",
      badge: "ask",
      title: theme.question || `${theme.title} doesn't seem to belong to this PR`,
      details: theme.question ? [{ label: "Unrelated change:", text: theme.title }] : [],
      path: first?.path,
      line: first?.lines?.start,
      foundBy: [SECTION_LABEL.changeMap],
      current: isCurrent("changeMap"),
      source: { kind: "theme", theme },
      target: themeTarget(theme),
    });
  }

  const { risk, approach } = report ?? {};
  if (risk && (risk.level === "high" || (impact?.band ?? 0) >= HIGH_IMPACT_BAND)) {
    place(needs, {
      severity: "medium",
      badge: "high risk",
      title: risk.clientImpact || "A mistake here would spread far",
      details: [],
      foundBy: ["Risk"],
      current: isCurrent("risk"),
      source: { kind: "risk", changes: attentionChanges(report) },
    });
  }
  if (approach && isSimplerWay(approach.rating)) {
    place(needs, {
      severity: "medium",
      badge: "approach",
      title: APPROACH_LABEL[approach.rating],
      details: [
        ...(approach.alternative ? [{ label: "Simpler way:", text: approach.alternative }] : []),
        ...(approach.reason ? [{ label: "Why:", text: approach.reason }] : []),
      ],
      path: approach.path,
      line: approach.line,
      foundBy: [SECTION_LABEL.approach],
      current: isCurrent("approach"),
      source: { kind: "approach" },
      target: approachTarget(approach),
    });
  }
  const mutants = currentMutationSummary(mutation);
  if (mutation && mutants && (mutants.verdict === "weak" || mutants.verdict === "mixed")) {
    place(needs, {
      severity: "medium",
      badge: `tests: ${mutants.verdict}`,
      title:
        mutants.survived > 0
          ? `The tests missed ${plural(mutants.survived, "deliberate bug", "deliberate bugs")} of ${mutants.valid}`
          : "Too few deliberate bugs reached a test to call the tests strong",
      details: [],
      foundBy: ["Mutation testing"],
      current: true,
      source: { kind: "mutation", run: mutation },
    });
  }
  for (const draft of evidenceProblems(evidence ?? [])) place(needs, draft);

  // A missing or contradicted claim blocks, so it lifts the finding it is listed on.
  const rank = (n: PageItem) =>
    n.claims.some((c) => c.status !== "partial") ? RANK.high : RANK[n.severity];
  const safetyFirst = (n: PageItem) => (n.target && SAFETY_CHECKS.has(n.target.section) ? 0 : 1);
  const lineFirst = (a: PageItem, b: PageItem) => Number(!!a.noLine) - Number(!!b.noLine);
  needs.sort((a, b) => rank(a) - rank(b) || safetyFirst(a) - safetyFirst(b) || lineFirst(a, b));
  const byRank = (a: PageItem, b: PageItem) =>
    RANK[a.severity] - RANK[b.severity] || lineFirst(a, b);

  // One the reviewer rejected, or the second opinion folded away, isn't worth preventing.
  const preventable = [...needs, ...folds.low, ...folds.followUps].filter(
    (i) => i.target && !i.rejectedBefore?.answers.length && verdictOn?.(i.target) !== "rejected",
  );
  for (const suggestion of input.prevention ?? []) {
    // Its findings come most severe first, so it shows once, on the worst one in view.
    for (const f of suggestion.findings) {
      const item = preventable.find(
        (i) =>
          !i.prevention &&
          i.target?.section === f.section &&
          i.title === f.title &&
          (i.path ?? null) === f.path &&
          (i.line ?? null) === f.line,
      );
      if (!item) continue;
      item.prevention = suggestion;
      break;
    }
  }

  const raisedAbove = (m: VerificationMustRead) => {
    const { lines, flags } = m;
    // What looks off in it is said nowhere else.
    if (!lines || flags?.length) return false;
    return needs.some(
      (n) =>
        (n.target?.kind === "finding" ||
          n.target?.kind === "gap" ||
          n.target?.kind === "concern" ||
          n.target?.kind === "claim") &&
        n.current === isCurrent("summary") &&
        n.path === m.path &&
        !!n.line &&
        n.line >= lines.start &&
        n.line <= lines.end,
    );
  };
  const mustRead = (report?.mustRead ?? []).map((entry) => ({
    entry,
    raisedAbove: raisedAbove(entry),
  }));
  const flagged = (m: { entry: VerificationMustRead }) => (m.entry.flags?.length ? 0 : 1);
  const toRead = mustRead.filter((m) => !m.raisedAbove).sort((a, b) => flagged(a) - flagged(b));

  const ciChecks = evidence?.find((e) => e.id === "ci-checks");
  const ci: ReviewPage["ci"] = ciChecks
    ? { text: `CI: ${ciChecks.summary}`, tone: ciChecks.tone }
    : { text: "CI: no results for this commit", tone: "warn" };
  const reasons = verdictReasons(input, needs, ci);
  return {
    verdict: VERDICT_FOR[assessment.suggestion],
    reasons,
    assessment,
    ci,
    ranAt: ranAt(items, headSha, reasons),
    intent: report?.changeMap?.intent || report?.summary,
    anyResult: items.some((i) => i.result),
    ran: currentSections.size,
    total: items.length,
    currentSections,
    storyOutdatedSections: new Set(
      items.filter((i) => i.result?.storyOutdated).map((i) => i.section),
    ),
    needsAnswer: needs,
    reads: toRead.slice(0, MAX_READS).map((m) => m.entry),
    moreReads: [...toRead.slice(MAX_READS), ...mustRead.filter((m) => m.raisedAbove)],
    notCovered: notCoveredBy(input, assessment, failedSections),
    low: folds.low.sort(byRank),
    followUps: folds.followUps.sort(byRank),
    disproved: folds.disproved.sort(byRank),
    rejected: folds.rejected.sort(byRank),
    claims: foldedClaims,
    unclaimed: report?.claims?.unclaimed ?? [],
    unclaimedLabel: unclaimedLabel(report?.claims),
    themes: themes.filter((t) => t.cohesion !== "outlier"),
  };
}

/** The changes scored high enough to need the reviewer's attention. */
export const attentionChanges = (report: VerificationReport | null): VerificationChange[] =>
  report?.risk?.impact?.changes.filter((c) => c.band >= HIGH_IMPACT_BAND) ?? [];
