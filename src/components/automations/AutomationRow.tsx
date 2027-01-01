import type { MouseEvent } from "react";
import type { AutomationRow as Row } from "../../lib/automations";

const RESULT_COLOR: Record<NonNullable<Row["result"]>["tone"], string> = {
  ok: "text-emerald-400",
  error: "text-red-400",
  running: "text-amber-400",
  plain: "text-zinc-400",
};

/**
 * One automation on one line: on or off, what it is, when it runs next and how
 * it last went. In a narrow list the last result goes first, then the kind, so
 * the name and the next run stay readable.
 */
export default function AutomationRow({
  row,
  open,
  busy,
  note,
  cancelLabel,
  onOpen,
  onToggle,
  onCancel,
  onContextMenu,
}: {
  row: Row;
  open: boolean;
  busy: boolean;
  /** A line under the name, for a row the user should read before turning on. */
  note?: string;
  /** What the ✕ does. Null when it can only be turned off. */
  cancelLabel: string | null;
  onOpen: (e: MouseEvent<HTMLButtonElement>) => void;
  /** Absent when it can't be turned off, only cancelled. */
  onToggle?: () => void;
  onCancel: (e: MouseEvent<HTMLButtonElement>) => void;
  onContextMenu?: (e: MouseEvent<HTMLButtonElement>) => void;
}) {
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
        <span className="min-w-0 flex-1">
          <span className="block truncate text-zinc-100" title={row.title}>
            {row.title}
          </span>
          {note && <span className="block text-xs text-zinc-500">{note}</span>}
        </span>
        <span className="hidden w-28 shrink-0 text-xs text-zinc-500 @2xl:block">{row.label}</span>
        <span className="hidden w-48 shrink-0 truncate text-xs @4xl:block" title={row.result?.text}>
          {row.result && <span className={RESULT_COLOR[row.result.tone]}>{row.result.text}</span>}
        </span>
        <span
          className="max-w-[50%] shrink-0 truncate text-right text-xs text-zinc-300 @2xl:w-60"
          title={row.next}
        >
          {row.next}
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
