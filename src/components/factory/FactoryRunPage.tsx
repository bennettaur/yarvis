import { type ReactNode, useEffect, useState } from "react";
import {
  type CriteriaProblem,
  type CriteriaReview,
  cancelFactoryRun,
  currentTickets,
  FACTORY_CACHE_KEYS,
  type FactoryEvent,
  type FactoryRequest,
  type FactoryRun,
  type FactoryRunDetail,
  type FactoryRunMetrics,
  type FactoryStep,
  type FactoryStepKind,
  type FactoryTicket,
  getFactoryRunDetail,
  hasManyTickets,
  isPaused,
  MAX_NOTE_CHARS,
  moveFactoryRun,
  NOTE_SAVED,
  type PrFinding,
  type PrReview,
  type RefineVerdict,
  reportFactoryProblem,
  retryFactoryTicket,
  type SeenBehaviour,
  setFactoryRunPaused,
  tellFactoryRun,
  ticketName,
  ticketRef,
} from "../../lib/factory";
import { SHIP_STAGE_LABEL } from "../../lib/headsDown";
import { useCachedResource } from "../../lib/resourceCache";
import type { BuilderIsolation } from "../../lib/settings";
import { formatDuration, formatRelativeTime } from "../../lib/time";
import RefreshingIndicator from "../RefreshingIndicator";
import { errorText, STATUS_CLASS, statusLabel, ticketClass, ticketLabel } from "./board";
import { RequestCard } from "./FactoryRequests";

/** Steps finish on the server's minute tick, so the page re-reads on its own. */
const POLL_MS = 10_000;

const VERDICT_LABEL: Record<RefineVerdict, string> = {
  complete: "complete",
  gaps: "had gaps",
  vague: "too vague",
  too_big: "too big for one PR",
};

/** Each ticket's criteria, and the number its first one has on the page. A run
 *  with several numbers them all from 1, as the criteria checker does. */
function criteriaByTicket(run: FactoryRun): { ticket: FactoryTicket; start: number }[] {
  let start = 1;
  return currentTickets(run).map((ticket) => {
    const group = { ticket, start };
    start += ticket.criteria.length;
    return group;
  });
}

/** The criteria refine wrote and its notes, all labelled as the planner's. */
function Criteria({ run }: { run: FactoryRun }) {
  const groups = hasManyTickets(run)
    ? criteriaByTicket(run).map(({ ticket, start }) => ({
        name: ticketName(ticket),
        criteria: ticket.criteria,
        start,
      }))
    : [{ name: null, criteria: run.criteria ?? [], start: 1 }];
  if (groups.every((g) => g.criteria.length === 0) && !run.refineNotes && !run.gateAPassedBy)
    return null;
  return (
    <div className="mt-2 space-y-1 rounded-lg border border-zinc-800 px-3 py-2 text-xs">
      {run.gateAPassedBy ? <p className="text-zinc-400">{PASSED_BY[run.gateAPassedBy]}</p> : null}
      {run.gateBPassedBy ? (
        <p className="text-zinc-400">Split into tickets. {PASSED_BY[run.gateBPassedBy]}</p>
      ) : null}
      <p className="text-zinc-500">
        {run.gateBPassedBy
          ? "Acceptance criteria, as the planner split them between tickets"
          : run.criteriaAccepted
            ? "Acceptance criteria, as you accepted them with the plan"
            : "Acceptance criteria, as the planner wrote them"}
        {run.refineVerdict ? ` (it judged the ticket ${VERDICT_LABEL[run.refineVerdict]})` : ""}:
      </p>
      {groups.map(({ name, criteria, start }) =>
        criteria.length > 0 ? (
          <div key={name}>
            {name ? <p className="font-medium text-zinc-400">{name}</p> : null}
            <ol start={start} className="list-decimal space-y-0.5 pl-5 text-zinc-300">
              {criteria.map((criterion, i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: criteria can repeat and never reorder
                <li key={i}>{criterion}</li>
              ))}
            </ol>
          </div>
        ) : null,
      )}
      {run.refineNotes ? (
        <p className="whitespace-pre-wrap text-zinc-400">
          <span className="text-zinc-500">The planner's notes: </span>
          {run.refineNotes}
        </p>
      ) : null}
      {run.gateBPassedBy && run.breakdown?.checks.length ? (
        <div className="text-zinc-400">
          <p className="text-zinc-500">
            What the planner says to check once everything has merged:
          </p>
          <ul className="list-disc space-y-0.5 pl-5">
            {run.breakdown.checks.map((check, i) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: checks can repeat and never reorder
              <li key={i}>{check}</li>
            ))}
          </ul>
        </div>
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

/** The title the app gives a ticket for what the final check found. */
const FIX_TITLE = "Fix what the final check found";

type ReviewSubject = NonNullable<CriteriaReview["subject"]>;

/** How each kind of review is worded: what it is called, one of the numbered
 *  things it judges, and its verdicts on one. */
const REVIEW_WORDS: Record<
  ReviewSubject,
  { title: string; item: string; ok: string; notOk: string }
> = {
  criteria: { title: "Criteria check", item: "criterion", ok: "met", notOk: "not met" },
  breakdown: { title: "Ticket check", item: "ticket", ok: "right", notOk: "not right" },
  integration: { title: "Final check", item: "item", ok: "met", notOk: "not met" },
};

function problemLabel(kind: CriteriaProblem["kind"], subject: ReviewSubject): string {
  if (subject === "breakdown" && kind === "untestable") return "can't merge by itself";
  return PROBLEM_LABEL[kind];
}

function reviewOutcome(review: CriteriaReview): string {
  if (review.subject === "integration" && review.verdict) {
    return review.verdict === "pass"
      ? "no problems in the merged code"
      : "it found problems in the merged code";
  }
  if (review.verdict === "pass") return "the checker passed them";
  if (review.verdict === "revise") return "the checker asked for changes";
  return review.error ? "the check failed" : "checking";
}

const PASSED_BY: Record<NonNullable<FactoryRun["gateAPassedBy"]>, string> = {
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
      {reviews.map((review) => {
        const subject = review.subject ?? "criteria";
        const { title, item, ok, notOk } = REVIEW_WORDS[subject];
        return (
          <li key={review.id} className="text-zinc-400">
            <span className="font-medium text-zinc-300">
              {title}, round {review.round}
            </span>
            {": "}
            {reviewOutcome(review)}
            {review.checkoutDirty ? (
              <span className="text-amber-400">
                {" "}
                (the planner's checkout had uncommitted changes)
              </span>
            ) : null}
            {review.needsHuman ? (
              <NeedsHuman who="checker" reason={review.needsHumanReason} />
            ) : null}
            {review.evidence?.length ? (
              <div className="mt-0.5">
                <p className="text-zinc-500">
                  The checker's evidence, {item} by {item}:
                </p>
                <ul className="list-disc space-y-0.5 pl-5 text-zinc-400">
                  {review.evidence.map((entry) => (
                    <li key={entry.n}>
                      {`${item[0].toUpperCase()}${item.slice(1)} ${entry.n}: ${entry.ok ? ok : notOk}`}
                      {subject === "integration" && review.criteria[entry.n - 1]
                        ? ` (${review.criteria[entry.n - 1]})`
                        : ""}{" "}
                      — {entry.evidence}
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
                      The checker says ({problemLabel(problem.kind, subject)}
                      {problem.criterion ? `, ${item} ${problem.criterion}` : ""}
                      {problem.repo ? `, in ${problem.repo}` : ""}):{" "}
                    </span>
                    {problem.detail}
                  </li>
                ))}
              </ul>
            ) : null}
          </li>
        );
      })}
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

/** What the PR reviewer said each time, labelled as its words. Failed
 *  attempts show only that they failed. `offset` is how many of the page's
 *  criteria come before the reviewed repo's, since a reviewer numbers only
 *  that repo's. */
function PrReviews({ reviews, offset = 0 }: { reviews: PrReview[]; offset?: number }) {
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
          {review.costUsd != null ? ` · $${review.costUsd.toFixed(2)}` : ""}
          {review.diffTruncated ? <span className="text-amber-400"> (Diff cut short)</span> : null}
          {review.appFlag ? <p className="mt-0.5 text-amber-400">{review.appFlag}</p> : null}
          {review.ledgerNotes?.map((note) => (
            <p key={note} className="mt-0.5 text-amber-400">
              {note}
            </p>
          ))}
          {review.needsHuman ? (
            <NeedsHuman who="reviewer" reason={review.needsHumanReason} />
          ) : null}
          {review.criteriaResults?.length ? (
            <div className="mt-0.5">
              <p className="text-zinc-500">The reviewer's evidence, criterion by criterion:</p>
              <ul className="list-disc space-y-0.5 pl-5 text-zinc-400">
                {review.criteriaResults.map((item) => (
                  <li key={item.n}>
                    Criterion {item.n + offset}: {item.met ? "met" : "not met"} — {item.evidence}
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
                    {finding.criterion ? `, criterion ${finding.criterion + offset}` : ""}
                    {finding.location ? `, ${finding.location}` : ""}):{" "}
                  </span>
                  {finding.detail}
                </li>
              ))}
            </ul>
          ) : null}
          <MinorExtras review={review} />
          <AskedFor review={review} offset={offset} />
          {review.commentsNote ? (
            <p className="mt-0.5 text-zinc-500">{review.commentsNote}</p>
          ) : null}
        </li>
      ))}
    </ul>
  );
}

/** The small things the change does that nobody asked for, which don't hold it
 *  up. The rest are among the findings. */
function MinorExtras({ review }: { review: PrReview }) {
  const minor = review.uncovered?.filter((item) => item.minor) ?? [];
  if (minor.length === 0) return null;
  return (
    <details className="mt-0.5">
      <summary className="cursor-pointer text-zinc-500">
        {minor.length} minor change{minor.length === 1 ? "" : "s"} nobody asked for
      </summary>
      <ul className="list-disc space-y-0.5 pl-5 text-zinc-400">
        {minor.map((item, i) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: a review's list never reorders
          <li key={i}>
            <Behaviour item={item} />
          </li>
        ))}
      </ul>
    </details>
  );
}

function Behaviour({ item }: { item: SeenBehaviour }) {
  return (
    <>
      {item.behaviour}{" "}
      <span className="text-zinc-500">
        ({item.path}
        {item.line ? `:${item.line}` : ""})
      </span>
    </>
  );
}

/** What asks for each thing the change does, so a wrong match can be seen. */
function AskedFor({ review, offset }: { review: PrReview; offset: number }) {
  const covered = review.covered ?? [];
  if (covered.length === 0) return null;
  return (
    <details className="mt-0.5">
      <summary className="cursor-pointer text-zinc-500">
        {covered.length} change{covered.length === 1 ? "" : "s"} matched to what asked for{" "}
        {covered.length === 1 ? "it" : "them"}
      </summary>
      <ul className="list-disc space-y-0.5 pl-5 text-zinc-400">
        {covered.map((item, i) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: a review's list never reorders
          <li key={i}>
            <Behaviour item={item} />
            {": "}
            {item.quote
              ? `“${item.quote}”`
              : `criterion ${item.criteria.map((n) => n + offset).join(", ")}`}
          </li>
        ))}
      </ul>
    </details>
  );
}

const STEP_KIND_LABEL: Record<FactoryStepKind, string> = {
  refine: "Refine",
  criteria_review: "Criteria check",
  breakdown: "Breakdown",
  breakdown_review: "Ticket check",
  pr_review: "PR review",
  integration: "Final check",
  build: "Build",
};

/** Whose words a step's report is. The reviews have no session, so
 *  their summary is always the app's. */
const STEP_SPEAKER: Record<FactoryStepKind, string | null> = {
  criteria_review: null,
  breakdown_review: null,
  breakdown: "planner",
  pr_review: null,
  integration: null,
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

function Steps({
  steps,
  onOpenWorkspace,
}: {
  steps: FactoryStep[];
  onOpenWorkspace: (workspaceId: string) => void;
}) {
  if (steps.length === 0) return null;
  return (
    <section className="space-y-1">
      <h2 className="text-sm font-semibold text-zinc-200">Steps</h2>
      <ul className="space-y-0.5">
        {steps.map((step) => (
          <StepLine key={step.id} step={step} onOpenWorkspace={onOpenWorkspace} />
        ))}
      </ul>
    </section>
  );
}

function OpenRequests({
  requests,
  onAnswered,
}: {
  requests: FactoryRequest[];
  onAnswered: () => Promise<unknown>;
}) {
  if (requests.length === 0) return null;
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-semibold text-zinc-200">Waiting on you ({requests.length})</h2>
      <ul className="space-y-2">
        {requests.map((request) => (
          <RequestCard key={request.id} request={request} onAnswered={onAnswered} />
        ))}
      </ul>
    </section>
  );
}

/** One ticket of a run with several: where it is, what it waits on the
 *  user for, its PR, and its own steps and reviews. */
function TicketSection({
  ticket,
  tickets,
  steps,
  reviews,
  open,
  criteriaBefore,
  retryable,
  busy,
  onAnswered,
  onRetry,
  onOpenWorkspace,
  onOpenHeadsDown,
}: {
  ticket: FactoryTicket;
  /** All of the run's. */
  tickets: FactoryTicket[];
  steps: FactoryStep[];
  reviews: PrReview[];
  open: FactoryRequest[];
  criteriaBefore: number;
  /** Whether the run is at a point where a failed or closed ticket can be built again. */
  retryable: boolean;
  busy: boolean;
  onAnswered: () => Promise<unknown>;
  onRetry: () => void;
  onOpenWorkspace: (workspaceId: string) => void;
  onOpenHeadsDown: () => void;
}) {
  const name = ticketName(ticket);
  const canRetry =
    retryable && !ticket.replaced && (ticket.status === "failed" || ticket.status === "closed");
  return (
    <section
      aria-label={
        ticket.replaced ? `${name}, earlier ticket` : ticket.number ? name : `${name} ticket`
      }
      className={`space-y-2 rounded-xl border px-3 py-2 ${
        open.length > 0 ? "border-amber-700" : "border-zinc-800"
      }`}
    >
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <h2 className="text-sm font-semibold text-zinc-200">{name}</h2>
        <span className={`font-medium ${ticketClass(ticket)}`}>
          {ticketLabel(ticket, open, tickets)}
        </span>
        {ticket.builderIsolation ? <IsolationLabel mode={ticket.builderIsolation} /> : null}
        {ticket.status === "pr_open" && ticket.shippedHeadSha ? (
          <ReviewedAt sha={ticket.shippedHeadSha} />
        ) : null}
        <span className="ml-auto flex gap-2">
          {ticket.trackerUrl ? <TrackerLink url={ticket.trackerUrl} /> : null}
          {ticket.prUrl ? <PrLink url={ticket.prUrl} number={ticket.prNumber} /> : null}
          {ticket.shipStage ? (
            <ActionButton onClick={onOpenHeadsDown}>Ship stream</ActionButton>
          ) : null}
          {canRetry ? (
            <ActionButton disabled={busy} onClick={onRetry}>
              Build it again
            </ActionButton>
          ) : null}
        </span>
      </div>
      {ticket.title ? (
        <div className="text-xs text-zinc-400">
          <p>
            {ticket.title === FIX_TITLE ? null : (
              <span className="text-zinc-500">The planner calls it: </span>
            )}
            {ticket.title}
          </p>
          {ticket.scope ? <p className="whitespace-pre-wrap">{ticket.scope}</p> : null}
        </div>
      ) : null}
      {ticket.error ? <p className="text-xs text-red-400">{ticket.error}</p> : null}
      <OpenRequests requests={open} onAnswered={onAnswered} />
      <Steps steps={steps} onOpenWorkspace={onOpenWorkspace} />
      <PrReviews reviews={reviews} offset={criteriaBefore} />
    </section>
  );
}

function IsolationLabel({ mode }: { mode: BuilderIsolation }) {
  return (
    <span
      className="rounded bg-zinc-800 px-1.5 py-0.5 text-zinc-400"
      title="How the builder was isolated from your credentials"
    >
      Builder: {mode}
    </span>
  );
}

function ReviewedAt({ sha }: { sha: string }) {
  return <span className="text-zinc-500">Reviewed at {sha.slice(0, 7)}</span>;
}

function PrLink({ url, number }: { url: string; number: number | null }) {
  return (
    <a
      href={url}
      target="_blank"
      rel="noreferrer"
      className="rounded-lg border border-emerald-900 px-2 py-1 text-emerald-300 hover:border-emerald-700"
    >
      PR #{number}
    </a>
  );
}

function TrackerLink({ url }: { url: string }) {
  return (
    <a
      href={url}
      target="_blank"
      rel="noreferrer"
      className="rounded-lg border border-zinc-700 px-2 py-1 text-zinc-300 hover:border-zinc-500"
    >
      Tracker item
    </a>
  );
}

/** What each of the run's events means, in the app's words. */
const EVENT_LABEL: Record<string, string> = {
  queued: "Queued",
  refining: "Planner started",
  refined: "Planner wrote the criteria",
  checker_sent_back: "Checker sent the criteria back",
  breaking_down: "Planner asked to split the work",
  broken_down: "Planner split the work into tickets",
  checker_sent_tickets_back: "Checker sent the tickets back",
  tickets_sent_back: "You sent the tickets back",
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
  problem_reported: "You reported a problem",
  follows_up: "Queued for a problem with",
  failed: "Failed",
  cancelled: "Cancelled",
  ticket_queued_again: "You built it again",
  final_check: "The final check finished",
  fix_queued: "You asked for a fix",
  issue_closed: "Closed the issue",
  marked_ready: "Marked the PR ready",
  auto_merged: "Merged the PR",
  auto_merge_waiting: "Couldn't merge the PR yet",
  tracker_filed: "Filed in the tracker",
  tracker_failed: "Couldn't file it in the tracker",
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

/** The run's events and requests, oldest first. With several tickets, each names
 *  the one it is about. A request's title already does. */
function timeline(
  run: FactoryRun,
  events: FactoryEvent[],
  requests: FactoryRequest[],
  unreadNoteIds: string[],
): TimelineEntry[] {
  const unread = new Set(unreadNoteIds);
  const nameOf = new Map(
    hasManyTickets(run)
      ? run.tickets.map((t) => [t.id, t.number ? `${t.repoName} ticket ${t.number}` : t.repoName])
      : [],
  );
  const about = (ticketId: string | null | undefined) => {
    const name = ticketId ? nameOf.get(ticketId) : undefined;
    return name ? `${name}: ` : "";
  };
  const entries: TimelineEntry[] = events.map((e) => ({
    key: `e:${e.id}`,
    at: e.createdAt,
    text: `${about(e.ticketId)}${eventLabel(e.kind)}`,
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

/** The user's note for a live run. A planning or build step with no question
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

/** Reports a problem with merged work, which queues a new run to fix it. */
function ReportProblem({
  run,
  tickets,
  onQueued,
}: {
  run: FactoryRun;
  /** The run's merged tickets; at least one. */
  tickets: FactoryTicket[];
  onQueued: () => Promise<unknown>;
}) {
  const [ticketId, setTicketId] = useState(tickets[0].id);
  const [title, setTitle] = useState("");
  const [details, setDetails] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const send = async () => {
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      await reportFactoryProblem(run.id, ticketId, { title, details });
      setTitle("");
      setDetails("");
      setResult("Queued a new run to fix it, with this work's PR and criteria in its ticket.");
      await onQueued();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const field =
    "w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2 py-1 text-sm text-zinc-200";
  return (
    <section className="space-y-1">
      <h2 className="text-sm font-semibold text-zinc-200">Report a problem</h2>
      {hasManyTickets(run) ? (
        <select
          aria-label="Ticket with the problem"
          className={field}
          value={ticketId}
          onChange={(e) => setTicketId(e.target.value)}
        >
          {tickets.map((ticket) => (
            <option key={ticket.id} value={ticket.id}>
              {ticketName(ticket)}
            </option>
          ))}
        </select>
      ) : null}
      <input
        aria-label="What's wrong"
        className={field}
        placeholder="What's wrong, in a line"
        maxLength={256}
        value={title}
        onChange={(e) => setTitle(e.target.value)}
      />
      <textarea
        aria-label="Details of the problem"
        className={field}
        placeholder="How to see it, and what should happen instead"
        rows={3}
        value={details}
        onChange={(e) => setDetails(e.target.value)}
      />
      <div className="flex items-center gap-2 text-xs">
        <ActionButton disabled={busy || title.trim() === ""} onClick={() => void send()}>
          Queue a fix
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

/** A run in several repos, each with its own owner. */
function severalRepos(run: FactoryRun): string {
  const repos = [...new Set(currentTickets(run).map((t) => `${t.repoOwner}/${t.repoName}`))];
  return `${repos.join(" + ")} description ${run.id.slice(0, 8)}`;
}

/** Whether the run's tickets are the ones to build: a run that ended while its
 *  work was being split still has those from before. */
function planApproved(run: FactoryRun): boolean {
  if (run.gateBPassedBy) return true;
  return Boolean(run.gateAPassedBy) && !run.steps.some((s) => s.kind === "breakdown");
}

const LIVE: FactoryRun["status"][] = ["queued", "building", "pr_open"];
/** A run that is only shipping can't be paused, but one paused while it built
 *  stays paused until it is resumed. */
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
  const merged = currentTickets(run).filter((t) => t.status === "merged");
  const paused = isPaused(run);
  const many = hasManyTickets(run);
  const reload = () => Promise.all([refresh(), onChanged()]);
  /** With several tickets, a ticket's own steps and requests show under it. */
  const forWholeRun = (of: { ticketId?: string | null }) => !many || !of.ticketId;
  const criteriaBefore = (ticket: FactoryTicket) =>
    (criteriaByTicket(run).find(
      (g) => g.ticket.repoId === ticket.repoId && g.ticket.number === ticket.number,
    )?.start ?? 1) - 1;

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
              {many && run.sourceKind === "description"
                ? severalRepos(run)
                : `${run.repoOwner}/${ticketRef(run)}`}
            </span>
          )}
          {run.lineName ? (
            <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-zinc-400">{run.lineName}</span>
          ) : null}
          {run.builderIsolation && !many ? <IsolationLabel mode={run.builderIsolation} /> : null}
          {run.tooBig ? (
            <span className="rounded bg-amber-950 px-1.5 py-0.5 text-amber-300">
              Too big for one PR
            </span>
          ) : null}
        </div>
        <h1 className="text-lg font-semibold text-zinc-100">{run.sourceTitle}</h1>
        <div className="flex flex-wrap items-center gap-2 text-xs">
          {run.prUrl && !many ? <PrLink url={run.prUrl} number={run.prNumber} /> : null}
          {run.workStreamId && !many ? (
            <ActionButton onClick={onOpenHeadsDown}>
              Ship stream{run.shipStage ? `: ${SHIP_STAGE_LABEL[run.shipStage]}` : ""}
            </ActionButton>
          ) : null}
          {run.status === "pr_open" && run.shippedHeadSha && !many ? (
            <ReviewedAt sha={run.shippedHeadSha} />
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
            {paused || PAUSABLE.includes(run.status) ? (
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
        {run.error && !many ? <p className="text-xs text-red-400">{run.error}</p> : null}
        {error ? <p className="text-sm text-red-400">{error}</p> : null}
      </header>

      <OpenRequests requests={open.filter(forWholeRun)} onAnswered={reload} />

      {many
        ? run.tickets.map((ticket) => (
            <TicketSection
              key={ticket.id}
              ticket={ticket}
              tickets={run.tickets}
              steps={run.steps.filter((s) => s.ticketId === ticket.id)}
              reviews={run.prReviews.filter((r) => r.ticketId === ticket.id)}
              open={open.filter((r) => r.ticketId === ticket.id)}
              criteriaBefore={criteriaBefore(ticket)}
              retryable={planApproved(run) && run.status !== "cancelled"}
              busy={busy}
              onAnswered={reload}
              onRetry={() => void act(() => retryFactoryTicket(run.id, ticket.id))}
              onOpenWorkspace={onOpenWorkspace}
              onOpenHeadsDown={onOpenHeadsDown}
            />
          ))
        : null}

      {LIVE.includes(run.status) ? <TellRun runId={run.id} onSent={reload} /> : null}
      {merged.length > 0 ? <ReportProblem run={run} tickets={merged} onQueued={reload} /> : null}

      <Criteria run={run} />

      <Steps steps={run.steps.filter(forWholeRun)} onOpenWorkspace={onOpenWorkspace} />

      <CriteriaReviews reviews={run.criteriaReviews} />
      {many ? null : <PrReviews reviews={run.prReviews} />}
      {detail.metrics ? <RunMetricsBlock metrics={detail.metrics} /> : null}
      <Timeline entries={timeline(run, events, requests, detail.unreadNoteIds)} />
    </div>
  );
}
