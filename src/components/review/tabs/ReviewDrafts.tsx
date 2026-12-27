import { useEffect, useState } from "react";
import { invalidate, prDetailKey } from "../../../lib/pr/cache";
import { primeCache } from "../../../lib/resourceCache";
import {
  clearDraftEdit,
  type DraftEdit,
  setDraftEdit,
  useDraftEdits,
} from "../../../lib/reviewWorkspaces/draftEdits";
import {
  acceptedDraftBeingEdited,
  answerReviewDraft,
  type DraftAnswer,
  draftText,
  postReviewDrafts,
  type ReviewDraft,
  type ReviewDrafts,
  sameAsShown,
} from "../../../lib/reviewWorkspaces/drafts";
import { invalidateLastReview, seenAt } from "../../../lib/reviewWorkspaces/sinceReview";
import Markdown from "../../Markdown";
import GrowingTextarea from "./GrowingTextarea";
import type { TabContext } from "./types";

const BUTTON =
  "rounded border border-zinc-700 px-2 py-0.5 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";

export interface DraftActions {
  /** The PR the drafts are on. */
  prId: string;
  answer: (draft: ReviewDraft, answer: DraftAnswer) => Promise<boolean>;
  /** Posts the accepted drafts `shown`. Resolves true when everything went up. */
  post: (shown: readonly ReviewDraft[], summary: string) => Promise<boolean>;
  busy: boolean;
  error: string | null;
  notice: string | null;
}

/**
 * Answers and posting for one PR's drafts. An answer is written into the
 * cached list straight away, so the diff and the bar agree without a reload.
 */
export function useDraftActions(
  ctx: TabContext,
  key: string,
  refresh: () => Promise<void>,
): DraftActions {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const answer = async (draft: ReviewDraft, a: DraftAnswer) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await answerReviewDraft(ctx.workspaceId, ctx.pr.id, draft, a);
      primeCache<ReviewDrafts>(key, (current) => ({
        headSha: current?.headSha ?? ctx.pr.headSha,
        drafts: (current?.drafts ?? []).map((d) => (d.id === updated.id ? updated : d)),
      }));
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      // It may have been refused because the draft on screen is out of date.
      await refresh();
      return false;
    } finally {
      setBusy(false);
    }
  };

  const post = async (shown: readonly ReviewDraft[], summary: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await postReviewDrafts(
        ctx.workspaceId,
        ctx.pr.id,
        shown,
        summary,
        seenAt(ctx.pr),
      );
      if (result.error) {
        setError(`${result.posted} posted, then: ${result.error}`);
        return false;
      }
      setNotice(`Posted ${result.posted} comment${result.posted === 1 ? "" : "s"}.`);
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      // Whatever went up shows on the PR, even when the rest didn't.
      invalidate(prDetailKey(ctx.prRef));
      invalidateLastReview(ctx.prRef);
      await refresh();
      setBusy(false);
    }
  };

  return { prId: ctx.pr.id, answer, post, busy, error, notice };
}

/**
 * A draft hanging under its line: dashed and violet so it can't be taken for
 * a posted thread, labelled with what proposed it. Its text is model-written,
 * so it renders through the same markdown as comments, which never renders HTML.
 */
export function DraftBlock({ draft, actions }: { draft: ReviewDraft; actions: DraftActions }) {
  const edit = useDraftEdits().get(draft.id);
  const changed = edit !== undefined && !sameAsShown(edit.shown, draft);
  const accepted = draft.status === "accepted";

  return (
    <div
      data-review-item={draft.id}
      tabIndex={-1}
      className="my-1 rounded border border-dashed border-violet-700 bg-violet-950/20 p-2 text-xs outline-none ring-inset ring-sky-400 focus-within:ring-2"
    >
      <div className="mb-1 flex flex-wrap items-center gap-2">
        <span className="rounded bg-violet-900/60 px-1.5 py-0.5 font-medium text-violet-200">
          Draft
        </span>
        <span className="text-zinc-400">
          {draft.label} · {draft.source}
        </span>
        {accepted && (
          <span className="text-emerald-400">
            Accepted{draft.outcome === "edited" ? ", edited" : ""}. Posts with the review.
          </span>
        )}
      </div>
      {edit ? (
        <>
          {changed && (
            <div className="mb-1 rounded border border-amber-800 p-2 text-zinc-300">
              <p role="alert" className="text-amber-400">
                This draft or the code changed since you started editing. It is now on {draft.path}:
                {draft.line}
                {" and reads:"}
              </p>
              <Markdown>{draftText(draft)}</Markdown>
              <button
                type="button"
                disabled={actions.busy}
                onClick={() => setDraftEdit(draft.id, { ...edit, shown: draft })}
                className={BUTTON}
              >
                Keep my edit
              </button>
            </div>
          )}
          <GrowingTextarea
            aria-label="Draft comment"
            value={edit.text}
            onChange={(e) => setDraftEdit(draft.id, { ...edit, text: e.target.value })}
            rows={5}
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 p-2 text-sm text-zinc-100"
          />
          <div className="mt-1 flex gap-2">
            <button
              type="button"
              disabled={actions.busy || changed || !edit.text.trim()}
              onClick={async () => {
                if (await actions.answer(edit.shown, { action: "accept", body: edit.text })) {
                  clearDraftEdit(draft.id);
                }
              }}
              className="rounded-md bg-violet-700 px-3 py-1 text-xs text-white hover:bg-violet-600 disabled:opacity-50"
            >
              Save and accept
            </button>
            <button
              type="button"
              disabled={actions.busy}
              onClick={() => clearDraftEdit(draft.id)}
              className={BUTTON}
            >
              Cancel
            </button>
          </div>
        </>
      ) : (
        <>
          <Markdown>{draftText(draft)}</Markdown>
          <div className="mt-1 flex gap-2">
            {accepted ? (
              <button
                type="button"
                disabled={actions.busy}
                onClick={() => void actions.answer(draft, { action: "reopen" })}
                className={BUTTON}
              >
                Undo
              </button>
            ) : (
              <button
                type="button"
                disabled={actions.busy}
                onClick={() => void actions.answer(draft, { action: "accept" })}
                className={BUTTON}
                data-review-control="accept"
              >
                Accept
              </button>
            )}
            <button
              type="button"
              disabled={actions.busy}
              onClick={() =>
                setDraftEdit(draft.id, {
                  prId: actions.prId,
                  text: draftText(draft),
                  shown: draft,
                })
              }
              className={BUTTON}
              data-review-control="edit"
            >
              Edit
            </button>
            <button
              type="button"
              disabled={actions.busy}
              onClick={() => void actions.answer(draft, { action: "drop" })}
              className={BUTTON}
              data-review-control="drop"
            >
              Drop
            </button>
          </div>
        </>
      )}
    </div>
  );
}

/** The collapsed row's height, so its zone is reserved at that size before it renders. */
export const DRAFT_ROW_HEIGHT = 24;

/**
 * A line's drafts as one row that opens to the full cards. Closed, it is a
 * fixed height, so drafts arriving or scrolling into view don't push the code
 * around; only opening it does, and that is the reviewer's own click.
 */
export function DraftLine({
  drafts,
  actions,
}: {
  drafts: readonly ReviewDraft[];
  actions: DraftActions;
}) {
  const [open, setOpen] = useState(false);
  const edits = useDraftEdits();
  const editing = drafts
    .filter((d) => edits.has(d.id))
    .map((d) => d.id)
    .join(",");
  // A draft that changes line moves to another row, which would hide its editor.
  useEffect(() => {
    if (editing) setOpen(true);
  }, [editing]);
  const accepted = drafts.filter((d) => d.status === "accepted").length;
  const labels = [...new Set(drafts.map((d) => d.label))].join(", ");

  return (
    <div>
      <button
        type="button"
        aria-expanded={open}
        data-review-drafts={drafts.map((d) => d.id).join(" ")}
        onClick={() => setOpen((o) => !o)}
        style={{ height: DRAFT_ROW_HEIGHT }}
        className="flex w-full items-center gap-2 overflow-hidden border-l-2 border-dashed border-violet-700 bg-violet-950/20 px-2 text-left text-xs hover:bg-violet-950/40"
      >
        <span aria-hidden="true" className="w-3 shrink-0 text-violet-300">
          {open ? "▾" : "▸"}
        </span>
        <span className="shrink-0 rounded bg-violet-900/60 px-1.5 font-medium text-violet-200">
          {drafts.length === 1 ? "Draft" : `${drafts.length} drafts`}
        </span>
        <span className="min-w-0 truncate text-zinc-300">
          {drafts.map((d) => d.title).join(" · ")}
        </span>
        <span className="min-w-0 shrink truncate text-zinc-500">{labels}</span>
        {accepted > 0 && <span className="shrink-0 text-emerald-400">{accepted} accepted</span>}
      </button>
      {open && (
        <div className="pb-1">
          {drafts.map((d) => (
            <DraftBlock key={d.id} draft={d} actions={actions} />
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * A draft whose finding has moved on. It has no line to hang a card under, so
 * the bar is the one place its whole text can be read.
 */
function StaleDraft({
  draft,
  actions,
  onJump,
}: {
  draft: ReviewDraft;
  actions: DraftActions;
  onJump: (draft: ReviewDraft) => void;
}) {
  const [open, setOpen] = useState(false);

  return (
    <li className="flex flex-wrap items-center gap-2 text-zinc-400">
      <span className="text-amber-400">Stale</span>
      <button
        type="button"
        onClick={() => onJump(draft)}
        className="font-mono text-sky-400 hover:text-sky-300"
      >
        {draft.path}:{draft.line}
      </button>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
        className="flex min-w-0 items-center gap-1 text-left hover:text-zinc-200"
      >
        <span aria-hidden="true">{open ? "▾" : "▸"}</span>
        <span className={open ? "min-w-0" : "min-w-0 truncate"}>
          {draft.title}
          {draft.editedBody !== null ? " (edited)" : ""}
        </span>
      </button>
      <button
        type="button"
        disabled={actions.busy}
        onClick={() => void actions.answer(draft, { action: "drop" })}
        className={BUTTON}
      >
        Drop
      </button>
      {open && (
        // Capped so a long finding doesn't push the diff off screen.
        <div className="max-h-[40vh] basis-full overflow-y-auto text-zinc-300">
          <Markdown>{draftText(draft)}</Markdown>
        </div>
      )}
    </li>
  );
}

/**
 * An edit whose draft has no row to edit it in: its finding is gone, it was
 * answered somewhere else, or it is on another commit than the page. The typed
 * text is kept here.
 */
function HomelessEdit({ draftId, edit }: { draftId: string; edit: DraftEdit }) {
  return (
    <div className="rounded border border-amber-800 p-2">
      <div className="flex flex-wrap items-center gap-2">
        <p role="alert" className="text-amber-400">
          The draft you were editing on {edit.shown.path}:{edit.shown.line} is gone or changed. Your
          text is kept here to copy.
        </p>
        <button type="button" onClick={() => clearDraftEdit(draftId)} className={BUTTON}>
          Discard edit
        </button>
      </div>
      <p className="mt-1 max-h-[40vh] select-text overflow-y-auto whitespace-pre-wrap text-zinc-100">
        {edit.text}
      </p>
    </div>
  );
}

/**
 * The PR's drafts at a glance: how many are left to answer, posting the
 * accepted ones as one review, and the stale ones, whose finding the latest
 * verification no longer reports.
 */
export function DraftsBar({
  ctx,
  drafts,
  actions,
  onJump,
}: {
  ctx: TabContext;
  drafts: readonly ReviewDraft[];
  actions: DraftActions;
  onJump: (draft: ReviewDraft) => void;
}) {
  const [summary, setSummary] = useState("");
  const edits = useDraftEdits();
  const current = drafts.filter((d) => !d.stale && d.headSha === ctx.pr.headSha);
  const open = current.filter((d) => d.status === "open");
  const accepted = current.filter((d) => d.status === "accepted");
  const stale = drafts.filter((d) => d.stale && (d.status === "open" || d.status === "accepted"));
  const answerable = new Set([...open, ...accepted].map((d) => d.id));
  const homeless = [...edits].filter(
    ([id, edit]) => edit.prId === ctx.pr.id && !answerable.has(id),
  );
  if (
    open.length + accepted.length + stale.length + homeless.length === 0 &&
    !actions.notice &&
    !actions.error
  ) {
    return null;
  }
  const github = ctx.prRef.provider === "github";
  const edited = acceptedDraftBeingEdited(accepted, edits);

  return (
    <div className="space-y-1 border-b border-violet-900/60 bg-violet-950/20 px-3 py-1 text-xs text-zinc-300">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium text-violet-200">Draft comments</span>
        <span>
          {open.length} to answer · {accepted.length} accepted
        </span>
        {accepted.length > 0 && (
          <>
            {github && (
              <input
                aria-label="Review summary"
                placeholder="Review summary (optional)"
                value={summary}
                onChange={(e) => setSummary(e.target.value)}
                className="min-w-40 flex-1 rounded border border-zinc-700 bg-zinc-800 px-2 py-0.5 text-xs text-zinc-100"
              />
            )}
            <button
              type="button"
              disabled={actions.busy || edited !== undefined}
              onClick={async () => {
                if (await actions.post(accepted, summary)) setSummary("");
              }}
              className="rounded bg-violet-700 px-2 py-0.5 text-xs text-white hover:bg-violet-600 disabled:opacity-50"
            >
              {github
                ? `Post ${accepted.length} as one review`
                : `Post ${accepted.length} comment${accepted.length === 1 ? "" : "s"}`}
            </button>
            {edited && (
              <span className="text-zinc-400">
                Save or cancel the edit on {edited.path}:{edited.line} first.
              </span>
            )}
          </>
        )}
      </div>
      {homeless.map(([id, edit]) => (
        <HomelessEdit key={id} draftId={id} edit={edit} />
      ))}
      {stale.length > 0 && (
        <ul className="space-y-0.5">
          {stale.map((d) => (
            <StaleDraft key={d.id} draft={d} actions={actions} onJump={onJump} />
          ))}
        </ul>
      )}
      {actions.error && (
        <p role="alert" className="text-red-400">
          {actions.error}
        </p>
      )}
      {actions.notice && (
        <p role="status" className="text-emerald-400">
          {actions.notice}
        </p>
      )}
    </div>
  );
}
