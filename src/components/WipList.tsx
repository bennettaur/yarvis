import type { WipItem, WipSource } from "../lib/wip";

const WIP_HINT: Record<WipSource, string> = {
  pr: "One of your open pull requests",
  "starred-pr": "A pull request you starred",
  review: "A guided review you haven't read to the end",
  issue: "An issue or ticket you are working on, labelled for you, or starred",
  task: "An open task that is due, overdue or marked in progress",
  workspace: "A workspace currently in use",
};

const WIP_LABEL: Record<WipSource, string> = {
  pr: "PR",
  "starred-pr": "★ PR",
  review: "Review",
  issue: "Issue",
  task: "Task",
  workspace: "Workspace",
};

function WipRow({ item, onOpen }: { item: WipItem; onOpen: (item: WipItem) => void }) {
  return (
    <li>
      <button
        type="button"
        onClick={() => onOpen(item)}
        className="flex w-full items-start gap-3 px-4 py-3 text-left hover:bg-zinc-800/60"
      >
        <span
          title={WIP_HINT[item.source]}
          className="mt-0.5 shrink-0 rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide text-zinc-400"
        >
          {WIP_LABEL[item.source]}
        </span>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm text-zinc-100">{item.title}</span>
          {item.subtitle && (
            <span className="block truncate text-xs text-zinc-500">{item.subtitle}</span>
          )}
        </span>
      </button>
      {item.related && item.related.length > 0 && (
        <div className="-mt-1.5 flex flex-wrap gap-1.5 px-4 pb-3">
          {item.related.map((part) => (
            <button
              key={part.id}
              type="button"
              onClick={() => onOpen(part)}
              title={part.title}
              className="max-w-full truncate rounded bg-zinc-800 px-1.5 py-0.5 text-[11px] text-zinc-400 hover:text-zinc-100"
            >
              {WIP_LABEL[part.source]}: {part.title}
            </button>
          ))}
        </div>
      )}
    </li>
  );
}

/**
 * The In progress rows, one per piece of work with its ticket, task and
 * workspace under it. What couldn't be read is said, so a short list is never
 * taken for a complete one.
 */
export default function WipList({
  items,
  unavailable,
  error,
  refreshing,
  onOpen,
  onRefresh,
}: {
  items: WipItem[];
  unavailable: string[];
  error: string | null;
  refreshing: boolean;
  onOpen: (item: WipItem) => void;
  onRefresh: () => void;
}) {
  const gaps = [
    ...(unavailable.length > 0 ? [`Couldn't read ${unavailable.join(", ")}.`] : []),
    ...(error ? [`Couldn't load the list: ${error}`] : []),
  ];
  return (
    <>
      {gaps.map((gap) => (
        <p key={gap} role="status" className="px-4 py-2 text-xs text-amber-400">
          {gap}
        </p>
      ))}
      {items.length > 0 && (
        <ul className="divide-y divide-zinc-800">
          {items.map((item) => (
            <WipRow key={item.id} item={item} onOpen={onOpen} />
          ))}
        </ul>
      )}
      {items.length === 0 && gaps.length === 0 && (
        <p className="px-4 py-4 text-xs text-zinc-500">No work in progress.</p>
      )}
      <button
        type="button"
        onClick={onRefresh}
        disabled={refreshing}
        className="px-4 py-2 text-xs text-zinc-500 hover:text-zinc-300 disabled:opacity-50"
      >
        {refreshing ? "Refreshing…" : "Refresh"}
      </button>
    </>
  );
}
