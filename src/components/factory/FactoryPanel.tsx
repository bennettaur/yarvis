import { useEffect, useState } from "react";
import {
  type CriteriaProblem,
  type CriteriaReview,
  cancelFactoryRun,
  enqueueFactoryRun,
  FACTORY_CACHE_KEYS,
  type FactoryConfig,
  type FactoryRun,
  type FactoryRunStatus,
  type FactoryStage,
  type FactoryStep,
  type FactoryStepKind,
  getFactoryConfig,
  listFactoryRuns,
  moveFactoryRun,
  type PrFinding,
  type PrReview,
  type RefineVerdict,
  saveFactoryConfig,
} from "../../lib/factory";
import { SHIP_STAGE_LABEL } from "../../lib/headsDown";
import { listRepos, type Repo } from "../../lib/repos";
import { useCachedResource } from "../../lib/resourceCache";
import { type FactoryLine, getSettings, type Settings } from "../../lib/settings";
import RefreshingIndicator from "../RefreshingIndicator";
import FactoryRequests from "./FactoryRequests";

/**
 * The factory's queue: tickets waiting, the ones being built in a workspace,
 * and the draft PRs they produced, through review and their ship stream.
 * The server runs everything; this page queues tickets, reorders and cancels
 * them, and shows where each one is.
 */

/** Builds finish on the server's minute tick, so the list re-reads on its own. */
const POLL_MS = 10_000;

const NO_RUNS: FactoryRun[] = [];
const NO_REPOS: Repo[] = [];
const NO_LINES: FactoryLine[] = [];

const STATUS_LABEL: Record<FactoryRunStatus, string> = {
  queued: "Queued",
  building: "Building",
  pr_open: "Shipping",
  merged: "Merged",
  closed: "PR closed",
  handed_off: "Handed to you",
  failed: "Failed",
  cancelled: "Cancelled",
};

const STATUS_CLASS: Record<FactoryRunStatus, string> = {
  queued: "text-zinc-400",
  building: "text-amber-400",
  pr_open: "text-emerald-400",
  merged: "text-emerald-400",
  closed: "text-zinc-500",
  handed_off: "text-zinc-400",
  failed: "text-red-400",
  cancelled: "text-zinc-500",
};

/** A building run's label says where it is. */
const STAGE_LABEL: Record<FactoryStage, string> = {
  refine: "Refining",
  criteria_review: "Checking criteria",
  gate_a: "Criteria to approve",
  build_queued: "Starting build",
  build: "Building",
  pr_review: "Reviewing the PR",
};

const VERDICT_LABEL: Record<RefineVerdict, string> = {
  complete: "complete",
  gaps: "had gaps",
  vague: "too vague",
  too_big: "too big for one PR",
};

/** What an `app` run with an open PR is waiting on, from its open request. */
const APP_REQUEST_LABEL: Record<string, string> = {
  approve_pr: "Waiting for your approval",
  pr_closed: "PR closed on GitHub",
  pr_head_changed: "PR changed after review",
  app_pr_unpublished: "PR has commits the factory didn't publish",
  app_checks_failed: "CI failed",
  app_head_moved: "PR moved after your approval",
  app_merge_refused: "GitHub refused the merge",
};

function appPrLabel(run: FactoryRun): string {
  const asked = run.openRequestPurpose ? APP_REQUEST_LABEL[run.openRequestPurpose] : undefined;
  if (asked) return asked;
  if (run.approvalReviewId === null) return "Waiting for your approval";
  return run.prReadyAt === null ? "Approved, marking ready" : "Approved, merging once CI passes";
}

function statusLabel(run: FactoryRun): string {
  if (run.status === "building" && run.stage) return STAGE_LABEL[run.stage];
  // An app run has no ship stream: Yarvis merges it once you approve and CI passes.
  if (run.status === "pr_open" && run.githubIdentity === "app") {
    return appPrLabel(run);
  }
  if (run.status === "pr_open" && run.shipStage) {
    return `Shipping (${SHIP_STAGE_LABEL[run.shipStage]})`;
  }
  return STATUS_LABEL[run.status];
}

/** The criteria refine wrote and its notes, all labelled as the planner's. */
function Criteria({ run }: { run: FactoryRun }) {
  const criteria = run.criteria ?? [];
  if (criteria.length === 0 && !run.refineNotes && !run.gateAPassedBy) return null;
  return (
    <div className="mt-2 space-y-1 rounded-lg border border-zinc-800 px-3 py-2 text-xs">
      {run.gateAPassedBy ? (
        <p className="text-zinc-400">{GATE_A_PASSED_BY[run.gateAPassedBy]}</p>
      ) : null}
      <p className="text-zinc-500">
        Acceptance criteria, as the planner wrote them
        {run.refineVerdict ? ` (it judged the ticket ${VERDICT_LABEL[run.refineVerdict]})` : ""}:
      </p>
      {criteria.length > 0 ? (
        <ol className="list-decimal space-y-0.5 pl-5 text-zinc-300">
          {criteria.map((criterion, i) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: criteria can repeat and never reorder
            <li key={i}>{criterion}</li>
          ))}
        </ol>
      ) : null}
      {run.refineNotes ? (
        <p className="whitespace-pre-wrap text-zinc-400">
          <span className="text-zinc-500">The planner's notes: </span>
          {run.refineNotes}
        </p>
      ) : null}
    </div>
  );
}

const PROBLEM_LABEL: Record<CriteriaProblem["kind"], string> = {
  missing: "missing",
  untestable: "untestable",
  contradicts_ticket: "contradicts the ticket",
  beyond_ticket: "beyond the ticket",
  other: "other",
};

function reviewOutcome(review: CriteriaReview): string {
  if (review.verdict === "pass") return "the checker passed them";
  if (review.verdict === "revise") return "the checker asked for changes";
  return review.error ? "the check failed" : "checking";
}

const GATE_A_PASSED_BY: Record<NonNullable<FactoryRun["gateAPassedBy"]>, string> = {
  user: "Approved by you",
  auto: "Let through by the line",
  auto_after_checker: "Let through by the line after the checker passed them",
};

/** A reviewer asking for a person: the ask is the app's, only the reason is
 *  the model's, so only the reason carries the label. */
function NeedsHuman({ who, reason }: { who: string; reason: string | null }) {
  return (
    <p className="mt-0.5 text-amber-400">
      The {who} wants a person to look
      {reason ? (
        <>
          <span className="text-zinc-500"> — the {who}'s words: </span>
          {reason}
        </>
      ) : null}
    </p>
  );
}

/** What the criteria checker said each round, labelled as its words. Failed
 *  attempts show only that they failed: the run's error text stays on the
 *  agent run. */
function CriteriaReviews({ reviews }: { reviews: CriteriaReview[] }) {
  if (reviews.length === 0) return null;
  return (
    <ul className="mt-2 space-y-1 text-xs">
      {reviews.map((review) => (
        <li key={review.id} className="text-zinc-400">
          <span className="font-medium text-zinc-300">Criteria check, round {review.round}</span>
          {": "}
          {reviewOutcome(review)}
          {review.checkoutDirty ? (
            <span className="text-amber-400">
              {" "}
              (the planner's checkout had uncommitted changes)
            </span>
          ) : null}
          {review.needsHuman ? <NeedsHuman who="checker" reason={review.needsHumanReason} /> : null}
          {review.evidence?.length ? (
            <div className="mt-0.5">
              <p className="text-zinc-500">The checker's evidence, criterion by criterion:</p>
              <ul className="list-disc space-y-0.5 pl-5 text-zinc-400">
                {review.evidence.map((item) => (
                  <li key={item.n}>
                    Criterion {item.n}: {item.ok ? "met" : "not met"} — {item.evidence}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          {review.problems?.length ? (
            <ul className="mt-0.5 list-disc space-y-0.5 pl-5 text-zinc-400">
              {review.problems.map((problem, i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: a review's problems never reorder
                <li key={i}>
                  <span className="text-zinc-500">
                    The checker says ({PROBLEM_LABEL[problem.kind]}
                    {problem.criterion ? `, criterion ${problem.criterion}` : ""}):{" "}
                  </span>
                  {problem.detail}
                </li>
              ))}
            </ul>
          ) : null}
        </li>
      ))}
    </ul>
  );
}

const FINDING_LABEL: Record<PrFinding["kind"], string> = {
  unmet: "criterion not met",
  bug: "bug",
  out_of_scope: "out of scope",
  safety: "safety",
  other: "other",
};

function prReviewOutcome(review: PrReview): string {
  if (review.verdict === "pass") return "the reviewer passed it";
  if (review.verdict === "fix") return "the reviewer asked for fixes";
  return review.error ? "the review failed" : "reviewing";
}

/** What the PR reviewer said each time, labelled as its words. Failed
 *  attempts show only that they failed. */
function PrReviews({ reviews }: { reviews: PrReview[] }) {
  if (reviews.length === 0) return null;
  return (
    <ul className="mt-2 space-y-1 text-xs">
      {reviews.map((review) => (
        <li key={review.id} className="text-zinc-400">
          <span className="font-medium text-zinc-300">
            PR review of #{review.prNumber}, round {review.round}
          </span>
          {": "}
          {prReviewOutcome(review)}
          {review.diffTruncated ? <span className="text-amber-400"> (Diff cut short)</span> : null}
          {review.appFlag ? <p className="mt-0.5 text-amber-400">{review.appFlag}</p> : null}
          {review.needsHuman ? (
            <NeedsHuman who="reviewer" reason={review.needsHumanReason} />
          ) : null}
          {review.criteriaResults?.length ? (
            <div className="mt-0.5">
              <p className="text-zinc-500">The reviewer's evidence, criterion by criterion:</p>
              <ul className="list-disc space-y-0.5 pl-5 text-zinc-400">
                {review.criteriaResults.map((item) => (
                  <li key={item.n}>
                    Criterion {item.n}: {item.met ? "met" : "not met"} — {item.evidence}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          {review.findings?.length ? (
            <ul className="mt-0.5 list-disc space-y-0.5 pl-5 text-zinc-400">
              {review.findings.map((finding, i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: a review's findings never reorder
                <li key={i}>
                  <span className="text-zinc-500">
                    The reviewer says ({FINDING_LABEL[finding.kind]}
                    {finding.criterion ? `, criterion ${finding.criterion}` : ""}
                    {finding.location ? `, ${finding.location}` : ""}):{" "}
                  </span>
                  {finding.detail}
                </li>
              ))}
            </ul>
          ) : null}
        </li>
      ))}
    </ul>
  );
}

const STEP_KIND_LABEL: Record<FactoryStepKind, string> = {
  refine: "Refine",
  criteria_review: "Criteria check",
  pr_review: "PR review",
  build: "Build",
};

/** Whose words a step's report is. The two reviews have no session, so
 *  their summary is always the app's. */
const STEP_SPEAKER: Record<FactoryStepKind, string | null> = {
  criteria_review: null,
  pr_review: null,
  refine: "planner",
  build: "builder",
};

const STEP_LABEL: Record<FactoryStep["status"], string> = {
  running: "running",
  waiting: "waiting on you",
  done: "done",
  failed: "failed",
  cancelled: "cancelled",
};

/** A step's line on its run: what it is, where it stands, and its summary. */
function StepLine({ step }: { step: FactoryStep }) {
  return (
    <li className="text-xs text-zinc-400">
      <span className="font-medium text-zinc-300">{STEP_KIND_LABEL[step.kind]}</span>{" "}
      <span>{STEP_LABEL[step.status]}</span>
      {/* "done" and "failed" share their status's name, so only a report that
          differs from where the step ended says something new. */}
      {step.outcome && step.outcome !== step.status ? (
        <span className="text-zinc-500"> (reported {step.outcome.replace(/_/g, " ")})</span>
      ) : null}
      {step.summary ? (
        <span className="text-zinc-500">
          : {step.outcome && STEP_SPEAKER[step.kind] ? `the ${STEP_SPEAKER[step.kind]} says ` : ""}
          {step.summary}
        </span>
      ) : null}
    </li>
  );
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** A number setting that saves on blur or Enter, so typing "12" saves once. */
function ConfigNumber({
  label,
  value,
  min,
  max,
  onSave,
}: {
  label: string;
  value: number;
  min: number;
  max: number;
  onSave: (value: number) => Promise<unknown>;
}) {
  const [draft, setDraft] = useState(String(value));
  useEffect(() => setDraft(String(value)), [value]);
  const commit = () => {
    const next = Number(draft);
    if (Number.isInteger(next) && next >= min && next <= max && next !== value) {
      void onSave(next);
    } else {
      setDraft(String(value));
    }
  };
  return (
    <label className="flex items-center gap-2">
      {label}
      <input
        type="number"
        min={min}
        max={max}
        className="w-16 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-zinc-100"
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
        }}
      />
    </label>
  );
}

export default function FactoryPanel({
  onOpenWorkspace,
}: {
  onOpenWorkspace: (workspaceId: string) => void;
}) {
  const runsRes = useCachedResource<FactoryRun[]>(FACTORY_CACHE_KEYS.runs, listFactoryRuns);
  const configRes = useCachedResource<FactoryConfig>(FACTORY_CACHE_KEYS.config, getFactoryConfig);
  const reposRes = useCachedResource<Repo[]>(FACTORY_CACHE_KEYS.repos, listRepos);
  const settingsRes = useCachedResource<Settings>(FACTORY_CACHE_KEYS.settings, getSettings);
  const runs = runsRes.data ?? NO_RUNS;
  const repos = reposRes.data ?? NO_REPOS;
  const lines = settingsRes.data?.factoryLines ?? NO_LINES;
  const warningAt = settingsRes.data?.factoryInFlightWarning ?? null;

  const [lineId, setLineId] = useState("");
  const [repoId, setRepoId] = useState("");
  const [number, setNumber] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const { refresh } = runsRes;
  useEffect(() => {
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  // Until the user picks, the form queues on the first line, for the first of
  // that line's repos. A line only builds in its own repos, so the repo list
  // follows the line.
  const chosenLine = lines.find((l) => l.id === lineId) ?? lines[0];
  const lineRepos = chosenLine ? repos.filter((r) => chosenLine.repos.includes(r.id)) : NO_REPOS;
  const chosenRepo = lineRepos.find((r) => r.id === repoId)?.id ?? lineRepos[0]?.id ?? "";

  const building = runs.filter((r) => r.status === "building");
  const buildingOn = (id: string) => building.filter((r) => r.lineId === id).length;
  const overWarning = warningAt !== null && building.length > warningAt;

  const act = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const queue = () =>
    act(async () => {
      if (!chosenLine) return;
      await enqueueFactoryRun({
        lineId: chosenLine.id,
        repoId: chosenRepo,
        number: Number(number),
      });
      setNumber("");
    });

  const setConfig = (next: FactoryConfig) =>
    act(async () => {
      await saveFactoryConfig(next);
      await configRes.refresh();
    });

  // The server only swaps a run with a neighbour of the same priority, so the
  // arrows are bounded the same way.
  const queuedAtPriority = (priority: number) =>
    runs.filter((r) => r.status === "queued" && r.priority === priority);
  const config = configRes.data;

  return (
    <div className="mx-auto max-w-4xl space-y-6">
      <header className="flex flex-wrap items-center gap-3">
        <h1 className="text-lg font-semibold text-zinc-100">Factory</h1>
        <RefreshingIndicator active={runsRes.refreshing} />
        {config ? (
          <div className="ml-auto flex items-center gap-3 text-sm text-zinc-400">
            <ConfigNumber
              label="Time limit (min)"
              value={config.buildTimeoutMinutes}
              min={5}
              max={24 * 60}
              onSave={(buildTimeoutMinutes) => setConfig({ ...config, buildTimeoutMinutes })}
            />
            <button
              type="button"
              className="rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600"
              disabled={busy}
              onClick={() => void setConfig({ ...config, paused: !config.paused })}
            >
              {config.paused ? "Resume" : "Pause"}
            </button>
          </div>
        ) : null}
      </header>

      <p className="text-sm text-zinc-500">
        Queue a GitHub issue and the factory builds it: a planner writes acceptance criteria, your
        line approves them or asks you to, then a builder writes the code in a workspace of its own
        and opens a draft PR. A PR reviewer checks it against the criteria and sends fixes back,
        then a ship stream carries it. It stays a draft until you mark it ready, and you merge it.
        {config?.paused ? " Paused: queued tickets wait until you resume." : ""}
      </p>

      {lines.length > 0 ? (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-zinc-400">
          <span className={overWarning ? "font-medium text-amber-400" : "text-zinc-300"}>
            {building.length} building
            {warningAt !== null ? ` (warning past ${warningAt})` : ""}
          </span>
          {lines.map((line) => {
            const count = buildingOn(line.id);
            const over = count > line.inFlight.limit;
            return (
              <span key={line.id} className={over ? "text-amber-400" : undefined}>
                {line.name}: {count}/{line.inFlight.limit}
                {line.inFlight.mode === "warn" ? " (warn)" : ""}
              </span>
            );
          })}
        </div>
      ) : settingsRes.data ? (
        <p className="text-sm text-amber-400">
          Add a factory line in Settings → Repositories → Factory lines before queueing. A line says
          which repos it builds in, with which harness, and how many at once.
        </p>
      ) : null}

      <form
        className="flex flex-wrap items-end gap-2 rounded-xl border border-zinc-800 bg-zinc-900/50 p-4"
        onSubmit={(e) => {
          e.preventDefault();
          void queue();
        }}
      >
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Line
          <select
            className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={chosenLine?.id ?? ""}
            onChange={(e) => setLineId(e.target.value)}
          >
            {lines.map((line) => (
              <option key={line.id} value={line.id}>
                {line.name}
              </option>
            ))}
          </select>
        </label>
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Repo
          <select
            className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={chosenRepo}
            onChange={(e) => setRepoId(e.target.value)}
          >
            {lineRepos.map((repo) => (
              <option key={repo.id} value={repo.id}>
                {repo.owner}/{repo.repo}
              </option>
            ))}
          </select>
        </label>
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Issue number
          <input
            inputMode="numeric"
            className="w-28 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={number}
            onChange={(e) => setNumber(e.target.value.replace(/\D/g, ""))}
            placeholder="123"
          />
        </label>
        <button
          type="submit"
          className="rounded-lg bg-indigo-600 px-3 py-1.5 text-sm text-white hover:bg-indigo-500 disabled:opacity-50"
          disabled={busy || !chosenLine || !chosenRepo || !number}
        >
          Queue
        </button>
      </form>

      <FactoryRequests onAnswered={refresh} />

      {error ? <p className="text-sm text-red-400">{error}</p> : null}
      {runsRes.error ? <p className="text-sm text-red-400">{runsRes.error}</p> : null}

      {runs.length === 0 && !runsRes.loading ? (
        <p className="text-sm text-zinc-500">Nothing queued yet.</p>
      ) : null}

      <ul className="space-y-2">
        {runs.map((run) => {
          const peers = queuedAtPriority(run.priority);
          const place = peers.indexOf(run);
          const { workspaceId, planningWorkspaceId } = run;
          return (
            <li key={run.id} className="rounded-xl border border-zinc-800 bg-zinc-900/50 px-4 py-3">
              <div className="flex flex-wrap items-center gap-2">
                <span className={`text-xs font-medium ${STATUS_CLASS[run.status]}`}>
                  {statusLabel(run)}
                </span>
                <a
                  href={run.sourceUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="text-xs text-zinc-500 hover:text-zinc-300"
                >
                  {run.repoOwner}/{run.repoName}#{run.sourceNumber}
                </a>
                {run.lineName ? (
                  <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-xs text-zinc-400">
                    {run.lineName}
                  </span>
                ) : null}
                {run.tooBig ? (
                  <span className="rounded bg-amber-950 px-1.5 py-0.5 text-xs text-amber-300">
                    Too big for one PR
                  </span>
                ) : null}
                <span className="min-w-0 flex-1 truncate text-sm text-zinc-100">
                  {run.sourceTitle}
                </span>
                {run.status === "queued" ? (
                  <>
                    <button
                      type="button"
                      aria-label="Move up"
                      className="px-1 text-zinc-400 hover:text-zinc-100 disabled:opacity-30"
                      disabled={busy || place <= 0}
                      onClick={() => void act(() => moveFactoryRun(run.id, "up"))}
                    >
                      ↑
                    </button>
                    <button
                      type="button"
                      aria-label="Move down"
                      className="px-1 text-zinc-400 hover:text-zinc-100 disabled:opacity-30"
                      disabled={busy || place === peers.length - 1}
                      onClick={() => void act(() => moveFactoryRun(run.id, "down"))}
                    >
                      ↓
                    </button>
                  </>
                ) : null}
                {planningWorkspaceId && !workspaceId && run.status === "building" ? (
                  <button
                    type="button"
                    className="rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600"
                    onClick={() => onOpenWorkspace(planningWorkspaceId)}
                  >
                    Planner
                  </button>
                ) : null}
                {workspaceId ? (
                  <button
                    type="button"
                    className="rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600"
                    onClick={() => onOpenWorkspace(workspaceId)}
                  >
                    Workspace
                  </button>
                ) : null}
                {run.prUrl ? (
                  <a
                    href={run.prUrl}
                    target="_blank"
                    rel="noreferrer"
                    className="rounded-lg border border-emerald-900 px-2 py-1 text-xs text-emerald-300 hover:border-emerald-700"
                  >
                    PR #{run.prNumber}
                  </a>
                ) : null}
                {run.status === "queued" ||
                run.status === "building" ||
                run.status === "pr_open" ? (
                  <button
                    type="button"
                    className="rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-400 hover:border-red-800 hover:text-red-300"
                    disabled={busy}
                    onClick={() => void act(() => cancelFactoryRun(run.id))}
                  >
                    Cancel
                  </button>
                ) : null}
              </div>
              {run.steps.length > 0 ? (
                <ul className="mt-1 space-y-0.5">
                  {run.steps.map((step) => (
                    <StepLine key={step.id} step={step} />
                  ))}
                </ul>
              ) : null}
              <Criteria run={run} />
              <CriteriaReviews reviews={run.criteriaReviews ?? []} />
              <PrReviews reviews={run.prReviews ?? []} />
              {run.status === "pr_open" && run.shippedHeadSha ? (
                <p className="mt-1 text-xs text-zinc-500">
                  Reviewed at {run.shippedHeadSha.slice(0, 7)}
                </p>
              ) : null}
              {run.error ? <p className="mt-1 text-xs text-red-400">{run.error}</p> : null}
            </li>
          );
        })}
      </ul>
    </div>
  );
}
