import { Fragment, useMemo } from "react";
import { type DiffRow, pairRows, type SplitCell, type SplitRow } from "../../lib/pr/diff";
import type { Gap } from "../../lib/pr/expand";
import { cellHtml, type DiffHighlight } from "../../lib/pr/highlight";
import type { PrFile, PrRef, ReviewThread } from "../../lib/pr/types";
import { CodeText, rowClass } from "../diff/DiffRow";
import ChangeMinimap from "./ChangeMinimap";
import GapMarker from "./GapMarker";
import InsightBlock, { hasInsightsAt } from "./InsightCards";
import {
  AddCommentButton,
  AskAboutLineButton,
  hasLineComments,
  LineActions,
  LineCommentBlock,
  SELECTED_GUTTER_CLASS,
  useLineComments,
  useNewLineText,
} from "./LineComments";
import { FOCUS_ATTR, FOCUS_STYLE } from "./shared";
import { useAskSelection } from "./useAskSelection";
import type { FileExpansion } from "./useFileExpansion";
import type { InsightsController } from "./usePrInsights";
import { useSyntaxHighlight } from "./useSyntaxHighlight";

/**
 * Background for the blank half of an uneven change — three deletions across
 * from one addition leaves two right-hand cells with nothing in them. Muted
 * rather than transparent so the gap reads as "no counterpart here" instead of
 * as an unchanged empty line.
 */
const FILLER_CLASS = "bg-zinc-900/40";

/**
 * One side's line-number gutter. `group/line` sits here rather than on a row
 * wrapper because in a CSS grid every cell is a sibling — there is no per-row
 * element to hang a hover state on — so the "+" reveals when the reader moves
 * onto the gutter beside the line they want to comment on. Named rather than
 * bare so an unrelated `group` added to an ancestor can't reveal every line's
 * buttons at once.
 */
function Gutter({
  cell,
  onComment,
  onDragStart,
  onDragOver,
  selected = false,
  onAsk,
  style,
  focusAnchor,
}: {
  cell: SplitCell | null;
  onComment?: (extend: boolean) => void;
  onDragStart?: () => void;
  onDragOver?: (buttons: number) => void;
  /** Inside the open composer's range. */
  selected?: boolean;
  onAsk?: (extend: boolean) => void;
  style?: React.CSSProperties;
  /** Marks the first row of a focused range so a scroll can find it. */
  focusAnchor?: boolean;
}) {
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: the drag is a pointer gesture; shift-click on the "+" is the keyboard path to a range
    // biome-ignore lint/a11y/useKeyWithMouseEvents: the drag is a pointer gesture; shift-click on the "+" is the keyboard path to a range
    <span
      style={style}
      {...(focusAnchor ? { [FOCUS_ATTR]: "true" } : {})}
      onMouseOver={onDragOver ? (e) => onDragOver(e.buttons) : undefined}
      // Top-aligned rather than centred: a line long enough to wrap makes its
      // row several lines tall, and the number belongs beside the line's first
      // visual row, not floating in the middle of the block.
      className={`group/line relative flex w-12 shrink-0 select-none items-start justify-end pr-2 text-zinc-600 ${
        cell ? rowClass(cell.kind) : FILLER_CLASS
      } ${selected ? SELECTED_GUTTER_CLASS : ""}`}
    >
      {(onAsk || onComment) && (
        <LineActions>
          {onAsk && <AskAboutLineButton onClick={onAsk} />}
          {onComment && (
            <AddCommentButton extendable onClick={onComment} onDragStart={onDragStart} />
          )}
        </LineActions>
      )}
      <span>{cell?.line ?? ""}</span>
    </span>
  );
}

/**
 * One side's code cell. Wrapped, unlike the unified view, where a line running
 * off sideways hides nothing but itself — here it would push the other file out
 * of the pane (see the layout note on `SplitDiffBody`).
 */
function Code({ cell, syntax }: { cell: SplitCell | null; syntax: DiffHighlight }) {
  return (
    <CodeText
      html={cell ? cellHtml(cell, syntax) : null}
      text={cell ? cell.text : " "}
      wrap
      className={`pr-4 ${cell ? rowClass(cell.kind) : FILLER_CLASS}`}
    />
  );
}

/**
 * A file's diff with the old and new file side by side, the nth deletion across
 * from the nth addition (see `pairRows`).
 *
 * Laid out as one CSS grid rather than two scrolling columns: comment blocks are
 * full-width and their height varies, so independent columns would drift out of
 * vertical alignment the moment a thread appeared.
 *
 * The two code tracks are `minmax(0, 1fr)` of the pane's own width, so each is
 * always an equal, visible half. They must never be sized to their content: one
 * long line anywhere in the file then widens both tracks past the pane and parks
 * the new file off the right edge, where it reads as if the "after" side had
 * vanished — and since showing the whole file pulls in lines the patch never
 * had, a file can look fine until it is expanded. Lines wrap to stay inside
 * their half (see `Code`), and because the two cells of a row share one grid
 * row, a wrapped line grows both sides together and the numbering stays in step.
 *
 * Everything spanning all four columns wraps for the same reason, so nothing
 * here is read by scrolling sideways; the scroll container behind it is a guard
 * against content that can't wrap rather than part of how the diff is read.
 *
 * Each gutter comments on its own file: the left one on the old file's line,
 * the right one on the new file's.
 */
/** A gap marker carried through pairing, to be drawn across both columns. */
type SplitOrGap = SplitRow | { kind: "gap"; gap: Gap; hidden: number };

/**
 * Pairs each stretch of rows on its own, so a run of changes is never matched
 * up across a stretch of code that isn't being shown.
 */
export function pairAroundGaps(rows: FileExpansion["rows"]): SplitOrGap[] {
  const out: SplitOrGap[] = [];
  let buffer: DiffRow[] = [];
  const flush = () => {
    if (buffer.length === 0) return;
    // Pushed one at a time rather than spread: in whole-file mode the buffer is
    // the entire file, and a spread passes one argument per row — past roughly
    // 65k arguments the engine throws instead of rendering.
    for (const row of pairRows(buffer)) out.push(row);
    buffer = [];
  };
  for (const item of rows) {
    if (item.kind === "gap") {
      flush();
      out.push(item);
    } else {
      buffer.push(item.row);
    }
  }
  flush();
  return out;
}

export default function SplitDiffBody({
  prRef,
  file,
  threads,
  expansion,
  highlight,
  insights,
  headSha = "",
  outdatedServer,
}: {
  prRef: PrRef;
  file: PrFile;
  threads: ReviewThread[];
  expansion: FileExpansion;
  /** Lines a guided review is pointing at, marked down the left edge. */
  highlight?: { start: number; end: number } | null;
  /** Omitted where there is no review to ask questions in (Omni widgets). */
  insights?: InsightsController;
  headSha?: string;
  /** See `useLineComments`. */
  outdatedServer?: boolean;
}) {
  const rows = useMemo(() => pairAroundGaps(expansion.rows), [expansion.rows]);
  const newLineText = useNewLineText(expansion.rows);
  const comments = useLineComments(prRef, file, threads, { headSha }, newLineText, outdatedServer);
  const ask = useAskSelection(file.filename, expansion.rows, insights);
  const syntax = useSyntaxHighlight(prRef, file.filename, file.patch ?? "", headSha);

  return (
    // `overflow-y-hidden` because `overflow-x-auto` alone computes y to `auto`,
    // and a nested vertical scroller swallows the review pane's first wheel gesture.
    <div className="relative overflow-x-auto overflow-y-hidden rounded-b-lg bg-zinc-950 font-mono text-xs leading-relaxed">
      <div className="grid w-full grid-cols-[3rem_minmax(0,1fr)_3rem_minmax(0,1fr)]">
        {rows.map((row, i) => {
          if (row.kind === "gap") {
            return (
              <GapMarker
                key={`gap-${row.gap.index}`}
                gap={row.gap}
                hidden={row.hidden}
                onExpand={expansion.expand}
                onExpandFully={expansion.expandFully}
                className="col-span-4"
              />
            );
          }
          if (row.kind === "hunk" || row.kind === "meta") {
            return (
              <span
                // biome-ignore lint/suspicious/noArrayIndexKey: rows are a stable render of an immutable patch
                key={i}
                // Wrapped like the code cells: a header carrying a long section
                // heading would otherwise run past the pane, and its stripe of
                // colour stops at the pane's edge whatever the text does.
                className={`col-span-4 whitespace-pre-wrap wrap-anywhere px-2 ${rowClass(row.kind)}`}
              >
                {row.text}
              </span>
            );
          }
          const rightLine = row.right?.line ?? null;
          const leftLine = row.left?.line ?? null;
          const marked =
            highlight != null &&
            rightLine != null &&
            rightLine >= highlight.start &&
            rightLine <= highlight.end;
          return (
            // biome-ignore lint/suspicious/noArrayIndexKey: rows are a stable render of an immutable patch
            <Fragment key={i}>
              {/* The marker rides the leftmost cell of the row. Grid cells are
                  siblings with no row element between them, so there is nothing
                  spanning the row to hang it on. */}
              <Gutter
                cell={row.left}
                style={marked ? FOCUS_STYLE : undefined}
                focusAnchor={marked && rightLine === highlight.start}
                onComment={
                  leftLine != null
                    ? (extend) => comments.openComposer("LEFT", leftLine, extend)
                    : undefined
                }
                onDragStart={
                  leftLine != null ? () => comments.startDrag("LEFT", leftLine) : undefined
                }
                onDragOver={
                  leftLine != null
                    ? (buttons) => comments.dragOver("LEFT", leftLine, buttons)
                    : undefined
                }
                selected={comments.inComposerRange("LEFT", leftLine)}
              />
              <Code cell={row.left} syntax={syntax} />
              <Gutter
                cell={row.right}
                onComment={
                  rightLine != null
                    ? (extend) => comments.openComposer("RIGHT", rightLine, extend)
                    : undefined
                }
                onDragStart={
                  rightLine != null ? () => comments.startDrag("RIGHT", rightLine) : undefined
                }
                onDragOver={
                  rightLine != null
                    ? (buttons) => comments.dragOver("RIGHT", rightLine, buttons)
                    : undefined
                }
                selected={comments.inComposerRange("RIGHT", rightLine)}
                onAsk={
                  insights && rightLine != null ? (extend) => ask(rightLine, extend) : undefined
                }
              />
              <Code cell={row.right} syntax={syntax} />
              {/* Only emitted for lines that actually have something below
                  them: a wrapper per line would double the grid's item count
                  on a long file. Held to a readable measure rather than run out
                  to the full width of the two code columns. */}
              {hasLineComments("LEFT", leftLine, comments) && (
                <div className="col-span-4 min-w-0 max-w-2xl">
                  <LineCommentBlock side="LEFT" line={leftLine} comments={comments} />
                </div>
              )}
              {hasLineComments("RIGHT", rightLine, comments) && (
                <div className="col-span-4 min-w-0 max-w-2xl">
                  <LineCommentBlock side="RIGHT" line={rightLine} comments={comments} />
                </div>
              )}
              {insights && hasInsightsAt(insights, file.filename, rightLine) && (
                <div className="col-span-4 min-w-0 max-w-2xl">
                  <InsightBlock
                    path={file.filename}
                    line={rightLine}
                    controller={insights}
                    currentSha={headSha}
                  />
                </div>
              )}
            </Fragment>
          );
        })}
      </div>
      {expansion.wholeFile && (
        <ChangeMinimap rows={expansion.rows} totalLines={expansion.totalLines} />
      )}
    </div>
  );
}
