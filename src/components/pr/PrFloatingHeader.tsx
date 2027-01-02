import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import {
  applyReviewAction,
  closePr,
  disableAutoMerge,
  enableAutoMerge,
  mergePastRules,
  mergePr,
  type ReviewAction,
} from "../../lib/pr/api";
import { approvalNotice, requireOpenedCommit } from "../../lib/pr/approval";
import { OUTDATED_SERVER } from "../../lib/pr/azure";
import { invalidate, invalidatePrReview, prDetailKey, prStackKey } from "../../lib/pr/cache";
import { MERGE_METHOD_LABEL, NO_REVIEWED_COMMIT } from "../../lib/pr/mergeMethods";
import { refDisplayRepo, refKey, refNumber, refProviderName } from "../../lib/pr/ref";
import type {
  CheckItem,
  MergeBypassOffer,
  MergeMethod,
  PrDetail,
  PrRef,
  PrSummary,
  ReviewerState,
  SeenCommits,
} from "../../lib/pr/types";
import { invalidateLastReview } from "../../lib/reviewWorkspaces/sinceReview";
import { openExternal } from "../../lib/url";
import CopyLinkButton from "../CopyLinkButton";
import OpenInReviewWorkspace from "../review/OpenInReviewWorkspace";
import MergePastRules from "./MergePastRules";
import PrConflictBanner from "./PrConflictBanner";
import PrWorkspaceAction from "./PrWorkspaceAction";
import SignedApproveButton from "./SignedApproveButton";
import SinceReviewNote from "./SinceReviewNote";

/**
 * The high-level lifecycle states the UI shows in the floating header.
 * `awaiting_review` is the catch-all for an open PR with no clearer signal.
 * Terminal states (`merged`, `closed`) suppress all review actions — there's
 * nothing left to approve or request changes on.
 */
export type PrUiStatus =
  "draft" | "ci_failing" | "awaiting_review" | "ready_to_merge" | "merged" | "closed";

/**
 * Derives the single-line status shown in the floating header. Provider state
 * vocabularies vary (GitHub GraphQL: OPEN/CLOSED/MERGED; the workspace poller
 * cache: open/closed/merged; Azure: active/completed/abandoned), so the
 * comparison is case-folded and covers all three. Terminal states win over
 * everything else — a merged PR's CI history doesn't change the verdict.
 * CI-failing then wins over draft so a draft with a broken pipeline still
 * surfaces the failure rather than nagging the author to mark it ready.
 */
export function derivePrUiStatus(detail: PrDetail | null, summary: PrSummary): PrUiStatus {
  const state = (detail?.state ?? summary.state ?? "").toLowerCase();
  if (state === "merged" || state === "completed") return "merged";
  if (state === "closed" || state === "abandoned") return "closed";
  const checks: CheckItem[] = detail?.checks ?? [];
  const ciFailing = checks.some(
    (c) =>
      c.status === "COMPLETED" &&
      !["SUCCESS", "NEUTRAL", "SKIPPED", null].includes((c.conclusion ?? "").toUpperCase()),
  );
  if (ciFailing) return "ci_failing";
  const isDraft = detail?.draft ?? summary.draft;
  if (isDraft) return "draft";
  const ciPending = checks.some((c) => c.status !== "COMPLETED");
  if (!ciPending && detail?.mergeable === "MERGEABLE") return "ready_to_merge";
  return "awaiting_review";
}

const STATUS_LABEL: Record<PrUiStatus, string> = {
  draft: "Draft",
  ci_failing: "CI failing",
  awaiting_review: "Awaiting review",
  ready_to_merge: "Ready to merge",
  merged: "Merged",
  closed: "Closed",
};

const STATUS_COLOR: Record<PrUiStatus, string> = {
  draft: "bg-zinc-700 text-zinc-200",
  ci_failing: "bg-red-900/60 text-red-200",
  awaiting_review: "bg-amber-900/40 text-amber-200",
  ready_to_merge: "bg-emerald-900/60 text-emerald-200",
  merged: "bg-violet-900/60 text-violet-200",
  closed: "bg-zinc-800 text-zinc-400",
};

/**
 * A small composer that captures an optional review comment before the action
 * fires. `required` flips the button to disabled until the user types
 * something; we use it for request-changes (both providers reject an empty
 * body) so the failure happens client-side rather than as a 400 round-trip.
 */
function CommentPrompt({
  label,
  notice,
  placeholder,
  required,
  pending,
  onConfirm,
  onCancel,
}: {
  label: string;
  /** Something to know before confirming, above the comment box. */
  notice?: string | null;
  placeholder: string;
  required: boolean;
  pending: boolean;
  onConfirm: (body: string) => void;
  onCancel: () => void;
}) {
  const [text, setText] = useState("");
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  // Focus the composer when it pops open without using autoFocus (which biome
  // flags for a11y). A11y-wise, focus following the user's deliberate click
  // onto "Approve"/"Request changes" is the expected behavior.
  useEffect(() => {
    textareaRef.current?.focus();
  }, []);
  const disabled = pending || (required && !text.trim());
  return (
    <div
      role="dialog"
      aria-label={label}
      className="flex flex-col gap-2 rounded-md border border-zinc-700 bg-zinc-900 p-2 shadow-lg"
    >
      {notice && (
        <p role="status" className="w-72 text-xs text-amber-300">
          {notice}
        </p>
      )}
      <textarea
        ref={textareaRef}
        value={text}
        placeholder={placeholder}
        aria-label={`${label} comment`}
        onChange={(e) => setText(e.target.value)}
        rows={3}
        className="w-72 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
      />
      <div className="flex items-center justify-end gap-2">
        <button
          type="button"
          onClick={onCancel}
          className="rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
        >
          Cancel
        </button>
        <button
          type="button"
          onClick={() => onConfirm(text)}
          disabled={disabled}
          className="rounded-md bg-indigo-600 px-2 py-1 text-xs font-medium text-white hover:bg-indigo-500 disabled:opacity-50"
        >
          {pending ? "…" : label}
        </button>
      </div>
    </div>
  );
}

interface ActionConfig {
  key: ReviewAction;
  label: string;
  className: string;
  /** Open the comment composer instead of firing immediately. */
  confirmInline: boolean;
  /** When `confirmInline`, whether an empty body is rejected client-side. */
  requireBody: boolean;
  placeholder: string;
  confirmLabel: string;
  /** The viewer's standing review that makes this action already done, and what to show instead. */
  done?: { when: ReviewerState; label: string; title: string };
}

const APPROVE: ActionConfig = {
  key: "approve",
  label: "Approve",
  className: "bg-emerald-600 hover:bg-emerald-700",
  confirmInline: true,
  requireBody: false,
  placeholder: "Optional comment for the approval…",
  confirmLabel: "Approve",
  done: { when: "approved", label: "✓ Approved", title: "You approved this PR" },
};

const REQUEST_CHANGES: ActionConfig = {
  key: "request_changes",
  label: "Request changes",
  className: "bg-red-600 hover:bg-red-700",
  confirmInline: true,
  requireBody: true,
  placeholder: "What needs to change?",
  confirmLabel: "Submit",
};

const PUBLISH: ActionConfig = {
  key: "publish",
  label: "Ready for review",
  className: "bg-indigo-600 hover:bg-indigo-500",
  confirmInline: false,
  requireBody: false,
  placeholder: "",
  confirmLabel: "Publish",
};

/**
 * Returns the action buttons relevant for the current status. Approval &
 * request-changes are hidden on drafts (you can't review a draft), and the
 * publish button is only relevant for drafts. Ready-to-merge keeps the
 * approve/request-changes buttons available — sometimes a second review is
 * still needed, or you might want to push back even on a green PR.
 */
function actionsForStatus(status: PrUiStatus): ActionConfig[] {
  if (status === "draft") return [PUBLISH];
  // Terminal states leave nothing to act on — no approve / request-changes.
  if (status === "merged" || status === "closed") return [];
  return [APPROVE, REQUEST_CHANGES];
}

/** Why a header button is greyed out: the only reason is another action in flight. */
const BUSY_TITLE = "Another action on this PR is still in progress";

/**
 * Whether the header offers "Close". GitHub only, like merge, and only while
 * the PR is still open.
 */
export function canClosePr(prRef: PrRef, status: PrUiStatus): boolean {
  return prRef.provider === "github" && status !== "merged" && status !== "closed";
}

/** Which merge controls the header should offer for the current PR. */
export interface MergeControls {
  /** Merge now (PR is mergeable and checks are green). */
  merge: boolean;
  /** Arm auto-merge (repo allows it and the viewer has permission). */
  enableAuto: boolean;
  /** Cancel an already-armed auto-merge. */
  disableAuto: boolean;
  /** Merge past the branch rules blocking the PR, which GitHub says the viewer may do. */
  pastRules: boolean;
}

const NO_MERGE_CONTROLS: MergeControls = {
  merge: false,
  enableAuto: false,
  disableAuto: false,
  pastRules: false,
};

/**
 * Decides which merge buttons are available for a PR. Terminal PRs and any PR
 * whose repo exposes no merge methods (e.g. Azure) get none. When auto-merge is
 * already armed the only control is cancelling it. Otherwise "Merge" shows once
 * the PR is ready to merge, and "Enable auto-merge" shows when it isn't yet but
 * the viewer may arm it — the two are complementary, never both at once.
 * GitHub merges past branch rules without a word when the viewer may, so a PR
 * those rules block never gets the plain "Merge", only the one that says so.
 */
export function mergeControlsFor(detail: PrDetail | null, status: PrUiStatus): MergeControls {
  if (!detail) return NO_MERGE_CONTROLS;
  if (status === "merged" || status === "closed") return NO_MERGE_CONTROLS;
  const pastRules = detail.canBypassRules;
  if (detail.autoMergeEnabled) {
    return {
      merge: false,
      enableAuto: false,
      disableAuto: detail.canDisableAutoMerge,
      pastRules,
    };
  }
  if (detail.mergeMethods.length === 0) return NO_MERGE_CONTROLS;
  const merge = status === "ready_to_merge" && !pastRules;
  return {
    merge,
    enableAuto: !merge && detail.canEnableAutoMerge,
    disableAuto: false,
    pastRules,
  };
}

/**
 * A button that opens a small popover of the repo's allowed merge strategies;
 * picking one fires the action. Used for both "Merge" and "Enable auto-merge",
 * which share the strategy choice but differ in what they do with it.
 */
function MergeMenu({
  label,
  title,
  className,
  methods,
  pending,
  isOpen,
  disabled,
  onToggle,
  onPick,
}: {
  label: string;
  /** Says what the button does; replaced by the busy reason while disabled. */
  title: string;
  className: string;
  methods: MergeMethod[];
  pending: boolean;
  isOpen: boolean;
  disabled: boolean;
  onToggle: () => void;
  onPick: (method: MergeMethod) => void;
}) {
  const toggleRef = useRef(onToggle);
  toggleRef.current = onToggle;
  useEffect(() => {
    if (!isOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented) toggleRef.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [isOpen]);

  return (
    <div className="relative">
      <button
        type="button"
        onClick={onToggle}
        disabled={disabled}
        title={disabled ? BUSY_TITLE : title}
        className={`rounded-md px-3 py-1.5 text-xs font-medium text-white shadow-sm transition-colors disabled:opacity-50 ${className}`}
      >
        {pending ? "…" : label}
      </button>
      {isOpen && (
        <div
          data-page-keys-off
          className="absolute right-0 top-full z-20 mt-1 flex flex-col gap-1 rounded-md border border-zinc-700 bg-zinc-900 p-1 shadow-lg"
        >
          {methods.map((m) => (
            <button
              key={m}
              type="button"
              onClick={() => onPick(m)}
              className="whitespace-nowrap rounded px-2 py-1 text-left text-xs text-zinc-200 hover:bg-zinc-800"
            >
              {MERGE_METHOD_LABEL[m]}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function reviewStateFor(action: Exclude<ReviewAction, "publish">): ReviewerState {
  return action === "approve" ? "approved" : "changes_requested";
}

const NO_DIFF_COMMIT =
  "The commit of the diff on this page isn't known, so there's nothing to review yet. Wait for the diff, or reload it, then try again.";

const TOO_MANY_FILES =
  "GitHub lists only the first 3,000 changed files, so not all of this PR is shown here. Merge it on GitHub.";

/**
 * The review and merge actions a PR offers — publish, approve, request changes,
 * merge, auto-merge — with the in-flight and error state they share. A hook so
 * the classic review's header and a review workspace's header drive the same
 * buttons, while each places the error line where its layout has room.
 *
 * The handlers invalidate the PR cache so the cached detail (which fed the
 * draft / mergeable state) is refetched after a publish or vote. `seen` is the
 * head the surface is showing, which a review records as where the user
 * reviewed. An approval goes on the head shown when its form was opened.
 */
export function usePrActions(
  prRef: PrRef,
  seen?: SeenCommits,
  // The commit a merge is pinned to, when it isn't the one reviews record.
  {
    mergeHeadSha = seen?.headSha,
    mergeRefusal,
    reviewRefusal,
    newCommits = false,
  }: {
    mergeHeadSha?: string | null;
    /** Why there's no commit to review. Set, it stops approvals and requests for changes. */
    reviewRefusal?: string;
    /** Why there's no commit to pin to, when it isn't that none is known yet. */
    mergeRefusal?: string;
    /** Whether the provider has commits newer than the ones on screen. */
    newCommits?: boolean;
  } = {},
) {
  // Publishing, approving or merging changes both how this pull request reads
  // and how its layer reads in a stack, so the two caches are dropped together.
  const invalidatePr = (ref: PrRef) => {
    invalidate(prDetailKey(ref));
    invalidate(prStackKey(ref));
  };
  const [openAction, setOpenAction] = useState<ReviewAction | null>(null);
  // What was on screen when the approval form opened. Keyed by PR, since this
  // header stays mounted across a stack's layers.
  const [approving, setApproving] = useState<{ prKey: string; seen?: SeenCommits } | null>(null);
  const open = openAction === "approve" && approving?.prKey !== refKey(prRef) ? null : openAction;
  const setOpen = (next: ReviewAction | null) => {
    setOpenAction(next);
    setApproving(next === "approve" ? { prKey: refKey(prRef), seen } : null);
  };
  const [pending, setPending] = useState<ReviewAction | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Merge controls run on their own pending flag so a merge in flight and a
  // review in flight don't clobber each other's spinner.
  const [mergeMenu, setMergeMenu] = useState<null | "merge" | "auto_merge">(null);
  const [mergePending, setMergePending] = useState(false);
  // Keyed by PR: this header stays mounted across a stack's layers, and one's
  // confirmation mustn't open for another.
  const [pastRulesFor, setPastRulesFor] = useState<string | null>(null);
  const pastRulesOpen = pastRulesFor === refKey(prRef);
  const setPastRulesOpen = (open: boolean) => setPastRulesFor(open ? refKey(prRef) : null);
  const [closeOpen, setCloseOpen] = useState(false);
  const [closePending, setClosePending] = useState(false);
  // The verdict just submitted, keyed by PR, so the buttons reflect it while
  // the refetched detail is on its way. `PrActionButtons` drops it once that
  // detail lands, so a later re-request or dismissal still shows.
  const [submittedReview, setSubmittedReview] = useState<{
    prKey: string;
    state: ReviewerState;
  } | null>(null);
  const clearSubmittedReview = useCallback(() => setSubmittedReview(null), []);

  const run = async (action: ReviewAction, body?: string) => {
    if (action !== "publish" && reviewRefusal) {
      setError(reviewRefusal);
      return;
    }
    setPending(action);
    setError(null);
    try {
      const at = action === "approve" ? requireOpenedCommit(approving?.seen) : seen;
      await applyReviewAction(prRef, action, body, at);
      if (action !== "publish") {
        setSubmittedReview({ prKey: refKey(prRef), state: reviewStateFor(action) });
        invalidateLastReview(prRef);
      }
      invalidatePr(prRef);
      setOpen(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setPending(null);
    }
  };

  const approvedWithKey = () => {
    invalidatePr(prRef);
    invalidateLastReview(prRef);
  };

  const runMerge = async (op: "merge" | "auto_merge", method: MergeMethod) => {
    // Pinned to the commit the reviewer is looking at, so a push since can't
    // merge unseen. With no head yet (a checkout still cloning, a diff still
    // loading) it refuses rather than merge unpinned.
    const headSha = mergeHeadSha;
    if (!headSha) {
      setError(mergeRefusal ?? NO_REVIEWED_COMMIT);
      return;
    }
    setMergePending(true);
    setError(null);
    try {
      if (op === "merge") await mergePr(prRef, method, headSha);
      else await enableAutoMerge(prRef, method, headSha);
      invalidatePr(prRef);
      setMergeMenu(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setMergePending(false);
    }
  };

  /** Answers whether it merged, so the confirmation can look again when it didn't. */
  const runMergePastRules = async (method: MergeMethod, offer: MergeBypassOffer) => {
    setMergePending(true);
    setError(null);
    try {
      await mergePastRules(prRef, method, offer);
      invalidatePr(prRef);
      setPastRulesOpen(false);
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setMergePending(false);
    }
  };

  const runDisableAutoMerge = async () => {
    setMergePending(true);
    setError(null);
    try {
      await disableAutoMerge(prRef);
      invalidatePr(prRef);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setMergePending(false);
    }
  };

  const runClose = async (comment: string) => {
    setClosePending(true);
    setError(null);
    try {
      await closePr(prRef, comment);
      invalidatePr(prRef);
      setCloseOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setClosePending(false);
    }
  };

  return {
    /** The commit on screen, which a signed approval has to match. */
    reviewedHead: mergeHeadSha ?? undefined,
    mergeRefusal,
    open,
    setOpen,
    approvalNotice: approvalNotice(
      prRef.provider,
      approving?.seen?.headSha,
      seen?.headSha,
      newCommits,
    ),
    pending,
    error,
    setError,
    mergeMenu,
    setMergeMenu,
    mergePending,
    mergeHeadSha,
    pastRulesOpen,
    setPastRulesOpen,
    submittedReview: submittedReview?.prKey === refKey(prRef) ? submittedReview.state : undefined,
    clearSubmittedReview,
    closeOpen,
    setCloseOpen,
    closePending,
    busy: pending !== null || mergePending || closePending,
    run,
    approvedWithKey,
    runMerge,
    runMergePastRules,
    runDisableAutoMerge,
    runClose,
  };
}

export type PrActionsState = ReturnType<typeof usePrActions>;

/**
 * The action buttons for a PR: its coding workspace, the review and merge
 * actions its status allows, refresh, open on the provider and copy link.
 * `leading` goes in front of them, for a control only one host offers.
 */
export function PrActionButtons({
  pr,
  detail,
  actions: state,
  reloading,
  onRefresh = () => invalidatePrReview(pr.ref),
  leading,
}: {
  pr: PrSummary;
  detail: PrDetail | null;
  actions: PrActionsState;
  /** Whether the detail is loading or reloading, which spins the refresh button. */
  reloading: boolean;
  /** Replaces the refresh button's full reload, for a host that has a comment to protect. */
  onRefresh?: () => void;
  leading?: ReactNode;
}) {
  const prRef = pr.ref;
  const status = derivePrUiStatus(detail, pr);
  const actions = actionsForStatus(status);
  const mergeControls = mergeControlsFor(detail, status);
  const { open, pending, busy, mergeMenu, mergePending } = state;
  // One popover at a time, as on the Mac, where a single prompt enum keeps them exclusive.
  const setOpen = (next: ReviewAction | null) => {
    state.setOpen(next);
    if (next) {
      state.setMergeMenu(null);
      state.setCloseOpen(false);
      state.setPastRulesOpen(false);
    }
  };
  const setMergeMenu = (next: null | "merge" | "auto_merge") => {
    state.setMergeMenu(next);
    if (next) {
      state.setOpen(null);
      state.setCloseOpen(false);
      state.setPastRulesOpen(false);
    }
  };
  const toggleClose = () => {
    if (!state.closeOpen) {
      state.setOpen(null);
      state.setMergeMenu(null);
      state.setPastRulesOpen(false);
    }
    state.setCloseOpen(!state.closeOpen);
  };
  const togglePastRules = () => {
    if (!state.pastRulesOpen) {
      state.setOpen(null);
      state.setMergeMenu(null);
      state.setCloseOpen(false);
    }
    state.setPastRulesOpen(!state.pastRulesOpen);
  };
  const viewerReview = state.submittedReview ?? detail?.viewerReview;
  // A newly loaded detail is the provider's answer, which outranks the verdict
  // kept from the submit. A null detail is a reload in flight, not an answer.
  const { clearSubmittedReview } = state;
  useEffect(() => {
    if (detail) clearSubmittedReview();
  }, [detail, clearSubmittedReview]);

  return (
    <div className="flex shrink-0 items-center gap-2">
      {leading}
      <PrWorkspaceAction prRef={prRef} fromFork={detail?.fromFork ?? false} />
      {actions.map((cfg) => {
        if (cfg.done && viewerReview === cfg.done.when) {
          return (
            <span
              key={cfg.key}
              title={cfg.done.title}
              className="rounded-md border border-emerald-700 bg-emerald-950/60 px-3 py-1.5 text-xs font-medium text-emerald-200"
            >
              {cfg.done.label}
            </span>
          );
        }
        const isPending = pending === cfg.key;
        const isOpen = open === cfg.key;
        const onClick = cfg.confirmInline
          ? () => setOpen(isOpen ? null : cfg.key)
          : () => void state.run(cfg.key);
        return (
          <div key={cfg.key} className="relative">
            <button
              onClick={onClick}
              disabled={busy}
              title={busy ? BUSY_TITLE : undefined}
              className={`rounded-md px-3 py-1.5 text-xs font-medium text-white shadow-sm transition-colors disabled:opacity-50 ${cfg.className}`}
            >
              {isPending ? "…" : cfg.label}
            </button>
            {isOpen && (
              <div className="absolute right-0 top-full z-20 mt-1">
                <CommentPrompt
                  label={cfg.confirmLabel}
                  notice={cfg.key === "approve" ? state.approvalNotice : null}
                  placeholder={cfg.placeholder}
                  required={cfg.requireBody}
                  pending={isPending}
                  onConfirm={(body) => void state.run(cfg.key, body)}
                  onCancel={() => setOpen(null)}
                />
              </div>
            )}
          </div>
        );
      })}
      {prRef.provider === "github" && status !== "merged" && status !== "closed" && (
        <SignedApproveButton
          key={refKey(prRef)}
          prRef={prRef}
          reviewedHead={state.reviewedHead}
          refusal={state.mergeRefusal}
          disabled={busy}
          onApproved={state.approvedWithKey}
        />
      )}
      {detail?.autoMergeEnabled && (
        <span
          className="rounded bg-sky-900/60 px-2 py-0.5 text-xs font-medium text-sky-200"
          title="This PR will merge on its own once its required checks and reviews pass"
        >
          Auto-merge on
        </span>
      )}
      {mergeControls.merge && detail && (
        <MergeMenu
          label="Merge"
          title="Merge this PR now, using the method you pick"
          className="bg-emerald-600 hover:bg-emerald-700"
          methods={detail.mergeMethods}
          pending={mergePending}
          isOpen={mergeMenu === "merge"}
          disabled={busy}
          onToggle={() => setMergeMenu(mergeMenu === "merge" ? null : "merge")}
          onPick={(method) => void state.runMerge("merge", method)}
        />
      )}
      {mergeControls.enableAuto && detail && (
        <MergeMenu
          label="Enable auto-merge"
          title="Merge this PR automatically once its required checks and reviews pass, using the method you pick"
          className="bg-sky-600 hover:bg-sky-700"
          methods={detail.mergeMethods}
          pending={mergePending}
          isOpen={mergeMenu === "auto_merge"}
          disabled={busy}
          onToggle={() => setMergeMenu(mergeMenu === "auto_merge" ? null : "auto_merge")}
          onPick={(method) => void state.runMerge("auto_merge", method)}
        />
      )}
      {mergeControls.disableAuto && (
        <button
          type="button"
          onClick={() => void state.runDisableAutoMerge()}
          disabled={busy}
          title={busy ? BUSY_TITLE : "Turn off auto-merge so this PR no longer merges on its own"}
          className="rounded-md border border-zinc-700 px-3 py-1.5 text-xs font-medium text-zinc-200 transition-colors hover:bg-zinc-800 disabled:opacity-50"
        >
          {mergePending ? "…" : "Cancel auto-merge"}
        </button>
      )}
      {mergeControls.pastRules && (
        <div className="relative">
          <button
            type="button"
            onClick={togglePastRules}
            disabled={busy}
            title={
              busy ? BUSY_TITLE : "Branch rules block this PR. See which, and merge it without them"
            }
            className="rounded-md border border-red-700 px-3 py-1.5 text-xs font-medium text-red-300 transition-colors hover:bg-red-950/60 disabled:opacity-50"
          >
            Merge past branch rules…
          </button>
          {state.pastRulesOpen && (
            <div className="absolute right-0 top-full z-20 mt-1">
              <MergePastRules
                key={refKey(prRef)}
                prRef={prRef}
                title={detail?.title || pr.title}
                headSha={state.mergeHeadSha}
                refusal={state.mergeRefusal}
                pending={mergePending}
                onConfirm={state.runMergePastRules}
                onCancel={() => state.setPastRulesOpen(false)}
              />
            </div>
          )}
        </div>
      )}
      {canClosePr(prRef, status) && (
        <div className="relative">
          <button
            type="button"
            onClick={toggleClose}
            disabled={busy}
            title={busy ? BUSY_TITLE : "Close this PR without merging, with an optional comment"}
            className="rounded-md border border-zinc-700 px-3 py-1.5 text-xs font-medium text-zinc-200 transition-colors hover:bg-zinc-800 disabled:opacity-50"
          >
            {state.closePending ? "…" : "Close"}
          </button>
          {state.closeOpen && (
            <div className="absolute right-0 top-full z-20 mt-1">
              <CommentPrompt
                label="Close pull request"
                placeholder="Optional comment explaining why…"
                required={false}
                pending={state.closePending}
                onConfirm={(comment) => void state.runClose(comment)}
                onCancel={() => state.setCloseOpen(false)}
              />
            </div>
          )}
        </div>
      )}
      <button
        type="button"
        onClick={onRefresh}
        disabled={reloading}
        className="rounded-md border border-zinc-700 px-2 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
        title="Refresh this pull request"
        aria-label="Refresh this pull request"
      >
        <span aria-hidden="true" className={`inline-block ${reloading ? "animate-spin" : ""}`}>
          ↻
        </span>
      </button>
      <button
        onClick={() => openExternal(pr.url)}
        className="rounded-md border border-zinc-700 px-2 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
        title={`Open on ${refProviderName(prRef)}`}
      >
        ↗
      </button>
      <CopyLinkButton
        url={pr.url}
        subject="PR link"
        title={`Copy the ${refProviderName(prRef)} link to this PR`}
      />
    </div>
  );
}

/** The lifecycle badge: draft, CI failing, awaiting review, and so on. */
export function PrStatusBadge({ status }: { status: PrUiStatus }) {
  return (
    <span className={`shrink-0 rounded px-2 py-0.5 text-xs font-medium ${STATUS_COLOR[status]}`}>
      {STATUS_LABEL[status]}
    </span>
  );
}

/**
 * The static title/status bar at the top of the in-app PR review. Sits above
 * the scrolling body (the parent `PrDetailView` is a flex column whose body
 * owns the scroll), so it never overlaps body content as the user scrolls.
 * Renders the title, lifecycle status badge, and the action buttons, with the
 * conflict banner beneath them when the PR conflicts with its base.
 */
export default function PrFloatingHeader({
  pr,
  detail,
  diffHeadSha = null,
  diffIncomplete = false,
  outdatedServer = false,
  loading = false,
  refreshing = false,
  onRefresh,
  onBack,
  starred,
  onToggleStar,
  newCommits = false,
}: {
  pr: PrSummary;
  detail: PrDetail | null;
  /**
   * The commit the diff on screen was read at. Reviews and merges are pinned
   * to it, and refused while it's unknown (still loading, or a push landed
   * mid-read).
   */
  diffHeadSha?: string | null;
  /** Whether the diff on screen stops short of the PR's last file. Merge is refused then. */
  diffIncomplete?: boolean;
  /** Whether the PR has commits newer than the diff on screen. */
  newCommits?: boolean;
  /** Whether the diff's commit is unknown because the server is too old to send it. */
  outdatedServer?: boolean;
  /**
   * Whether the detail behind this header is still on its way. Clicking a layer
   * of a stack swaps the pull request instantly and then waits on a provider
   * round trip, so without saying so the header reads as a click that did
   * nothing (#268).
   */
  loading?: boolean;
  /** Whether a reload is running behind a detail already on screen. */
  refreshing?: boolean;
  /** See `PrActionButtons`. */
  onRefresh?: () => void;
  onBack: () => void;
  starred: boolean;
  onToggleStar: (pr: PrSummary, starred: boolean) => Promise<void>;
}) {
  const prRef: PrRef = pr.ref;
  // Merge is GitHub-only, and needs a diff that holds every file.
  const actions = usePrActions(
    prRef,
    { headSha: diffHeadSha },
    {
      reviewRefusal: diffHeadSha ? undefined : outdatedServer ? OUTDATED_SERVER : NO_DIFF_COMMIT,
      newCommits,
      ...(prRef.provider !== "github"
        ? { mergeHeadSha: null }
        : diffIncomplete
          ? { mergeHeadSha: null, mergeRefusal: TOO_MANY_FILES }
          : { mergeHeadSha: diffHeadSha }),
    },
  );
  const [starPending, setStarPending] = useState(false);
  // The summary's title can be empty when the entry came from the workspace
  // poller cache, which doesn't store PR titles, so prefer the detail's.
  const title = detail?.title || pr.title;
  const status = derivePrUiStatus(detail, pr);

  const toggleStar = async () => {
    setStarPending(true);
    actions.setError(null);
    try {
      await onToggleStar({ ...pr, title }, starred);
    } catch (e) {
      actions.setError(e instanceof Error ? e.message : String(e));
    } finally {
      setStarPending(false);
    }
  };

  return (
    <div aria-busy={loading} className="shrink-0 border-b border-zinc-800 bg-zinc-950 px-6 py-3">
      <div className="flex items-center gap-3">
        <button
          onClick={onBack}
          title="Back to the list (Esc)"
          className="rounded-md border border-zinc-700 px-2 py-1 text-sm hover:bg-zinc-800"
        >
          ← Back
        </button>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-2">
            <button
              type="button"
              onClick={() => void toggleStar()}
              disabled={starPending}
              className={`shrink-0 disabled:opacity-50 ${
                starred ? "text-amber-400" : "text-zinc-600 hover:text-zinc-400"
              }`}
              title={starred ? "Unstar" : "Star"}
              aria-pressed={starred}
            >
              ★
            </button>
            {/* Show a placeholder while detail loads so the bar isn't blank. */}
            <h2 className="min-w-0 truncate text-base font-semibold text-zinc-100" title={title}>
              {title || <span className="font-normal italic text-zinc-500">Loading…</span>}
            </h2>
            <span className="font-normal text-zinc-500">#{refNumber(prRef)}</span>
          </div>
          <div className="flex min-w-0 items-center gap-2 text-xs text-zinc-500">
            <span className="truncate">
              {refDisplayRepo(prRef)} · {detail?.author || pr.author || "—"}
            </span>
            {loading && <span className="shrink-0 animate-pulse text-indigo-300">Loading…</span>}
          </div>
        </div>
        <PrStatusBadge status={status} />
        <PrActionButtons
          pr={pr}
          detail={detail}
          actions={actions}
          reloading={loading || refreshing}
          onRefresh={onRefresh}
          leading={<OpenInReviewWorkspace pr={{ ...pr, title }} />}
        />
      </div>
      <PrConflictBanner key={refKey(prRef)} prRef={prRef} detail={detail} />
      <SinceReviewNote prRef={prRef} title={title} detail={detail} />
      {actions.error && <p className="mt-2 text-xs text-red-400">{actions.error}</p>}
    </div>
  );
}
