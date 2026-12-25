import type { MouseEvent } from "react";
import type { AutomationRow as Row } from "../../lib/automations";

const RESULT_COLOR: Record<NonNullable<Row["result"]>["tone"], string> = {
  ok: "text-emerald-400",
  error: "text-red-400",
  running: "text-amber-400",
  plain: "text-zinc-400",
};

/** One automation on one line: on or off, what it is, when it runs next and how it last went. */
export default function AutomationRow({
  row,
  open,
  compact,
  busy,
  cancelLabel,
  onOpen,
  onToggle,
  onCancel,
  onContextMenu,
}: {
  row: Row;
  open: boolean;
  /** Something is open beside the list, so there is only room for the name and the next run. */
  compact: boolean;
  busy: boolean;
  /** What the ✕ does. Null when it can only be turned off. */
  cancelLabel: string | null;
  onOpen: () => void;
  /** Absent when it can't be turned off, only cancelled. */
  onToggle?: () => void;
  onCancel: () => void;
  onContextMenu?: (e: MouseEvent<HTMLButtonElement>) => void;
}) {
  const extra = compact ? "hidden" : "";
  return (
    <li
      className={`flex items-center gap-3 px-3 text-sm ${open ? "bg-indigo-950/30" : "hover:bg-zinc-900"}`}
    >
      <span className="flex w-4 shrink-0 justify-center">
        {onToggle && (
          <input
            type="checkbox"
            checked={row.on}
            disabled={busy}
            onChange={onToggle}
            aria-label={`${row.title} is on`}
          />
        )}
      </span>
      <button
        type="button"
        aria-expanded={open}
        onClick={onOpen}
        onContextMenu={onContextMenu}
        className="flex min-w-0 flex-1 items-center gap-3 py-2 text-left"
      >
        <span className="min-w-0 flex-1 truncate text-zinc-100" title={row.title}>
          {row.title}
        </span>
        <span className={`w-20 shrink-0 text-xs text-zinc-500 ${extra}`}>{row.label}</span>
        <span
          className={`w-56 shrink-0 truncate text-xs text-zinc-300 ${extra}`}
          title={row.result?.text}
        >
          {row.result && <span className={RESULT_COLOR[row.result.tone]}>{row.result.text}</span>}
        </span>
        <span
          className={`shrink-0 truncate text-right text-xs text-zinc-300 ${compact ? "max-w-[50%]" : "w-64"}`}
          title={row.on ? row.next : undefined}
        >
          {row.on && row.next}
        </span>
      </button>
      <span className="flex w-5 shrink-0 justify-center">
        {cancelLabel && (
          <button
            type="button"
            disabled={busy}
            onClick={onCancel}
            title={cancelLabel}
            aria-label={`${cancelLabel} ${row.title}`}
            className="text-xs text-zinc-500 hover:text-red-300 disabled:opacity-50"
          >
            ✕
          </button>
        )}
      </span>
    </li>
  );
}
