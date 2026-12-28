import { leaf, type Pane, type PaneId } from "./paneTree";
import { storageKeyFor } from "./sessionIds";
import { addTab, closeInSplit, parseSplit, selectTab, type TabSplit, viewOf } from "./tabSplit";

/**
 * The persisted shape of one terminal surface, and the rules for what it holds
 * when it has no tabs of its own. Split out from `TerminalTabs` — like
 * `paneTree` and `reorderTabs` — so the decisions can be exercised without
 * mounting a surface full of live shells.
 */

/** A normal tab: a splittable tree of terminal panes. */
export interface TerminalTab {
  id: string;
  title: string;
  kind: "terminal";
  root: Pane;
}

/**
 * A tab viewing the diff of a changed file. The tab only tracks which file it
 * shows (repo + path, and which of the repo's worktrees when it isn't the
 * primary one); the surface's owner supplies the actual renderer via
 * `renderFileDiff`. Tracking the file here is what lets us avoid opening the
 * same file twice — a repeat request just re-selects this tab.
 */
export interface DiffTab {
  id: string;
  title: string;
  kind: "diff";
  repoId: string;
  path: string;
  worktree?: string;
}

/**
 * A tab showing a workspace repo's setup-script output (and any provisioning
 * error) after a failed provision. Like a diff tab it owns no PTY and only
 * tracks which repo it shows; the surface's owner renders the body via
 * `renderSetupLog`. Tracking the repo here lets a repeat request re-select the
 * existing tab instead of opening a second one.
 */
export interface SetupLogTab {
  id: string;
  title: string;
  kind: "setup";
  workspaceRepoId: string;
}

/**
 * A tab editing one file in a repo's worktree. Like a diff tab it owns no PTY
 * and only tracks which file it shows, so a repeat request re-selects it rather
 * than opening the file twice. It is a separate kind from `DiffTab` because the
 * same file is legitimately open as both — the diff to review, the editor to
 * change it.
 */
export interface EditorTab {
  id: string;
  title: string;
  kind: "editor";
  repoId: string;
  path: string;
  worktree?: string;
}

/** The tab with the workspace's agent team. A surface has at most one. */
export interface TeammatesTab {
  id: string;
  title: string;
  kind: "teammates";
}

export type Tab = TerminalTab | DiffTab | SetupLogTab | EditorTab | TeammatesTab;

/**
 * A tab bound to an externally-managed PTY session (e.g. an agent session the
 * core spawned over the control channel). Unlike a normal tab it uses a fixed
 * session id rather than a derived one, is single-pane (not splittable), and is
 * shown only while the caller includes it.
 */
export interface PinnedTab {
  key: string;
  title: string;
  sessionId: string;
  cwd?: string;
  initialCommand?: string;
}

export interface SurfaceState {
  tabs: Tab[];
  activeTabId: string;
  /** Last focused pane per tab — lets a tab switch restore the pane the user was in. */
  focused: Record<string, PaneId>;
  /**
   * Left-to-right order of every tab in the strip, pinned ids (`pinned:key`)
   * included, once the user has dragged one. Absent until then, which means
   * pinned tabs first and regular tabs in `tabs` order.
   */
  order?: string[];
  /** Set while two tabs show at once; see `tabSplit`. */
  split?: TabSplit;
}

/**
 * What a surface holds when it has no tabs of its own — on first open, and after
 * the last one is closed. `"terminal"` always keeps one shell open, which is what
 * a standalone terminal surface wants; `"none"` lets the surface sit empty, for
 * one whose owner supplies the tab that matters.
 */
export type InitialTab = "terminal" | "none";

/** activeTabId value marking a pinned tab as selected. */
const PINNED_PREFIX = "pinned:";
export const pinnedTabId = (key: string) => `${PINNED_PREFIX}${key}`;
export const isPinnedTabId = (id: string) => id.startsWith(PINNED_PREFIX);

let uidCounter = 0;
export const uid = (kind: "t" | "p") =>
  `${kind}${Date.now().toString(36)}${(uidCounter++).toString(36)}`;

function freshState(): SurfaceState {
  const paneId = uid("p");
  const tabId = uid("t");
  return {
    tabs: [{ id: tabId, title: "Terminal", kind: "terminal", root: leaf(paneId) }],
    activeTabId: tabId,
    focused: { [tabId]: paneId },
  };
}

/** A surface with no tabs of its own, so opening one doesn't spawn a shell the
 *  user never asked for and then has to close. */
function emptyState(): SurfaceState {
  return { tabs: [], activeTabId: "", focused: {} };
}

export function defaultState(initialTab: InitialTab): SurfaceState {
  return initialTab === "none" ? emptyState() : freshState();
}

export function loadState(key: string, initialTab: InitialTab): SurfaceState {
  try {
    const raw = localStorage.getItem(storageKeyFor(key));
    if (!raw) return defaultState(initialTab);
    const parsed = JSON.parse(raw) as SurfaceState;
    if (!parsed.tabs?.length) return defaultState(initialTab);
    // Backfill `kind` for states persisted before diff tabs existed: a tab with a
    // pane tree is a terminal tab.
    parsed.tabs = parsed.tabs.map((t) =>
      (t as Tab).kind ? t : ({ ...t, kind: "terminal" } as TerminalTab),
    );
    if (!Array.isArray(parsed.order) || !parsed.order.every((id) => typeof id === "string")) {
      delete parsed.order;
    }
    parsed.split = parseSplit(parsed.split);
    return parsed;
  } catch {
    return defaultState(initialTab);
  }
}

/**
 * The state after an editor tab is asked for: the existing tab for that file
 * re-selected, or a new one opened and selected.
 *
 * A diff tab for the same file is deliberately not a match — the two answer
 * different questions about it, and both are worth having open at once. Lives
 * here rather than in `TerminalTabs` so the dedupe rule can be exercised without
 * mounting a surface. Returns `prev` unchanged when the tab is already active,
 * which is what keeps the request/consume effect from looping.
 */
export function stateAfterOpenEditor(
  prev: SurfaceState,
  file: { repoId: string; path: string; worktree?: string },
  title: string,
): SurfaceState {
  const existing = prev.tabs.find(
    (t) =>
      t.kind === "editor" &&
      t.repoId === file.repoId &&
      t.path === file.path &&
      t.worktree === file.worktree,
  );
  if (existing) {
    return selectTab(prev, existing.id);
  }
  const tab: EditorTab = {
    id: uid("t"),
    title,
    kind: "editor",
    repoId: file.repoId,
    path: file.path,
    ...(file.worktree ? { worktree: file.worktree } : {}),
  };
  return addTab(prev, tab);
}

/** The state after the teammates tab is asked for: selected, and opened first if need be. */
export function stateAfterOpenTeammates(prev: SurfaceState): SurfaceState {
  const existing = prev.tabs.find((t) => t.kind === "teammates");
  if (existing) return selectTab(prev, existing.id);
  return addTab(prev, { id: uid("t"), title: "Teammates", kind: "teammates" });
}

/**
 * The state after a tab is removed. Closing the last one is the interesting
 * case: a surface that owns no default tab may sit empty — its pinned tab is the
 * point, and respawning a shell there is exactly the tab the user was trying to
 * get rid of — while anywhere else reopens one, so the surface is never left with
 * nothing to show. The empty case selects the first of `pinnedIds`, or nothing
 * when there are none. While split, the closed tab's own side picks what to show
 * next. The caller kills the tab's sessions; this only moves state.
 */
export function stateAfterCloseTab(
  prev: SurfaceState,
  tabId: string,
  initialTab: InitialTab,
  pinnedIds: string[],
): SurfaceState {
  const remaining = prev.tabs.filter((t) => t.id !== tabId);
  const { [tabId]: _omit, ...focused } = prev.focused;
  if (remaining.length === 0 && initialTab !== "none") return freshState();
  if (viewOf(prev, pinnedIds).split) {
    return { ...closeInSplit(prev, tabId, pinnedIds), tabs: remaining, focused };
  }
  if (remaining.length === 0) {
    return {
      tabs: [],
      activeTabId: pinnedIds[0] ?? "",
      focused: {},
    };
  }
  const activeTabId = prev.activeTabId === tabId ? (remaining[0]?.id ?? "") : prev.activeTabId;
  return { ...prev, tabs: remaining, activeTabId, focused };
}
