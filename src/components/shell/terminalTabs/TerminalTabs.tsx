import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { setViewedSessions } from "../../../lib/attentionScope";
import { useAttentionSessionKeys } from "../../../lib/attentionStore";
import { currentChordStyle } from "../../../lib/chords";
import { fileKey } from "../../../lib/fileDrafts";
import { isPtyBusy, killPty } from "../../../lib/pty";
import SplitPane from "../../SplitPane";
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
import { orderStripIds, reorderTabs, saveStripOrder } from "./reorderTabs";
import { parseSessionId, sessionId, storageKeyFor } from "./sessionIds";
import {
  type DiffTab,
  type InitialTab,
  isPinnedTabId,
  loadState,
  type PinnedTab,
  pinnedKeyOf,
  pinnedTabId,
  type SetupLogTab,
  type SurfaceState,
  stateAfterCloseTab,
  stateAfterOpenEditor,
  type Tab,
  type TerminalTab,
  uid,
} from "./surfaceState";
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
  onDiscardEditor,
  openSetupLog = null,
  onSetupLogOpened,
  renderSetupLog,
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
  /** Called when an editor tab with unsaved edits is closed and the user
   *  confirmed losing them, so the owner can drop the buffer it is holding. */
  onDiscardEditor?: (file: FileTabTarget) => void;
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
  // Refs to xterm handles so a tab/pane switch can move focus into the right shell.
  const handlesRef = useRef<Map<string, TerminalPanelHandle | null>>(new Map());
  const rootRef = useRef<HTMLDivElement | null>(null);
  // Pinned tab keys seen on the previous render, to detect newly-appeared ones.
  const prevPinnedKeysRef = useRef<string[]>([]);

  // Persist on every change. State changes are coarse (tab/split/focus) so this
  // is plenty cheap to do unconditionally.
  useEffect(() => {
    localStorage.setItem(storageKeyFor(storageKey), JSON.stringify(state));
  }, [storageKey, state]);

  const activePinned = useMemo(
    () => pinnedTabs.find((p) => state.activeTabId === pinnedTabId(p.key)) ?? null,
    [pinnedTabs, state.activeTabId],
  );
  // When a pinned tab is active, no regular tab is selected (undefined); the
  // body renders the pinned session instead of the pane tree.
  const activeTab = useMemo(() => {
    const match = state.tabs.find((t) => t.id === state.activeTabId);
    if (match) return match;
    return activePinned ? undefined : state.tabs[0];
  }, [state.tabs, state.activeTabId, activePinned]);
  const focusedPane =
    activeTab?.kind === "terminal"
      ? (state.focused[activeTab.id] ?? firstLeafId(activeTab.root))
      : "";

  // Where selection lands if the last regular tab is closed. Read as a primitive
  // because `pinnedTabs` is a fresh array every render, so depending on the array
  // itself would rebuild `closeTab` even when the pinned set hasn't changed.
  const firstPinnedKey = pinnedTabs[0]?.key ?? null;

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

  // The sessions actually on screen — only the active tab's, since the others
  // are unmounted. Publishing them is what lets attention items raised by a tab
  // the user is already watching clear themselves.
  const visibleSessions = useMemo(() => {
    if (activePinned) return [activePinned.sessionId];
    if (activeTab?.kind !== "terminal") return [];
    return allLeafIds(activeTab.root).map((pane) => sessionId(storageKey, activeTab.id, pane));
  }, [activePinned, activeTab, storageKey]);

  useEffect(() => {
    setViewedSessions(storageKey, visibleSessions);
  }, [storageKey, visibleSessions]);

  // Withdrawal is its own effect so a tab switch republishes once instead of
  // clearing and re-adding this surface's entry.
  useEffect(() => () => setViewedSessions(storageKey, []), [storageKey]);

  // Reconcile pinned tabs: focus one that just appeared (e.g. a Claude session
  // that started), and fall back to a normal tab when the active pinned tab goes
  // away. Keyed on the set of keys, not the array identity.
  const pinnedKeysSig = pinnedTabs.map((p) => p.key).join(",");
  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on pinnedKeysSig; pinnedTabs identity changes each render
  useEffect(() => {
    const keys = pinnedTabs.map((p) => p.key);
    const appeared = keys.filter((k) => !prevPinnedKeysRef.current.includes(k));
    prevPinnedKeysRef.current = keys;
    setState((prev) => {
      if (isPinnedTabId(prev.activeTabId)) {
        const activeKey = pinnedKeyOf(prev.activeTabId);
        if (!keys.includes(activeKey)) {
          return { ...prev, activeTabId: prev.tabs[0]?.id ?? "" };
        }
      }
      const first = appeared[0];
      if (first) return { ...prev, activeTabId: pinnedTabId(first) };
      return prev;
    });
  }, [pinnedKeysSig]);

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

  const openTab = useCallback(() => {
    setState((prev) => {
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
        ...prev,
        tabs: [...prev.tabs, tab],
        activeTabId: tabId,
        focused: { ...prev.focused, [tabId]: paneId },
      };
    });
  }, []);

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
        return prev.activeTabId === existing.id ? prev : { ...prev, activeTabId: existing.id };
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
      return { ...prev, tabs: [...prev.tabs, tab], activeTabId: tabId };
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
        return prev.activeTabId === existing.id ? prev : { ...prev, activeTabId: existing.id };
      }
      const tabId = uid("t");
      const tab: SetupLogTab = {
        id: tabId,
        title: req.title,
        kind: "setup",
        workspaceRepoId: req.workspaceRepoId,
      };
      return { ...prev, tabs: [...prev.tabs, tab], activeTabId: tabId };
    });
  }, []);

  // Consume an open-setup-log request, mirroring the open-diff flow above.
  useEffect(() => {
    if (!openSetupLog) return;
    openSetup(openSetupLog);
    onSetupLogOpened?.();
  }, [openSetupLog, openSetup, onSetupLogOpened]);

  const selectTab = useCallback(
    (tabId: string) => {
      setState((prev) => (prev.activeTabId === tabId ? prev : { ...prev, activeTabId: tabId }));
      const pane = state.focused[tabId];
      if (pane) focusPane(pane);
    },
    [state.focused, focusPane],
  );

  const selectPinned = useCallback((key: string) => {
    setState((prev) => ({ ...prev, activeTabId: pinnedTabId(key) }));
  }, []);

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

  // Pinned and regular tabs reorder as one strip. `tabs` is kept in strip
  // order too: the fallbacks that pick `tabs[0]` (or `remaining[0]` on close)
  // then land on the leftmost regular tab the user sees.
  const pinnedIdsSig = pinnedTabs.map((p) => pinnedTabId(p.key)).join(",");
  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on pinnedIdsSig; pinnedTabs identity changes each render
  const reorder = useCallback(
    (dragId: string, targetId: string, position: "before" | "after") => {
      const pinnedIds = pinnedIdsSig ? pinnedIdsSig.split(",") : [];
      setState((prev) => {
        const ids = orderStripIds(
          pinnedIds,
          prev.tabs.map((t) => t.id),
          prev.order,
        );
        const next = reorderTabs(
          ids.map((id) => ({ id })),
          dragId,
          targetId,
          position,
        ).map((entry) => entry.id);
        if (next.every((id, i) => id === ids[i])) return prev;
        const byId = new Map(prev.tabs.map((t) => [t.id, t]));
        const tabs = next.flatMap((id) => byId.get(id) ?? []);
        return { ...prev, tabs, order: saveStripOrder(next, prev.order) };
      });
    },
    [pinnedIdsSig],
  );

  // Closing a pinned tab ends its underlying session; the caller stops listing it
  // on its next poll, which removes the header.
  // Closing a pinned tab ends its underlying session and tells the owner, which
  // is what actually removes the header — this surface doesn't decide whether a
  // pinned tab exists.
  const closePinned = useCallback(
    async (pinned: PinnedTab) => {
      await killPty(pinned.sessionId).catch(() => undefined);
      setState((prev) =>
        prev.activeTabId === pinnedTabId(pinned.key)
          ? { ...prev, activeTabId: prev.tabs[0]?.id ?? "" }
          : prev,
      );
      onClosePinned?.(pinned);
    },
    [onClosePinned],
  );

  const closeTab = useCallback(
    async (tabId: string) => {
      const tab = state.tabs.find((t) => t.id === tabId);
      if (!tab) return;
      // An editor tab's buffer belongs to the surface's owner and closing the tab
      // is what drops it, so this is the last chance to keep the edits.
      if (tab.kind === "editor" && dirtyTabIds.has(tabId)) {
        const ok = window.confirm(`“${tab.title}” has unsaved changes. Close it and lose them?`);
        if (!ok) return;
        onDiscardEditor?.({ repoId: tab.repoId, path: tab.path, worktree: tab.worktree });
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
      setState((prev) => stateAfterCloseTab(prev, tabId, initialTab, firstPinnedKey));
    },
    [state.tabs, storageKey, initialTab, firstPinnedKey, dirtyTabIds, onDiscardEditor],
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
    async (paneId: PaneId) => {
      if (activeTab?.kind !== "terminal") return;
      const sid = sessionId(storageKey, activeTab.id, paneId);
      const busy = await isPtyBusy(sid).catch(() => false);
      if (busy) {
        const ok = window.confirm(
          "This pane has a running process. Close it and kill the process?",
        );
        if (!ok) return;
      }
      await killPty(sid).catch(() => undefined);
      // Compute the next focused pane against the current tree before we update it.
      const next = nextFocusAfterRemove(activeTab.root, paneId);
      if (next === null) {
        // Last pane in the tab: collapse the tab too.
        await closeTab(activeTab.id);
        return;
      }
      setState((prev) => ({
        ...prev,
        tabs: prev.tabs.map((t) => {
          if (t.id !== activeTab.id || t.kind !== "terminal") return t;
          const root = removePane(t.root, paneId);
          // null is impossible here because we just confirmed `next` exists.
          return root ? { ...t, root } : t;
        }),
        focused: { ...prev.focused, [activeTab.id]: next },
      }));
      focusPane(next);
    },
    [activeTab, storageKey, closeTab, focusPane],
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
      } else splitFocused(action === "split-below" ? "horizontal" : "vertical");
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [activeTab, openTab, closeTab, splitFocused]);

  // Defensive: a saved focus may point at a leaf that no longer exists (e.g.
  // a stale localStorage from a previous schema). Snap it back to a real leaf.
  useEffect(() => {
    if (activeTab?.kind !== "terminal") return;
    const fp = state.focused[activeTab.id];
    if (!fp || !hasPane(activeTab.root, fp)) {
      setFocusedPane(activeTab.id, firstLeafId(activeTab.root));
    }
  }, [activeTab, state.focused, setFocusedPane]);

  // No early return when nothing is active: a surface whose only tab was a pinned
  // one the user just closed still has to render its strip, or there is no "+" to
  // open a terminal with.
  return (
    <div ref={rootRef} className="flex h-full min-h-0 w-full min-w-0 flex-col bg-zinc-950">
      <TabStrip
        tabs={state.tabs}
        pinnedTabs={pinnedTabs}
        activeId={state.activeTabId}
        order={state.order}
        flaggedTabIds={flaggedTabIds}
        dirtyTabIds={dirtyTabIds}
        onSelect={selectTab}
        onSelectPinned={selectPinned}
        onClose={(id) => void closeTab(id)}
        onClosePinned={(p) => void closePinned(p)}
        onNew={openTab}
        onReorder={reorder}
      />
      <div className="min-h-0 min-w-0 flex-1">
        {activePinned ? (
          <TerminalPanel
            sessionId={activePinned.sessionId}
            cwd={activePinned.cwd}
            initialCommand={activePinned.initialCommand}
            embedded
          />
        ) : activeTab?.kind === "diff" ? (
          (renderFileDiff?.({
            repoId: activeTab.repoId,
            path: activeTab.path,
            worktree: activeTab.worktree,
          }) ?? null)
        ) : activeTab?.kind === "editor" ? (
          (renderFileEditor?.({
            repoId: activeTab.repoId,
            path: activeTab.path,
            worktree: activeTab.worktree,
          }) ?? null)
        ) : activeTab?.kind === "setup" ? (
          (renderSetupLog?.({ workspaceRepoId: activeTab.workspaceRepoId }) ?? null)
        ) : activeTab ? (
          <PaneTreeView
            pane={activeTab.root}
            path={[]}
            tabId={activeTab.id}
            storageKey={storageKey}
            cwd={cwd}
            focusedPane={focusedPane}
            onPaneFocus={(p) => setFocusedPane(activeTab.id, p)}
            onPaneClose={(p) => void closePane(p)}
            onPaneResize={(path, ratio) => resizePane(activeTab.id, path, ratio)}
            handles={handlesRef.current}
          />
        ) : null}
      </div>
    </div>
  );
}

/** MIME type carrying a dragged tab's id in dataTransfer, namespaced so it
 * won't be picked up as a drop by unrelated drop targets on the page. */
const TAB_DRAG_MIME = "application/x-yarvis-tab";

function TabStrip({
  tabs,
  pinnedTabs,
  activeId,
  flaggedTabIds,
  dirtyTabIds,
  onSelect,
  onSelectPinned,
  onClose,
  onClosePinned,
  onNew,
  onReorder,
  order,
}: {
  tabs: Tab[];
  pinnedTabs: PinnedTab[];
  activeId: string;
  /** Saved strip order, see `SurfaceState.order`. */
  order?: string[];
  /** Tabs with a pending attention item, marked with a dot in the strip. */
  flaggedTabIds: ReadonlySet<string>;
  /** Editor tabs holding unsaved edits, marked with a dot of their own. */
  dirtyTabIds: ReadonlySet<string>;
  onSelect: (id: string) => void;
  onSelectPinned: (key: string) => void;
  onClose: (id: string) => void;
  onClosePinned: (pinned: PinnedTab) => void;
  onNew: () => void;
  onReorder: (dragId: string, targetId: string, position: "before" | "after") => void;
}) {
  // The active drag: which tab is being dragged, which tab the cursor is over,
  // and which side of that tab the drop would land on. Bundled so the three
  // fields always clear together on drop / drag end / drag leave.
  const [drag, setDrag] = useState<{
    dragId: string;
    overId: string | null;
    side: "before" | "after";
  } | null>(null);

  const onTabDragStart = (e: React.DragEvent<HTMLDivElement>, id: string) => {
    e.dataTransfer.setData(TAB_DRAG_MIME, id);
    e.dataTransfer.effectAllowed = "move";
    setDrag({ dragId: id, overId: null, side: "before" });
  };

  const onTabDragOver = (e: React.DragEvent<HTMLDivElement>, id: string) => {
    // Only accept drops carrying our namespaced MIME; ignore drags from other apps.
    if (!e.dataTransfer.types.includes(TAB_DRAG_MIME)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    // Dragging over the source tab itself never renders an indicator; skip the
    // rect math and the state churn dragover would otherwise cause every fire.
    if (drag && drag.dragId === id) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const midpoint = rect.left + rect.width / 2;
    // Drop lands before the target when the cursor is on its left half, after otherwise.
    const side: "before" | "after" = e.clientX < midpoint ? "before" : "after";
    // dragover fires continuously; bail when neither the hovered tab nor the
    // insertion side has changed so we don't re-render on every pointer sample.
    if (drag && drag.overId === id && drag.side === side) return;
    setDrag((prev) => (prev ? { ...prev, overId: id, side } : prev));
  };

  const onTabDrop = (e: React.DragEvent<HTMLDivElement>, id: string) => {
    const from = e.dataTransfer.getData(TAB_DRAG_MIME);
    if (!from) return;
    e.preventDefault();
    // Read side from the drop state, not the previous render's closure — the
    // last dragover before drop set it to the current cursor position.
    const side = drag?.side ?? "before";
    onReorder(from, id, side);
    setDrag(null);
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
      showBefore: isOver && drag?.side === "before",
      showAfter: isOver && drag?.side === "after",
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
      onDragLeave={onStripDragLeave}
      className="flex shrink-0 items-center gap-0.5 border-b border-zinc-800 bg-zinc-950 px-1"
    >
      <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto">
        {orderStripIds(
          pinnedTabs.map((p) => pinnedTabId(p.key)),
          tabs.map((t) => t.id),
          order,
        ).map((id) => {
          const pinned = pinnedTabs.find((p) => pinnedTabId(p.key) === id);
          if (pinned) return renderPinned(pinned);
          const tab = tabs.find((t) => t.id === id);
          return tab ? renderTab(tab) : null;
        })}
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
