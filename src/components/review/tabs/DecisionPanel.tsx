import { useMemo, useState } from "react";
import { applyReviewAction, postPrComment } from "../../../lib/pr/api";
import { approvalNotice, requireOpenedCommit } from "../../../lib/pr/approval";
import { prDetailKey, prStackKey } from "../../../lib/pr/cache";
import type { PrRef, SeenCommits } from "../../../lib/pr/types";
import { invalidate } from "../../../lib/resourceCache";
import {
  type DraftComment,
  draftComments,
  postedAsDraft,
  reviewSummary,
} from "../../../lib/reviewWorkspaces/decision";
import type { ReviewDrafts } from "../../../lib/reviewWorkspaces/drafts";
import { feedbackItemKey } from "../../../lib/reviewWorkspaces/feedback";
import type { ReviewPage } from "../../../lib/reviewWorkspaces/reviewPage";
import { invalidateLastReview, requireCommit } from "../../../lib/reviewWorkspaces/sinceReview";
import type { EvidenceItem, VerificationReport } from "../../../lib/reviewWorkspaces/verification";
import GrowingTextarea from "./GrowingTextarea";
import type { FeedbackController } from "./ReportItemActions";

type Mode = "approve" | "request_changes";

const MODE_LABEL: Record<Mode, string> = {
  approve: "Approve",
  request_changes: "Request changes",
};

const BUTTON =
  "rounded border border-zinc-700 px-2.5 py-1 text-xs text-zinc-200 hover:bg-zinc-800 disabled:opacity-50";

/** What the reviewer sends with an approval; nothing more than a note. */
function ApproveForm({
  page,
  notice,
  onSubmit,
  busy,
}: {
  page: ReviewPage;
  /** Set once the PR has moved on from the commit this form was opened at. */
  notice: string | null;
  onSubmit: (body: string) => void;
  busy: boolean;
}) {
  const [body, setBody] = useState("");
  const problems = page.needsAnswer.length;
  const { blockers, concerns } = page.assessment;
  const unsettled = problems === 0 && blockers.length + concerns.length > 0;
  const notRun = page.assessment.notRun.length;
  const gaps = page.notCovered.length;
  return (
    <div className="space-y-2">
      {notice && (
        <p role="status" className="text-xs text-amber-300">
          {notice}
        </p>
      )}
      {(problems > 0 || unsettled || gaps > 0) && (
        <p className="text-xs text-amber-300">
          {problems > 0 &&
            `${problems === 1 ? "One thing above needs" : `${problems} things above need`} an answer. `}
          {unsettled && "CI or a check above hasn't given a clean result. "}
          {notRun > 0 &&
            `${notRun === 1 ? "One check hasn't" : `${notRun} checks haven't`} run on this commit. `}
          {gaps > 0 && notRun === 0 && "Something above wasn't covered. "}
          Approve only if you've looked for yourself.
        </p>
      )}
      <textarea
        aria-label="Approval comment"
        value={body}
        onChange={(e) => setBody(e.target.value)}
        placeholder="Optional comment for the author"
        rows={2}
        className="w-full rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-xs text-zinc-200"
      />
      <button type="button" disabled={busy} onClick={() => onSubmit(body)} className={BUTTON}>
        {busy ? "Approving…" : "Submit approval"}
      </button>
    </div>
  );
}

/**
 * The comments a "request changes" review would carry, each to tick and edit,
 * and the summary that goes with the verdict. Those with a line go on it; the
 * rest are written into the summary.
 *
 * Ticks and edits are kept by each comment's id, which names what it is about,
 * so they stay with their comment when the report refreshes underneath; a
 * comment that arrives later starts ticked or not by its own default. One the
 * reviewer ticked or edited stays when the second opinion disproves its finding.
 */
function RequestChangesForm({
  drafts,
  posted,
  inDrafts,
  draftsUnread,
  draftsError,
  onSubmit,
  busy,
}: {
  drafts: DraftComment[];
  /** Comments already posted by an earlier try, so a retry doesn't repeat them. */
  posted: ReadonlySet<string>;
  /** Comments posted from the diff as draft comments, so they aren't part of this review. */
  inDrafts: ReadonlySet<string>;
  /** Until the drafts are read, what they already posted isn't known. */
  draftsUnread: boolean;
  draftsError: string | null;
  onSubmit: (chosen: DraftComment[], summary: string) => void;
  busy: boolean;
}) {
  const [ticks, setTicks] = useState<Record<string, boolean>>({});
  const [edits, setEdits] = useState<Record<string, string>>({});
  const [typedSummary, setTypedSummary] = useState<string | null>(null);
  const isPicked = (d: DraftComment) => !inDrafts.has(d.id) && (ticks[d.id] ?? d.pickedByDefault);
  const isPosted = (d: DraftComment) => posted.has(d.id) || inDrafts.has(d.id);
  const shown = drafts.filter((d) => !d.folded || ticks[d.id] || d.id in edits);
  const chosen = shown.filter(isPicked).map((d) => ({ ...d, body: edits[d.id] ?? d.body }));
  // Drafted from what is ticked until the reviewer edits it.
  const summary = typedSummary ?? reviewSummary(chosen);

  return (
    <div className="space-y-2">
      {shown.length === 0 && (
        <p className="text-xs text-zinc-400">
          The report has nothing to raise. Say what needs changing in the summary below.
        </p>
      )}
      {draftsError && (
        <p role="alert" className="text-xs text-rose-300">
          Couldn't read the draft comments, so one you already posted may be ticked here:{" "}
          {draftsError}
        </p>
      )}
      <ul className="space-y-2">
        {shown.map((d) => (
          <li key={d.id} className="space-y-1 text-xs">
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                aria-label={`Include ${d.title}`}
                checked={isPicked(d)}
                onChange={() => setTicks((prev) => ({ ...prev, [d.id]: !isPicked(d) }))}
                disabled={isPosted(d)}
              />
              <span className="text-[10px] uppercase text-zinc-500">{d.severity}</span>
              <span className="text-zinc-200">{d.title}</span>
              <span className="text-zinc-500">{d.source}</span>
              {d.path && d.line ? (
                <span className="font-mono text-[11px] text-zinc-400">
                  {d.path}:{d.line}
                </span>
              ) : (
                <span className="text-[11px] text-zinc-500">in the summary</span>
              )}
              {d.folded && (
                <span className="text-amber-300">
                  {d.rejectedBefore?.folds
                    ? "you rejected this"
                    : "disproved by the second opinion"}
                </span>
              )}
              {isPosted(d) && <span className="text-emerald-400">posted</span>}
            </label>
            {isPicked(d) && !isPosted(d) && (
              <GrowingTextarea
                aria-label={`Comment on ${d.title}`}
                value={edits[d.id] ?? d.body}
                onChange={(e) => setEdits((prev) => ({ ...prev, [d.id]: e.target.value }))}
                rows={3}
                className="ml-5 w-[calc(100%-1.25rem)] rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-zinc-200"
              />
            )}
          </li>
        ))}
      </ul>
      <GrowingTextarea
        aria-label="Review summary"
        value={summary}
        onChange={(e) => setTypedSummary(e.target.value)}
        rows={4}
        className="w-full rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-xs text-zinc-200"
      />
      {typedSummary !== null && (
        <button
          type="button"
          onClick={() => setTypedSummary(null)}
          className="text-[11px] text-sky-400 hover:text-sky-300"
        >
          Draft the summary again from what's ticked
        </button>
      )}
      <button
        type="button"
        disabled={busy || (draftsUnread && !draftsError) || !summary.trim()}
        onClick={() => onSubmit(chosen, summary)}
        className={BUTTON}
      >
        {busy
          ? "Requesting changes…"
          : `Request changes${chosen.length ? ` (${chosen.length})` : ""}`}
      </button>
    </div>
  );
}

/**
 * Approve, or request changes with comments drafted from the report. It stays
 * at the bottom of the page, so it is in reach wherever the reviewer is.
 * Nothing goes to the PR until they submit.
 */
export default function DecisionPanel({
  prRef,
  seen,
  newCommits,
  reportSeen,
  page,
  report,
  evidence,
  currentSections,
  changedPaths,
  reviewDrafts,
  feedback,
}: {
  prRef: PrRef;
  /** The head the review is of, recorded with the verdict. */
  seen: SeenCommits;
  /** Whether the provider has commits newer than `seen`. */
  newCommits: boolean;
  /** The head the report's line numbers count in, which its comments go on. */
  reportSeen: SeenCommits;
  /** What the page above shows, for what approving would pass over. */
  page: ReviewPage;
  report: VerificationReport | null;
  /** CI and scanner results for the PR's head; null when there are none for it. */
  evidence: readonly EvidenceItem[] | null;
  /** Sections whose result is for the PR's head; only these comment on lines. */
  currentSections: ReadonlySet<string>;
  /** The files the PR changes, the only ones a comment can go on; absent until loaded. */
  changedPaths?: ReadonlySet<string>;
  /** The PR's draft comments, to leave out the findings already posted from them. */
  reviewDrafts: { data: ReviewDrafts | null; error: string | null };
  /** Keeps which report items were posted, like the report's own buttons do. */
  feedback?: FeedbackController;
}) {
  const drafts = useMemo(
    () => draftComments(report, evidence, currentSections, changedPaths),
    [report, evidence, currentSections, changedPaths],
  );
  const inDrafts = useMemo(
    () => postedAsDraft(drafts, reviewDrafts.data?.drafts ?? []),
    [drafts, reviewDrafts.data],
  );
  const [mode, setMode] = useState<Mode | null>(null);
  // What was on screen when the approval form opened, which the approval goes on.
  const [approving, setApproving] = useState<SeenCommits | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [doneMessage, setDoneMessage] = useState<string | null>(null);
  // Kept per head: after a push, nothing posted at the old one counts.
  const [postedAt, setPostedAt] = useState<{ head: string; ids: ReadonlySet<string> }>({
    head: "",
    ids: new Set(),
  });
  const posted = postedAt.head === reportSeen.headSha ? postedAt.ids : new Set<string>();

  // Refetch so the PR's threads, its vote in a stack, and the "last reviewed"
  // mark show what was just sent.
  const refreshPr = () => {
    invalidate(prDetailKey(prRef));
    invalidate(prStackKey(prRef));
    invalidateLastReview(prRef);
  };

  // Failing to keep what was posted mustn't look like the post failed.
  const recordPosted = ({ about }: DraftComment) => {
    const runId = about && feedback?.runFor(about.section);
    if (!feedback || !about || !runId) return;
    const itemKey = feedbackItemKey(about.kind, about.item);
    void feedback
      .save({ ...about, runId, itemKey, action: "posted-pr" })
      .catch((e) => console.warn("[verification] could not record a posted item:", e));
  };

  const approve = async (body: string) => {
    setBusy(true);
    setError(null);
    try {
      requireCommit(seen);
      const at = requireOpenedCommit(approving);
      await applyReviewAction(prRef, "approve", body.trim() || undefined, at);
      refreshPr();
      setDoneMessage("Approved.");
      setMode(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  // Line comments go first, one at a time; the verdict is sent only once all
  // of them are up, so a failure never leaves a verdict pointing at comments
  // that aren't there. A retry skips the ones already posted.
  const requestChanges = async (chosen: DraftComment[], summary: string) => {
    setBusy(true);
    setError(null);
    const nowPosted = new Set(posted);
    try {
      requireCommit(seen);
      for (const d of chosen) {
        if (!d.path || !d.line || nowPosted.has(d.id)) continue;
        await postPrComment(prRef, { path: d.path, line: d.line, body: d.body }, reportSeen);
        nowPosted.add(d.id);
        recordPosted(d);
      }
      await applyReviewAction(prRef, "request_changes", summary, seen);
      // The reviewer may have written a ticked comment out of the summary.
      for (const d of chosen) {
        const text = d.body.trim();
        if (!(d.path && d.line) && text && summary.includes(text)) recordPosted(d);
      }
      setDoneMessage("Changes requested.");
      setMode(null);
      nowPosted.clear();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      // Whatever went up shows on the PR, even when the rest didn't.
      refreshPr();
      setPostedAt({ head: reportSeen.headSha ?? "", ids: nowPosted });
      setBusy(false);
    }
  };

  return (
    <section
      data-review-decision
      aria-label="Decision"
      tabIndex={-1}
      className="min-h-0 space-y-2 overflow-y-auto border-t border-zinc-700 bg-zinc-950 py-3 outline-none focus:ring-2 focus:ring-sky-400"
    >
      {mode === "approve" && (
        <ApproveForm
          page={page}
          notice={approvalNotice(prRef.provider, approving?.headSha, seen.headSha, newCommits)}
          onSubmit={(b) => void approve(b)}
          busy={busy}
        />
      )}
      {mode === "request_changes" && (
        <RequestChangesForm
          drafts={drafts}
          posted={posted}
          inDrafts={inDrafts}
          draftsUnread={!reviewDrafts.data}
          draftsError={reviewDrafts.error}
          onSubmit={(c, s) => void requestChanges(c, s)}
          busy={busy}
        />
      )}
      <div className="flex flex-wrap items-center gap-1.5">
        {(Object.keys(MODE_LABEL) as Mode[]).map((m) => (
          <button
            key={m}
            type="button"
            aria-pressed={mode === m}
            onClick={() => {
              setDoneMessage(null);
              setMode(mode === m ? null : m);
              setApproving(seen);
            }}
            className={`${BUTTON} ${mode === m ? "bg-zinc-800" : ""}`}
          >
            {MODE_LABEL[m]}
          </button>
        ))}
      </div>

      {error && (
        <p role="alert" className="text-xs text-red-400">
          {error}
        </p>
      )}
      {doneMessage && (
        <p role="status" className="text-xs text-emerald-400">
          {doneMessage}
        </p>
      )}
    </section>
  );
}
