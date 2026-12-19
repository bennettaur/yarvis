import { useEffect, useMemo, useRef, useState } from "react";
import { requestOpenPlace, requestOpenReview, requestOpenWorkspace } from "../../lib/nav";
import {
  rankSwitchItems,
  reviewItems,
  type SwitchItem,
  type SwitchTarget,
  tabItems,
  workspaceItems,
} from "../../lib/quickSwitch";
import { placeOnScreen, recentPlaces } from "../../lib/recentPlaces";
import { useCachedResource } from "../../lib/resourceCache";
import { useReviewWorkspaces } from "../../lib/reviewWorkspaces/cache";
import { listWorkspaces, WORKSPACES_KEY, type WorkspaceSummary } from "../../lib/workspaces";

/**
 * The quick switcher: Cmd+K, type a few words of a workspace's name or a PR's
 * title, Enter to go there. With nothing typed the first row is the last
 * workspace or review the user had open other than the one on screen, so
 * Cmd+K, Enter flips back to it.
 *
 * Like the clipboard palette it unmounts when hidden, so each summon starts
 * with an empty query, and its lists load only while it is open.
 */
export default function QuickSwitcher({ open, onClose }: { open: boolean; onClose: () => void }) {
  if (!open) return null;
  return <QuickSwitcherPanel onClose={onClose} />;
}

function openTarget(target: SwitchTarget): void {
  switch (target.kind) {
    case "workspace":
      requestOpenWorkspace({ id: target.id });
      break;
    case "review":
      requestOpenReview({ workspaceId: target.id, prId: target.prId });
      break;
    case "tab":
      requestOpenPlace({ kind: "tab", tab: target.tab });
      break;
  }
}

function QuickSwitcherPanel({ onClose }: { onClose: () => void }) {
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);

  // The same cache keys the Workspaces and Review tabs read, so a list either
  // tab has loaded shows at once.
  const workspacesRes = useCachedResource<WorkspaceSummary[]>(WORKSPACES_KEY, () =>
    listWorkspaces(),
  );
  const reviewsRes = useReviewWorkspaces();

  // Read once per summon: the switcher is open for a few keystrokes, and
  // nothing can visit a place while it covers the screen.
  const [recent] = useState(recentPlaces);
  const [onScreen] = useState(placeOnScreen);

  const items = useMemo<SwitchItem[]>(
    () => [
      ...workspaceItems(workspacesRes.data ?? []),
      ...reviewItems(reviewsRes.data ?? []),
      ...tabItems(),
    ],
    [workspacesRes.data, reviewsRes.data],
  );
  const loading = workspacesRes.loading || reviewsRes.loading;
  // With nothing typed, Enter means "back to the previous place", which can be
  // in a list still loading. Showing the rest early would send Enter elsewhere.
  const rows = useMemo(
    () => (loading && !query.trim() ? [] : rankSwitchItems(items, query, recent, onScreen)),
    [loading, items, query, recent, onScreen],
  );
  const activeIndex = rows.length === 0 ? 0 : Math.min(selected, rows.length - 1);
  const error = workspacesRes.error ?? reviewsRes.error;

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  // Esc closes from anywhere, matching the other overlays.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // Keep the selected row in view as the arrows walk past the visible ones.
  useEffect(() => {
    const row = listRef.current?.children[activeIndex] as HTMLElement | undefined;
    row?.scrollIntoView?.({ block: "nearest" });
  }, [activeIndex]);

  const choose = (item: SwitchItem) => {
    onClose();
    openTarget(item.target);
  };

  const onSearchKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setSelected(rows.length === 0 ? 0 : (activeIndex + 1) % rows.length);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelected(rows.length === 0 ? 0 : (activeIndex - 1 + rows.length) % rows.length);
    } else if (e.key === "Enter") {
      e.preventDefault();
      const row = rows[activeIndex];
      if (row) choose(row);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-start justify-center pt-[15vh]">
      <button
        type="button"
        aria-label="Close quick switcher"
        onClick={onClose}
        className="absolute inset-0 h-full w-full cursor-default bg-black/40"
      />
      <div
        role="dialog"
        aria-label="Quick switcher"
        className="relative z-10 flex max-h-[70vh] w-[640px] max-w-[92vw] flex-col gap-3 rounded-xl border border-zinc-700 bg-zinc-900 p-4 text-zinc-100 shadow-2xl"
      >
        <input
          ref={inputRef}
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setSelected(0);
          }}
          onKeyDown={onSearchKeyDown}
          placeholder="Search workspaces, reviews, PRs and views…"
          aria-label="Search workspaces, reviews, PRs and views"
          className="rounded-md border border-zinc-700 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder:text-zinc-600"
        />

        {error && (
          <p className="text-xs text-amber-300">Some workspaces couldn't be loaded: {error}</p>
        )}

        <div className="min-h-0 flex-1 overflow-y-auto">
          {rows.length === 0 ? (
            <p className="px-1 py-6 text-center text-sm text-zinc-500">
              {loading ? "Loading…" : "Nothing matches that."}
            </p>
          ) : (
            <ul ref={listRef} className="space-y-0.5">
              {rows.map((row, index) => (
                <li key={row.key}>
                  <button
                    type="button"
                    onClick={() => choose(row)}
                    onMouseMove={() => setSelected(index)}
                    aria-current={index === activeIndex ? "true" : undefined}
                    className={`flex w-full items-center gap-3 rounded-md px-2 py-1.5 text-left ${
                      index === activeIndex ? "bg-indigo-600/20" : "hover:bg-zinc-800/50"
                    }`}
                  >
                    <span className="w-20 shrink-0 text-xs text-zinc-500">{row.label}</span>
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-sm text-zinc-100">{row.title}</span>
                      {row.subtitle && (
                        <span className="block truncate text-xs text-zinc-500">{row.subtitle}</span>
                      )}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>

        <p className="text-xs text-zinc-600">↑↓ to move · Enter to open · Esc to close</p>
      </div>
    </div>
  );
}
