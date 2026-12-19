import { useState } from "react";
import { fetchPrSummary } from "../../lib/pr/api";
import { listRecentPrs, type RecentPr } from "../../lib/pr/recentlyViewed";
import { refDisplayRepo, refKey, refNumber } from "../../lib/pr/ref";
import type { Provider, PrSummary } from "../../lib/pr/types";
import { type Freshness, SIDECAR_FRESHNESS, useCachedResource } from "../../lib/resourceCache";

const COLLAPSED_STORAGE_KEY = "yarvis.prs.recentCollapsed";

/** Reloads on every visit: the PR the user just left belongs at the top. */
const RECENT_FRESHNESS: Freshness = { ttlMs: 0, hardMs: SIDECAR_FRESHNESS.hardMs };

function readCollapsed(): boolean {
  try {
    return localStorage.getItem(COLLAPSED_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

/** The last few PRs opened, for jumping back between reviews. */
export default function PrRecentlyViewed({
  providers,
  onOpen,
}: {
  /** PRs from a provider with no working credentials can't be opened, so they are left out. */
  providers: Set<Provider>;
  onOpen: (pr: PrSummary) => void;
}) {
  const { data, error } = useCachedResource("prs:recent", listRecentPrs, RECENT_FRESHNESS);
  const [collapsed, setCollapsed] = useState(readCollapsed);
  const [opening, setOpening] = useState(false);
  const [openError, setOpenError] = useState<string | null>(null);
  const prs = (data ?? []).filter((pr) => providers.has(pr.ref.provider));

  // The log holds no state or draft flag, and the detail view would show a
  // merged PR as awaiting review without them.
  const open = async (pr: RecentPr) => {
    setOpening(true);
    setOpenError(null);
    try {
      onOpen(await fetchPrSummary(pr.ref));
    } catch (e) {
      setOpenError(
        `Couldn't open ${refDisplayRepo(pr.ref)}#${refNumber(pr.ref)}: ${
          e instanceof Error ? e.message : String(e)
        }`,
      );
    } finally {
      setOpening(false);
    }
  };

  const toggle = () => {
    const next = !collapsed;
    setCollapsed(next);
    try {
      localStorage.setItem(COLLAPSED_STORAGE_KEY, next ? "1" : "0");
    } catch {
      // Best-effort; the section still folds for this visit.
    }
  };

  if (prs.length === 0) {
    return error ? (
      <p className="text-sm text-red-400">Couldn't load recently viewed PRs: {error}</p>
    ) : null;
  }

  return (
    <section>
      <button
        type="button"
        onClick={toggle}
        aria-expanded={!collapsed}
        className="mb-2 flex items-center gap-2 text-sm font-medium text-zinc-300 hover:text-zinc-100"
      >
        <span className={`text-zinc-600 ${collapsed ? "" : "rotate-90"}`}>▶</span>
        Recently viewed
        <span className="text-xs text-zinc-600">({prs.length})</span>
      </button>
      {!collapsed && (
        <ul className="divide-y divide-zinc-800 rounded-xl border border-zinc-800 bg-zinc-900/50">
          {prs.map((pr) => (
            <li key={refKey(pr.ref)}>
              <button
                type="button"
                disabled={opening}
                onClick={() => void open(pr)}
                className="flex w-full items-baseline gap-3 px-4 py-1.5 text-left hover:bg-zinc-800/50"
              >
                <span className="min-w-0 flex-1 truncate text-sm text-zinc-100">{pr.title}</span>
                <span className="shrink-0 text-xs text-zinc-500">
                  {refDisplayRepo(pr.ref)}#{refNumber(pr.ref)}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {openError && <p className="mt-1.5 text-sm text-red-400">{openError}</p>}
    </section>
  );
}
