import type { SplitDirection } from "./paneTree";
import { orderStripIds, reorderTabs, saveStripOrder } from "./reorderTabs";
import { isPinnedTabId, type SurfaceState, type Tab } from "./surfaceState";

/**
 * Showing two of a surface's tabs at once. Pure data and functions, like
 * `paneTree`, which does the same for the panes inside one terminal tab.
 *
 * `SurfaceState.activeTabId` is always the tab the keyboard acts on, split or
 * not, and the side holding it is the focused one.
 */

/** 0 is the left or top side, 1 the right or bottom one. */
export type Side = 0 | 1;

export interface TabSplit {
  direction: SplitDirection;
  /** The first side's share of the space. */
  ratio: number;
  /**
   * The tabs on the second side; every other tab is on the first. A pinned tab
   * keeps its place here while its session is away, so the split comes back
   * with it.
   */
  second: string[];
  /** The tab showing on the side without the focus. */
  otherActiveId: string;
}

/** Smallest share either side may be dragged down to. */
const MIN_SIDE_RATIO = 0.2;

export interface SideView {
  /** The side's tabs, left to right in its strip. */
  ids: string[];
  /** The tab showing, or "" when there is none to show. */
  activeId: string;
}

export interface SurfaceView {
  /** One side, or two while split. */
  sides: SideView[];
  focusedSide: Side;
  /** Null when unsplit, or when one side has no tabs to show. */
  split: TabSplit | null;
}

export function parseSplit(raw: unknown): TabSplit | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const r = raw as Record<string, unknown>;
  if (r.direction !== "vertical" && r.direction !== "horizontal") return undefined;
  if (!Array.isArray(r.second) || !r.second.every((id) => typeof id === "string")) return undefined;
  return {
    direction: r.direction,
    ratio: clampRatio(typeof r.ratio === "number" && Number.isFinite(r.ratio) ? r.ratio : 0.5),
    second: r.second,
    otherActiveId: typeof r.otherActiveId === "string" ? r.otherActiveId : "",
  };
}

const clampRatio = (ratio: number) => Math.min(1 - MIN_SIDE_RATIO, Math.max(MIN_SIDE_RATIO, ratio));

const sideOf = (split: TabSplit | undefined, id: string): Side =>
  split?.second.includes(id) ? 1 : 0;

const firstRegular = (ids: string[]) => ids.find((id) => !isPinnedTabId(id));

/** What the surface shows, given the ids of the pinned tabs it has right now. */
export function viewOf(state: SurfaceState, pinnedIds: string[]): SurfaceView {
  const ids = orderStripIds(
    pinnedIds,
    state.tabs.map((t) => t.id),
    state.order,
  );
  const { split } = state;
  const wanted = split ? [state.activeTabId, split.otherActiveId] : [state.activeTabId];
  const shown = (side: string[]) => wanted.find((id) => side.includes(id)) ?? firstRegular(side);
  if (split) {
    const sides = ([0, 1] as const).map((side) => ids.filter((id) => sideOf(split, id) === side));
    if (sides.every((side) => side.length > 0)) {
      return {
        sides: sides.map((side) => ({ ids: side, activeId: shown(side) ?? side[0] ?? "" })),
        focusedSide: sideOf(split, state.activeTabId),
        split,
      };
    }
  }
  return { sides: [{ ids, activeId: shown(ids) ?? "" }], focusedSide: 0, split: null };
}

/** Shows a tab on the side it is on, and focuses that side. */
export function selectTab(state: SurfaceState, id: string): SurfaceState {
  if (state.activeTabId === id) return state;
  const { split } = state;
  if (!split || sideOf(split, id) === sideOf(split, state.activeTabId)) {
    return { ...state, activeTabId: id };
  }
  return { ...state, activeTabId: id, split: { ...split, otherActiveId: state.activeTabId } };
}

/** Adds a tab to the focused side and shows it. */
export function addTab(state: SurfaceState, tab: Tab): SurfaceState {
  const { split } = state;
  const next = { ...state, tabs: [...state.tabs, tab], activeTabId: tab.id };
  if (!split || sideOf(split, state.activeTabId) === 0) return next;
  return { ...next, split: { ...split, second: [...split.second, tab.id] } };
}

/** What a side shows once `id` has left it, or null when nothing is left. */
function shownWithout(side: SideView, id: string): string | null {
  if (side.activeId !== id) return side.activeId;
  const at = side.ids.indexOf(id);
  return side.ids[at + 1] ?? side.ids[at - 1] ?? null;
}

/**
 * Moves a tab to `side` and focuses it there. Unsplit, this splits the view
 * along `direction`; already split, the direction stays as it is. Moving a
 * side's last tab away folds the split.
 */
export function moveToSide(
  state: SurfaceState,
  id: string,
  side: Side,
  pinnedIds: string[],
  direction: SplitDirection = "vertical",
): SurfaceState {
  const view = viewOf(state, pinnedIds);
  const from = view.sides.find((s) => s.ids.includes(id));
  if (!from) return state;
  const next = shownWithout(from, id);
  if (!view.split) {
    // Splitting off the only tab would leave nothing beside it.
    if (next === null) return state;
    const second = side === 1 ? [id] : from.ids.filter((other) => other !== id);
    return {
      ...state,
      activeTabId: id,
      split: { direction, ratio: 0.5, second, otherActiveId: next },
    };
  }
  if (sideOf(view.split, id) === side) return selectTab(state, id);
  if (next === null) return { ...state, activeTabId: id, split: undefined };
  const second = view.split.second.filter((other) => other !== id);
  if (side === 1) second.push(id);
  return { ...state, activeTabId: id, split: { ...view.split, second, otherActiveId: next } };
}

/** Moves the focused tab to the other side, splitting side by side if needed. */
export function moveActiveToOtherSide(state: SurfaceState, pinnedIds: string[]): SurfaceState {
  const view = viewOf(state, pinnedIds);
  const id = view.sides[view.focusedSide]?.activeId;
  if (!id) return state;
  return moveToSide(state, id, view.split && view.focusedSide === 1 ? 0 : 1, pinnedIds);
}

/**
 * Drops a tab next to another one in either strip. `tabs` is kept in strip
 * order too, so the fallbacks that pick the first tab land on the leftmost
 * regular tab the user sees.
 */
export function dropOnTab(
  state: SurfaceState,
  dragId: string,
  targetId: string,
  position: "before" | "after",
  pinnedIds: string[],
): SurfaceState {
  const view = viewOf(state, pinnedIds);
  const target = view.sides.findIndex((s) => s.ids.includes(targetId));
  const from = view.sides.findIndex((s) => s.ids.includes(dragId));
  if (target < 0 || from < 0) return state;
  const moved = target === from ? state : moveToSide(state, dragId, target as Side, pinnedIds);
  const ids = orderStripIds(
    pinnedIds,
    state.tabs.map((t) => t.id),
    state.order,
  );
  const next = reorderTabs(
    ids.map((id) => ({ id })),
    dragId,
    targetId,
    position,
  ).map((entry) => entry.id);
  if (next.every((id, i) => id === ids[i])) return moved;
  const byId = new Map(state.tabs.map((t) => [t.id, t]));
  const tabs = next.flatMap((id) => byId.get(id) ?? []);
  return { ...moved, tabs, order: saveStripOrder(next, state.order) };
}

/**
 * The selection and split after a tab closes, while the view is split. Folds
 * the split when it was its side's last tab. The caller removes the tab itself.
 */
export function closeInSplit(state: SurfaceState, id: string, pinnedIds: string[]): SurfaceState {
  const view = viewOf(state, pinnedIds);
  const { split } = view;
  if (!split) return state;
  const side = sideOf(split, id);
  const rest = (view.sides[side]?.ids ?? []).filter((other) => other !== id);
  if (rest.length === 0) {
    return { ...state, activeTabId: view.sides[1 - side]?.activeId ?? "", split: undefined };
  }
  const shown = view.sides[side]?.activeId;
  const next = shown && shown !== id ? shown : (firstRegular(rest) ?? rest[0] ?? "");
  const other = view.sides[1 - side]?.activeId ?? "";
  const onFocusedSide = view.focusedSide === side;
  return {
    ...state,
    activeTabId: onFocusedSide ? next : other,
    split: {
      ...split,
      second: isPinnedTabId(id) ? split.second : split.second.filter((s) => s !== id),
      otherActiveId: onFocusedSide ? other : next,
    },
  };
}

export function setSplitRatio(state: SurfaceState, ratio: number): SurfaceState {
  if (!state.split || !Number.isFinite(ratio)) return state;
  const clamped = clampRatio(ratio);
  if (clamped === state.split.ratio) return state;
  return { ...state, split: { ...state.split, ratio: clamped } };
}
