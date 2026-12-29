import { Fragment, type RefObject, useMemo, useRef, useState } from "react";
import { requestOpenWorkspace } from "../../../lib/nav";
import { parsePatch } from "../../../lib/pr/diff";
import { refNumber } from "../../../lib/pr/ref";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import { feedbackItemKey, type RejectedBefore } from "../../../lib/reviewWorkspaces/feedback";
import { prWebUrl } from "../../../lib/reviewWorkspaces/open";
import {
  approachTarget,
  attentionChanges,
  CLAIM_LABEL,
  changeTarget,
  claimBadge,
  claimCounts,
  claimTarget,
  type ItemTarget,
  impactTarget,
  isUnmetClaim,
  LEVEL_FOR_BAND,
  mutationTarget,
  type NotCovered,
  type PageItem,
  proofOutcome,
  type ReviewPage,
  riskLevelTarget,
  themeTarget,
  unclaimedTarget,
  VERDICT_LABEL,
  type Verdict,
  type VerdictReason,
  verdictTarget,
} from "../../../lib/reviewWorkspaces/reviewPage";
import { rowsInRange } from "../../../lib/reviewWorkspaces/story";
import {
  APPROACH_LABEL,
  asMitigation,
  CHECK_LABEL,
  type ChangeKind,
  type ChangeTheme,
  type ClaimStatus,
  changedUpstack,
  claimsLabel,
  coverageKnown,
  type EvidenceItem,
  type FindingOpinion,
  findingListLabel,
  type ImpactBand,
  type InstructedCheck,
  OPINION_LABEL,
  PROOF_LABEL,
  type PreventionSuggestion,
  REPORT_SECTIONS,
  type RepoCommand,
  type RepoInstructions,
  SESSION_DISAGREES_LABEL,
  type SecondOpinionCheck,
  type SeenBehaviour,
  type SessionAnswer,
  type Severity,
  sameModelWarning,
  secondOpinionSummary,
  THEME_RISK_LABEL,
  type ThemeCohesion,
  type ThemeRisk,
  type VerificationChange,
  type VerificationChangeMap,
  type VerificationClaim,
  type VerificationClaims,
  type VerificationCoverage,
  type VerificationImpact,
  type VerificationMitigation,
  type VerificationMustRead,
  type VerificationProof,
  type VerificationReport,
  type VerificationTripwire,
  type VerificationUpstack,
} from "../../../lib/reviewWorkspaces/verification";
import { openExternal } from "../../../lib/url";
import { rowClass } from "../../diff/DiffRow";
import { Button } from "../../ui/button";
import { RatingFeedback, type ReportActions, ReportItemActions } from "./ReportItemActions";
import { useReviewFileDiff } from "./reviewData";

export type { FindingPoster, Located, ReportActions } from "./ReportItemActions";

/** What a must-read's flags are called, in the report and on the diff. */
export const FLAG_LABEL = "Looks off";

const OPINION_CLASS: Record<FindingOpinion["verdict"], string> = {
  agree: "border-emerald-800 text-emerald-300",
  disagree: "border-amber-700 text-amber-300",
  unsure: "border-zinc-700 text-zinc-400",
};

/** The second opinion's verdict on a finding, with why. */
function OpinionNote({ opinion, onOpen }: { opinion?: FindingOpinion; onOpen: OpenLocation }) {
  if (!opinion) return null;
  return (
    <p className="text-xs text-zinc-400">
      <span
        className={`mr-1.5 rounded border px-1 py-0.5 text-[10px] ${OPINION_CLASS[opinion.verdict]}`}
      >
        {OPINION_LABEL[opinion.verdict]}
      </span>
      {opinion.reason} <Location path={opinion.path} line={opinion.line} onOpen={onOpen} />
      {opinion.quote && <code className="ml-1 break-all text-zinc-300">{opinion.quote}</code>}
      {opinion.sameModel && (
        <span className="text-[11px] text-zinc-500"> · same model as this check</span>
      )}
    </p>
  );
}

/** Why the session that wrote the PR left a finding, under the finding itself. */
function SessionNote({ answer }: { answer?: SessionAnswer }) {
  if (!answer) return null;
  return (
    <p className="text-xs text-zinc-400">
      <span className="mr-1.5 rounded border border-amber-700 px-1 py-0.5 text-[10px] text-amber-300">
        {SESSION_DISAGREES_LABEL}
      </span>
      {answer.reason}
    </p>
  );
}

const SEVERITY_CLASS: Record<Severity, string> = {
  high: "border-red-800 text-red-300",
  medium: "border-amber-800 text-amber-300",
  low: "border-zinc-700 text-zinc-400",
};

type VerificationRiskLevel = NonNullable<VerificationReport["risk"]>["level"];

const RISK_CLASS: Record<VerificationRiskLevel, string> = {
  high: "border-red-700 bg-red-950/40 text-red-300",
  medium: "border-amber-700 bg-amber-950/40 text-amber-300",
  low: "border-emerald-800 bg-emerald-950/30 text-emerald-300",
};

const THEME_RISK_CLASS: Record<ThemeRisk, string> = {
  ...RISK_CLASS,
  none: "border-zinc-700 text-zinc-400",
};

const THEME_RISK_HELP =
  "How bad a mistake in this theme would be, before any proof. High: breaks users, data, money, security or a contract. Medium: breaks a feature. Low: an annoyance with a workaround. None: nothing a mistake could hurt.";

const COHESION_LABEL: Record<ThemeCohesion, string> = {
  core: "Core",
  supporting: "Supporting",
  outlier: "Outlier",
};

const COHESION_CLASS: Record<ThemeCohesion, string> = {
  core: "border-sky-800 text-sky-300",
  supporting: "border-zinc-700 text-zinc-400",
  outlier: "border-amber-700 text-amber-300",
};

const CLAIM_CLASS: Record<ClaimStatus, string> = {
  verified: "border-emerald-800 text-emerald-300",
  partial: "border-amber-700 text-amber-300",
  missing: "border-red-700 text-red-300",
  contradicted: "border-red-700 text-red-300",
  unverifiable: "border-zinc-700 text-zinc-400",
};

// The band labels and kind names copy `scripts/verify/shared/impact.ts`, and the
// evidence text copies `scripts/verify/report.ts`. The frontend can't import them, so change both together.
const IMPACT_LABEL: Record<ImpactBand, string> = {
  1: "minimal",
  2: "low",
  3: "moderate",
  4: "high",
  5: "very high",
};

const IMPACT_CLASS: Record<ImpactBand, string> = {
  1: RISK_CLASS.low,
  2: RISK_CLASS.low,
  3: RISK_CLASS.medium,
  4: RISK_CLASS.high,
  5: RISK_CLASS.high,
};

const KIND_NAMES: [ChangeKind, string, string][] = [
  ["passive", "passive", "passive"],
  ["reorganization", "reorganization", "reorganizations"],
  ["addition", "addition", "additions"],
  ["removal", "removal", "removals"],
  ["interface", "interface change", "interface changes"],
  ["logic", "logic change", "logic changes"],
];

const EVIDENCE_TEXT: Record<VerificationChange["evidence"], string> = {
  proven: "proven by tests",
  partial: "partly tested",
  unproven: "untested",
};

// What each trait means, for a reader who doesn't know the scoring. Copies the
// definitions the risk agent classifies by (`yarvis-review/agents/risk-reviewer.md`).
const KIND_HELP: Record<ChangeKind, string> = {
  passive: "What it does: comments, formatting, docs or tests only. Behaviour can't change.",
  reorganization: "What it does: code moved or split, with the same behaviour.",
  addition: "What it does: new code that only a new flag, setting or endpoint reaches.",
  removal: "What it does: deletes code.",
  interface: "What it does: changes a signature, schema, API or config key other code relies on.",
  logic: "What it does: an existing input now gets a different result or path.",
};

const REACH_HELP: Record<VerificationChange["reach"], string> = {
  leaf: "Reach: used only in its own file, a test or a script.",
  local: "Reach: used within its own module and at most one other.",
  shared: "Reach: used from two to four other modules.",
  core: "Reach: used from five or more modules, or something many features go through.",
};

const EVIDENCE_HELP: Record<VerificationChange["evidence"], string> = {
  proven: "Proof: a test that runs this would fail without the change.",
  partial: "Proof: tests run some of it, but not all of what could break.",
  unproven: "Proof: no test runs the changed lines.",
};

const BAND_HELP =
  "Impact, 1 to 5: how far a mistake in this change could spread. Scored the same way every time from what the change does, how much code uses it, and whether tests prove it. 4 and above needs a reviewer's attention.";

function countsText(counts: VerificationImpact["counts"]): string {
  return KIND_NAMES.filter(([kind]) => counts[kind] > 0)
    .map(([kind, one, many]) => `${counts[kind]} ${counts[kind] === 1 ? one : many}`)
    .join(", ");
}

/**
 * Props for an element whose tooltip explains it. Focusable and labelled, so
 * a keyboard or screen-reader user gets the explanation a mouse user hovers for.
 */
const explained = (text: string, help: string) => ({
  title: help,
  tabIndex: 0,
  "aria-label": `${text}: ${help}`,
});

/** A small labelled chip whose tooltip says what it means. */
function Trait({ text, help, className = "" }: { text: string; help: string; className?: string }) {
  return (
    <span
      {...explained(text, help)}
      className={`cursor-help rounded border border-zinc-700 px-1 py-0.5 text-[10px] text-zinc-400 ${className}`}
    >
      {text}
    </span>
  );
}

/** A change's kind, reach and proof as chips a reader can hover to learn what they mean. */
function ChangeTraits({ change }: { change: VerificationChange }) {
  return (
    <span className="inline-flex flex-wrap items-center gap-1">
      <Trait text={`${change.band}/5`} help={BAND_HELP} className={IMPACT_CLASS[change.band]} />
      <Trait text={change.kind} help={KIND_HELP[change.kind]} />
      <Trait text={`reach: ${change.reach}`} help={REACH_HELP[change.reach]} />
      <Trait text={EVIDENCE_TEXT[change.evidence]} help={EVIDENCE_HELP[change.evidence]} />
      {change.sensitive && (
        <Trait
          text="sensitive"
          help="Touches secrets, permissions, what an agent may do, or deletes or migrates data. Raises the score by one."
        />
      )}
      {!change.sensitive && change.internal && (
        <Trait
          text="internal only"
          help="A mistake can reach only staff, not clients. Lowers the score by one."
        />
      )}
      {change.count > 1 && (
        <Trait text={`×${change.count}`} help="This entry stands for this many similar changes." />
      )}
    </span>
  );
}

/**
 * Proofs and mitigations are the agent's reading of a checkout the PR's author
 * wrote, so the label says to confirm them rather than take them as checked.
 */
const CLAIM_HELP =
  "What the agent says it found. Open the file to confirm it: a test's name or a comment is not proof.";

/** A proof or mitigation: what it shows, and where in the code. */
function EvidenceLine({ proof, onOpen }: { proof: VerificationProof; onOpen: OpenLocation }) {
  return (
    <span className="inline-flex flex-wrap items-center gap-x-2">
      <span className="text-emerald-200/90">{proof.text}</span>
      <Location path={proof.path} line={proof.line} onOpen={onOpen} />
    </span>
  );
}

/** A labelled line in an item: "Risk:", "Proof:", "Suggested fix:". */
function Labelled({
  label,
  children,
  tone = "text-zinc-400",
}: {
  label: string;
  children: React.ReactNode;
  tone?: string;
}) {
  return (
    <p className={`text-xs ${tone}`}>
      <span className="text-zinc-500">{label} </span>
      {children}
    </p>
  );
}

/**
 * Opens a file of the PR at a line; the report's every location goes through
 * it. `canOpen` says whether a path is one of the PR's files: the report is
 * model-written, so a path it names is only a link when the PR has that file.
 */
export interface OpenLocation {
  open: (path: string, line?: number) => void;
  canOpen: (path: string) => boolean;
}

export function Location({
  path,
  line,
  onOpen,
  className = "text-[11px]",
  label,
}: {
  path?: string;
  line?: number;
  onOpen: OpenLocation;
  className?: string;
  /** What to show after the path; `:line` by default. */
  label?: string;
}) {
  if (!path) return null;
  const text = `${path}${label ?? (line ? `:${line}` : "")}`;
  if (!onOpen.canOpen(path)) {
    return <span className={`break-all font-mono text-zinc-400 ${className}`}>{text}</span>;
  }
  return (
    <button
      type="button"
      onClick={() => onOpen.open(path, line)}
      className={`break-all font-mono text-sky-400 hover:text-sky-300 ${className}`}
    >
      {text}
    </button>
  );
}

/** Paths the reviewer has marked viewed. */
type Viewed = ReadonlySet<string>;

const NONE_VIEWED: Viewed = new Set();

const isViewed = (viewed: Viewed, path?: string) => !!path && viewed.has(path);

/** Struck through and dimmed once its file is viewed. */
const viewedClass = (done: boolean) => (done ? "line-through opacity-50" : "");

/** Says a layer stacked on this PR changes the finding's line, so it may be fixed there. */
function UpstackNote({
  upstack,
  path,
  line,
}: {
  upstack: VerificationUpstack | null;
  path?: string;
  line?: number;
}) {
  const layer = changedUpstack(upstack, path, line);
  if (!layer) return null;
  return (
    <button
      type="button"
      onClick={() => openExternal(layer.url)}
      title="A PR stacked on this one changes this line; it may already be fixed there."
      className="rounded border border-sky-800 px-1 py-0.5 text-[10px] text-sky-300 hover:bg-sky-950"
    >
      changed in #{layer.number} above
    </button>
  );
}

/** A report item's actions, less what an answer from an older commit can't do: its lines may have moved. */
function ItemActions({
  target,
  current,
  folded,
  rejectedBefore,
  actions,
}: {
  target: ItemTarget;
  current: boolean;
  folded?: boolean;
  rejectedBefore?: RejectedBefore;
  actions?: ReportActions;
}) {
  return (
    <ReportItemActions
      {...target}
      folded={folded}
      rejectedBefore={rejectedBefore}
      actions={current ? actions : actions && { feedback: actions.feedback }}
    />
  );
}

/** A stop for the next and previous shortcuts on an item with nothing to post. */
function ItemStop({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    // biome-ignore lint/a11y/useSemanticElements: a fieldset would restyle one line of buttons
    <div
      data-review-item="finding"
      role="group"
      aria-label={label}
      tabIndex={-1}
      className="flex flex-wrap items-center gap-1.5 text-[11px] outline-none"
    >
      {children}
    </div>
  );
}

const LINK = "text-sky-400 hover:text-sky-300";

const TRIPWIRE_LABEL: Record<VerificationTripwire["kind"], string> = {
  build: "Runs code or sets rules",
  binary: "Binary",
  "hidden-text": "Hidden text",
  "opaque-blob": "Encoded string",
  "test-tampering": "Tests",
};

/**
 * The places Yarvis's fixed rules flagged for the malicious-intent check.
 * Listed whatever the check made of them, since the point is that a model's
 * reading can't make one disappear.
 */
function TripwireList({
  tripwires,
  omitted,
  onOpen,
}: {
  tripwires: VerificationTripwire[];
  omitted: number;
  onOpen: OpenLocation;
}) {
  return (
    <ul className="space-y-0.5 text-xs">
      {tripwires.map((t, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: two tripwires can share a kind, path and line
        <li key={i} className="flex flex-wrap items-center gap-2">
          <span className="text-zinc-500">{TRIPWIRE_LABEL[t.kind]}</span>
          <Location path={t.path} line={t.line} onOpen={onOpen} />
          <span className="text-zinc-400">{t.note}</span>
        </li>
      ))}
      {omitted > 0 && <li className="text-zinc-500">{omitted} more not listed.</li>}
    </ul>
  );
}

/** How the second opinion's verdicts add up, and whether it was a different model at all. */
function SecondOpinionNote({ second }: { second: SecondOpinionCheck }) {
  const warning = sameModelWarning(second.sameModelSections);
  return (
    <div className="text-[11px] text-zinc-500">
      {secondOpinionSummary(second).map((line) => (
        <p key={line} className={line === warning ? "text-amber-300" : undefined}>
          {line}
        </p>
      ))}
    </div>
  );
}

const COMMAND_STATUS: Record<RepoCommand["status"], string> = {
  passed: "Passed",
  failed: "Failed",
  "not-run": "Not run",
  "couldnt-run": "Couldn't run",
};

/**
 * Under a repo or playbook check: which commit the repo's instructions came
 * from, how the commands they asked for ran, and the steps nobody could take.
 */
function InstructedNote({
  label,
  check,
  instructions,
  commands = [],
}: {
  label: string;
  check: InstructedCheck;
  instructions?: RepoInstructions;
  commands?: RepoCommand[];
}) {
  const skipped = check.skipped ?? [];
  if (!instructions && skipped.length === 0 && commands.length === 0) return null;
  return (
    <div className="space-y-1 text-xs text-zinc-400">
      <p className="text-zinc-300">{label}</p>
      {instructions && (
        <p>
          Instructions from {instructions.branch} at{" "}
          <code className="font-mono">{instructions.commit.slice(0, 7)}</code>:{" "}
          {instructions.files.length === 0
            ? "the repo has none."
            : `${instructions.files.join(", ")}${instructions.omitted > 0 ? `, and ${instructions.omitted} more left out` : ""}.`}
        </p>
      )}
      {commands.length > 0 && (
        <ul className="space-y-1">
          {commands.map((c, i) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: two commands can be the same
            <li key={i}>
              <details>
                <summary className="cursor-pointer">
                  <span className="text-zinc-300">{COMMAND_STATUS[c.status]}</span>{" "}
                  <code className="font-mono">{c.argv.join(" ")}</code>
                  {c.reason && <span className="text-zinc-500"> ({c.reason})</span>}
                </summary>
                <p className="mt-1 text-zinc-500">{c.why}</p>
                {c.output && (
                  <pre className="mt-1 max-h-48 overflow-auto whitespace-pre-wrap rounded bg-zinc-900 p-2 font-mono text-[11px] text-zinc-400">
                    {c.output}
                  </pre>
                )}
              </details>
            </li>
          ))}
        </ul>
      )}
      {skipped.length > 0 && (
        <details>
          <summary className="cursor-pointer">
            {skipped.length} {skipped.length === 1 ? "step" : "steps"} left for you
          </summary>
          <ul className="mt-1 space-y-0.5">
            {skipped.map((s, i) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: two steps can read the same
              <li key={i}>
                <span className="text-zinc-300">{s.step}</span>{" "}
                <span className="text-zinc-500">{s.reason}</span>
              </li>
            ))}
          </ul>
        </details>
      )}
    </div>
  );
}

/**
 * Why a theme is risky and what shows the risk is handled. A report from
 * before themes carried proof has no `proofs`, so it says nothing either way
 * rather than "no proof found".
 */
function ThemeRiskDetail({ theme, onOpen }: { theme: ChangeTheme; onOpen: OpenLocation }) {
  if (theme.risk === "none" || theme.proofs === undefined) return null;
  return (
    <>
      {theme.riskWhy && <Labelled label="Risk:">{theme.riskWhy}</Labelled>}
      {theme.proofs.length > 0 ? (
        <div className="text-xs">
          <span
            {...explained("Proof it's handled", CLAIM_HELP)}
            className="cursor-help text-zinc-500"
          >
            Proof it's handled:
          </span>
          <ul className="ml-3 list-disc space-y-0.5 pl-2">
            {theme.proofs.map((p) => (
              <li key={`${p.text}:${p.path}:${p.line}`}>
                <EvidenceLine proof={p} onOpen={onOpen} />
              </li>
            ))}
          </ul>
        </div>
      ) : (
        <Labelled label="Proof it's handled:" tone="text-amber-300">
          None found
        </Labelled>
      )}
      {theme.unmitigated && (
        <Labelled label="Not covered:" tone="text-amber-200">
          {theme.unmitigated}
        </Labelled>
      )}
    </>
  );
}

/** What a theme changes, what shows its risk is handled, and its files. */
function ThemeDetail({ theme, onOpen }: { theme: ChangeTheme; onOpen: OpenLocation }) {
  return (
    <>
      <Labelled label="Change:">{theme.description}</Labelled>
      <ThemeRiskDetail theme={theme} onOpen={onOpen} />
      <div className="flex flex-wrap gap-x-3 gap-y-0.5">
        {theme.files.map((f) => (
          <Location
            key={f.path}
            path={f.path}
            line={f.lines?.start}
            label={f.lines ? `:${f.lines.start}-${f.lines.end}` : ""}
            onOpen={onOpen}
          />
        ))}
      </div>
    </>
  );
}

function ThemeChips({ theme }: { theme: ChangeTheme }) {
  return (
    <>
      <span
        className={`rounded border px-1 py-0.5 text-[10px] uppercase ${COHESION_CLASS[theme.cohesion]}`}
      >
        {COHESION_LABEL[theme.cohesion]}
      </span>
      <span
        {...explained(THEME_RISK_LABEL[theme.risk], THEME_RISK_HELP)}
        className={`cursor-help rounded border px-1 py-0.5 text-[10px] ${THEME_RISK_CLASS[theme.risk]}`}
      >
        {THEME_RISK_LABEL[theme.risk]}
      </span>
    </>
  );
}

/** One verified, unclear or already raised claim, with the code behind it. */
function ClaimItem({
  claim: c,
  onOpen,
  viewed,
  current,
  actions,
}: {
  claim: VerificationClaim;
  onOpen: OpenLocation;
  viewed: Viewed;
  current: boolean;
  actions?: ReportActions;
}) {
  const covering = findingListLabel(c.coveredBy);
  return (
    <li className={`space-y-0.5 ${viewedClass(isViewed(viewed, c.path))}`}>
      <div className="flex flex-wrap items-center gap-2">
        <span
          className={`rounded border px-1 py-0.5 text-[10px] uppercase ${CLAIM_CLASS[c.status]}`}
        >
          {claimBadge(c)}
        </span>
        <span className="text-zinc-200">{c.claim}</span>
        <span className="text-[11px] text-zinc-500">{c.source}</span>
        <Location path={c.path} line={c.line} onOpen={onOpen} />
        <Location path={c.test?.path} line={c.test?.line} onOpen={onOpen} />
        {covering && <span className="text-[11px] text-zinc-500">see {covering}</span>}
      </div>
      <p className="text-xs text-zinc-400">{c.evidence}</p>
      <SessionNote answer={c.sessionAnswer} />
      {c.proof?.current && <p className="text-xs text-zinc-400">{c.proof.reason}</p>}
      {c.behaviours?.map((b) => (
        <p
          key={`${b.behaviour}:${b.path}:${b.line}`}
          className="flex flex-wrap items-center gap-x-2 text-xs text-zinc-500"
        >
          <span>Covers: {b.behaviour}</span>
          <Location path={b.path} line={b.line} onOpen={onOpen} />
        </p>
      ))}
      <ItemActions target={claimTarget(c)} current={current} actions={actions} />
    </li>
  );
}

/** Something the code does that no claim covers. */
function UnclaimedItem({
  item,
  label,
  ctx: { onOpen, viewed, actions },
  current,
}: {
  item: SeenBehaviour;
  label: string;
  ctx: ItemContext;
  current: boolean;
}) {
  return (
    <li className={`space-y-0.5 ${viewedClass(isViewed(viewed, item.path))}`}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-zinc-200">{item.behaviour}</span>
        <Location path={item.path} line={item.line} onOpen={onOpen} />
      </div>
      <ItemActions target={unclaimedTarget(item, label)} current={current} actions={actions} />
    </li>
  );
}

/** What the claims were checked against. */
function Tickets({ claims }: { claims: VerificationClaims }) {
  const { tickets } = claims;
  return (
    <>
      {claims.items.length === 0 && <p className="text-xs text-zinc-500">No claims to check.</p>}
      {tickets && (
        <p className="flex flex-wrap items-center gap-1.5 text-xs text-zinc-500">
          {tickets.length === 0 ? (
            "Checked against the title and description; no tickets were read."
          ) : (
            <>
              Checked against the title, description and
              {tickets.map((t, i) => (
                <span key={t.key}>
                  <button
                    type="button"
                    title={t.title}
                    onClick={() => openExternal(t.url)}
                    className="text-sky-400 hover:text-sky-300"
                  >
                    {t.key}
                  </button>
                  {i < tickets.length - 1 && ","}
                </span>
              ))}
            </>
          )}
        </p>
      )}
    </>
  );
}

const files = (n: number) => `${n} ${n === 1 ? "file" : "files"}`;

/** What the checks read, when they read it all, and the bulk they only skimmed. */
function ReadFiles({ coverage, onOpen }: { coverage: VerificationCoverage; onOpen: OpenLocation }) {
  const { skimmed, notExamined, examined } = coverage;
  return (
    <>
      {notExamined.length === 0 && (
        <p className="text-xs text-zinc-500">
          At least one check read each of the {files(examined)} to read
          {skimmed.length > 0 ? `, and skimmed ${files(skimmed.length)}` : ""}.
        </p>
      )}
      {skimmed.length > 0 && (
        <details className="text-xs text-zinc-400">
          <summary className="cursor-pointer">Generated, skimmed: {files(skimmed.length)}</summary>
          <p className="mt-1 text-zinc-500">
            Lockfiles and generated, vendored or minified files. The checks read only their first
            page.
          </p>
          <ul className="mt-1 space-y-1">
            {skimmed.map((s) => (
              <li key={s.path}>
                <Location path={s.path} label="" className="text-xs" onOpen={onOpen} />{" "}
                <span className="text-zinc-500">({s.kind})</span>
              </li>
            ))}
          </ul>
        </details>
      )}
    </>
  );
}

/** Where a must-read's diff comes from: the review PR, at the head its lines are for. */
export interface DiffSource {
  workspaceId: string;
  pr: Pick<ReviewWorkspacePr, "id" | "headSha" | "mergeBaseSha">;
}

/** Most diff rows a snippet shows before sending the reader to the file. */
const SNIPPET_MAX_ROWS = 80;

/** The hunks of a must-read's diff that touch its lines, read through the review's diff cache. */
function SnippetRows({
  source,
  path,
  lines,
}: {
  source: DiffSource;
  path: string;
  lines?: { start: number; end: number };
}) {
  const diff = useReviewFileDiff(source.workspaceId, source.pr, path);
  const rows = useMemo(
    () => (diff.data && !diff.data.tooLarge ? rowsInRange(parsePatch(diff.data.patch), lines) : []),
    [diff.data, lines],
  );
  if (!diff.data) {
    return diff.error ? (
      <p className="mt-1 text-red-300">Couldn't load the diff.</p>
    ) : (
      <p className="mt-1 text-zinc-500">Loading…</p>
    );
  }
  if (rows.length === 0) {
    return (
      <p className="mt-1 text-zinc-500">
        {diff.data.tooLarge ? "The diff is too large to show here." : "No changes in these lines."}
      </p>
    );
  }
  return (
    <pre className="mt-1 max-h-80 overflow-auto rounded border border-zinc-800 bg-zinc-950 py-1 font-mono text-[11px] leading-snug">
      {rows.slice(0, SNIPPET_MAX_ROWS).map((r, i) => (
        // Rows have no id of their own, and their order is fixed once parsed.
        // biome-ignore lint/suspicious/noArrayIndexKey: see above
        <div key={i} className={`whitespace-pre px-2 ${rowClass(r.kind)}`}>
          <span className="mr-2 inline-block w-8 select-none text-right text-zinc-600">
            {r.rightLine ?? ""}
          </span>
          {r.text}
        </div>
      ))}
      {rows.length > SNIPPET_MAX_ROWS && (
        <div className="px-2 text-zinc-500">
          {rows.length - SNIPPET_MAX_ROWS} more lines: open the file to read them.
        </div>
      )}
    </pre>
  );
}

/**
 * A must-read's part of the diff. Read only while open, so a closed report
 * loads nothing, and opening it again after a failure asks again.
 */
function DiffSnippet({
  source,
  path,
  lines,
}: {
  source: DiffSource;
  path: string;
  lines?: { start: number; end: number };
}) {
  const [open, setOpen] = useState(false);
  return (
    <details className="text-xs" onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary className="cursor-pointer text-zinc-500 hover:text-zinc-300">Show the diff</summary>
      {open && <SnippetRows source={source} path={path} lines={lines} />}
    </details>
  );
}

/** A place to read: its question, its lines, and what already looks off or unclear in it. */
function MustReadItem({
  entry,
  onOpen,
  viewed,
  actions,
  diffSource,
  raisedAbove,
}: {
  entry: VerificationMustRead;
  onOpen: OpenLocation;
  viewed: Viewed;
  actions?: ReportActions;
  /** Absent where the diff can't be read, or the must-reads are for an older head. */
  diffSource?: DiffSource;
  /** Its lines hold a problem the page already lists. */
  raisedAbove: boolean;
}) {
  const flags = entry.flags ?? [];
  return (
    <li className={`space-y-0.5 text-sm ${viewedClass(isViewed(viewed, entry.path))}`}>
      <p className="text-zinc-200">{entry.reason}</p>
      {raisedAbove && (
        <p className="text-[11px] text-zinc-500">A problem above is about these lines.</p>
      )}
      <Location
        path={entry.path}
        line={entry.lines?.start}
        label={entry.lines ? `:${entry.lines.start}–${entry.lines.end}` : ""}
        className="text-xs"
        onOpen={onOpen}
      />
      {diffSource && <DiffSnippet source={diffSource} path={entry.path} lines={entry.lines} />}
      {/* Must-reads are written by the summary run, so their feedback is filed under it. */}
      <ReportItemActions
        section="summary"
        sectionLabel="Must read"
        kind="mustRead"
        item={{
          title: entry.reason,
          detail: entry.why ?? "",
          path: entry.path,
          line: entry.lines?.start,
        }}
        lines={entry.lines}
        actions={actions}
        canPost={false}
      />
      {flags.length > 0 && (
        <ul aria-label={FLAG_LABEL} className="mt-1 space-y-1.5 border-l border-amber-900/60 pl-2">
          {flags.map((flag, i) => (
            // The agent can repeat a note, so its position keeps the key unique.
            <li key={`${i}:${flag.note}`} className="space-y-0.5 text-xs">
              <div className="flex flex-wrap items-center gap-1.5">
                <span
                  title="Something in this file that already looks wrong or unclear: check it, then post it, reject it or ask about it."
                  className="rounded border border-amber-800 px-1 py-0.5 text-[10px] uppercase text-amber-300"
                >
                  {FLAG_LABEL}
                </span>
                <span className="text-amber-100">{flag.note}</span>
                {flag.line && <Location path={entry.path} line={flag.line} onOpen={onOpen} />}
              </div>
              <ReportItemActions
                section="summary"
                sectionLabel={FLAG_LABEL}
                kind="mustReadFlag"
                item={{
                  title: flag.note,
                  detail: entry.reason,
                  path: entry.path,
                  line: flag.line ?? entry.lines?.start,
                }}
                actions={actions}
              />
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

type Risk = NonNullable<VerificationReport["risk"]>;

const sameTitle = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/** The mitigations that name this risk by its title. */
const mitigationsFor = (mitigations: readonly VerificationMitigation[], title: string) =>
  mitigations.filter((m) => m.addresses && sameTitle(m.addresses, title));

function MitigationList({
  mitigations,
  onOpen,
}: {
  mitigations: readonly VerificationMitigation[];
  onOpen: OpenLocation;
}) {
  if (mitigations.length === 0) return null;
  return (
    <div className="text-xs">
      <span {...explained("Limited by", CLAIM_HELP)} className="cursor-help text-zinc-500">
        Limited by:
      </span>
      <ul className="ml-3 list-disc space-y-0.5 pl-2">
        {mitigations.map((m) => (
          <li key={`${m.text}:${m.path}:${m.line}`}>
            <EvidenceLine proof={m} onOpen={onOpen} />
          </li>
        ))}
      </ul>
    </div>
  );
}

/** The change map theme each path falls in, so scored changes can be read beside their theme. */
function themeOfPath(map: VerificationChangeMap | undefined): (path?: string) => string | null {
  const byPath = new Map<string, string>();
  for (const theme of map?.themes ?? []) {
    for (const f of theme.files) if (!byPath.has(f.path)) byPath.set(f.path, theme.title);
  }
  return (path) => {
    if (!path) return null;
    const exact = byPath.get(path);
    if (exact) return exact;
    // A folded change can name a folder.
    const folder = path.endsWith("/") ? path : `${path}/`;
    for (const [file, title] of byPath) if (file.startsWith(folder)) return title;
    return null;
  };
}

/**
 * The score: what the PR could break with nothing proven, and what is left
 * once its tests count. Older reports have only the second.
 */
function Score({
  risk,
  actions,
  levelNamed = false,
}: {
  risk: Risk;
  actions?: ReportActions;
  /** The item it is on already says the level. */
  levelNamed?: boolean;
}) {
  const { impact, level } = risk;
  const levelFeedback = <RatingFeedback target={riskLevelTarget(risk)} actions={actions} />;
  if (!impact) {
    return (
      <div className="flex flex-wrap items-center gap-2">
        {!levelNamed && (
          <span className={`shrink-0 rounded border px-1.5 py-0.5 text-xs ${RISK_CLASS[level]}`}>
            {level} risk
          </span>
        )}
        {levelFeedback}
      </div>
    );
  }
  const potential = impact.potentialBand;
  const showsPotential = potential !== undefined && potential !== impact.band;
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs">
      {showsPotential && (
        <>
          <span
            {...explained(
              `Potential ${potential}/5`,
              "The score if none of the PR's changes were proven by tests: how much could go wrong.",
            )}
            className={`cursor-help rounded border px-1.5 py-0.5 ${IMPACT_CLASS[potential]}`}
          >
            Potential {potential}/5
          </span>
          <span className="text-zinc-500" aria-hidden="true">
            →
          </span>
        </>
      )}
      <span
        {...explained(
          `Impact ${impact.band}/5`,
          showsPotential
            ? `${BAND_HELP} This counts the tests the PR has; other mitigations are listed under the risks they limit.`
            : BAND_HELP,
        )}
        className={`cursor-help rounded border px-1.5 py-0.5 ${IMPACT_CLASS[impact.band]}`}
      >
        {showsPotential ? "With its tests" : "Impact"} {impact.band}/5 · {IMPACT_LABEL[impact.band]}
      </span>
      <RatingFeedback target={impactTarget(risk, impact)} actions={actions} />
      {/* The level shows, and is asked about, only when the agent judged it stricter: otherwise the score says the same. */}
      {level !== LEVEL_FOR_BAND[impact.band] && (
        <>
          <span
            {...explained(
              `${level} risk`,
              "The risk agent judged the PR riskier than its changes score, from something the score can't see, such as a failing CI check.",
            )}
            className={`cursor-help rounded border px-1.5 py-0.5 ${RISK_CLASS[level]}`}
          >
            {level} risk
          </span>
          {levelFeedback}
        </>
      )}
    </div>
  );
}

/** A change scored 4 or 5: what to confirm, what proves it, and what to add if nothing does. */
function AttentionChange({
  change: c,
  mitigations,
  onOpen,
  viewed,
  current,
  actions,
}: {
  change: VerificationChange;
  mitigations: readonly VerificationMitigation[];
  onOpen: OpenLocation;
  viewed: Viewed;
  current: boolean;
  actions?: ReportActions;
}) {
  return (
    <li className={`space-y-0.5 ${viewedClass(isViewed(viewed, c.path))}`}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium text-zinc-200">{c.title}</span>
        <Location path={c.path} line={c.line} onOpen={onOpen} />
      </div>
      <ChangeTraits change={c} />
      {c.check && <Labelled label="Confirm:">{c.check}</Labelled>}
      {c.proof ? (
        <div className="text-xs">
          <span {...explained("Proof", CLAIM_HELP)} className="cursor-help text-zinc-500">
            Proof:{" "}
          </span>
          <EvidenceLine proof={c.proof} onOpen={onOpen} />
        </div>
      ) : null}
      {c.fix && (
        <Labelled label="To prove it:" tone="text-sky-200/90">
          {c.fix}
        </Labelled>
      )}
      <MitigationList mitigations={mitigationsFor(mitigations, c.title)} onOpen={onOpen} />
      <ItemActions target={changeTarget(c)} current={current} actions={actions} />
    </li>
  );
}

/** Every scored change, under the change map theme its file belongs to. */
function EveryChange({
  impact,
  changeMap,
  onOpen,
}: {
  impact: VerificationImpact;
  changeMap?: VerificationChangeMap;
  onOpen: OpenLocation;
}) {
  // Without a change map there are no themes, so one untitled group holds every change.
  const groups = new Map<string | null, VerificationChange[]>();
  const themeOf = themeOfPath(changeMap);
  for (const c of impact.changes) {
    const theme = changeMap ? (themeOf(c.path) ?? "In no theme") : null;
    const group = groups.get(theme);
    if (group) group.push(c);
    else groups.set(theme, [c]);
  }
  return (
    <details className="text-xs">
      <summary className="cursor-pointer text-zinc-500">
        Every scored change ({impact.changes.length})
      </summary>
      <p className="mt-1 text-[11px] text-zinc-500">
        Each change is scored 1 to 5 for how far a mistake in it could spread. Hover a label to see
        what it means. {changeMap && "Grouped by the change map's themes."}
      </p>
      <div className="mt-1.5 space-y-2">
        {[...groups].map(([theme, changes]) => (
          <div key={theme ?? ""} className="space-y-1">
            {theme && <div className="text-zinc-400">{theme}</div>}
            <ul className="space-y-1">
              {changes.map((c, i) => (
                <li key={`${i}:${c.title}`} className="flex flex-wrap items-center gap-2">
                  <span className="text-zinc-300">{c.title}</span>
                  <Location path={c.path} line={c.line} onOpen={onOpen} />
                  <ChangeTraits change={c} />
                </li>
              ))}
            </ul>
          </div>
        ))}
      </div>
    </details>
  );
}

const VERDICT_CLASS: Record<Verdict, string> = {
  changes_needed: "border-red-700 bg-red-950/40 text-red-300",
  ready: "border-emerald-800 bg-emerald-950/30 text-emerald-300",
  read_first: "border-sky-800 bg-sky-950/40 text-sky-300",
  unknown: "border-amber-700 bg-amber-950/40 text-amber-300",
};

const TONE_TEXT: Record<EvidenceItem["tone"], string> = {
  good: "text-emerald-300",
  warn: "text-amber-300",
  bad: "text-red-300",
  muted: "text-zinc-400",
};

const HEADING = "text-xs font-semibold uppercase tracking-wide";

/** Whether the opinion's reason shows without a click: when it is why the item is folded, or left open. */
const showsReason = ({ folded, opinion }: PageItem) => folded || opinion?.verdict === "unsure";

/** What only this kind of problem has, one click away. */
function MoreDetail({
  item,
  mitigations,
  onOpen,
}: {
  item: PageItem;
  mitigations: readonly VerificationMitigation[];
  onOpen: OpenLocation;
}) {
  const { source, opinion } = item;
  const limits = source.kind === "concern" ? mitigationsFor(mitigations, source.concern.title) : [];
  // Said in a few words above, so the reason can wait.
  const reason = opinion && !showsReason(item) ? opinion : undefined;
  if (source.kind !== "theme" && limits.length === 0 && !reason) return null;
  return (
    <details className="text-xs">
      <summary className="cursor-pointer text-zinc-500 hover:text-zinc-300">More</summary>
      <div className="mt-1 space-y-1">
        {source.kind === "theme" && (
          <div className="flex gap-2">
            <ThemeChips theme={source.theme} />
          </div>
        )}
        {source.kind === "theme" && <ThemeDetail theme={source.theme} onOpen={onOpen} />}
        <MitigationList mitigations={limits} onOpen={onOpen} />
        <OpinionNote opinion={reason} onOpen={onOpen} />
      </div>
    </details>
  );
}

/** What can be done with an item: its report actions, or a link to what raised it. */
function ProblemActions({
  item,
  risk,
  actions,
  onOpenMutation,
}: {
  item: PageItem;
  risk?: Risk;
  actions?: ReportActions;
  onOpenMutation?: () => void;
}) {
  const { source, target } = item;
  if (target) {
    // A folded item is brought back before it can be posted.
    const allowed = item.folded && actions ? { ...actions, poster: undefined } : actions;
    return (
      <ItemActions
        target={target}
        current={item.current}
        folded={item.folded}
        rejectedBefore={item.rejectedBefore}
        actions={allowed}
      />
    );
  }
  if (source.kind === "risk" && risk) {
    return (
      <ItemStop label={item.title}>
        <Score risk={risk} actions={actions} levelNamed />
      </ItemStop>
    );
  }
  const url = source.kind === "evidence" ? source.entry?.url : null;
  const mutation = source.kind === "mutation" ? mutationTarget(source.run) : null;
  return (
    <ItemStop label={item.title}>
      {url && (
        <button type="button" onClick={() => openExternal(url)} className={LINK}>
          Open on the PR
        </button>
      )}
      {source.kind === "mutation" && onOpenMutation && (
        <button type="button" onClick={onOpenMutation} className={LINK}>
          Open mutation testing
        </button>
      )}
      {mutation && <RatingFeedback target={mutation} actions={actions} />}
    </ItemStop>
  );
}

const PREVENTION_LABEL: Record<PreventionSuggestion["kind"], string> = {
  "lint-rule": "a lint rule",
  hook: "a hook",
  test: "a test",
  "custom-tool": "a custom check",
};

const counted = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** The suggestions ticked to send to a session. */
interface PreventionTicks {
  ids: readonly string[];
  toggle: (id: string) => void;
  /** A session is being started with them. */
  starting: boolean;
}

/** What would stop a problem from recurring: one line, with what backs it a click away. */
function Prevention({
  suggestion: s,
  onOpen,
  ticks,
  onDismiss,
}: {
  suggestion: PreventionSuggestion;
  onOpen: OpenLocation;
  ticks?: PreventionTicks;
  onDismiss?: (id: string) => Promise<void>;
}) {
  const [dismissing, setDismissing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dismiss = async () => {
    setDismissing(true);
    setError(null);
    try {
      await onDismiss?.(s.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setDismissing(false);
    }
  };
  const alarms = s.falseAlarms.length;
  const pastPrs = new Set(s.pastCases.map((c) => refNumber(c.pr))).size;
  return (
    <div className="flex items-start gap-2 text-xs">
      {ticks && !s.started && (
        <input
          type="checkbox"
          aria-label={`Send to a session: ${s.change}`}
          checked={ticks.ids.includes(s.id)}
          disabled={ticks.starting || dismissing}
          onChange={() => ticks.toggle(s.id)}
        />
      )}
      <details className="min-w-0">
        <summary className="cursor-pointer text-zinc-400 hover:text-zinc-200">
          Stop this recurring with {PREVENTION_LABEL[s.kind]}: {s.change} · seen on{" "}
          {counted(pastPrs, "other PR")} ·{" "}
          {alarms > 0 && <>{counted(alarms, "likely false alarm")} · </>}runs in{" "}
          <code>{s.check.name}</code>
        </summary>
        <div className="mt-1 ml-3 space-y-1 text-zinc-400">
          <div>
            <span className="text-zinc-500">You agreed with:</span>
            <ul className="space-y-0.5">
              {s.pastCases.map((c, i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: past cases have no id and never reorder while shown
                <li key={i}>
                  <button
                    type="button"
                    onClick={() => openExternal(prWebUrl(c.pr))}
                    className={LINK}
                  >
                    #{refNumber(c.pr)}
                  </button>{" "}
                  {c.title}
                </li>
              ))}
            </ul>
          </div>
          {alarms > 0 && (
            <div>
              <span className="text-zinc-500">Would also flag:</span>
              <ul className="space-y-0.5">
                {s.falseAlarms.map((a) => (
                  <li key={`${a.path}:${a.line}`}>
                    <Location path={a.path} line={a.line} onOpen={onOpen} />
                  </li>
                ))}
              </ul>
            </div>
          )}
          <div>
            <span className="text-zinc-500">Joins:</span>{" "}
            <Location path={s.check.path} line={s.check.line} onOpen={onOpen} />
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {onDismiss && !s.workspaceId && (
              <button
                type="button"
                onClick={() => void dismiss()}
                disabled={dismissing || ticks?.starting}
                title="Yarvis won't suggest this again in this repo."
                className="rounded border border-zinc-700 px-1.5 py-0.5 text-[11px] text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
              >
                Dismiss
              </button>
            )}
            {error && (
              <span role="alert" className="text-red-400">
                {error}
              </span>
            )}
          </div>
        </div>
      </details>
      {s.workspaceId ? (
        <button
          type="button"
          onClick={() => requestOpenWorkspace({ id: s.workspaceId as string })}
          className={`shrink-0 ${LINK}`}
        >
          Open workspace
        </button>
      ) : (
        s.started && <span className="shrink-0 text-zinc-500">Session started</span>
      )}
    </div>
  );
}

interface ItemContext {
  /** True for a section that is out of date only because the PR's description changed. */
  readOlderDescription: (section?: string) => boolean;
  report: VerificationReport | null;
  onOpen: OpenLocation;
  viewed: Viewed;
  actions?: ReportActions;
  upstack: VerificationUpstack | null;
  onOpenMutation?: () => void;
  preventionTicks?: PreventionTicks;
  onDismissPrevention?: (id: string) => Promise<void>;
}

/** One problem: its title and place, what goes wrong and the fix, who found it, and its actions. */
function Problem({ item, ctx }: { item: PageItem; ctx: ItemContext }) {
  const { onOpen, viewed, actions, upstack } = ctx;
  const { source, opinion } = item;
  const risk = ctx.report?.risk;
  const mitigations = risk?.mitigations.map(asMitigation) ?? [];
  const changes = source.kind === "risk" ? source.changes : [];
  return (
    <li className={`space-y-0.5 text-sm ${viewedClass(isViewed(viewed, item.path))}`}>
      <div className="flex flex-wrap items-center gap-2">
        <span
          className={`rounded border px-1 py-0.5 text-[10px] uppercase ${SEVERITY_CLASS[item.severity]}`}
        >
          {item.badge}
        </span>
        <span className="font-medium text-zinc-200">{item.title}</span>
        <Location path={item.path} line={item.line} onOpen={onOpen} />
      </div>
      {item.details.map((l) => (
        <p key={l.label ?? ""} className="text-xs text-zinc-400">
          {l.label && <span className="text-zinc-500">{l.label} </span>}
          {l.text}
        </p>
      ))}
      {item.claims.map((c) => (
        <div key={`${c.source}:${c.claim}`}>
          <p className="text-xs text-amber-200">
            Claim {CLAIM_LABEL[c.status].toLowerCase()}: {c.claim}
          </p>
          <SessionNote answer={c.sessionAnswer} />
        </div>
      ))}
      <div className="flex flex-wrap items-center gap-x-2 text-[11px] text-zinc-500">
        <span>{item.foundBy.join(", ")}</span>
        {item.noLine && (
          <span
            className="text-amber-300"
            title="Yarvis couldn't find the code this quotes, so check it before acting on it."
          >
            No line given
          </span>
        )}
        {!item.current && (
          <span className="text-amber-300">
            older {ctx.readOlderDescription(item.target?.section) ? "description" : "head"}
          </span>
        )}
        {item.tests && (
          <span title="From the risk check's score of this change.">{item.tests}</span>
        )}
        {opinion && !showsReason(item) && (
          <span className={opinion.verdict === "disagree" ? "text-amber-300" : undefined}>
            {OPINION_LABEL[opinion.verdict]}
          </span>
        )}
        <UpstackNote
          upstack={item.current && source.kind === "finding" ? upstack : null}
          path={item.path}
          line={item.line}
        />
      </div>
      {showsReason(item) && <OpinionNote opinion={opinion} onOpen={onOpen} />}
      <SessionNote answer={item.sessionAnswer} />
      <MoreDetail item={item} mitigations={mitigations} onOpen={onOpen} />
      {item.prevention && (
        <Prevention
          key={item.prevention.id}
          suggestion={item.prevention}
          onOpen={onOpen}
          ticks={ctx.preventionTicks}
          onDismiss={ctx.onDismissPrevention}
        />
      )}
      <ProblemActions
        item={item}
        risk={risk}
        actions={actions}
        onOpenMutation={ctx.onOpenMutation}
      />
      {changes.length > 0 && (
        <details className="text-xs">
          <summary className="cursor-pointer text-zinc-500 hover:text-zinc-300">
            {changes.length} {changes.length === 1 ? "change" : "changes"} scored 4 or 5
          </summary>
          <ul className="mt-1 space-y-2">
            {changes.map((c, i) => (
              <AttentionChange
                // Folded entries can share a title and have no location, so the position keeps keys unique.
                key={`${i}:${c.title}`}
                change={c}
                mitigations={mitigations}
                onOpen={onOpen}
                viewed={viewed}
                current={item.current}
                actions={actions}
              />
            ))}
          </ul>
        </details>
      )}
    </li>
  );
}

/** Why the verdict isn't ready, as counts that open the section naming each one. */
function VerdictReasons({
  reasons,
  onShow,
}: {
  reasons: readonly VerdictReason[];
  onShow: (section: NonNullable<VerdictReason["listedIn"]>) => void;
}) {
  if (reasons.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-x-1.5 text-zinc-300">
      <span className="text-zinc-500">Why:</span>
      {reasons.map(({ text, listedIn }, i) => (
        <Fragment key={text}>
          {i > 0 && (
            <span className="text-zinc-600" aria-hidden="true">
              ·
            </span>
          )}
          {listedIn ? (
            <button type="button" onClick={() => onShow(listedIn)} className={LINK}>
              {text}
            </button>
          ) : (
            <span>{text}</span>
          )}
        </Fragment>
      ))}
    </div>
  );
}

/**
 * Whether the suggested verdict was right. Any check may have settled it, so it
 * is filed under the first one current, or under the one that already has an
 * answer, which then doesn't vanish when an earlier check finishes.
 */
function VerdictFeedback({ page, actions }: { page: ReviewPage; actions?: ReportActions }) {
  const feedback = actions?.feedback;
  if (!feedback) return null;
  const targets = REPORT_SECTIONS.filter((s) => page.currentSections.has(s)).map((s) =>
    verdictTarget(page, s),
  );
  const answered = targets.find(({ section, kind, item }) => {
    const runId = feedback.runFor(section);
    return runId && feedback.get(section, runId, feedbackItemKey(kind, item))?.verdict;
  });
  const target = answered ?? targets[0];
  // Keyed so a rejection being typed about one verdict isn't saved against the next.
  return target ? <RatingFeedback key={page.verdict} target={target} actions={actions} /> : null;
}

/** What nothing here vouches for. Never folded: a long file list scrolls in place instead. */
function NotCoveredSection({
  ref,
  gaps,
  onOpen,
  onShowChecks,
}: {
  ref: RefObject<HTMLElement | null>;
  gaps: NotCovered[];
  onOpen: OpenLocation;
  onShowChecks: () => void;
}) {
  return (
    <section
      ref={ref}
      tabIndex={-1}
      aria-label="Not covered"
      className="space-y-1.5 rounded border border-amber-800 bg-amber-950/30 p-3 outline-none"
    >
      <div className="flex items-center justify-between gap-2">
        <h3 className={`${HEADING} text-amber-300`}>Not covered</h3>
        <button type="button" onClick={onShowChecks} className={`text-[11px] ${LINK}`}>
          Go to the checks
        </button>
      </div>
      <ul className="space-y-1.5 text-xs text-amber-200">
        {gaps.map((gap) => (
          <li key={gap.id} className="break-words">
            {gap.text}
            {gap.files && (
              <ul className="mt-0.5 max-h-40 space-y-0.5 overflow-y-auto">
                {gap.files.map((f) => (
                  <li key={f.path}>
                    <Location path={f.path} label="" onOpen={onOpen} />
                    {f.reason && <span className="text-amber-200/70"> {f.reason}</span>}
                  </li>
                ))}
              </ul>
            )}
          </li>
        ))}
      </ul>
    </section>
  );
}

/** A row that opens in place. Its count is what it holds, so nothing folds away unseen. */
function Fold({
  title,
  count,
  detail = String(count),
  children,
}: {
  title: string;
  count: number;
  /** What to show for the count, when a number alone says too little. */
  detail?: string;
  children: React.ReactNode;
}) {
  if (count === 0) return null;
  return (
    <details className="py-1.5 text-sm">
      <summary className="cursor-pointer text-zinc-300 hover:text-zinc-100">
        {title} <span className="text-zinc-500">({detail})</span>
      </summary>
      <div className="mt-2 space-y-2 pl-4">{children}</div>
    </details>
  );
}

/** Claims whose test showed them, so there is nothing left to read. */
const FOLDED_PROOF = ["proved", "unchanged"] as const;

/** The claims counted, with the unmet ones last, as "raised above". */
function claimsDetail(claims: readonly VerificationClaim[]): string {
  const raised = claims.filter((c) => isUnmetClaim(c.status)).length;
  return [
    claimCounts(claims.filter((c) => !isUnmetClaim(c.status))),
    raised > 0 && `${raised} raised above`,
  ]
    .filter(Boolean)
    .join(", ");
}

/** The risk score and everything scored, less the changes already listed on a high-risk problem. */
function Scores({ page, ctx }: { page: ReviewPage; ctx: ItemContext }) {
  const { report, onOpen, viewed, actions } = ctx;
  if (!report) return null;
  const { risk, approach, secondOpinion, repoVerify, playbookVerify, claims, coverage } = report;
  const riskItem = page.needsAnswer.find((n) => n.source.kind === "risk");
  const attention = attentionChanges(report);
  const mitigations = risk?.mitigations.map(asMitigation) ?? [];
  const titles = [...(risk?.concerns ?? []), ...attention].map((r) => r.title);
  const unplaced = mitigations.filter(
    (m) => !m.addresses || !titles.some((t) => sameTitle(t, m.addresses)),
  );
  const simpler = page.needsAnswer.some((n) => n.source.kind === "approach");
  return (
    <div className="space-y-3">
      {risk && (
        <div className="space-y-1">
          {!riskItem && <Score risk={risk} actions={actions} />}
          {!riskItem && risk.clientImpact && (
            <Labelled label="If it's wrong, users see:" tone="text-zinc-300">
              {risk.clientImpact}
            </Labelled>
          )}
          {risk.impact && (
            <p className="text-[11px] text-zinc-500">
              {countsText(risk.impact.counts)}
              {risk.impact.raisedByVolume > 0 &&
                ` · raised from ${IMPACT_LABEL[risk.impact.highestChangeBand]} by the number of changes, so splitting the PR would lower it`}
            </p>
          )}
          {unplaced.length > 0 && (
            <div className="text-xs">
              <span className="text-zinc-500">Other mitigations in the PR:</span>
              <ul className="ml-3 list-disc space-y-0.5 pl-2">
                {unplaced.map((m) => (
                  <li key={`${m.text}:${m.path}:${m.line}`}>
                    <EvidenceLine proof={m} onOpen={onOpen} />
                    {m.addresses && <span className="text-zinc-500"> (limits: {m.addresses})</span>}
                  </li>
                ))}
              </ul>
            </div>
          )}
          {!riskItem && attention.length > 0 && (
            <ul className="space-y-2">
              {attention.map((c, i) => (
                <AttentionChange
                  // Position keeps keys unique, as on a high-risk problem.
                  key={`${i}:${c.title}`}
                  change={c}
                  mitigations={mitigations}
                  onOpen={onOpen}
                  viewed={viewed}
                  current={page.currentSections.has("risk")}
                  actions={actions}
                />
              ))}
            </ul>
          )}
          {risk.impact && (
            <EveryChange impact={risk.impact} changeMap={report.changeMap} onOpen={onOpen} />
          )}
        </div>
      )}
      {approach && !simpler && (
        <ul>
          <li className="space-y-0.5 text-xs text-zinc-400">
            <p>
              <span className="text-zinc-300">{APPROACH_LABEL[approach.rating]}:</span>{" "}
              {approach.reason}
            </p>
            <ItemActions
              target={approachTarget(approach)}
              current={page.currentSections.has("approach")}
              actions={actions}
            />
          </li>
        </ul>
      )}
      {claims && <Tickets claims={claims} />}
      {secondOpinion && <SecondOpinionNote second={secondOpinion} />}
      {repoVerify && (
        <InstructedNote
          label={CHECK_LABEL.repoVerify}
          check={repoVerify}
          instructions={repoVerify.instructions}
          commands={repoVerify.commands}
        />
      )}
      {playbookVerify && (
        <InstructedNote label={CHECK_LABEL.playbookVerify} check={playbookVerify} />
      )}
      {coverageKnown(coverage) && <ReadFiles coverage={coverage} onOpen={onOpen} />}
    </div>
  );
}

/**
 * The review on one page, each fact once: the verdict and what the PR is for,
 * the problems to settle, the few places to read, and what nothing covered.
 * The rest folds into counted rows. What goes where is decided in
 * `lib/reviewWorkspaces/reviewPage`.
 *
 * The report is model-written from an outsider's code, so its text is shown
 * as plain text and its paths link only to files the PR has.
 */
export default function VerificationReportView({
  page,
  report,
  onOpen,
  viewed = NONE_VIEWED,
  actions,
  upstack = null,
  diffSource,
  onOpenMutation,
  onDismissPrevention,
  onStartPrevention,
  preventionUnlimitedTools,
  tools,
  checks,
  claimProof,
}: {
  page: ReviewPage;
  report: VerificationReport | null;
  onOpen: OpenLocation;
  viewed?: Viewed;
  /** What the PRs stacked on this one change in it, read at the PR's head. */
  upstack?: VerificationUpstack | null;
  /** Absent where items can't be sent anywhere or judged. */
  actions?: ReportActions;
  /** Where a must-read's diff snippet is read from. */
  diffSource?: DiffSource;
  onOpenMutation?: () => void;
  onDismissPrevention?: (id: string) => Promise<void>;
  /** Starts one session on the ticked suggestions. */
  onStartPrevention?: (ids: string[]) => Promise<void>;
  /** That session would run on an agent whose tools Yarvis can't limit. */
  preventionUnlimitedTools?: boolean;
  /** Buttons at the end of the verdict line. */
  tools?: React.ReactNode;
  /** The checklist and its run controls, folded with the scores. */
  checks?: React.ReactNode;
  /** The claims' tests and the button that runs them. Once they all `ran`, it folds in with the claims. */
  claimProof?: { ran: boolean; panel: React.ReactNode };
}) {
  const claimItems = (claims: readonly VerificationClaim[]) => (
    <ul className="space-y-1.5">
      {claims.map((c) => (
        <ClaimItem
          key={`${c.source}:${c.claim}:${c.path}:${c.line}`}
          claim={c}
          onOpen={onOpen}
          viewed={viewed}
          current={page.currentSections.has("claims")}
          actions={actions}
        />
      ))}
    </ul>
  );
  const [ticked, setTicked] = useState<string[]>([]);
  const [startingSession, setStartingSession] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  // Only what is still shown and waiting: a rejected finding takes its suggestion with it.
  const picked = [...page.needsAnswer, ...page.low, ...page.followUps].flatMap(({ prevention }) =>
    prevention && !prevention.started && ticked.includes(prevention.id) ? [prevention.id] : [],
  );
  const startSession = async () => {
    setStartingSession(true);
    setStartError(null);
    try {
      await onStartPrevention?.(picked);
    } catch (e) {
      setStartError(e instanceof Error ? e.message : String(e));
    } finally {
      setStartingSession(false);
    }
  };
  const proofInFold = !!claimProof?.ran && page.claims.length > 0;
  const readOlderDescription = (section?: string) =>
    [...page.storyOutdatedSections].some((s) => s === section);
  const ctx: ItemContext = {
    readOlderDescription,
    report,
    onOpen,
    viewed,
    actions,
    upstack,
    onOpenMutation,
    preventionTicks: onStartPrevention && {
      ids: picked,
      toggle: (id) => {
        setStartError(null);
        setTicked((ids) => (ids.includes(id) ? ids.filter((i) => i !== id) : [...ids, id]));
      },
      starting: startingSession,
    },
    onDismissPrevention,
  };
  const checksFold = useRef<HTMLDetailsElement>(null);
  const needsAnswer = useRef<HTMLElement>(null);
  const notCovered = useRef<HTMLElement>(null);
  const showSection = (section: NonNullable<VerdictReason["listedIn"]>) => {
    const target = (section === "needsAnswer" ? needsAnswer : notCovered).current;
    target?.scrollIntoView({ block: "start" });
    target?.focus({ preventScroll: true });
  };
  // With nothing to show yet, running the checks is what the page is for.
  const [checksOpenAtFirst] = useState(!page.anyResult);
  const showChecks = () => {
    const fold = checksFold.current;
    if (!fold) return;
    fold.open = true;
    fold.scrollIntoView({ block: "start" });
    fold.querySelector("summary")?.focus({ preventScroll: true });
  };
  const summaryIsCurrent = page.currentSections.has("summary");
  const read = (entry: VerificationMustRead, raisedAbove = false) => (
    <MustReadItem
      key={entry.path}
      entry={entry}
      raisedAbove={raisedAbove}
      onOpen={onOpen}
      viewed={viewed}
      actions={actions && (summaryIsCurrent ? actions : { feedback: actions.feedback })}
      // The diff is read at the current head, so it matches only current must-reads.
      diffSource={summaryIsCurrent ? diffSource : undefined}
    />
  );
  const list = (items: PageItem[]) => (
    <ul className="space-y-3">
      {items.map((item) => (
        <Problem key={item.id} item={item} ctx={ctx} />
      ))}
    </ul>
  );
  const unclaimed = (items: SeenBehaviour[]) => (
    <ul className="space-y-1.5">
      {items.map((u) => (
        <UnclaimedItem
          key={`${u.behaviour}:${u.path}:${u.line}`}
          item={u}
          label={page.unclaimedLabel}
          ctx={ctx}
          current={page.currentSections.has("claims")}
        />
      ))}
    </ul>
  );
  const problems = page.needsAnswer;
  const flaggedReads = page.moreReads.filter((m) => m.entry.flags?.length).length;
  const tripwires = report?.malice?.tripwires ?? [];
  const tripwiresOmitted = report?.malice?.tripwiresOmitted ?? 0;
  const unmapped = report?.changeMap?.unmapped ?? [];
  const otherFiles = new Set([
    ...page.themes.flatMap((t) => t.files.map((f) => f.path)),
    ...unmapped,
  ]);

  return (
    <div className="space-y-5">
      <header className="space-y-1.5">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs">
          <h2
            className={`rounded border px-2 py-0.5 text-sm font-semibold ${VERDICT_CLASS[page.verdict]}`}
          >
            {VERDICT_LABEL[page.verdict]}
          </h2>
          <VerdictReasons reasons={page.reasons} onShow={showSection} />
          {!page.reasons.some((r) => r.kind === "ci") && (
            <span className={TONE_TEXT[page.ci.tone]}>{page.ci.text}</span>
          )}
          {page.ranAt && <span className="text-zinc-500">{page.ranAt}</span>}
          <VerdictFeedback page={page} actions={actions} />
          {tools && <span className="ml-auto">{tools}</span>}
        </div>
        {page.intent && <p className="text-sm text-zinc-200">{page.intent}</p>}
      </header>

      {(problems.length > 0 || page.anyResult) && (
        <section
          ref={needsAnswer}
          tabIndex={-1}
          aria-label="Needs an answer"
          className="space-y-2 outline-none"
        >
          <h3 className={`${HEADING} text-zinc-300`}>Needs an answer ({problems.length})</h3>
          {problems.length === 0 && (
            <p className="text-xs text-zinc-400">
              {page.verdict === "ready" && page.notCovered.length === 0
                ? "Nothing."
                : page.verdict === "ready"
                  ? "Nothing found, but see what isn't covered below."
                  : "Nothing found so far. That isn't a clean result until CI passes and every check has finished on this commit."}
            </p>
          )}
          <ol className="list-decimal space-y-3 pl-6 text-sm marker:text-zinc-500">
            {problems.map((item) => (
              <Problem key={item.id} item={item} ctx={ctx} />
            ))}
          </ol>
        </section>
      )}

      {page.reads.length + page.moreReads.length > 0 && (
        <section aria-label="Read these" className="space-y-2">
          <h3 className={`${HEADING} text-zinc-300`}>
            Read these ({page.reads.length})
            {!summaryIsCurrent &&
              ` · older ${readOlderDescription("summary") ? "description" : "head"}`}
          </h3>
          <ul className="space-y-2.5">{page.reads.map((entry) => read(entry))}</ul>
          <Fold
            title="More places to read"
            count={page.moreReads.length}
            detail={
              flaggedReads > 0
                ? `${page.moreReads.length}, ${flaggedReads} with something that looks off`
                : undefined
            }
          >
            <ul className="space-y-2.5">
              {page.moreReads.map((m) => read(m.entry, m.raisedAbove))}
            </ul>
          </Fold>
        </section>
      )}

      {page.notCovered.length > 0 && (
        <NotCoveredSection
          ref={notCovered}
          gaps={page.notCovered}
          onOpen={onOpen}
          onShowChecks={showChecks}
        />
      )}

      {!proofInFold && claimProof?.panel}

      <div className="divide-y divide-zinc-800 border-y border-zinc-800">
        <Fold title="Low findings" count={page.low.length}>
          {list(page.low)}
        </Fold>
        <Fold title="Follow-ups" count={page.followUps.length}>
          {list(page.followUps)}
        </Fold>
        <Fold title="Disproved by the second opinion" count={page.disproved.length}>
          {list(page.disproved)}
        </Fold>
        <Fold title="You rejected this before" count={page.rejected.length}>
          {list(page.rejected)}
        </Fold>
        <Fold
          title={claimsLabel(report?.claims ?? {})}
          count={page.claims.length}
          detail={claimsDetail(page.claims)}
        >
          {report?.claims?.unclaimed && (
            <p className="text-xs text-zinc-500">
              Replaces Claims. Proved: its test fails without the change and passes with it. Weaker
              proof: without the change it can't load. Unchanged: it passes both ways. Tested: a
              test checks it, but no run has shown it. Argued: only the code shows it. Unverified:
              the code can't show it, or the line given for it isn't there.
            </p>
          )}
          {claimItems(page.claims.filter((c) => !FOLDED_PROOF.some((o) => o === proofOutcome(c))))}
          {FOLDED_PROOF.map((outcome) => {
            const shown = page.claims.filter((c) => proofOutcome(c) === outcome);
            return (
              <Fold key={outcome} title={PROOF_LABEL[outcome]} count={shown.length}>
                {claimItems(shown)}
              </Fold>
            );
          })}
          {proofInFold && claimProof.panel}
        </Fold>
        <Fold title={page.unclaimedLabel} count={page.unclaimed.length}>
          <p className="text-xs text-zinc-500">
            {report?.claims?.claimsNotMatched
              ? "The code does this. Some of the PR's claims weren't checked, and one of those may cover it."
              : "The code does this and the PR doesn't say so."}{" "}
            Worth a closer look, but it doesn't count towards the verdict.
          </p>
          {unclaimed(page.unclaimed.filter((u) => !u.minor))}
          <Fold title="Minor" count={page.unclaimed.filter((u) => u.minor).length}>
            {unclaimed(page.unclaimed.filter((u) => u.minor))}
          </Fold>
        </Fold>
        <Fold title="Tripwires to confirm" count={tripwires.length + tripwiresOmitted}>
          <TripwireList tripwires={tripwires} omitted={tripwiresOmitted} onOpen={onOpen} />
        </Fold>
        <Fold title="Other files, by theme" count={otherFiles.size}>
          <ul className="space-y-2.5">
            {page.themes.map((theme) => (
              <li key={`${theme.title}:${theme.files[0]?.path}`} className="space-y-1">
                <div
                  className={`flex flex-wrap items-center gap-2 ${viewedClass(theme.files.every((f) => isViewed(viewed, f.path)))}`}
                >
                  <ThemeChips theme={theme} />
                  <span className="font-medium text-zinc-200">{theme.title}</span>
                </div>
                <ThemeDetail theme={theme} onOpen={onOpen} />
                <ItemActions
                  target={themeTarget(theme)}
                  current={page.currentSections.has("changeMap")}
                  actions={actions}
                />
              </li>
            ))}
          </ul>
          {unmapped.length > 0 && (
            <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-xs text-zinc-500">
              <span>In no theme:</span>
              {unmapped.map((path) => (
                <Location key={path} path={path} onOpen={onOpen} />
              ))}
            </div>
          )}
        </Fold>
        <details ref={checksFold} open={checksOpenAtFirst} className="py-1.5 text-sm">
          <summary className="cursor-pointer text-zinc-300 hover:text-zinc-100">
            Checks and scores{" "}
            <span className="text-zinc-500">
              ({page.ran} of {page.total} run)
            </span>
          </summary>
          <div className="mt-2 space-y-4 pl-4">
            {checks}
            <Scores page={page} ctx={ctx} />
          </div>
        </details>
      </div>

      {picked.length > 0 && (
        <div className="flex items-center gap-3">
          <Button size="sm" disabled={startingSession} onClick={() => void startSession()}>
            Start a session with {picked.length}
          </Button>
          {preventionUnlimitedTools && (
            <p className="text-xs text-amber-300">
              Your default agent isn't Claude Code, so Yarvis can't limit its tools, and the brief
              quotes findings from other people's PRs.
            </p>
          )}
        </div>
      )}
      {startError && (
        <p role="alert" className="text-xs text-red-400">
          {startError}
        </p>
      )}
    </div>
  );
}
