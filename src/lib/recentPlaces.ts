/**
 * The workspaces and review workspaces the user has had open, most recent
 * first, so the quick switcher can offer "back to where I just was" as its
 * first row. Kept in localStorage: it is about this browser's habits, and
 * losing it costs nothing but a reordered list.
 */

export type RecentPlace = { kind: "workspace"; id: string } | { kind: "review"; id: string };

const STORAGE_KEY = "yarvis.recentPlaces";

/** Enough to cover a working session's back-and-forth without growing forever. */
export const MAX_RECENT_PLACES = 10;

/** The place on screen right now, if a workspace or review workspace is open. */
let onScreen: RecentPlace | null = null;

const samePlace = (a: RecentPlace, b: RecentPlace) => a.kind === b.kind && a.id === b.id;

function isRecentPlace(value: unknown): value is RecentPlace {
  if (typeof value !== "object" || value === null) return false;
  const { kind, id } = value as Record<string, unknown>;
  return (kind === "workspace" || kind === "review") && typeof id === "string";
}

export function recentPlaces(): RecentPlace[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter(isRecentPlace) : [];
  } catch {
    return [];
  }
}

/**
 * Records that `place` is open on screen. Pass null when the open view closes
 * (the panel unmounts or goes back to its list), so the switcher stops
 * treating that place as the one the user is looking at.
 */
export function visitPlace(place: RecentPlace | null): void {
  onScreen = place;
  if (!place) return;
  const next = [place, ...recentPlaces().filter((p) => !samePlace(p, place))].slice(
    0,
    MAX_RECENT_PLACES,
  );
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // Non-fatal: the switcher just loses its ordering.
  }
}

export function placeOnScreen(): RecentPlace | null {
  return onScreen;
}

/** Drops a place that no longer exists, such as an archived workspace. */
export function forgetPlace(place: RecentPlace): void {
  if (onScreen && samePlace(onScreen, place)) onScreen = null;
  try {
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify(recentPlaces().filter((p) => !samePlace(p, place))),
    );
  } catch {
    // Non-fatal, as above.
  }
}
