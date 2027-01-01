import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { postPrComment } from "../../lib/pr/api";
import { OUTDATED_SERVER } from "../../lib/pr/azure";
import { invalidate, prDetailKey } from "../../lib/pr/cache";
import type { ExpandedRow } from "../../lib/pr/expand";
import type { DiffSide, PrFile, PrRef, ReviewThread, SeenCommits } from "../../lib/pr/types";
import { invalidateLastReview } from "../../lib/reviewWorkspaces/sinceReview";
import { CommentComposer, describeLines, needsLineLabel, ThreadView } from "./ThreadView";
import { comparableBody, type ThreadActions, useThreadActions } from "./useThreadActions";

/**
 * The line-comment layer of a file diff: existing review threads, comments
 * posted this session, and the composer, each anchored to a line on one side
 * of the diff — the new file ("RIGHT") or the old one ("LEFT"). Both the
 * unified and the side-by-side renderer drive it, so a comment behaves
 * identically whichever way the reader is looking at the diff.
 */

/** Where a new comment goes: its last line, and its first for a range. */
export interface CommentTarget {
  side: DiffSide;
  line: number;
  startLine?: number;
  /** The commits on screen when the lines were picked, which their numbers count in. */
  seen?: SeenCommits;
}

const anchorKey = (side: DiffSide, line: number) => `${side}:${line}`;

/** Groups a file's review threads by the side and line they hang below. */
function threadsByAnchor(threads: ReviewThread[]): Map<string, ReviewThread[]> {
  const map = new Map<string, ReviewThread[]>();
  for (const thread of threads) {
    if (thread.line == null) continue;
    const key = anchorKey(thread.side, thread.line);
    const list = map.get(key);
    if (list) list.push(thread);
    else map.set(key, [thread]);
  }
  return map;
}

/** A comment posted this session, shown optimistically until the server has it. */
interface PostedComment extends CommentTarget {
  /** Survives an entry being dropped from the middle, which an index key can't. */
  id: number;
  body: string;
}

export interface LineComments {
  threadsAt(side: DiffSide, line: number): ReviewThread[] | undefined;
  pending: PostedComment[];
  /** Where the open composer will post, or null when none is open. */
  composer: CommentTarget | null;
  /**
   * The lines of the last comment GitHub put on the whole file because they
   * aren't part of the diff, so the line can say where the comment went.
   */
  movedToFile: CommentTarget | null;
  dismissMovedToFile: () => void;
  /**
   * Opens the composer on a line. `extend` grows an open composer on the same
   * side to cover every line between it and this one instead.
   */
  openComposer: (side: DiffSide, line: number, extend?: boolean) => void;
  /**
   * Starts a drag from a line's "+". The range follows the pointer through
   * `dragOver`, and the composer opens on it when the mouse button comes up.
   * `buttons` is the mouse event's, so a drag whose mouseup never arrived
   * (the window lost focus mid-press) ends on the next move.
   */
  startDrag: (side: DiffSide, line: number) => void;
  dragOver: (side: DiffSide, line: number, buttons: number) => void;
  /** Whether a line is in the range being dragged or the open composer's, to shade it. */
  inComposerRange: (side: DiffSide, line: number | null) => boolean;
  /** Text for a suggested change on these lines, or null where none is offered. */
  suggestionFor: (target: CommentTarget) => string | null;
  /** What a comment covers, when the line it hangs under doesn't say it. */
  labelFor: (target: CommentTarget) => string | undefined;
  closeComposer: () => void;
  submit: (target: CommentTarget, body: string) => Promise<void>;
  /** Reply and resolve for the threads this file shows. */
  threadActions: ThreadActions;
}

/** The composer's range after a shift-click on `line`. */
function extendTarget(current: CommentTarget, line: number): CommentTarget {
  const first = Math.min(current.startLine ?? current.line, current.line, line);
  const last = Math.max(current.line, line);
  return first < last ? { ...current, line: last, startLine: first } : current;
}

/** The range a drag from `anchor` to `line` covers. */
function dragTarget(
  side: DiffSide,
  anchor: number,
  line: number,
  seen: SeenCommits | undefined,
): CommentTarget {
  return anchor === line
    ? { side, line, seen }
    : { side, line: Math.max(anchor, line), startLine: Math.min(anchor, line), seen };
}

/**
 * Reads a line of the new file from a diff's rendered rows, marker column
 * dropped. Lines the diff isn't showing read as undefined.
 */
export function useNewLineText(rows: readonly ExpandedRow[]): (line: number) => string | undefined {
  const lines = useMemo(() => {
    const byLine = new Map<number, string>();
    for (const item of rows) {
      if (item.kind !== "row") continue;
      const { row } = item;
      if (row.rightLine != null && (row.kind === "add" || row.kind === "context")) {
        byLine.set(row.rightLine, row.text.slice(1));
      }
    }
    return byLine;
  }, [rows]);
  return useCallback((line: number) => lines.get(line), [lines]);
}

/**
 * Owns one file's comment state, shared by whichever renderer is showing it.
 * `seen` is the head the renderer is showing. A comment keeps the head its lines
 * were picked at, since the renderer can move on while it is written. That head
 * is also recorded as where the user reviewed. `newLineText` reads a line of the
 * new file, which a suggested change starts from; without it there is no
 * "Suggest change".
 * `outdatedServer` says that `seen` lacks a commit because the server is too
 * old to send one.
 */
export function useLineComments(
  prRef: PrRef,
  file: PrFile,
  threads: ReviewThread[],
  seen?: SeenCommits,
  newLineText?: (line: number) => string | undefined,
  outdatedServer = false,
): LineComments {
  const byAnchor = useMemo(() => threadsByAnchor(threads), [threads]);
  const threadActions = useThreadActions(prRef, threads);
  const [composer, setComposer] = useState<CommentTarget | null>(null);
  const [movedToFile, setMovedToFile] = useState<CommentTarget | null>(null);
  // Every comment posted this session; `unechoed` below narrows it to the ones
  // the server hasn't echoed back yet.
  const [posted, setPosted] = useState<PostedComment[]>([]);
  const nextId = useRef(0);

  // A posted comment stops being optimistic the moment the refetched threads
  // carry it. Matching on the body rather than clearing the whole list on any
  // thread change keeps the comment on screen when the provider hasn't caught
  // up yet — a read-after-write that misses it would otherwise blink it away.
  const unechoed = useMemo(
    () =>
      posted.filter(
        (p) =>
          !byAnchor
            .get(anchorKey(p.side, p.line))
            ?.some((thread) =>
              thread.comments.some((c) => comparableBody(c.body) === comparableBody(p.body)),
            ),
      ),
    [posted, byAnchor],
  );

  // Forget a comment for good once a thread has carried it. Re-deriving the
  // match every render would otherwise resurrect the optimistic card if that
  // thread later stopped carrying the body — an outdated thread loses its line,
  // and `threadsByAnchor` skips it.
  useEffect(() => {
    if (unechoed.length !== posted.length) setPosted(unechoed);
  }, [unechoed, posted.length]);

  /** Whether the target's line numbers still count in the commit being shown. */
  const isOnScreen = (target: CommentTarget) => target.seen?.headSha === seen?.headSha;
  // A comment on an older commit has no line to wait under in the newer one.
  const pending = unechoed.filter(isOnScreen);

  const submit = async (target: CommentTarget, body: string) => {
    // Without the commit, the line could mean something else on the newest one.
    if (target.seen && !target.seen.headSha) {
      if (outdatedServer) throw new Error(OUTDATED_SERVER);
      throw new Error(
        "The commit of this diff isn't known, so the comment could land on the wrong line. Copy it, close this box, reload the diff, then comment on the lines again.",
      );
    }
    const { placement } = await postPrComment(
      prRef,
      {
        path: file.filename,
        line: target.line,
        body,
        // Left out when it is the provider's default (the new file, one line).
        ...(target.side === "LEFT" ? { side: "LEFT" as const } : {}),
        ...(target.startLine != null ? { startLine: target.startLine } : {}),
      },
      target.seen,
    );
    invalidateLastReview(prRef);
    // A comment GitHub moved onto the whole file never comes back on this
    // line, so an optimistic copy here would never be cleared.
    if (placement === "file") {
      setMovedToFile(target);
    } else {
      // Read the counter outside the updater, which React may call more than once.
      const id = nextId.current++;
      setPosted((p) => [...p, { ...target, id, body }]);
    }
    setComposer(null);
    // Drop the cached detail so the real thread arrives and supersedes the
    // optimistic copy. This wakes every mounted subscriber, so the refetch can
    // land while this file is still on screen.
    invalidate(prDetailKey(prRef));
  };

  const openComposer = (side: DiffSide, line: number, extend = false) => {
    // The note is about the last post only; starting another comment moves on from it.
    setMovedToFile(null);
    setComposer((current) =>
      extend && current?.side === side && isOnScreen(current)
        ? extendTarget(current, line)
        : { side, line, seen },
    );
  };

  // Where the drag started and the line it is over, read by every row's
  // pointer handler. `dragged` mirrors it for the shading. The composer opens
  // only on release: opened during the drag, it would sit under the range's
  // last line, in the pointer's path, and take focus at every step.
  const drag = useRef<{
    side: DiffSide;
    anchor: number;
    over: number;
    seen?: SeenCommits;
  } | null>(null);
  const [dragged, setDragged] = useState<CommentTarget | null>(null);

  const finishDrag = useCallback(() => {
    const current = drag.current;
    if (!current) return;
    drag.current = null;
    setDragged(null);
    setMovedToFile(null);
    setComposer(dragTarget(current.side, current.anchor, current.over, current.seen));
  }, []);

  useEffect(() => {
    window.addEventListener("mouseup", finishDrag);
    window.addEventListener("blur", finishDrag);
    return () => {
      window.removeEventListener("mouseup", finishDrag);
      window.removeEventListener("blur", finishDrag);
    };
  }, [finishDrag]);

  const startDrag = (side: DiffSide, line: number) => {
    drag.current = { side, anchor: line, over: line, seen };
    setDragged({ side, line });
  };

  const dragOver = (side: DiffSide, line: number, buttons: number) => {
    const current = drag.current;
    if (!current) return;
    if ((buttons & 1) === 0) {
      finishDrag();
      return;
    }
    if (current.side !== side || current.over === line) return;
    current.over = line;
    setDragged(dragTarget(side, current.anchor, line, current.seen));
  };

  const inComposerRange = (side: DiffSide, line: number | null) => {
    const range = dragged ?? composer;
    return (
      line != null &&
      range?.side === side &&
      line >= (range.startLine ?? range.line) &&
      line <= range.line
    );
  };

  // GitHub applies a `suggestion` block, and only to the new file's lines.
  // Azure Repos isn't offered one, since nothing here confirms it applies it.
  const suggestionFor = (target: CommentTarget) => {
    if (prRef.provider !== "github" || target.side !== "RIGHT" || !newLineText) return null;
    // `newLineText` reads the file being shown, which can be newer than the target's lines.
    if (!isOnScreen(target)) return null;
    const lines: string[] = [];
    for (let line = target.startLine ?? target.line; line <= target.line; line++) {
      const text = newLineText(line);
      if (text === undefined) return null;
      lines.push(text);
    }
    return lines.join("\n");
  };

  const labelFor = (target: CommentTarget) => {
    const lines = `Commenting on ${describeLines(target)}`;
    const sha = target.seen?.headSha;
    // The box hangs under another commit's line, so name the one the comment is about.
    if (sha && !isOnScreen(target)) return `${lines} at ${sha.slice(0, 7)}`;
    return needsLineLabel(target) ? lines : undefined;
  };

  return {
    threadsAt: (side, line) => byAnchor.get(anchorKey(side, line)),
    pending,
    composer,
    movedToFile,
    dismissMovedToFile: () => setMovedToFile(null),
    openComposer,
    startDrag,
    dragOver,
    inComposerRange,
    suggestionFor,
    labelFor,
    closeComposer: () => setComposer(null),
    submit,
    threadActions,
  };
}

/**
 * Whether a line has anything hanging below it. Exported so a renderer that
 * needs a wrapper element around the block (the grid-based side-by-side view)
 * can skip emitting one for the vast majority of lines that have no comments.
 */
export function hasLineComments(
  side: DiffSide,
  line: number | null,
  comments: LineComments,
): boolean {
  if (line == null) return false;
  return (
    comments.threadsAt(side, line) != null ||
    (comments.composer?.side === side && comments.composer.line === line) ||
    (comments.movedToFile?.side === side && comments.movedToFile.line === line) ||
    comments.pending.some((p) => p.side === side && p.line === line)
  );
}

/**
 * Everything hanging below one diff line on one side: its threads, this
 * session's optimistic comments, a note when GitHub moved this session's
 * comment onto the whole file, and the composer when open. Renders nothing
 * when the line has none of those — an empty container's padding would
 * otherwise show up as a blank gap between consecutive rows.
 */
export function LineCommentBlock({
  side,
  line,
  comments,
}: {
  side: DiffSide;
  line: number | null;
  comments: LineComments;
}) {
  // The null check is redundant with `hasLineComments` but narrows `line` to a
  // number for the composer's submit below.
  if (line == null || !hasLineComments(side, line, comments)) return null;
  const threads = comments.threadsAt(side, line);
  const pending = comments.pending.filter((p) => p.side === side && p.line === line);
  const target =
    comments.composer?.side === side && comments.composer.line === line ? comments.composer : null;
  const moved =
    comments.movedToFile?.side === side && comments.movedToFile.line === line
      ? comments.movedToFile
      : null;

  return (
    <div className="space-y-2 px-3 py-2 font-sans">
      {threads?.map((t, i) => (
        // A provider can leave a thread's id off (Azure does on some threads),
        // and then its position stands in for it.
        <ThreadView key={t.id || `at-${i}`} {...comments.threadActions.viewProps(t)} />
      ))}
      {pending.map((p) => (
        <div
          key={`p-${p.id}`}
          className="rounded-lg border border-zinc-800 bg-zinc-900/50 p-3 text-sm text-zinc-300"
        >
          <div className="mb-1 text-xs font-medium text-zinc-500">you · just now</div>
          {p.body}
        </div>
      ))}
      {moved && (
        <div
          role="status"
          className="flex items-start justify-between gap-3 rounded-lg border border-amber-900/60 bg-amber-950/30 p-3 text-sm text-amber-200"
        >
          <span>
            Posted on the whole file instead. GitHub only takes line comments on lines inside the
            diff, so the comment names {describeLines(moved)} at the top.
          </span>
          <button
            type="button"
            onClick={comments.dismissMovedToFile}
            className="shrink-0 text-xs text-amber-300 hover:text-amber-100"
          >
            Dismiss
          </button>
        </div>
      )}
      {target && (
        <CommentComposer
          label={comments.labelFor(target)}
          suggestion={comments.suggestionFor(target) ?? undefined}
          onSubmit={(body) => comments.submit(target, body)}
          onCancel={comments.closeComposer}
        />
      )}
    </div>
  );
}

/**
 * Holds a line's "?" and "+" just past the right edge of its gutter, floating
 * over the start of the code. The gutter is three rem wide and the line number
 * owns it — a four-digit number fills it — so keeping the pair out of the
 * gutter's flow is what lets them be sized for a pointer rather than shrinking
 * to a bare glyph. `z-[5]` lifts them over the rows they overlap while staying
 * under the file's sticky header at `z-10`.
 *
 * Hidden until the `group/line` around the line is hovered or holds focus. The
 * reveal sits on this wrapper rather than on each button because a transparent
 * parent hides its children whatever their own opacity, so a tabbed-to button
 * would otherwise stay invisible. `pointer-events-none` while hidden so the
 * cluster doesn't swallow clicks and text selection on the code beneath it.
 *
 * Centred on the line's first visual row rather than on the gutter as a whole:
 * in the split view a long line wraps and makes its row several lines tall, and
 * the buttons belong beside the number they act on. `0.8em` is half a line box
 * at the diff's own leading, so on a single-line row — every row of the unified
 * view — this lands where centring on the gutter did.
 */
export function LineActions({ children }: { children: React.ReactNode }) {
  return (
    <span className="pointer-events-none absolute top-[0.8em] left-full z-[5] flex -translate-y-1/2 items-center gap-1 opacity-0 group-focus-within/line:pointer-events-auto group-focus-within/line:opacity-100 group-hover/line:pointer-events-auto group-hover/line:opacity-100">
      {children}
    </span>
  );
}

/**
 * Shades the gutter of a line the open composer covers, so a drag shows what it
 * has selected. Marked `!important` so it wins over the add/delete colour
 * the gutter already carries.
 */
export const SELECTED_GUTTER_CLASS = "bg-sky-800/60! text-sky-200!";

/** Shared shape of the per-line action buttons; the glyph's colour is the caller's. */
const ACTION_CLASS =
  "flex size-5 items-center justify-center rounded border border-zinc-700 bg-zinc-900 text-sm leading-none shadow";

/**
 * The hover-revealed "+" that opens the composer on a commentable line. Where
 * the caller supports it (`extendable`), shift-clicking stretches an open
 * composer to cover every line from its own to this one, the same gesture the
 * "?" uses. With `onDragStart`, pressing it and dragging over other lines
 * selects them the way GitHub's "+" does.
 */
export function AddCommentButton({
  onClick,
  onDragStart,
  extendable = false,
}: {
  onClick: (extend: boolean) => void;
  onDragStart?: () => void;
  extendable?: boolean;
}) {
  const label = extendable
    ? "Comment on this line — drag or shift-click to cover more lines"
    : "Comment on this line";
  return (
    <button
      type="button"
      onMouseDown={
        onDragStart
          ? (e) => {
              // A shift-click extends through onClick instead.
              if (e.button !== 0 || e.shiftKey) return;
              // Keeps the browser from selecting the code the pointer drags across.
              e.preventDefault();
              onDragStart();
            }
          : undefined
      }
      onClick={(e) => {
        // A pointer press opens the composer through the drag, on mouseup. A
        // keyboard press (detail 0) has no mousedown, so it opens it here.
        if (onDragStart && !e.shiftKey && e.detail > 0) return;
        onClick(e.shiftKey);
      }}
      title={label}
      // The glyph is the label a screen reader would otherwise read out, and
      // "plus" says nothing about what the button does.
      aria-label={label}
      className={`${ACTION_CLASS} text-sky-400 hover:bg-zinc-800 hover:text-sky-300`}
    >
      +
    </button>
  );
}

/**
 * The hover-revealed "?" that asks about a line. Shift-clicking extends the
 * question to cover everything from the last line asked about in this file, so
 * a reviewer can ask about a block without a drag gesture that would fight the
 * browser's own text selection.
 */
export function AskAboutLineButton({ onClick }: { onClick: (extend: boolean) => void }) {
  return (
    <button
      type="button"
      onClick={(e) => onClick(e.shiftKey)}
      title="Ask about this line — shift-click to extend from the last one"
      aria-label="Ask about this line — shift-click to extend from the last one"
      className={`${ACTION_CLASS} text-violet-400 hover:bg-zinc-800 hover:text-violet-300`}
    >
      ?
    </button>
  );
}
