import { type ReactNode, useEffect, useState } from "react";
import {
  type CriteriaProblem,
  type CriteriaReview,
  cancelFactoryRun,
  FACTORY_CACHE_KEYS,
  type FactoryEvent,
  type FactoryRequest,
  type FactoryRun,
  type FactoryRunDetail,
  type FactoryRunMetrics,
  type FactoryStep,
  type FactoryStepKind,
  getFactoryRunDetail,
  isPaused,
  MAX_NOTE_CHARS,
  moveFactoryRun,
  NOTE_SAVED,
  type PrFinding,
  type PrReview,
  type RefineVerdict,
  setFactoryRunPaused,
  tellFactoryRun,
  ticketRef,
} from "../../lib/factory";
import { SHIP_STAGE_LABEL } from "../../lib/headsDown";
import { useCachedResource } from "../../lib/resourceCache";
import { formatRelativeTime } from "../../lib/time";
import RefreshingIndicator from "../RefreshingIndicator";
import { errorText, STATUS_CLASS, statusLabel } from "./board";
import { RequestCard } from "./FactoryRequests";

/** Steps finish on the server's minute tick, so the page re-reads on its own. */
const POLL_MS = 10_000;

const VERDICT_LABEL: Record<RefineVerdict, string> = {
  complete: "complete",
  gaps: "had gaps",
  vague: "too vague",
  too_big: "too big for one PR",
};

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
        {run.criteriaAccepted
          ? "Acceptance criteria, as you accepted them with the plan"
          : "Acceptance criteria, as the planner wrote them"}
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
/** A duration as the metrics block shows it: "42s", "7m", "2h 5m". */
function formatDuration(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

/** The ended run's numbers. "Not recorded" stands for a null: no transcript
 *  was found, or the number doesn't apply to this run. */
function RunMetricsBlock({ metrics }: { metrics: FactoryRunMetrics }) {
  const none = "not recorded";
  const count = (n: number | null) => (n === null ? none : n.toLocaleString());
  const time = (s: number | null) => (s === null ? none : formatDuration(s));
  const rows: [string, string][] = [
    ["Isolation", metrics.builderIsolation ?? none],
    ["PR reviewer fix rounds", count(metrics.reviewerFixRounds)],
    ["CI fix rounds", count(metrics.ciFixRounds)],
    ["Build time", time(metrics.buildSeconds)],
    ["To first commit", time(metrics.firstCommitSeconds)],
    ["To merge", time(metrics.mergeSeconds)],
    [
      "Tokens (in / out / cache read / cache write)",
      metrics.inputTokens === null
        ? none
        : [
            metrics.inputTokens,
            metrics.outputTokens,
            metrics.cacheReadTokens,
            metrics.cacheWriteTokens,
          ]
            .map((n) => (n ?? 0).toLocaleString())
            .join(" / "),
    ],
    ["Sandbox denials", count(metrics.sandboxDenials)],
    ["Commands not found", count(metrics.missingToolCommands)],
    ["Questions from the builder", count(metrics.bellItems)],
  ];
  return (
    <section className="space-y-1" aria-label="Run metrics">
      <h2 className="text-sm font-semibold text-zinc-200">Metrics</h2>
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-xs">
        {rows.map(([label, value]) => (
          <div key={label} className="contents">
            <dt className="text-zinc-500">{label}</dt>
            <dd className="text-zinc-300">{value}</dd>
          </div>
        ))}
      </dl>
      <p className="text-xs text-zinc-500">
        Read from {metrics.transcripts} Claude Code transcript
        {metrics.transcripts === 1 ? "" : "s"}. Sandbox denials and missing commands are counted
        from the builder's command output, so they are rough.
      </p>
    </section>
  );
}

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
function StepLine({
  step,
  onOpenWorkspace,
}: {
  step: FactoryStep;
  onOpenWorkspace: (workspaceId: string) => void;
}) {
  const { workspaceId } = step;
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
      {workspaceId ? (
        <button
          type="button"
          className="ml-2 text-indigo-300 hover:text-indigo-200"
          onClick={() => onOpenWorkspace(workspaceId)}
        >
          Open workspace
        </button>
      ) : null}
    </li>
  );
}

/** What each of the run's events means, in the app's words. */
const EVENT_LABEL: Record<string, string> = {
  queued: "Queued",
  refining: "Planner started",
  refined: "Planner wrote the criteria",
  checker_sent_back: "Checker sent the criteria back",
  building: "Build started",
  pr_review: "PR sent to the reviewer",
  pr_sent_back: "Reviewer sent the PR back",
  pr_review_again: "PR goes back to the reviewer",
  pr_open: "PR passed review",
  shipping: "Ship stream took the PR",
  pr_head_moved: "The PR changed after review",
  pr_change_shipped: "You chose to ship the changed PR",
  step_reported: "A step reported",
  answer_sent: "Your answer was sent",
  reminded: "The session was reminded to report",
  escalated: "Asked you to step in",
  requeue_refused: "Couldn't queue the ticket again",
  failed: "Failed",
  cancelled: "Cancelled",
  user_note: "You left a note",
  note_delivered: "Your note went to the running session",
  paused: "You paused the run",
  resumed: "You resumed the run",
};

function eventLabel(kind: string): string {
  return EVENT_LABEL[kind] ?? kind.replace(/_/g, " ");
}

interface TimelineEntry {
  key: string;
  at: string;
  text: string;
  detail: string | null;
  /** A note no session has been given yet. */
  undelivered?: boolean;
}

/** The run's events and requests, oldest first. */
function timeline(
  events: FactoryEvent[],
  requests: FactoryRequest[],
  unreadNoteIds: string[],
): TimelineEntry[] {
  const unread = new Set(unreadNoteIds);
  const entries: TimelineEntry[] = events.map((e) => ({
    key: `e:${e.id}`,
    at: e.createdAt,
    text: eventLabel(e.kind),
    detail: e.detail,
    undelivered: unread.has(e.id),
  }));
  for (const request of requests) {
    entries.push({
      key: `q:${request.id}`,
      at: request.createdAt,
      text: `Asked you: ${request.title}`,
      detail: null,
    });
    if (request.status === "answered" && request.answeredAt) {
      const what = [request.choice, request.answer].filter(Boolean).join(" — ");
      const via = request.answeredVia === "chat" ? " (through the assistant)" : "";
      entries.push({
        key: `a:${request.id}`,
        at: request.answeredAt,
        text: `You answered${via}: ${request.title}`,
        detail: what || null,
      });
    }
  }
  return entries.sort((a, b) => Date.parse(a.at) - Date.parse(b.at));
}

function Timeline({ entries }: { entries: TimelineEntry[] }) {
  if (entries.length === 0) return null;
  return (
    <section className="space-y-1">
      <h2 className="text-sm font-semibold text-zinc-200">Timeline</h2>
      <ol className="space-y-0.5 text-xs">
        {entries.map((entry) => (
          <li key={entry.key} className="text-zinc-400">
            <span className="text-zinc-500">{formatRelativeTime(entry.at)}</span>{" "}
            <span className="text-zinc-300">{entry.text}</span>
            {entry.detail ? <span className="text-zinc-500">: {entry.detail}</span> : null}
            {entry.undelivered ? (
              <span className="ml-1 text-amber-400">(not delivered yet)</span>
            ) : null}
          </li>
        ))}
      </ol>
    </section>
  );
}

/** The user's note for a live run. A refine or build step with no question
 *  open gets it now; otherwise it waits for the next step that talks to a
 *  session. No confirm: the user typed it. */
function TellRun({ runId, onSent }: { runId: string; onSent: () => Promise<unknown> }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const send = async () => {
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      const { delivered } = await tellFactoryRun(runId, text);
      setText("");
      setResult(delivered ? "Sent to the running session, and saved on the run." : NOTE_SAVED);
      await onSent();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="space-y-1">
      <h2 className="text-sm font-semibold text-zinc-200">Tell the run something</h2>
      <textarea
        aria-label="Note for the run"
        className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2 py-1 text-sm text-zinc-200"
        rows={2}
        maxLength={MAX_NOTE_CHARS}
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
      <div className="flex items-center gap-2 text-xs">
        <ActionButton disabled={busy || text.trim() === ""} onClick={() => void send()}>
          Send
        </ActionButton>
        {result ? <span className="text-zinc-400">{result}</span> : null}
        {error ? <span className="text-red-400">{error}</span> : null}
      </div>
    </section>
  );
}

/** The page's outlined action button. */
function ActionButton({
  disabled,
  onClick,
  children,
}: {
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      className="rounded-lg border border-zinc-800 px-2 py-1 text-zinc-300 hover:border-zinc-600 disabled:opacity-50"
      disabled={disabled}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

const LIVE: FactoryRun["status"][] = ["queued", "building", "pr_open"];
/** A shipping run has nothing left for the engine to start, so only these pause. */
const PAUSABLE: FactoryRun["status"][] = ["queued", "building"];

/**
 * One run's page: where it is, what waits on the user, the criteria, each
 * step and review, and a timeline of everything that happened to it. Text a
 * session or reviewer wrote is always labelled as theirs.
 */
export default function FactoryRunPage({
  runId,
  onBack,
  onOpenWorkspace,
  onOpenHeadsDown,
  onChanged,
}: {
  runId: string;
  onBack: () => void;
  onOpenWorkspace: (workspaceId: string) => void;
  /** Opens the Heads down page, where the run's ship stream is. */
  onOpenHeadsDown: () => void;
  /** Called after an action here, so the board re-reads. */
  onChanged: () => Promise<unknown>;
}) {
  const res = useCachedResource<FactoryRunDetail>(FACTORY_CACHE_KEYS.run(runId), () =>
    getFactoryRunDetail(runId),
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { refresh } = res;
  useEffect(() => {
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  const act = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      await Promise.all([refresh(), onChanged()]);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const back = (
    <button type="button" className="text-sm text-zinc-400 hover:text-zinc-100" onClick={onBack}>
      ← Factory
    </button>
  );
  const detail = res.data;
  if (!detail) {
    return (
      <div className="mx-auto max-w-4xl space-y-3">
        {back}
        {res.error ? <p className="text-sm text-red-400">{res.error}</p> : null}
      </div>
    );
  }
  const { run, events, requests } = detail;
  const open = requests.filter((r) => r.status === "open");
  const paused = isPaused(run);

  return (
    <div className="mx-auto max-w-4xl space-y-5">
      <div className="flex items-center gap-3">
        {back}
        <RefreshingIndicator active={res.refreshing} />
      </div>
      <header className="space-y-1">
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <span className={`font-medium ${STATUS_CLASS[run.status]}`}>{statusLabel(run)}</span>
          {paused ? (
            <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-amber-300">Paused</span>
          ) : null}
          {run.sourceKind === "github_issue" && run.sourceUrl ? (
            <a
              href={run.sourceUrl}
              target="_blank"
              rel="noreferrer"
              className="text-zinc-500 hover:text-zinc-300"
            >
              {run.repoOwner}/{run.repoName}#{run.sourceNumber}
            </a>
          ) : (
            <span className="text-zinc-500">
              {run.repoOwner}/{ticketRef(run)}
            </span>
          )}
          {run.lineName ? (
            <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-zinc-400">{run.lineName}</span>
          ) : null}
          {run.builderIsolation ? (
            <span
              className="rounded bg-zinc-800 px-1.5 py-0.5 text-zinc-400"
              title="How the builder was isolated from your credentials"
            >
              Builder: {run.builderIsolation}
            </span>
          ) : null}
          {run.tooBig ? (
            <span className="rounded bg-amber-950 px-1.5 py-0.5 text-amber-300">
              Too big for one PR
            </span>
          ) : null}
        </div>
        <h1 className="text-lg font-semibold text-zinc-100">{run.sourceTitle}</h1>
        <div className="flex flex-wrap items-center gap-2 text-xs">
          {run.prUrl ? (
            <a
              href={run.prUrl}
              target="_blank"
              rel="noreferrer"
              className="rounded-lg border border-emerald-900 px-2 py-1 text-emerald-300 hover:border-emerald-700"
            >
              PR #{run.prNumber}
            </a>
          ) : null}
          {run.workStreamId ? (
            <ActionButton onClick={onOpenHeadsDown}>
              Ship stream{run.shipStage ? `: ${SHIP_STAGE_LABEL[run.shipStage]}` : ""}
            </ActionButton>
          ) : null}
          {run.status === "pr_open" && run.shippedHeadSha ? (
            <span className="text-zinc-500">Reviewed at {run.shippedHeadSha.slice(0, 7)}</span>
          ) : null}
          <span className="ml-auto flex gap-2">
            {run.status === "queued" ? (
              <>
                <ActionButton
                  disabled={busy}
                  onClick={() => void act(() => moveFactoryRun(run.id, "up"))}
                >
                  Move up
                </ActionButton>
                <ActionButton
                  disabled={busy}
                  onClick={() => void act(() => moveFactoryRun(run.id, "down"))}
                >
                  Move down
                </ActionButton>
              </>
            ) : null}
            {PAUSABLE.includes(run.status) ? (
              <ActionButton
                disabled={busy}
                onClick={() => void act(() => setFactoryRunPaused(run.id, !paused))}
              >
                {paused ? "Resume this run" : "Pause this run"}
              </ActionButton>
            ) : null}
            {LIVE.includes(run.status) ? (
              <button
                type="button"
                className="rounded-lg border border-zinc-800 px-2 py-1 text-zinc-400 hover:border-red-800 hover:text-red-300"
                disabled={busy}
                onClick={() => void act(() => cancelFactoryRun(run.id))}
              >
                Cancel
              </button>
            ) : null}
          </span>
        </div>
        {run.error ? <p className="text-xs text-red-400">{run.error}</p> : null}
        {error ? <p className="text-sm text-red-400">{error}</p> : null}
      </header>

      {open.length > 0 ? (
        <section className="space-y-2">
          <h2 className="text-sm font-semibold text-zinc-200">Waiting on you ({open.length})</h2>
          <ul className="space-y-2">
            {open.map((request) => (
              <RequestCard
                key={request.id}
                request={request}
                onAnswered={() => Promise.all([refresh(), onChanged()])}
              />
            ))}
          </ul>
        </section>
      ) : null}

      {LIVE.includes(run.status) ? (
        <TellRun runId={run.id} onSent={() => Promise.all([refresh(), onChanged()])} />
      ) : null}

      <Criteria run={run} />

      {run.steps.length > 0 ? (
        <section className="space-y-1">
          <h2 className="text-sm font-semibold text-zinc-200">Steps</h2>
          <ul className="space-y-0.5">
            {run.steps.map((step) => (
              <StepLine key={step.id} step={step} onOpenWorkspace={onOpenWorkspace} />
            ))}
          </ul>
        </section>
      ) : null}

      <CriteriaReviews reviews={run.criteriaReviews} />
      <PrReviews reviews={run.prReviews} />
      {detail.metrics ? <RunMetricsBlock metrics={detail.metrics} /> : null}
      <Timeline entries={timeline(events, requests, detail.unreadNoteIds)} />
    </div>
  );
}
