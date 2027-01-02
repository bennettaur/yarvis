import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { setViewedSessions } from "../../../lib/attentionScope";
import { useAttentionSessionKeys } from "../../../lib/attentionStore";
import { currentChordStyle } from "../../../lib/chords";
import { fileKey } from "../../../lib/fileDrafts";
import { isPtyBusy, killPty } from "../../../lib/pty";
import SplitPane, { SplitDivider } from "../../SplitPane";
import TerminalPanel, { type TerminalPanelHandle } from "../../TerminalPanel";
import {
  allLeafIds,
  firstLeafId,
  hasPane,
  leaf,
  nextFocusAfterRemove,
  type Pane,
  type PaneId,
  type PanePath,
  removePane,
  type SplitDirection,
  setRatioAtPath,
  splitPane,
} from "./paneTree";
import { parseSessionId, sessionId, storageKeyFor } from "./sessionIds";
import {
  type DiffTab,
  type InitialTab,
  isPinnedTabId,
  loadState,
  type PinnedTab,
  pinnedTabId,
  type SetupLogTab,
  type SurfaceState,
  stateAfterCloseTab,
  stateAfterOpenEditor,
  stateAfterOpenTeammates,
  type Tab,
  type TerminalTab,
  uid,
} from "./surfaceState";
import {
  addTab,
  closeInSplit,
  dropOnTab,
  moveActiveToOtherSide,
  moveToSide,
  type Side,
  type SideView,
  type SurfaceView,
  selectTab as selectTabState,
  setSplitRatio,
  viewOf,
} from "./tabSplit";
import { resolveTerminalTabShortcut } from "./terminalTabShortcuts";

/**
 * A single terminal surface with iTerm-style tabs and splittable panes.
 *
 * Each surface is identified by a `storageKey` ("tab:terminal", "ws:<id>",
 * "omni:<sid>"). State (tabs, splits, focused pane) persists in localStorage
 * under that key. PTY session ids are derived as `${storageKey}/<tabUid>/<paneUid>`
 * so multiple surfaces can coexist without colliding.
 *
 * Keyboard shortcuts when this surface has focus:
 *  - Cmd+T:        new tab
 *  - Cmd+W:        close active tab (with confirm if a process is running)
 *  - Cmd+D:        split focused pane vertically (new pane to the right)
 *  - Cmd+Shift+D:  split focused pane horizontally (new pane below)
 *  - Cmd+\:        move the active tab to the other side, splitting the surface
 *
 * The surface itself can also show two tabs at once (`tabSplit`). Each side has
 * its own strip, but the tab bodies are siblings in one grid, so changing sides
 * only changes a body's grid cell and never remounts it.
 */

/**
 * Tab title for a file tab: the file's basename, which is short and unique
 * enough — plus the worktree's label when it isn't the repo's primary one, since
 * the same file is then legitimately open once per branch.
 */
const fileTitle = (file: OpenFileDiff) => {
  const name = file.path.split("/").pop() || file.path;
  return file.worktree && file.worktreeLabel ? `${name} · ${file.worktreeLabel}` : name;
};

/** A request to open (or re-focus) a diff tab for a changed file. */
export interface OpenFileDiff {
  repoId: string;
  path: string;
  /** Another of the repo's worktrees to read from; the primary one when unset. */
  worktree?: string;
  /** How the tab title names that worktree, typically its branch. */
  worktreeLabel?: string;
}

/** A request to open (or re-focus) an editor tab for a file in a repo's worktree. */
export type OpenFileEditor = OpenFileDiff;

/** The file a diff or editor tab shows, as handed back to its renderer. */
export interface FileTabTarget {
  repoId: string;
  path: string;
  worktree?: string;
}

/** A request to open (or re-focus) a setup-log tab for a workspace repo. */
export interface OpenSetupLog {
  workspaceRepoId: string;
  /** Tab title, typically the repo's name. */
  title: string;
}

/**
 * Pinned tabs and the close handler that makes them closable, paired so neither
 * can be supplied alone.
 *
 * This surface kills a pinned tab's session but cannot remove the tab — only the
 * owner decides whether a pinned tab exists, and it learns that from
 * `onClosePinned`. An optional handler would mean a caller could pass
 * `pinnedTabs` and silently get a tab the user cannot close (and, for one
 * carrying an `initialCommand`, one that relaunches its session on the next
 * reattach). That was the bug in issue #155, so the pairing is enforced here
 * rather than left to a test.
 */
type PinnedTabProps =
  | {
      pinnedTabs: PinnedTab[];
      onClosePinned: (pinned: PinnedTab) => void;
    }
  | { pinnedTabs?: never; onClosePinned?: never };

export default function TerminalTabs({
  storageKey,
  cwd,
  pinnedTabs = [],
  onClosePinned,
  initialTab = "terminal",
  openFileDiff = null,
  onFileDiffOpened,
  renderFileDiff,
  openFileEditor = null,
  onFileEditorOpened,
  renderFileEditor,
  dirtyEditorKeys,
  onCloseEditor,
  openSetupLog = null,
  onSetupLogOpened,
  renderSetupLog,
  openTeammates = false,
  onTeammatesOpened,
  renderTeammates,
  focusSessionKey = null,
  onFocusSessionHandled,
}: {
  /** Stable namespace for this surface — both for localStorage and PTY ids. */
  storageKey: string;
  /** Working directory for freshly spawned shells in this surface. */
  cwd?: string;
  /** What this surface shows with no tabs of its own; see `InitialTab`. */
  initialTab?: InitialTab;
  /**
   * A changed file to open in a diff tab. Setting this opens a new tab, or
   * re-focuses the existing tab already viewing that file. Cleared by the caller
   * via `onFileDiffOpened` once consumed, mirroring the request/consume pattern
   * used elsewhere for cross-component navigation.
   */
  openFileDiff?: OpenFileDiff | null;
  /** Called once an `openFileDiff` request has been handled. */
  onFileDiffOpened?: () => void;
  /** Supplies a diff tab's body. When omitted, diff tabs are not used. */
  renderFileDiff?: (file: FileTabTarget) => ReactNode;
  /**
   * A file to open in an editor tab, using the same request/consume pattern as
   * `openFileDiff`. The same file may be open as both a diff and an editor tab.
   */
  openFileEditor?: OpenFileEditor | null;
  /** Called once an `openFileEditor` request has been handled. */
  onFileEditorOpened?: () => void;
  /** Supplies an editor tab's body. When omitted, editor tabs are not used. */
  renderFileEditor?: (file: FileTabTarget) => ReactNode;
  /**
   * Files with unsaved edits, keyed by `fileKey`. The buffer lives
   * with the surface's owner (it has to outlive the tab, which unmounts when
   * another is selected), so this is the only way the strip can mark a tab dirty
   * and the only way closing one knows to ask first.
   */
  dirtyEditorKeys?: ReadonlySet<string>;
  /** Called when an editor tab is closed, once the user has confirmed losing any
   *  unsaved edits, so the owner can drop what it is holding for the file. */
  onCloseEditor?: (file: FileTabTarget) => void;
  /**
   * A workspace repo's setup log to open in a tab, using the same
   * request/consume pattern as `openFileDiff`. Setting this opens a new tab or
   * re-focuses the existing one for that repo; cleared via `onSetupLogOpened`.
   */
  openSetupLog?: OpenSetupLog | null;
  /** Called once an `openSetupLog` request has been handled. */
  onSetupLogOpened?: () => void;
  /** Supplies a setup-log tab's body. When omitted, setup-log tabs are not used. */
  renderSetupLog?: (req: Pick<OpenSetupLog, "workspaceRepoId">) => ReactNode;
  /** Set to open or re-focus the teammates tab; the same request/consume shape. */
  openTeammates?: boolean;
  /** Called once an `openTeammates` request has been handled. */
  onTeammatesOpened?: () => void;
  /** Supplies the teammates tab's body. When omitted, there is no such tab. */
  renderTeammates?: () => ReactNode;
  /**
   * A PTY session to bring into view — how opening an attention item lands on
   * the exact tab that raised it. Same request/consume shape as `openFileDiff`;
   * a session belonging to another surface is ignored.
   */
  focusSessionKey?: string | null;
  /** Called once a `focusSessionKey` request has been handled (or found nothing). */
  onFocusSessionHandled?: () => void;
} & PinnedTabProps) {
  const [state, setState] = useState<SurfaceState>(() => loadState(storageKey, initialTab));
  // Handles to the mounted terminals, by pane id, or by tab id for a pinned tab,
  // so a tab/pane switch can move focus into the right shell.
  const handlesRef = useRef<Map<string, TerminalPanelHandle | null>>(new Map());
  const rootRef = useRef<HTMLDivElement | null>(null);
  // Pinned tabs seen on the previous render, to detect newly-appeared ones.
  const prevPinnedIdsRef = useRef<string[]>([]);

  // Persist on every change. State changes are coarse (tab/split/focus) so this
  // is plenty cheap to do unconditionally.
  useEffect(() => {
    localStorage.setItem(storageKeyFor(storageKey), JSON.stringify(state));
  }, [storageKey, state]);

  const pinnedIdsSig = pinnedTabs.map((p) => pinnedTabId(p.key)).join(",");
  const pinnedIds = useMemo(() => (pinnedIdsSig ? pinnedIdsSig.split(",") : []), [pinnedIdsSig]);
  const view = useMemo(() => viewOf(state, pinnedIds), [state, pinnedIds]);
  const frontId = view.sides[view.focusedSide]?.activeId ?? "";
  // The regular tab in front; undefined while a pinned tab is.
  const activeTab = useMemo(() => state.tabs.find((t) => t.id === frontId), [state.tabs, frontId]);
  const focusedPane =
    activeTab?.kind === "terminal"
      ? (state.focused[activeTab.id] ?? firstLeafId(activeTab.root))
      : "";

  const attentionSessions = useAttentionSessionKeys();

  // Tab ids with a pending attention item behind one of their panes, so the
  // strip can point at the tab that wants the user even from another tab.
  const flaggedTabIds = useMemo(() => {
    const flagged = new Set<string>();
    if (attentionSessions.size === 0) return flagged;
    for (const tab of state.tabs) {
      if (tab.kind !== "terminal") continue;
      const wants = allLeafIds(tab.root).some((pane) =>
        attentionSessions.has(sessionId(storageKey, tab.id, pane)),
      );
      if (wants) flagged.add(tab.id);
    }
    for (const pinned of pinnedTabs) {
      if (attentionSessions.has(pinned.sessionId)) flagged.add(pinnedTabId(pinned.key));
    }
    return flagged;
  }, [attentionSessions, state.tabs, pinnedTabs, storageKey]);

  // Editor tabs whose file has unsaved edits, so the strip can mark them and
  // closing one can ask first.
  const dirtyTabIds = useMemo(() => {
    const dirty = new Set<string>();
    if (!dirtyEditorKeys?.size) return dirty;
    for (const tab of state.tabs) {
      if (
        tab.kind === "editor" &&
        dirtyEditorKeys.has(fileKey(tab.repoId, tab.path, tab.worktree))
      ) {
        dirty.add(tab.id);
      }
    }
    return dirty;
  }, [dirtyEditorKeys, state.tabs]);

  // The sessions actually on screen — only the showing tabs', since the others
  // are unmounted. Publishing them is what lets attention items raised by a tab
  // the user is already watching clear themselves.
  const visibleSessions = useMemo(
    () =>
      view.sides.flatMap(({ activeId }) => {
        const tab = state.tabs.find((t) => t.id === activeId);
        if (tab?.kind === "terminal") {
          return allLeafIds(tab.root).map((pane) => sessionId(storageKey, tab.id, pane));
        }
        const pinned = pinnedTabs.find((p) => pinnedTabId(p.key) === activeId);
        return pinned ? [pinned.sessionId] : [];
      }),
    [view, state.tabs, pinnedTabs, storageKey],
  );
  const visibleSessionsSig = visibleSessions.join(",");

  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on visibleSessionsSig; visibleSessions identity changes each render
  useEffect(() => {
    setViewedSessions(storageKey, visibleSessions);
  }, [storageKey, visibleSessionsSig]);

  // Withdrawal is its own effect so a tab switch republishes once instead of
  // clearing and re-adding this surface's entry.
  useEffect(() => () => setViewedSessions(storageKey, []), [storageKey]);

  // What a tab that just came to the front should hand the keyboard to: a
  // terminal's focused pane, else the surface, so its shortcuts keep working.
  const frontHandleRef = useRef("");
  frontHandleRef.current = focusedPane || frontId;
  const focusFront = useCallback((handleId?: string) => {
    requestAnimationFrame(() => {
      const handle = handlesRef.current.get(handleId ?? frontHandleRef.current);
      if (handle) handle.focus();
      else rootRef.current?.focus();
    });
  }, []);

  // Reconcile pinned tabs: focus one that just appeared (e.g. a Claude session
  // that started), and fall back to a normal tab when the active pinned tab goes
  // away. Keyed on the set of keys, not the array identity.
  useEffect(() => {
    const appeared = pinnedIds.find((id) => !prevPinnedIdsRef.current.includes(id));
    prevPinnedIdsRef.current = pinnedIds;
    setState((prev) => {
      if (appeared) return selectTabState(prev, appeared);
      if (isPinnedTabId(prev.activeTabId) && !pinnedIds.includes(prev.activeTabId)) {
        const { sides, focusedSide } = viewOf(prev, pinnedIds);
        return { ...prev, activeTabId: sides[focusedSide]?.activeId ?? "" };
      }
      return prev;
    });
    // In a split, the new tab's terminal mounts before it is selected, so it
    // doesn't take the keyboard itself. Its id is passed because the selection
    // may not have rendered by the time focus moves.
    if (appeared) focusFront(appeared);
  }, [pinnedIds, focusFront]);

  const setFocusedPane = useCallback((tabId: string, paneId: PaneId) => {
    setState((prev) => {
      if (prev.focused[tabId] === paneId) return prev;
      return { ...prev, focused: { ...prev.focused, [tabId]: paneId } };
    });
  }, []);

  const focusPane = useCallback(
    (paneId: PaneId) => {
      // Defer to next frame so a freshly-mounted xterm has a textarea to focus.
      requestAnimationFrame(() => handlesRef.current.get(paneId)?.focus());
    },
    // handlesRef is stable
    [],
  );

  // Closing a tab, or moving one to the other strip, can take the focused element
  // with it, and the shortcuts only work while something in here has the keyboard.
  const lastFocusedRef = useRef<Element | null>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs whenever the view changes, since that is what removes elements
  useEffect(() => {
    const last = lastFocusedRef.current;
    if (last && !last.isConnected && document.activeElement === document.body) focusFront();
  }, [view, focusFront]);

  const openTab = useCallback(
    (side?: Side) => {
      setState((current) => {
        const { sides } = viewOf(current, pinnedIds);
        const prev =
          side === undefined ? current : selectTabState(current, sides[side]?.activeId ?? "");
        const tabId = uid("t");
        const paneId = uid("p");
        const terminalCount = prev.tabs.filter((t) => t.kind === "terminal").length;
        const tab: TerminalTab = {
          id: tabId,
          title: `Terminal ${terminalCount + 1}`,
          kind: "terminal",
          root: leaf(paneId),
        };
        return {
          ...addTab(prev, tab),
          focused: { ...prev.focused, [tabId]: paneId },
        };
      });
    },
    [pinnedIds],
  );

  // Open a diff tab for a changed file, or re-focus the tab already showing it.
  const openDiff = useCallback((file: OpenFileDiff) => {
    setState((prev) => {
      const existing = prev.tabs.find(
        (t) =>
          t.kind === "diff" &&
          t.repoId === file.repoId &&
          t.path === file.path &&
          t.worktree === file.worktree,
      );
      if (existing) {
        return selectTabState(prev, existing.id);
      }
      const tabId = uid("t");
      const tab: DiffTab = {
        id: tabId,
        title: fileTitle(file),
        kind: "diff",
        repoId: file.repoId,
        path: file.path,
        ...(file.worktree ? { worktree: file.worktree } : {}),
      };
      return addTab(prev, tab);
    });
  }, []);

  // Consume an open-diff request from the surface owner, then signal completion
  // so a repeat click on the same (or another) file fires the effect again.
  useEffect(() => {
    if (!openFileDiff) return;
    openDiff(openFileDiff);
    onFileDiffOpened?.();
  }, [openFileDiff, openDiff, onFileDiffOpened]);

  // Open an editor tab for a file, or re-focus the tab already editing it.
  const openEditor = useCallback((file: OpenFileEditor) => {
    setState((prev) => stateAfterOpenEditor(prev, file, fileTitle(file)));
  }, []);

  // Consume an open-editor request, mirroring the open-diff flow above.
  useEffect(() => {
    if (!openFileEditor) return;
    openEditor(openFileEditor);
    onFileEditorOpened?.();
  }, [openFileEditor, openEditor, onFileEditorOpened]);

  // Open a setup-log tab for a workspace repo, or re-focus the tab already
  // showing it (a repo has a single setup log, so dedupe on its id).
  const openSetup = useCallback((req: OpenSetupLog) => {
    setState((prev) => {
      const existing = prev.tabs.find(
        (t) => t.kind === "setup" && t.workspaceRepoId === req.workspaceRepoId,
      );
      if (existing) {
        return selectTabState(prev, existing.id);
      }
      const tabId = uid("t");
      const tab: SetupLogTab = {
        id: tabId,
        title: req.title,
        kind: "setup",
        workspaceRepoId: req.workspaceRepoId,
      };
      return addTab(prev, tab);
    });
  }, []);

  // Consume an open-setup-log request, mirroring the open-diff flow above.
  useEffect(() => {
    if (!openSetupLog) return;
    openSetup(openSetupLog);
    onSetupLogOpened?.();
  }, [openSetupLog, openSetup, onSetupLogOpened]);

  useEffect(() => {
    if (!openTeammates) return;
    setState(stateAfterOpenTeammates);
    onTeammatesOpened?.();
  }, [openTeammates, onTeammatesOpened]);

  const selectTab = useCallback(
    (tabId: string) => {
      setState((prev) => selectTabState(prev, tabId));
      const pane = state.focused[tabId];
      if (pane) focusPane(pane);
    },
    [state.focused, focusPane],
  );

  const selectPinned = useCallback(
    (key: string) => {
      const id = pinnedTabId(key);
      setState((prev) => selectTabState(prev, id));
      // Already showing on the other side, it has no mount to take focus on.
      focusFront(id);
    },
    [focusFront],
  );

  // Bring a requested session into view, then consume the request — including
  // when nothing matches, so a session whose tab has since been closed (or that
  // belongs to a surface this one doesn't own) can't strand the caller's state.
  // Keyed on the request alone, like the pinned-tab effect above: the callbacks
  // and `pinnedTabs` change identity every render and would re-fire it.
  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on focusSessionKey; the rest change identity each render
  useEffect(() => {
    if (!focusSessionKey) return;
    const pinned = pinnedTabs.find((p) => p.sessionId === focusSessionKey);
    if (pinned) {
      selectPinned(pinned.key);
      onFocusSessionHandled?.();
      return;
    }
    const ref = parseSessionId(focusSessionKey);
    const tab = ref?.surfaceKey === storageKey ? state.tabs.find((t) => t.id === ref.tabId) : null;
    if (tab && ref) {
      selectTab(tab.id);
      if (tab.kind === "terminal" && hasPane(tab.root, ref.paneId)) {
        setFocusedPane(tab.id, ref.paneId);
        focusPane(ref.paneId);
      }
    }
    onFocusSessionHandled?.();
  }, [focusSessionKey]);

  const dropTabOnTab = useCallback(
    (dragId: string, targetId: string, position: "before" | "after") => {
      setState((prev) => dropOnTab(prev, dragId, targetId, position, pinnedIds));
      const changesSide = !view.sides.some(
        ({ ids }) => ids.includes(dragId) && ids.includes(targetId),
      );
      if (changesSide) focusFront();
    },
    [pinnedIds, view, focusFront],
  );

  const dropTabOnSide = useCallback(
    (dragId: string, side: Side, direction?: SplitDirection) => {
      setState((prev) => moveToSide(prev, dragId, side, pinnedIds, direction));
      focusFront();
    },
    [pinnedIds, focusFront],
  );

  const focusSide = useCallback(
    (side: Side) => {
      setState((prev) => {
        const id = viewOf(prev, pinnedIds).sides[side]?.activeId;
        return id ? selectTabState(prev, id) : prev;
      });
    },
    [pinnedIds],
  );

  // Closing a pinned tab ends its underlying session; the caller stops listing it
  // on its next poll, which removes the header.
  // Closing a pinned tab ends its underlying session and tells the owner, which
  // is what actually removes the header — this surface doesn't decide whether a
  // pinned tab exists.
  const closePinned = useCallback(
    async (pinned: PinnedTab) => {
      await killPty(pinned.sessionId).catch(() => undefined);
      const id = pinnedTabId(pinned.key);
      setState((prev) => {
        if (viewOf(prev, pinnedIds).split) return closeInSplit(prev, id, pinnedIds);
        return prev.activeTabId === id ? { ...prev, activeTabId: prev.tabs[0]?.id ?? "" } : prev;
      });
      onClosePinned?.(pinned);
    },
    [onClosePinned, pinnedIds],
  );

  const closeTab = useCallback(
    async (tabId: string) => {
      const tab = state.tabs.find((t) => t.id === tabId);
      if (!tab) return;
      // An editor tab's buffer belongs to the surface's owner and closing the tab
      // is what drops it, so this is the last chance to keep the edits.
      if (tab.kind === "editor") {
        if (
          dirtyTabIds.has(tabId) &&
          !window.confirm(`“${tab.title}” has unsaved changes. Close it and lose them?`)
        )
          return;
        onCloseEditor?.({ repoId: tab.repoId, path: tab.path, worktree: tab.worktree });
      }
      // Only terminal tabs own PTYs; the rest close with no busy check or kill.
      const leafIds = tab.kind === "terminal" ? allLeafIds(tab.root) : [];
      // Heuristic: any pane busy → confirm. The user opted into "confirm if a
      // process is running"; idle shells close silently.
      const busyChecks = await Promise.all(
        leafIds.map((p) => isPtyBusy(sessionId(storageKey, tabId, p)).catch(() => false)),
      );
      const busy = busyChecks.some(Boolean);
      if (busy) {
        const ok = window.confirm(
          `“${tab.title}” has a running process. Close it and kill the process?`,
        );
        if (!ok) return;
      }
      await Promise.all(
        leafIds.map((p) => killPty(sessionId(storageKey, tabId, p)).catch(() => undefined)),
      );
      setState((prev) => stateAfterCloseTab(prev, tabId, initialTab, pinnedIds));
    },
    [state.tabs, storageKey, initialTab, pinnedIds, dirtyTabIds, onCloseEditor],
  );

  const splitFocused = useCallback(
    (direction: SplitDirection) => {
      if (activeTab?.kind !== "terminal") return;
      const target = focusedPane;
      const newId = uid("p");
      setState((prev) => {
        const tabs = prev.tabs.map((t) =>
          t.id === activeTab.id && t.kind === "terminal"
            ? { ...t, root: splitPane(t.root, target, direction, newId) }
            : t,
        );
        return { ...prev, tabs, focused: { ...prev.focused, [activeTab.id]: newId } };
      });
      focusPane(newId);
    },
    [activeTab, focusedPane, focusPane],
  );

  const resizePane = useCallback((tabId: string, path: PanePath, ratio: number) => {
    setState((prev) => ({
      ...prev,
      tabs: prev.tabs.map((t) =>
        t.id === tabId && t.kind === "terminal"
          ? { ...t, root: setRatioAtPath(t.root, path, ratio) }
          : t,
      ),
    }));
  }, []);

  const closePane = useCallback(
    async (tabId: string, paneId: PaneId) => {
      const tab = state.tabs.find((t) => t.id === tabId);
      if (tab?.kind !== "terminal") return;
      const sid = sessionId(storageKey, tab.id, paneId);
      const busy = await isPtyBusy(sid).catch(() => false);
      if (busy) {
        const ok = window.confirm(
          "This pane has a running process. Close it and kill the process?",
        );
        if (!ok) return;
      }
      await killPty(sid).catch(() => undefined);
      // Compute the next focused pane against the current tree before we update it.
      const next = nextFocusAfterRemove(tab.root, paneId);
      if (next === null) {
        // Last pane in the tab: collapse the tab too.
        await closeTab(tab.id);
        return;
      }
      setState((prev) => ({
        ...prev,
        tabs: prev.tabs.map((t) => {
          if (t.id !== tab.id || t.kind !== "terminal") return t;
          const root = removePane(t.root, paneId);
          // null is impossible here because we just confirmed `next` exists.
          return root ? { ...t, root } : t;
        }),
        focused: { ...prev.focused, [tab.id]: next },
      }));
      focusPane(next);
    },
    [state.tabs, storageKey, closeTab, focusPane],
  );

  // Keyboard shortcuts — fire only when the focus is inside this surface so a
  // background terminal tab doesn't react to keystrokes meant for another view.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const root = rootRef.current;
      if (!root?.contains(document.activeElement)) return;
      const action = resolveTerminalTabShortcut(e, currentChordStyle());
      if (!action) return;
      e.preventDefault();
      e.stopPropagation();
      if (action === "new-tab") openTab();
      else if (action === "close-tab") {
        if (activeTab) void closeTab(activeTab.id);
      } else if (action === "other-side") {
        setState((prev) => moveActiveToOtherSide(prev, pinnedIds));
      } else splitFocused(action === "split-below" ? "horizontal" : "vertical");
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [activeTab, openTab, closeTab, splitFocused, pinnedIds]);

  // Defensive: a saved focus may point at a leaf that no longer exists (e.g.
  // a stale localStorage from a previous schema). Snap it back to a real leaf.
  useEffect(() => {
    if (activeTab?.kind !== "terminal") return;
    const fp = state.focused[activeTab.id];
    if (!fp || !hasPane(activeTab.root, fp)) {
      setFocusedPane(activeTab.id, firstLeafId(activeTab.root));
    }
  }, [activeTab, state.focused, setFocusedPane]);

  const [drag, setDrag] = useState<TabDrag | null>(null);
  const gridRef = useRef<HTMLDivElement | null>(null);
  const grid = gridFor(view);

  const direction = view.split?.direction;
  const resizeSides = useCallback(
    (e: React.PointerEvent) => {
      const box = gridRef.current?.getBoundingClientRect();
      if (!box) return;
      let ratio = (e.clientX - box.left) / box.width;
      if (direction === "horizontal") {
        // The ratio divides only what the two strips leave, and they are equally tall.
        const strip = gridRef.current?.querySelector<HTMLElement>("[data-tab-strip]");
        const height = strip?.offsetHeight ?? 0;
        ratio = (e.clientY - box.top - height) / (box.height - 2 * height);
      }
      setState((prev) => setSplitRatio(prev, ratio));
    },
    [direction],
  );

  const renderBody = (id: string, focused: boolean): ReactNode => {
    const pinned = pinnedTabs.find((p) => pinnedTabId(p.key) === id);
    if (pinned) {
      return (
        <TerminalPanel
          sessionId={pinned.sessionId}
          cwd={pinned.cwd}
          initialCommand={pinned.initialCommand}
          embedded
          takesFocus={focused}
          panelRef={(h) => {
            if (h) handlesRef.current.set(id, h);
            else handlesRef.current.delete(id);
          }}
        />
      );
    }
    const tab = state.tabs.find((t) => t.id === id);
    if (!tab) return null;
    if (tab.kind === "diff" || tab.kind === "editor") {
      const render = tab.kind === "diff" ? renderFileDiff : renderFileEditor;
      return render?.({ repoId: tab.repoId, path: tab.path, worktree: tab.worktree }) ?? null;
    }
    if (tab.kind === "setup") {
      return renderSetupLog?.({ workspaceRepoId: tab.workspaceRepoId }) ?? null;
    }
    if (tab.kind === "teammates") return renderTeammates?.() ?? null;
    const saved = state.focused[id];
    return (
      <PaneTreeView
        pane={tab.root}
        path={[]}
        tabId={id}
        storageKey={storageKey}
        cwd={cwd}
        focusedPane={saved && hasPane(tab.root, saved) ? saved : firstLeafId(tab.root)}
        takesFocus={focused}
        onPaneFocus={(p) => setFocusedPane(id, p)}
        onPaneClose={(p) => void closePane(id, p)}
        onPaneResize={(path, ratio) => resizePane(id, path, ratio)}
        handles={handlesRef.current}
      />
    );
  };

  // In a fixed order, so a move never reorders the DOM: that would reset the
  // scroll position of whatever moved.
  const bodies = view.sides
    .map(({ activeId }, side) => ({ id: activeId, side: side as Side }))
    .filter(({ id }) => id !== "")
    .sort((a, b) => (a.id < b.id ? -1 : 1));

  // Rendered even when nothing is active: a surface whose only tab was a pinned
  // one the user just closed still needs its strip, or there is no "+" to open a
  // terminal with.
  return (
    // Focusable, so a click on a file tab or its strip leaves the keyboard here
    // for the shortcuts above.
    <div
      ref={rootRef}
      tabIndex={-1}
      onFocusCapture={(e) => {
        lastFocusedRef.current = e.target;
      }}
      className="h-full min-h-0 w-full min-w-0 bg-zinc-950 outline-none"
    >
      <div ref={gridRef} className="grid h-full min-h-0 w-full min-w-0" style={grid.container}>
        {view.sides.map((sideView, i) => {
          const side = i as Side;
          return (
            <TabStrip
              key={`strip-${side}`}
              style={grid.strip[side]}
              sideView={sideView}
              focused={view.split !== null && view.focusedSide === side}
              tabs={state.tabs}
              pinnedTabs={pinnedTabs}
              flaggedTabIds={flaggedTabIds}
              dirtyTabIds={dirtyTabIds}
              onSelect={selectTab}
              onSelectPinned={selectPinned}
              onClose={(id) => void closeTab(id)}
              onClosePinned={(p) => void closePinned(p)}
              onNew={() => openTab(side)}
              onDropOnTab={dropTabOnTab}
              drag={drag}
              setDrag={setDrag}
            />
          );
        })}
        {bodies.map(({ id, side }) => (
          <div
            key={`body-${id}`}
            data-tab-body={id}
            className="min-h-0 min-w-0"
            style={grid.body[side]}
            onPointerDownCapture={() => focusSide(side)}
            onFocusCapture={() => focusSide(side)}
          >
            {renderBody(id, view.focusedSide === side)}
          </div>
        ))}
        {view.split && (
          <SplitDivider
            orientation={view.split.direction === "vertical" ? "horizontal" : "vertical"}
            onDrag={resizeSides}
            style={grid.divider}
          />
        )}
        {drag &&
          view.sides.map((sideView, i) => (
            <SideDropZone
              key={`drop-${i as Side}`}
              style={grid.body[i as Side]}
              side={i as Side}
              ids={sideView.ids}
              split={view.split !== null}
              dragId={drag.dragId}
              onDrop={dropTabOnSide}
              onEnd={() => setDrag(null)}
            />
          ))}
      </div>
    </div>
  );
}

/**
 * The grid cells for one side or two. Strips size themselves, so stacked sides
 * share out what the strips leave.
 */
function gridFor({ split }: SurfaceView): {
  container: React.CSSProperties;
  strip: Record<Side, React.CSSProperties>;
  body: Record<Side, React.CSSProperties>;
  divider: React.CSSProperties;
} {
  const cell = (row: string, column: string) => ({ gridRow: row, gridColumn: column });
  const first = (split?.ratio ?? 0.5) * 100;
  const sizes = [`minmax(0, ${first}fr)`, `minmax(0, ${100 - first}fr)`];
  if (split?.direction === "horizontal") {
    return {
      container: {
        gridTemplateColumns: "minmax(0, 1fr)",
        gridTemplateRows: `auto ${sizes[0]} 1px auto ${sizes[1]}`,
      },
      strip: { 0: cell("1", "1"), 1: cell("4", "1") },
      body: { 0: cell("2", "1"), 1: cell("5", "1") },
      divider: cell("3", "1"),
    };
  }
  return {
    container: {
      gridTemplateColumns: split ? `${sizes[0]} 1px ${sizes[1]}` : "minmax(0, 1fr)",
      gridTemplateRows: "auto minmax(0, 1fr)",
    },
    strip: { 0: cell("1", "1"), 1: cell("1", "3") },
    body: { 0: cell("2", "1"), 1: cell("2", "3") },
    divider: cell("1 / 3", "2"),
  };
}

/** MIME type carrying a dragged tab's id in dataTransfer, namespaced so it
 * won't be picked up as a drop by unrelated drop targets on the page. */
const TAB_DRAG_MIME = "application/x-yarvis-tab";

/** The tab being dragged, the tab the cursor is over, and whether the drop
 * would land before or after that one. Bundled so the fields always clear together. */
interface TabDrag {
  dragId: string;
  overId: string | null;
  position: "before" | "after";
}

/** Holding Option on a Mac turns a drag into a copy, and a drop is refused
 * unless the target asks for the operation the drag is in. */
const dropEffectOf = (e: React.DragEvent) => (e.altKey ? "copy" : "move");

/**
 * Covers one side's body while a tab is dragged, so the terminal or editor
 * under it doesn't take the drop, and shows where the tab would land. Unsplit,
 * that is the half under the cursor: left or right, or top or bottom with
 * Option held.
 */
function SideDropZone({
  side,
  ids,
  split,
  dragId,
  style,
  onDrop,
  onEnd,
}: {
  side: Side;
  ids: string[];
  split: boolean;
  dragId: string;
  style: React.CSSProperties;
  onDrop: (dragId: string, side: Side, direction: SplitDirection) => void;
  /** The drag is over, dropped or not. */
  onEnd: () => void;
}) {
  const [hint, setHint] = useState<{ side: Side; direction: SplitDirection } | null>(null);
  // Splitting needs another tab to stay behind, and a side already holding the
  // tab has nothing to take.
  const accepts = split ? !ids.includes(dragId) : ids.length > 1;

  const landing = (e: React.DragEvent): { side: Side; direction: SplitDirection } => {
    // The direction is unused: a split keeps the one it has.
    if (split) return { side, direction: "vertical" };
    const box = e.currentTarget.getBoundingClientRect();
    if (e.altKey) {
      return { side: e.clientY < box.top + box.height / 2 ? 0 : 1, direction: "horizontal" };
    }
    return { side: e.clientX < box.left + box.width / 2 ? 0 : 1, direction: "vertical" };
  };

  const place = split || !hint ? "inset-0" : HINT_PLACE[hint.direction][hint.side];

  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: a drop target; Cmd+\ is the keyboard way.
    <div
      data-tab-drop-zone={side}
      className="relative z-40"
      style={style}
      onDragOver={(e) => {
        if (!accepts || !e.dataTransfer.types.includes(TAB_DRAG_MIME)) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = dropEffectOf(e);
        const next = landing(e);
        if (hint?.side !== next.side || hint.direction !== next.direction) setHint(next);
      }}
      onDragLeave={() => setHint(null)}
      onDrop={(e) => {
        onEnd();
        const id = e.dataTransfer.getData(TAB_DRAG_MIME);
        if (!accepts || !id) return;
        e.preventDefault();
        const to = landing(e);
        onDrop(id, to.side, to.direction);
      }}
      // The browser sends no pointer moves during a drag, so one means the drag
      // ended without a dragend, as when the dragged tab was removed.
      onPointerMove={onEnd}
    >
      {hint && (
        <div
          data-split-hint={split ? "side" : `${hint.direction}-${hint.side}`}
          className={`pointer-events-none absolute border-2 border-indigo-500/60 bg-indigo-500/10 ${place}`}
        />
      )}
    </div>
  );
}

const HINT_PLACE: Record<SplitDirection, Record<Side, string>> = {
  vertical: { 0: "inset-y-0 left-0 w-1/2", 1: "inset-y-0 right-0 w-1/2" },
  horizontal: { 0: "inset-x-0 top-0 h-1/2", 1: "inset-x-0 bottom-0 h-1/2" },
};

function TabStrip({
  sideView,
  focused,
  style,
  tabs,
  pinnedTabs,
  flaggedTabIds,
  dirtyTabIds,
  onSelect,
  onSelectPinned,
  onClose,
  onClosePinned,
  onNew,
  onDropOnTab,
  drag,
  setDrag,
}: {
  /** The tabs in this strip and the one showing. */
  sideView: SideView;
  /** True on the side the keyboard acts on, while there are two. */
  focused: boolean;
  style: React.CSSProperties;
  tabs: Tab[];
  pinnedTabs: PinnedTab[];
  /** Tabs with a pending attention item, marked with a dot in the strip. */
  flaggedTabIds: ReadonlySet<string>;
  /** Editor tabs holding unsaved edits, marked with a dot of their own. */
  dirtyTabIds: ReadonlySet<string>;
  onSelect: (id: string) => void;
  onSelectPinned: (key: string) => void;
  onClose: (id: string) => void;
  onClosePinned: (pinned: PinnedTab) => void;
  onNew: () => void;
  onDropOnTab: (dragId: string, targetId: string, position: "before" | "after") => void;
  /** Shared by both strips, so a tab can be dragged from one to the other. */
  drag: TabDrag | null;
  setDrag: React.Dispatch<React.SetStateAction<TabDrag | null>>;
}) {
  const { activeId } = sideView;

  const onTabDragStart = (e: React.DragEvent<HTMLDivElement>, id: string) => {
    e.dataTransfer.setData(TAB_DRAG_MIME, id);
    e.dataTransfer.effectAllowed = "copyMove";
    setDrag({ dragId: id, overId: null, position: "before" });
  };

  const onTabDragOver = (e: React.DragEvent<HTMLDivElement>, id: string) => {
    // Only accept drops carrying our namespaced MIME; ignore drags from other apps.
    if (!e.dataTransfer.types.includes(TAB_DRAG_MIME)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = dropEffectOf(e);
    // Dragging over the source tab itself never renders an indicator; skip the
    // rect math and the state churn dragover would otherwise cause every fire.
    if (drag && drag.dragId === id) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const midpoint = rect.left + rect.width / 2;
    // Drop lands before the target when the cursor is on its left half, after otherwise.
    const position: "before" | "after" = e.clientX < midpoint ? "before" : "after";
    // dragover fires continuously; bail when neither the hovered tab nor the
    // insertion point has changed so we don't re-render on every pointer sample.
    if (drag && drag.overId === id && drag.position === position) return;
    setDrag((prev) => (prev ? { ...prev, overId: id, position } : prev));
  };

  const onTabDrop = (e: React.DragEvent<HTMLDivElement>, id: string) => {
    const from = e.dataTransfer.getData(TAB_DRAG_MIME);
    if (!from) return;
    e.preventDefault();
    // Read position from the drop state, not the previous render's closure — the
    // last dragover before drop set it to the current cursor position.
    const position = drag?.position ?? "before";
    onDropOnTab(from, id, position);
    setDrag(null);
  };

  // The strip's empty end takes a tab from the other side.
  const lastId = sideView.ids[sideView.ids.length - 1];
  const endHandlers = {
    onDragOver: (e: React.DragEvent) => {
      if (!drag || sideView.ids.includes(drag.dragId)) return;
      if (!e.dataTransfer.types.includes(TAB_DRAG_MIME)) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = dropEffectOf(e);
    },
    onDrop: (e: React.DragEvent) => {
      const from = e.dataTransfer.getData(TAB_DRAG_MIME);
      setDrag(null);
      if (!from || !lastId || sideView.ids.includes(from)) return;
      e.preventDefault();
      onDropOnTab(from, lastId, "after");
    },
  };

  const onTabDragEnd = () => setDrag(null);
  // Clearing on strip leave prevents a stale indicator from lingering when the
  // cursor exits without dropping (the drag may still be alive over another view).
  const onStripDragLeave = (e: React.DragEvent<HTMLDivElement>) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
    setDrag((prev) => (prev ? { ...prev, overId: null } : prev));
  };

  const dragState = (id: string) => {
    const isOver = drag?.overId === id && drag.dragId !== id;
    return {
      dragging: drag?.dragId === id,
      showBefore: isOver && drag?.position === "before",
      showAfter: isOver && drag?.position === "after",
    };
  };
  const dragHandlers = (id: string) => ({
    draggable: true,
    onDragStart: (e: React.DragEvent<HTMLDivElement>) => onTabDragStart(e, id),
    onDragOver: (e: React.DragEvent<HTMLDivElement>) => onTabDragOver(e, id),
    onDrop: (e: React.DragEvent<HTMLDivElement>) => onTabDrop(e, id),
    onDragEnd: onTabDragEnd,
  });

  const renderPinned = (p: PinnedTab) => {
    const active = activeId === pinnedTabId(p.key);
    const id = pinnedTabId(p.key);
    const flagged = flaggedTabIds.has(id);
    const { dragging, showBefore, showAfter } = dragState(id);
    return (
      // biome-ignore lint/a11y/noStaticElementInteractions: drag handlers on wrapper; the inner buttons still own click/keyboard activation.
      <div
        key={`pinned:${p.key}`}
        {...dragHandlers(id)}
        className={`group relative flex shrink-0 items-center gap-1 border-b-2 px-2 py-1 text-xs ${
          active
            ? "border-indigo-400 text-zinc-100"
            : flagged
              ? "border-transparent text-amber-300 hover:text-amber-200"
              : "border-transparent text-zinc-400 hover:text-zinc-200"
        } ${dragging ? "opacity-50" : ""}`}
      >
        <DropMarks before={showBefore} after={showAfter} />
        <button
          type="button"
          onClick={() => onSelectPinned(p.key)}
          className="flex max-w-40 items-center gap-1 truncate"
          title={flagged ? `${p.title} — needs you` : p.title}
        >
          <span className={flagged ? "text-amber-400" : "text-emerald-400"}>●</span>
          {p.title}
        </button>
        <button
          type="button"
          onClick={() => onClosePinned(p)}
          aria-label={`End ${p.title}`}
          title="End session"
          className="rounded px-1.5 py-0.5 text-sm leading-none text-zinc-500 opacity-0 hover:bg-zinc-800 hover:text-zinc-200 group-hover:opacity-100"
        >
          ×
        </button>
      </div>
    );
  };

  const renderTab = (t: Tab) => {
    const active = t.id === activeId;
    const flagged = flaggedTabIds.has(t.id);
    const dirty = dirtyTabIds.has(t.id);
    const { dragging, showBefore, showAfter } = dragState(t.id);
    return (
      // biome-ignore lint/a11y/noStaticElementInteractions: drag handlers on wrapper; the inner buttons still own click/keyboard activation.
      <div
        key={t.id}
        {...dragHandlers(t.id)}
        className={`group relative flex shrink-0 items-center gap-1 border-b-2 px-2 py-1 text-xs ${
          active
            ? "border-indigo-400 text-zinc-100"
            : flagged
              ? "border-transparent text-amber-300 hover:text-amber-200"
              : "border-transparent text-zinc-400 hover:text-zinc-200"
        } ${dragging ? "opacity-50" : ""}`}
      >
        <DropMarks before={showBefore} after={showAfter} />
        <button
          type="button"
          onClick={() => onSelect(t.id)}
          className="flex max-w-40 items-center gap-1 truncate"
          title={
            t.kind === "diff" || t.kind === "editor"
              ? t.path
              : flagged
                ? `${t.title} — needs you`
                : t.title
          }
        >
          {flagged && <span className="text-amber-400">●</span>}
          {t.kind === "diff" && (
            <span className="text-sky-400" title="Diff view">
              ±
            </span>
          )}
          {/* One glyph either way, coloured when unsaved: an amber dot
                  here would read as the attention marker above. */}
          {t.kind === "editor" && (
            <span
              className={dirty ? "text-amber-400" : "text-zinc-500"}
              title={dirty ? "Unsaved changes" : undefined}
            >
              ✎
            </span>
          )}
          {t.kind === "setup" && (
            <span className="text-red-400" title="Setup log for a repo whose setup failed">
              ⚠
            </span>
          )}
          {t.title}
        </button>
        <button
          type="button"
          onClick={() => onClose(t.id)}
          aria-label={`Close ${t.title}`}
          title="Close tab (⌘W)"
          className="rounded px-1.5 py-0.5 text-sm leading-none text-zinc-500 opacity-0 hover:bg-zinc-800 hover:text-zinc-200 group-hover:opacity-100"
        >
          ×
        </button>
      </div>
    );
  };

  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: dragleave clears the drop indicator; keyboard interaction is on inner buttons.
    <div
      data-tab-strip
      style={style}
      onDragLeave={onStripDragLeave}
      className={`flex min-w-0 items-center gap-0.5 border-b bg-zinc-950 px-1 ${
        focused ? "border-indigo-500/60" : "border-zinc-800"
      }`}
    >
      <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto">
        {sideView.ids.map((id) => {
          const pinned = pinnedTabs.find((p) => pinnedTabId(p.key) === id);
          if (pinned) return renderPinned(pinned);
          const tab = tabs.find((t) => t.id === id);
          return tab ? renderTab(tab) : null;
        })}
        <div className="min-w-4 flex-1 self-stretch" {...endHandlers} />
      </div>
      <button
        type="button"
        onClick={onNew}
        title="New tab (⌘T)"
        aria-label="New tab"
        className="shrink-0 rounded px-2 py-0.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
      >
        +
      </button>
    </div>
  );
}

function DropMarks({ before, after }: { before: boolean; after: boolean }) {
  return (
    <>
      {before && (
        <span
          aria-hidden
          className="pointer-events-none absolute inset-y-0 -left-0.5 w-0.5 bg-indigo-400"
        />
      )}
      {after && (
        <span
          aria-hidden
          className="pointer-events-none absolute inset-y-0 -right-0.5 w-0.5 bg-indigo-400"
        />
      )}
    </>
  );
}

function PaneTreeView({
  pane,
  path,
  tabId,
  storageKey,
  cwd,
  focusedPane,
  takesFocus,
  onPaneFocus,
  onPaneClose,
  onPaneResize,
  handles,
  inSplit = false,
}: {
  pane: Pane;
  /** This node's location in the tree, so a divider drag names its split. */
  path: PanePath;
  tabId: string;
  storageKey: string;
  cwd?: string;
  focusedPane: PaneId;
  /** False while the surface's other side has the keyboard. */
  takesFocus: boolean;
  onPaneFocus: (p: PaneId) => void;
  onPaneClose: (p: PaneId) => void;
  onPaneResize: (path: PanePath, ratio: number) => void;
  handles: Map<string, TerminalPanelHandle | null>;
  /** True below a split, where an unfocused pane is dimmed. A tab's only pane
   * never is: there is nowhere else the keyboard could be going. */
  inSplit?: boolean;
}) {
  if (pane.kind === "leaf") {
    const active = pane.id === focusedPane;
    const sid = sessionId(storageKey, tabId, pane.id);
    return (
      // biome-ignore lint/a11y/noStaticElementInteractions: focus tracker; xterm's textarea owns keyboard input
      <div
        data-pane-id={pane.id}
        className={`group relative h-full min-h-0 w-full ${
          active ? "ring-1 ring-inset ring-indigo-500/40" : ""
        }`}
        onMouseDown={() => onPaneFocus(pane.id)}
      >
        <TerminalPanel
          sessionId={sid}
          cwd={cwd}
          embedded
          takesFocus={takesFocus}
          onFocusRequested={() => onPaneFocus(pane.id)}
          panelRef={(h) => {
            if (h) handles.set(pane.id, h);
            else handles.delete(pane.id);
          }}
        />
        {inSplit && !active && (
          // A wash rather than opacity on the pane: xterm renders its own
          // background, and fading the whole element lets the surface behind it
          // show through instead of just muting what the shell drew. Above
          // xterm's own layers (its scrollbar sits at z-index 11) and below the
          // close button, which stays undimmed.
          <div aria-hidden className="pointer-events-none absolute inset-0 z-20 bg-zinc-950/40" />
        )}
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onPaneClose(pane.id);
          }}
          title="Close pane"
          aria-label="Close pane"
          className="absolute right-1 top-1 z-30 rounded bg-zinc-900/80 px-1.5 py-0.5 text-sm leading-none text-zinc-400 opacity-0 hover:bg-zinc-800 hover:text-zinc-100 group-hover:opacity-100"
        >
          ×
        </button>
      </div>
    );
  }
  // paneTree "vertical" = vertical divider / panes side-by-side, which is a
  // "horizontal" flow for SplitPane; "horizontal" = stacked panes = "vertical".
  return (
    <SplitPane
      className="h-full w-full"
      orientation={pane.direction === "vertical" ? "horizontal" : "vertical"}
      ratio={pane.ratio ?? 0.5}
      onRatioChange={(ratio) => onPaneResize(path, ratio)}
      first={
        <PaneTreeView
          pane={pane.first}
          path={[...path, "first"]}
          tabId={tabId}
          storageKey={storageKey}
          cwd={cwd}
          focusedPane={focusedPane}
          takesFocus={takesFocus}
          onPaneFocus={onPaneFocus}
          onPaneClose={onPaneClose}
          onPaneResize={onPaneResize}
          handles={handles}
          inSplit
        />
      }
      second={
        <PaneTreeView
          pane={pane.second}
          path={[...path, "second"]}
          tabId={tabId}
          storageKey={storageKey}
          cwd={cwd}
          focusedPane={focusedPane}
          takesFocus={takesFocus}
          onPaneFocus={onPaneFocus}
          onPaneClose={onPaneClose}
          onPaneResize={onPaneResize}
          handles={handles}
          inSplit
        />
      }
    />
  );
}
