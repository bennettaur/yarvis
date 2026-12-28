/**
 * What the verification checklist adds up to: a suggested decision on the PR
 * with the reasons for it, and the comments a "request changes" review would
 * carry.
 *
 * The rules are deliberately few and visible: the review page keeps everything
 * behind a suggestion in view (`reviewPage.ts`), so the reviewer can disagree.
 */

import type { ReviewDraft } from "./drafts";
import type { FeedbackItem, FeedbackKind, RejectedBefore } from "./feedback";
import { currentMutationSummary, type MutationRun } from "./mutation";
import {
  CHECK_LABEL,
  type ChecklistItem,
  changedUpstack,
  claimsLabel,
  commandsWithoutResult,
  DEFAULT_SECTIONS,
  type EvidenceItem,
  findingCommentBody,
  type ReportSection,
  type Severity,
  VERIFICATION_CHECKS,
  type VerificationReport,
  type VerificationUpstack,
  wrongProof,
} from "./verification";

export type Suggestion =
  "approve" | "read_first" | "request_changes" | "review_deeper" | "run_checks";

/** What each suggestion says in an exported report. */
export const SUGGESTION_LABEL: Record<Suggestion, string> = {
  approve: "Looks ready to approve",
  read_first: "No issues, but read the risky parts yourself",
  request_changes: "Changes needed",
  review_deeper: "Review deeper first",
  run_checks: "Run the checks first",
};

export interface Assessment {
  suggestion: Suggestion;
  /** Why changes are needed: each one is enough on its own. */
  blockers: string[];
  /** What deserves a closer look before approving. */
  concerns: string[];
  /**
   * What makes the change worth a person's reading though nothing is wrong
   * with it. The author can't fix these, so they never read as problems.
   */
  attention: string[];
  /** Labels of the default checks with no result for the PR's head. */
  notRun: string[];
}

/** Impact bands run 1 to 5; from this one up a change needs attention, as `ATTENTION_BAND` in `scripts/verify/shared/impact.ts`. */
export const HIGH_IMPACT_BAND = 4;

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/**
 * Checks whose findings are follow-ups, not reasons to hold the PR: they never
 * block, change the suggestion or start ticked in a drafted review, and a run
 * of one that hasn't happened isn't waited on. They are still listed, marked
 * on the diff and exported like any finding; their severity ranks value.
 */
export const FOLLOW_UP_CHECKS: ReadonlySet<string> = new Set(["improvements"]);

/** Whether a section's check has to run, whole, before the verdict can be ready. */
export const isRequiredCheck = (section: ReportSection) =>
  DEFAULT_SECTIONS.includes(section) && !FOLLOW_UP_CHECKS.has(section);

function countFindings(report: VerificationReport, severity: Severity): number {
  const inChecks = VERIFICATION_CHECKS.filter((key) => !FOLLOW_UP_CHECKS.has(key)).flatMap(
    (key) => report[key]?.findings ?? [],
  );
  const all = [...inChecks, ...(report.claims?.gaps ?? [])];
  return all.filter((f) => f.severity === severity && !f.folded).length;
}

/** What CI says about approving: a blocker when it fails, a concern until it passes. */
function ciReasons(
  evidence: readonly EvidenceItem[] | null,
  blockers: string[],
  concerns: string[],
) {
  const ci = evidence?.find((e) => e.id === "ci-checks");
  if (!ci) concerns.push("No CI results for this commit yet");
  else if (ci.tone === "bad") blockers.push(`CI: ${ci.summary}`);
  else if (ci.tone !== "good") concerns.push(`CI: ${ci.summary}`);
}

/**
 * The suggested decision. A reason added here is also counted by
 * `verdictReasons` in `reviewPage.ts`, so the page can say it. Changes are needed when CI fails, a scanner raised a
 * high alert, a claim isn't met, or a check found something high. A closer
 * look is due for an outlier, a partial claim, a claim its test doesn't show, a medium
 * finding, a high risk concern, a simpler approach, a security bot's comment, CI that hasn't
 * passed, or a check not run on the PR's head or that covered only part of it. Approving is suggested only
 * when none of that is there. A high-risk change with none of it has no issues,
 * and is one to read before approving.
 *
 * `evidence` is null when there is none for the PR's head: not loaded yet, or
 * read at another commit.
 */
export function assessReview(
  report: VerificationReport | null,
  evidence: readonly EvidenceItem[] | null,
  items: readonly ChecklistItem[],
  mutation: MutationRun | null = null,
  upstack: VerificationUpstack | null = null,
): Assessment {
  const blockers: string[] = [];
  const concerns: string[] = [];
  const attention: string[] = [];
  const judged = items.filter((i) => isRequiredCheck(i.section));
  const notRun = judged.filter((i) => !i.result?.current).map((i) => i.label);

  ciReasons(evidence, blockers, concerns);
  // A check that finds nothing in files it never read hasn't cleared them.
  for (const { label, result } of judged) {
    if (result?.current && result.incomplete) {
      concerns.push(`${label} is incomplete: ${result.incomplete}`);
    }
  }
  const scanning = evidence?.find((e) => e.id === "code-scanning");
  const highAlerts = scanning?.entries.filter((e) => e.severity === "high").length ?? 0;
  if (highAlerts > 0) {
    blockers.push(plural(highAlerts, "high code scanning alert", "high code scanning alerts"));
  }
  const securityBots = evidence?.find((e) => e.id === "security-bots");
  if (securityBots && securityBots.entries.length > 0) {
    concerns.push(`Security bots commented: ${securityBots.summary}`);
  }

  if (report) {
    for (const c of report.claims?.items ?? []) {
      if (c.status === "missing" || c.status === "contradicted") {
        blockers.push(`Claim ${c.status}: ${c.claim}`);
      }
    }
    const partial = report.claims?.items.filter((c) => c.status === "partial").length ?? 0;
    if (partial > 0) {
      concerns.push(plural(partial, "claim only partly met", "claims only partly met"));
    }
    const unproved = report.claims?.items.filter(wrongProof).length ?? 0;
    if (unproved > 0) {
      concerns.push(
        plural(unproved, "claim its test doesn't show", "claims their tests don't show"),
      );
    }

    const high = countFindings(report, "high");
    if (high > 0) blockers.push(plural(high, "high finding", "high findings"));
    // Still a blocker: the PR's author controls the layer above, so it can
    // only point at where a fix may be. Only results for the current commit
    // have line numbers the layer's can be matched against.
    const current = new Set(items.filter((i) => i.result?.current).map((i) => i.section));
    const above = VERIFICATION_CHECKS.filter(
      (key) => current.has(key) && !FOLLOW_UP_CHECKS.has(key),
    )
      .flatMap((key) => report[key]?.findings ?? [])
      .filter((f) => f.severity === "high")
      .flatMap((f) => changedUpstack(upstack, f.path, f.line) ?? []);
    if (above.length > 0) {
      const layers = [...new Set(above.map((l) => `#${l.number}`))].join(", ");
      concerns.push(
        `${plural(above.length, "high finding is", "high findings are")} on lines that ${layers} (stacked above) changes; check whether ${above.length === 1 ? "it's" : "they're"} fixed there`,
      );
    }
    const medium = countFindings(report, "medium");
    if (medium > 0) concerns.push(plural(medium, "medium finding", "medium findings"));

    const risky = (report.risk?.concerns ?? []).filter((c) => c.severity === "high" && !c.folded);
    if (risky.length > 0) {
      concerns.push(plural(risky.length, "high risk concern", "high risk concerns"));
    }

    const unrun = commandsWithoutResult(report.repoVerify?.commands).length;
    if (unrun > 0) {
      concerns.push(
        `Repo verification: ${plural(unrun, "command", "commands")} didn't run, so nothing is known from ${unrun === 1 ? "it" : "them"}`,
      );
    } else if (report.repoVerify?.status === "incomplete") {
      concerns.push("Repo verification is incomplete: not every command passed");
    }

    const { risk } = report;
    if (risk && (risk.level === "high" || (risk.impact?.band ?? 0) >= HIGH_IMPACT_BAND)) {
      attention.push(`High risk: ${risk.clientImpact}`);
    }
    const outliers = report.changeMap?.themes.filter((t) => t.cohesion === "outlier") ?? [];
    if (outliers.length > 0) {
      concerns.push(
        `${plural(outliers.length, "change doesn't", "changes don't")} seem to belong to the PR's goal: ${outliers.map((t) => t.title).join(", ")}`,
      );
    }
    const rating = report.approach?.rating;
    if (rating === "simpler" || rating === "much-simpler") {
      concerns.push(
        rating === "much-simpler" ? "A much simpler way exists" : "A simpler way exists",
      );
    }
  }

  // Mutation testing runs the PR's code, so it is opt-in: not having run it isn't a gap.
  const summary = currentMutationSummary(mutation);
  if (summary && (summary.verdict === "weak" || summary.verdict === "mixed")) {
    concerns.push(
      `Mutation testing: ${summary.verdict}, ${plural(summary.survived, "mutant", "mutants")} the tests missed`,
    );
  }

  const nothingRun = judged.length > 0 && notRun.length === judged.length;
  let suggestion: Suggestion;
  if (blockers.length > 0) suggestion = "request_changes";
  else if (nothingRun) suggestion = "run_checks";
  else if (concerns.length > 0 || notRun.length > 0) suggestion = "review_deeper";
  else suggestion = attention.length > 0 ? "read_first" : "approve";
  return { suggestion, blockers, concerns, attention, notRun };
}

/** A comment a "request changes" review can carry, drafted from the report. */
export interface DraftComment {
  /** Built from what the comment is about, so it names the same comment when the report refreshes. */
  id: string;
  /** Where it came from, as the report labels it. */
  source: string;
  title: string;
  /** The comment text, made safe to post; the reviewer can edit it. */
  body: string;
  severity: Severity;
  /** With both, it goes on its line; without, into the review's summary. */
  path?: string;
  line?: number;
  /** Ticked at first: the ones a reviewer would almost always raise. */
  pickedByDefault: boolean;
  /** The report item it came from, so posting it is kept as feedback on that item. Absent for CI. */
  about?: { section: ReportSection; kind: FeedbackKind; item: FeedbackItem };
  /** What it is about is out of view: disproved, or with `rejectedBefore`, rejected. */
  folded?: true;
  rejectedBefore?: RejectedBefore;
  /** The `sourceKey` of the draft the server makes from the same item, when it makes one. */
  draftKey?: string;
}

interface DraftInput {
  draftKey?: string;
  section: ReportSection | "evidence";
  /** What the report item is; with `rating`, as its own buttons on the report save it. */
  kind?: FeedbackKind;
  rating?: string;
  folded?: true;
  rejectedBefore?: RejectedBefore;
  source: string;
  title: string;
  detail: string;
  severity: Severity;
  path?: string;
  line?: number;
  pickedByDefault: boolean;
}

/** What goes wrong and the fix, for a comment to the author. */
export const withFix = (f: { detail: string; fix?: string }) =>
  f.fix ? `${f.detail}\nSuggested fix: ${f.fix}` : f.detail;

/**
 * Comments for a "request changes" review: unmet claims, outlier questions,
 * unfinished work, high and medium findings, risk concerns, and failing CI.
 * Only results for the PR's head go on a line, since an older head's line
 * numbers may point at different code now; `currentSections` names those.
 * So do only lines in `changedPaths`, when given: GitHub refuses a comment on
 * a file the PR doesn't change, which a bug or improvement can cite.
 * What the server folded is marked, so a form can keep one
 * the reviewer already picked.
 */
export function draftComments(
  report: VerificationReport | null,
  evidence: readonly EvidenceItem[] | null,
  currentSections: ReadonlySet<string>,
  changedPaths?: ReadonlySet<string>,
): DraftComment[] {
  const drafts: DraftComment[] = [];
  const ids = new Set<string>();
  const add = (input: DraftInput) => {
    const { section, kind, rating, source, path, line, pickedByDefault, ...rest } = input;
    const { folded, rejectedBefore, draftKey, ...f } = rest;
    const located =
      currentSections.has(section) && path && line && (!changedPaths || changedPaths.has(path));
    let id = `${section}:${path ?? ""}:${line ?? ""}:${f.title}`;
    // Two identical results would share an id; the second gets a suffix.
    for (let n = 2; ids.has(id); n++) id = `${id}#${n}`;
    ids.add(id);
    drafts.push({
      id,
      source,
      title: f.title,
      body: findingCommentBody(f, source),
      severity: f.severity,
      ...(located && { path, line }),
      pickedByDefault,
      ...(kind &&
        section !== "evidence" && {
          about: { section, kind, item: { title: f.title, detail: f.detail, rating, path, line } },
        }),
      ...(folded && { folded, rejectedBefore }),
      ...(draftKey && { draftKey }),
    });
  };

  // As the server's `verification_drafts` has it: a draft needs a line, and the
  // first item with a key keeps it, a low one included. A folded item gets no
  // new draft, but one posted before it folded has its key.
  const keys = new Set<string>();
  const takeDraftKey = (
    kind: string,
    { folded, path, line, title }: Pick<DraftInput, "folded" | "path" | "line" | "title">,
  ) => {
    if (!path || !line) return undefined;
    const key = `${kind}:${path}:${title.toLowerCase().trim().split(/\s+/).join(" ")}`;
    if (folded) return key;
    if (keys.has(key)) return undefined;
    keys.add(key);
    return key;
  };

  if (report) {
    for (const c of report.claims?.items ?? []) {
      // Skip a covered claim: its finding is drafted from its own list.
      if (c.status === "verified" || c.status === "unverifiable" || c.coveredBy) continue;
      const severity: Severity = c.status === "partial" ? "medium" : "high";
      add({
        section: "claims",
        kind: "claim",
        draftKey: takeDraftKey("claim", { ...c, title: c.claim }),
        rating: c.status,
        source: `${claimsLabel(c)}: ${c.status}`,
        title: c.claim,
        detail: c.evidence,
        severity,
        path: c.path,
        line: c.line,
        // The line given for a contradiction may not be there, so the reviewer decides.
        pickedByDefault:
          severity === "high" && !(c.status === "contradicted" && c.support === "unverified"),
      });
    }
    for (const t of report.changeMap?.themes ?? []) {
      const first = t.files[0];
      if (t.cohesion !== "outlier" || !t.question || !first) continue;
      add({
        section: "changeMap",
        kind: "theme",
        rating: t.risk,
        source: "Change map",
        title: t.title,
        detail: t.question,
        severity: "medium",
        path: first.path,
        line: first.lines?.start ?? 1,
        pickedByDefault: true,
      });
    }
    for (const g of report.claims?.gaps ?? []) {
      const draftKey = takeDraftKey("gap", g);
      if (g.severity === "low") continue;
      add({
        ...g,
        draftKey,
        detail: withFix(g),
        section: "claims",
        kind: "gap",
        rating: g.severity,
        source: "Unfinished work",
        pickedByDefault: g.severity === "high",
      });
    }
    for (const key of VERIFICATION_CHECKS) {
      for (const f of report[key]?.findings ?? []) {
        const draftKey = takeDraftKey(key, f);
        if (f.severity === "low") continue;
        add({
          ...f,
          draftKey,
          detail: withFix(f),
          section: key,
          kind: "finding",
          rating: f.severity,
          source: CHECK_LABEL[key],
          pickedByDefault: f.severity === "high" && !FOLLOW_UP_CHECKS.has(key),
        });
      }
    }
    for (const c of report.risk?.concerns ?? []) {
      // Concerns from before they carried a severity read as medium. A low one
      // is still drafted, unticked: the severity is the agent's call.
      const severity = c.severity ?? "medium";
      add({
        ...c,
        detail: withFix(c),
        section: "risk",
        kind: "concern",
        draftKey: takeDraftKey("risk", c),
        rating: c.severity,
        source: "Risk",
        severity,
        pickedByDefault: severity === "high",
      });
    }
  }

  // A failing check, for the summary. Its annotations are left out: they
  // already show on the PR's lines, where the check put them.
  for (const e of evidence?.find((i) => i.id === "ci-checks")?.entries ?? []) {
    if (e.severity !== "high" || e.path) continue;
    add({
      section: "evidence",
      source: "CI",
      title: e.title,
      detail: e.detail,
      severity: "high",
      pickedByDefault: true,
    });
  }
  return drafts.map((d) =>
    d.folded && d.draftKey && keys.has(d.draftKey) ? { ...d, draftKey: undefined } : d,
  );
}

/** The comments whose finding is already on the PR as a posted draft. */
export function postedAsDraft(
  comments: readonly DraftComment[],
  drafts: readonly ReviewDraft[],
): Set<string> {
  const posted = new Set(
    drafts
      .filter((d) => d.source === "verification" && d.status === "posted")
      .map((d) => d.sourceKey),
  );
  return new Set(comments.filter((c) => c.draftKey && posted.has(c.draftKey)).map((c) => c.id));
}

/**
 * The review's summary: each picked comment with no line, whole, then how
 * many went on the diff. Each one's text is its draft's, which
 * `findingCommentBody` made safe to post, or the reviewer's own edit.
 */
export function reviewSummary(picked: readonly DraftComment[]): string {
  const onDiff = picked.filter((d) => d.path && d.line);
  const general = picked.filter((d) => !(d.path && d.line));
  const parts = ["Requesting changes based on the verification report."];
  parts.push(...general.map((d) => d.body));
  if (onDiff.length > 0) {
    parts.push(`${plural(onDiff.length, "more comment is", "more comments are")} on the diff.`);
  }
  return parts.join("\n\n");
}
