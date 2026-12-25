import { type ReactNode, useCallback, useRef, useState } from "react";

/**
 * "horizontal" = children sit side-by-side with a vertical divider you drag
 * left/right; "vertical" = children are stacked with a horizontal divider you
 * drag up/down. Named after the axis the children flow along, matching CSS
 * flex-direction rather than the divider's own orientation.
 */
export type SplitOrientation = "horizontal" | "vertical";

/**
 * The seam between two panes. It holds the pointer while dragged, so the drag
 * keeps tracking even as the pointer passes over a child that would otherwise
 * swallow the events (an xterm canvas, an iframe).
 */
export function SplitDivider({
  orientation,
  onDrag,
  style,
}: {
  orientation: SplitOrientation;
  onDrag: (e: React.PointerEvent) => void;
  style?: React.CSSProperties;
}) {
  const [dragging, setDragging] = useState(false);
  const horizontal = orientation === "horizontal";
  return (
    <div
      onPointerDown={(e) => {
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        setDragging(true);
      }}
      onPointerMove={(e) => {
        if (e.currentTarget.hasPointerCapture(e.pointerId)) onDrag(e);
      }}
      onPointerUp={(e) => {
        e.currentTarget.releasePointerCapture(e.pointerId);
        setDragging(false);
      }}
      onPointerCancel={() => setDragging(false)}
      aria-hidden="true"
      style={style}
      className={`group relative shrink-0 ${
        horizontal ? "w-px cursor-col-resize" : "h-px cursor-row-resize"
      } ${dragging ? "bg-indigo-500" : "bg-zinc-800 hover:bg-zinc-600"}`}
    >
      {/* Invisible hit area wider than the 1px seam so the divider is easy to grab. */}
      <div
        className={`absolute ${
          horizontal ? "inset-y-0 -left-1 -right-1" : "inset-x-0 -top-1 -bottom-1"
        }`}
      />
    </div>
  );
}

/**
 * Two panes separated by a draggable divider. Controlled: the caller owns
 * `ratio` (the fraction of the main axis given to the first pane, 0–1) and
 * persists it however it likes via `onRatioChange`. The second pane always
 * fills the remainder, so the two stay flush regardless of container size.
 *
 * With `second` null the first pane fills the container on its own. It stays
 * the same element either way, so opening a second pane beside it doesn't
 * remount it (a chat keeps its scroll position and focus).
 */
export default function SplitPane({
  orientation,
  ratio,
  onRatioChange,
  first,
  second,
  minRatio = 0.1,
  className = "",
}: {
  orientation: SplitOrientation;
  ratio: number;
  onRatioChange: (ratio: number) => void;
  first: ReactNode;
  /** Null, undefined or false shows `first` alone. */
  second: ReactNode;
  /** Smallest fraction either pane may shrink to, clamping the drag. */
  minRatio?: number;
  className?: string;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const horizontal = orientation === "horizontal";
  const hasSecond = second !== null && second !== undefined && second !== false;

  const onDrag = useCallback(
    (e: React.PointerEvent) => {
      const el = containerRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const raw = horizontal
        ? (e.clientX - rect.left) / rect.width
        : (e.clientY - rect.top) / rect.height;
      if (!Number.isFinite(raw)) return;
      onRatioChange(Math.min(1 - minRatio, Math.max(minRatio, raw)));
    },
    [horizontal, minRatio, onRatioChange],
  );

  const clamped = Math.min(1 - minRatio, Math.max(minRatio, ratio));

  return (
    <div
      ref={containerRef}
      className={`flex min-h-0 min-w-0 ${horizontal ? "flex-row" : "flex-col"} ${className}`}
    >
      <div
        className="min-h-0 min-w-0 shrink-0 grow-0"
        style={{ flexBasis: hasSecond ? `${clamped * 100}%` : "100%" }}
      >
        {first}
      </div>
      {hasSecond && <SplitDivider orientation={orientation} onDrag={onDrag} />}
      {hasSecond && <div className="min-h-0 min-w-0 flex-1">{second}</div>}
    </div>
  );
}

/**
 * A split ratio persisted in localStorage under `key`. Falls back to `initial`
 * when nothing valid is stored, so a fresh install or a corrupted value both
 * open at the default size.
 */
export function usePersistedRatio(key: string, initial: number): [number, (ratio: number) => void] {
  const [ratio, setRatio] = useState<number>(() => {
    try {
      const raw = localStorage.getItem(key);
      const n = raw ? Number.parseFloat(raw) : Number.NaN;
      return Number.isFinite(n) ? n : initial;
    } catch {
      return initial;
    }
  });
  const set = useCallback(
    (r: number) => {
      setRatio(r);
      try {
        localStorage.setItem(key, String(r));
      } catch {
        // Private-mode / quota failures are non-fatal; the size just won't stick.
      }
    },
    [key],
  );
  return [ratio, set];
}

/**
 * A boolean flag persisted in localStorage under `key`, stored as "1"/"0".
 * Companion to `usePersistedRatio` for panel state (e.g. collapsed) so both
 * layout preferences guard storage failures the same way.
 */
export function usePersistedBoolean(
  key: string,
  initial: boolean,
): [boolean, (value: boolean) => void] {
  const [value, setValue] = useState<boolean>(() => {
    try {
      const raw = localStorage.getItem(key);
      return raw === null ? initial : raw === "1";
    } catch {
      return initial;
    }
  });
  const set = useCallback(
    (v: boolean) => {
      setValue(v);
      try {
        localStorage.setItem(key, v ? "1" : "0");
      } catch {
        // Private-mode / quota failures are non-fatal; the choice just won't stick.
      }
    },
    [key],
  );
  return [value, set];
}
