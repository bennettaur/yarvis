import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { SidecarError } from "../../lib/api";
import type { AttentionItem, AttentionNavTarget } from "../../lib/attention";
import { markAttention } from "../../lib/attentionStore";
import {
  answerQuestion,
  denialAnswer,
  type HeadsDownQuestion,
  listOpenQuestions,
  MAX_ANSWER_CHARS,
  type MergeReview,
  type PrFeedback,
} from "../../lib/headsDown";
import { AUTO_OPEN_ARMING_MS, useArmed, useFocusOnShow } from "../../lib/useArmed";
import DecisionReviewNote from "../DecisionReviewNote";

/** How long until another try when the held call couldn't be read. */
const CALL_RETRY_MS = 2_000;

const NOT_WAITING = "Heads-down mode isn't waiting on you any more.";
const ANSWERED_TOO_LATE = `${NOT_WAITING} It was settled some other way, so your answer wasn't sent.`;

/** The exact call an approval would let run. */
interface HeldCall {
  tool: string;
  /** Null when the tool is called with no arguments. */
  args: unknown;
}

interface HeldCallLoad {
  /** Null until it has loaded, or when it can't be shown. */
  call: HeldCall | null;
  error: string | null;
  /** True once the question was found not to be open any more. */
  settled?: boolean;
}

function heldCallIn(questions: HeadsDownQuestion[], questionId: string): HeldCallLoad {
  const question = questions.find((q) => q.id === questionId);
  if (!question) return { call: null, error: null, settled: true };
  if (!question.action) return { call: null, error: "It doesn't say which tool it would call." };
  return { call: { tool: question.action, args: question.toolArgs ?? null }, error: null };
}

/** Reads the held call from the open question, since the attention item doesn't carry it. */
function useHeldCall(questionId: string | null): HeldCallLoad {
  const [load, setLoad] = useState<HeldCallLoad>({ call: null, error: null });
  useEffect(() => {
    if (questionId === null) return;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let stopped = false;
    const read = async () => {
      try {
        const questions = await listOpenQuestions();
        if (stopped) return;
        setLoad(heldCallIn(questions, questionId));
      } catch (e) {
        if (stopped) return;
        const why = e instanceof Error ? e.message : String(e);
        setLoad({ call: null, error: `Couldn't load the call it would make: ${why}` });
        retry = setTimeout(() => void read(), CALL_RETRY_MS);
      }
    };
    void read();
    return () => {
      stopped = true;
      clearTimeout(retry);
    };
  }, [questionId]);
  return load;
}

/**
 * Asks the user about a merge heads-down mode held back because the PR has
 * open review feedback. Approve lets the merge run on the next pass. Review
 * denies it and opens the PR, and passes any directions the user typed to the
 * next pass. When the held call is an instruction to a workspace's session
 * (held because it mentions merging), the modal says so and shows its text.
 * When the feedback couldn't be checked there is no PR to name, so the modal
 * shows the question and the exact call, and Approve waits for it.
 * Later, or Escape, puts it away for now; it still waits under Needs you. Once
 * the question has been settled some other way, all it offers is Close, which
 * clears its item.
 */
export default function MergeReviewDialog({
  item,
  review,
  more,
  onNavigate,
  onDefer,
  armingMs = AUTO_OPEN_ARMING_MS,
}: {
  item: AttentionItem;
  review: MergeReview;
  /** How many other held merges are waiting behind this one. */
  more: number;
  /** Goes to the PR after the user chose to review it. The answer already settled the item. */
  onNavigate: (target: AttentionNavTarget, title: string) => void;
  onDefer: () => void;
  /**
   * How long both buttons stay disabled, and Escape ignored, after the dialog
   * appears, and again whenever what it shows changes. It pops up over
   * whatever the user is doing, so input already on its way mustn't answer it or put it away.
   */
  armingMs?: number;
}) {
  const [busy, setBusy] = useState(false);
  const couldNotCheck = review.unchecked !== null;
  const {
    call,
    error: callError,
    settled: callSettled,
  } = useHeldCall(couldNotCheck ? review.questionId : null);
  const [error, setError] = useState<string | null>(null);
  // The server refused the answer because the question wasn't open.
  const [tooLate, setTooLate] = useState(false);
  const settled = tooLate || callSettled === true;
  const [directions, setDirections] = useState("");
  const dialogRef = useRef<HTMLDivElement>(null);
  // Not only the item's id: whatever changes the words or moves the buttons waits again.
  const shown = useMemo(
    () => JSON.stringify([item.id, item.body, review, more, call, callError, error, settled]),
    [item.id, item.body, review, more, call, callError, error, settled],
  );
  const armed = useArmed(shown, armingMs);
  const firstPr = review.prs[0];
  const label = firstPr ? `${firstPr.repo}#${firstPr.number}` : "a PR";

  useFocusOnShow(dialogRef, item.id);

  const putAway = useCallback(() => {
    // Nothing waits behind a settled question, so its item would only pop up again.
    if (settled) void markAttention(item.id, "dismissed");
    else onDefer();
  }, [settled, item.id, onDefer]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (armed) putAway();
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  }, [armed, putAway]);

  const answer = async (choice: "approve" | "deny") => {
    setBusy(true);
    setError(null);
    try {
      await answerQuestion(
        review.questionId,
        choice === "deny" ? denialAnswer(directions) : { choice },
      );
      if (choice === "deny") {
        const [owner, repo] = firstPr?.repo.split("/") ?? [];
        // With no PR to open (one it couldn't check), the Heads down page has the merge.
        if (firstPr && owner && repo) {
          onNavigate({ type: "pr", owner, repo, number: firstPr.number }, label);
        } else {
          onNavigate({ type: "heads-down" }, item.title);
        }
      }
    } catch (e) {
      if (e instanceof SidecarError && e.status === 409) {
        setTooLate(true);
      } else {
        setError(e instanceof Error ? e.message : String(e));
      }
      setBusy(false);
    }
  };

  const instruction = review.instruction;
  const sendsInstruction = instruction !== undefined;
  const whichPr = couldNotCheck ? "a PR it couldn't check for feedback" : "a PR with open feedback";
  const heading = sendsInstruction
    ? `Heads down wants to send an instruction that mentions merging ${whichPr}`
    : `Heads down wants to merge ${whichPr}`;
  const disabled = busy || !armed;

  return (
    <div className="fixed inset-0 z-[60] flex items-center justify-center p-4">
      <div className="absolute inset-0 bg-black/60" />
      <div
        ref={dialogRef}
        tabIndex={-1}
        role="alertdialog"
        aria-modal="true"
        aria-label={
          sendsInstruction
            ? `Heads down wants to send an instruction about ${label}`
            : `Heads down wants to merge ${label}`
        }
        className="relative flex max-h-[85vh] w-[600px] max-w-full flex-col rounded-lg border-2 border-amber-500/70 bg-zinc-900 shadow-2xl outline-none"
      >
        <div className="space-y-3 overflow-y-auto px-5 py-4">
          <div className="text-xs font-semibold uppercase tracking-wide text-amber-300">
            {heading}
          </div>
          {couldNotCheck && item.body && (
            <p className="whitespace-pre-wrap text-sm text-zinc-100 [overflow-wrap:anywhere]">
              {item.body}
            </p>
          )}
          {sendsInstruction && (
            <div>
              <div className="text-xs text-zinc-400">
                It would send this to the workspace's session:
              </div>
              <pre className="mt-1 max-h-48 overflow-auto whitespace-pre-wrap rounded-md bg-zinc-950 p-2 text-sm text-zinc-200 [overflow-wrap:anywhere]">
                {instruction}
              </pre>
            </div>
          )}
          {couldNotCheck && (
            <p className="text-sm text-zinc-300">
              It couldn't check the PR for open review feedback: {review.unchecked}
            </p>
          )}
          {call && (
            <div>
              <div className="text-xs text-zinc-400 [overflow-wrap:anywhere]">
                It would call <span className="font-mono text-zinc-200">{call.tool}</span>
                {call.args === null ? " with no arguments." : " with:"}
              </div>
              {call.args !== null && (
                <pre className="mt-1 max-h-48 overflow-auto whitespace-pre-wrap [overflow-wrap:anywhere] rounded-md bg-zinc-950 p-2 text-xs text-zinc-300">
                  {JSON.stringify(call.args, null, 2)}
                </pre>
              )}
            </div>
          )}
          {couldNotCheck && callError && <p className="text-sm text-red-300">{callError}</p>}
          {review.prs.map((pr) => (
            <PrFeedbackView key={`${pr.repo}#${pr.number}`} pr={pr} />
          ))}
          <DecisionReviewNote review={review.decisionReview} />
          <textarea
            value={directions}
            onChange={(e) => setDirections(e.target.value)}
            disabled={busy || settled}
            placeholder="If you don't approve, what should heads down do instead? (optional)"
            aria-label="Directions with a denial"
            maxLength={MAX_ANSWER_CHARS}
            rows={2}
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm"
          />
          {error && <p className="text-sm text-red-300">{error}</p>}
          {more > 0 && (
            <p className="text-xs text-zinc-500">
              {more} more merge{more > 1 ? "s" : ""} waiting on you.
            </p>
          )}
        </div>
        <footer className="flex items-center justify-end gap-2 border-t border-zinc-800 px-5 py-3">
          {/* Here rather than in the body, where long feedback can scroll it out of sight. */}
          {settled && (
            <p role="alert" className="mr-auto text-sm text-red-300">
              {tooLate ? ANSWERED_TOO_LATE : NOT_WAITING}
            </p>
          )}
          <button
            type="button"
            disabled={!armed}
            onClick={putAway}
            title={settled ? undefined : "Put this away for now; it still waits under Needs you"}
            className={`rounded-md px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50 ${settled ? "border border-zinc-700" : "mr-auto"}`}
          >
            {settled ? "Close" : "Later"}
          </button>
          {!settled && (
            <>
              <button
                type="button"
                disabled={disabled}
                onClick={() => void answer("deny")}
                className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
              >
                {sendsInstruction ? "Review, don't send" : "Review, don't merge"}
              </button>
              <button
                type="button"
                disabled={disabled || (couldNotCheck && call === null)}
                onClick={() => void answer("approve")}
                className="rounded-md bg-amber-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-amber-500 disabled:opacity-50"
              >
                {sendsInstruction ? "Approve sending it" : "Approve merge"}
              </button>
            </>
          )}
        </footer>
      </div>
    </div>
  );
}

/** Why the PR's workspace did or didn't act on the feedback. */
function handoffNote(pr: PrFeedback): string {
  if (pr.handedOff)
    return "Its workspace was asked to address this feedback, and some is still open.";
  if (!pr.workspaceId) return "No workspace has this PR, so nobody was asked to address it.";
  if (pr.fromOutsiders) {
    return "Some of it may be from people outside the repo, so its workspace wasn't asked to act on it.";
  }
  return "Its workspace couldn't be asked to address this.";
}

function PrFeedbackView({ pr }: { pr: PrFeedback }) {
  const hidden = pr.threadCount - pr.threads.length;
  return (
    <section className="space-y-2">
      <div>
        <div className="text-lg font-semibold text-zinc-100">
          {pr.repo}#{pr.number}
        </div>
        {pr.title && (
          <div className="break-words text-sm text-zinc-300">
            <span className="text-zinc-500">PR title: </span>
            {pr.title}
          </div>
        )}
        <p className="mt-1 text-xs text-zinc-400">{handoffNote(pr)}</p>
      </div>
      {pr.changesRequestedBy.length > 0 && (
        <p className="break-words text-sm text-red-200">
          Changes requested by {pr.changesRequestedBy.join(", ")}
        </p>
      )}
      <ul className="space-y-2">
        {pr.threads.map((t, i) => (
          <li
            // biome-ignore lint/suspicious/noArrayIndexKey: threads have no id in the payload, and their order doesn't change
            key={i}
            className="rounded-md border border-zinc-800 bg-zinc-950/60 px-3 py-2"
          >
            <div className="break-words text-xs text-zinc-500">
              <span className="text-zinc-400">Reviewer comment</span> from {t.author}
              {t.path && (
                <>
                  {" on "}
                  <span className="font-mono">
                    {t.path}
                    {t.line !== null ? `:${t.line}` : ""}
                  </span>
                </>
              )}
              {t.outdated && " (outdated)"}
              {t.replies > 0 && ` · ${t.replies} repl${t.replies === 1 ? "y" : "ies"}`}
            </div>
            <p className="mt-1 whitespace-pre-wrap text-sm text-zinc-200 [overflow-wrap:anywhere]">
              {t.body}
            </p>
          </li>
        ))}
      </ul>
      {(hidden > 0 || pr.threadsTruncated) && (
        <p className="text-xs text-zinc-500">
          {hidden > 0
            ? `${hidden} more unresolved thread${hidden > 1 ? "s" : ""} on the PR.`
            : "The PR may have more threads that couldn't be loaded."}
        </p>
      )}
    </section>
  );
}
