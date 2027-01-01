import {
  ChevronRightIcon,
  PanelLeftCloseIcon,
  PanelLeftOpenIcon,
  PlusIcon,
  Trash2Icon,
  XIcon,
} from "lucide-react";
import { memo, useCallback, useEffect, useRef, useState } from "react";
import { type ChatSession, deleteSession, listSessions } from "../lib/chat";
import {
  addTab,
  type ChatTab,
  type ChatTabsState,
  closeTab,
  createTabId,
  loadChatTabs,
  loadHistoryOpen,
  openSessionInTabs,
  saveChatTabs,
  saveHistoryOpen,
  setTabSession,
  splitByAge,
} from "../lib/chatTabs";
import { formatError } from "../lib/errors";
import { primeCache, SIDECAR_FRESHNESS, useCachedResource } from "../lib/resourceCache";
import ChatPanel, { type ChatPanelStatus } from "./ChatPanel";
import ErrorNotice from "./ErrorNotice";
import ConfirmDialog from "./review/ConfirmDialog";

const UNTITLED = "Untitled chat";
const SESSIONS_KEY = "chat:sessions";
const NO_SESSIONS: ChatSession[] = [];

function tabLabel(tab: ChatTab, sessions: ChatSession[]): string {
  if (!tab.sessionId) return "New chat";
  return sessions.find((s) => s.id === tab.sessionId)?.title ?? UNTITLED;
}

/**
 * The Chat tab: several chats open side by side as tabs, with a collapsible
 * list of every chat beside them. Each tab is its own `ChatPanel`, and all of
 * them stay mounted, so a reply keeps streaming in a tab the user has left.
 *
 * `requestedSessionId` opens that chat, re-reading it in the tab that already
 * has it, since a scheduled task may have added to it in the background.
 * `requestedArtifactId` opens an artifact beside the active tab's thread.
 */
export default function ChatTabs({
  active,
  requestedSessionId,
  onRequestConsumed,
  requestedArtifactId,
  onArtifactRequestConsumed,
}: {
  active: boolean;
  requestedSessionId: string | null;
  onRequestConsumed: () => void;
  requestedArtifactId: string | null;
  onArtifactRequestConsumed: () => void;
}) {
  const [state, setState] = useState<ChatTabsState>(loadChatTabs);
  // The tabs as last rendered, for callbacks that must not change with them.
  const tabsRef = useRef(state.tabs);
  tabsRef.current = state.tabs;
  // Chats a tab still has to read: every saved tab's on mount, one opened from
  // the history, and one asked to be re-read.
  const [pendingLoads, setPendingLoads] = useState<Set<string>>(
    () => new Set(state.tabs.flatMap((t) => (t.sessionId ? [t.sessionId] : []))),
  );
  const [statuses, setStatuses] = useState<Record<string, ChatPanelStatus>>({});
  // The same `busy` flags, readable inside a state update.
  const busyTabs = useRef(new Set<string>());
  const {
    data: listedSessions,
    error: sessionsError,
    refresh: refreshSessions,
  } = useCachedResource(SESSIONS_KEY, listSessions, SIDECAR_FRESHNESS);
  const sessions = listedSessions ?? NO_SESSIONS;
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const [historyOpen, setHistoryOpen] = useState(loadHistoryOpen);
  const [olderOpen, setOlderOpen] = useState(false);
  const [deleting, setDeleting] = useState<ChatSession | null>(null);
  const deleteButton = useRef<HTMLElement | null>(null);

  useEffect(() => saveChatTabs(state), [state]);
  useEffect(() => saveHistoryOpen(historyOpen), [historyOpen]);

  // Other surfaces add chats while this tab sits hidden. The first load comes
  // from mounting, so only a return to the tab refreshes.
  const wasActive = useRef(active);
  useEffect(() => {
    if (active && !wasActive.current) void refreshSessions();
    wasActive.current = active;
  }, [active, refreshSessions]);

  const openSession = useCallback((sessionId: string, { reload }: { reload: boolean }) => {
    const alreadyOpen = tabsRef.current.some((t) => t.sessionId === sessionId);
    if (reload || !alreadyOpen) setPendingLoads((loads) => new Set(loads).add(sessionId));
    const newTabId = createTabId();
    setState((prev) =>
      openSessionInTabs(prev, sessionId, {
        newTabId,
        activeTabIdle: !busyTabs.current.has(prev.activeId),
      }),
    );
  }, []);

  useEffect(() => {
    if (!requestedSessionId) return;
    openSession(requestedSessionId, { reload: true });
    onRequestConsumed();
  }, [requestedSessionId, openSession, onRequestConsumed]);

  const handleTabSessionChange = useCallback(
    (tabId: string, sessionId: string | null) => {
      // A panel reports null while its saved chat is still loading; that must
      // not wipe the tab's session.
      if (!sessionId) return;
      setState((prev) => setTabSession(prev, tabId, sessionId));
      // A chat this tab just started has no row in the history yet.
      if (!sessionsRef.current.some((s) => s.id === sessionId)) void refreshSessions();
    },
    [refreshSessions],
  );

  const handleTabStatusChange = useCallback(
    (tabId: string, status: ChatPanelStatus) => {
      // A reply that just finished is when an untitled chat gets its title.
      if (busyTabs.current.has(tabId) && !status.busy) {
        const sessionId = tabsRef.current.find((t) => t.id === tabId)?.sessionId;
        const listed = sessionsRef.current.find((s) => s.id === sessionId);
        if (!listed?.title) void refreshSessions();
      }
      if (status.busy) busyTabs.current.add(tabId);
      else busyTabs.current.delete(tabId);
      setStatuses((prev) => ({ ...prev, [tabId]: status }));
    },
    [refreshSessions],
  );

  const consumeLoad = useCallback((sessionId: string) => {
    setPendingLoads((loads) => {
      const next = new Set(loads);
      next.delete(sessionId);
      return next;
    });
  }, []);

  const closeChatTab = (tab: ChatTab) => {
    const newTabId = createTabId();
    setState((prev) => closeTab(prev, tab.id, newTabId));
    if (tab.sessionId) consumeLoad(tab.sessionId);
    busyTabs.current.delete(tab.id);
    setStatuses(({ [tab.id]: _, ...rest }) => rest);
  };

  const deleteChat = async (sessionId: string) => {
    await deleteSession(sessionId);
    primeCache<ChatSession[]>(SESSIONS_KEY, (listed) =>
      (listed ?? sessionsRef.current).filter((s) => s.id !== sessionId),
    );
    for (const tab of tabsRef.current) if (tab.sessionId === sessionId) closeChatTab(tab);
    setDeleting(null);
    // Priming drops a load already running, which may have been fetching a title.
    void refreshSessions();
  };

  const newTab = () => {
    const newTabId = createTabId();
    setState((prev) => addTab(prev, newTabId));
  };

  const openTabSessions = new Set(state.tabs.map((t) => t.sessionId));
  const activeSessionId = state.tabs.find((t) => t.id === state.activeId)?.sessionId ?? null;
  const { recent, older } = splitByAge(sessions);

  const historyRow = (s: ChatSession) => {
    const title = s.title ?? UNTITLED;
    const current = s.id === activeSessionId;
    return (
      <li key={s.id} className="group relative">
        <button
          type="button"
          onClick={() => openSession(s.id, { reload: false })}
          title={title}
          aria-current={current ? "true" : undefined}
          className={`block w-full truncate rounded py-1.5 pr-7 pl-2 text-left text-sm ${
            current
              ? "bg-zinc-800 text-zinc-100"
              : openTabSessions.has(s.id)
                ? "text-zinc-200 hover:bg-zinc-900"
                : "text-zinc-400 hover:bg-zinc-900 hover:text-zinc-200"
          }`}
        >
          {title}
        </button>
        <button
          type="button"
          onClick={(e) => {
            deleteButton.current = e.currentTarget;
            setDeleting(s);
          }}
          aria-label={`Delete ${title}`}
          title="Delete chat"
          className="absolute top-1/2 right-1 -translate-y-1/2 rounded p-1 text-zinc-500 opacity-0 hover:bg-zinc-700 hover:text-zinc-100 focus-visible:opacity-100 group-hover:opacity-100 [@media(hover:none)]:opacity-100"
        >
          <Trash2Icon className="size-3.5" />
        </button>
      </li>
    );
  };

  return (
    <div className="flex h-full min-h-0">
      {historyOpen && (
        <aside
          aria-label="Chat history"
          className="flex w-64 shrink-0 flex-col border-r border-zinc-800 bg-zinc-950"
        >
          <div className="flex items-center justify-between px-3 py-2">
            <span className="text-xs font-medium tracking-wide text-zinc-400 uppercase">Chats</span>
            <button
              type="button"
              onClick={() => setHistoryOpen(false)}
              aria-label="Hide chat history"
              title="Hide chat history"
              className="rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
            >
              <PanelLeftCloseIcon className="size-4" />
            </button>
          </div>
          {sessionsError && (
            <div className="px-2">
              <ErrorNotice error={formatError(sessionsError)} />
            </div>
          )}
          <ul className="min-h-0 flex-1 overflow-y-auto px-1 pb-2">
            {recent.map(historyRow)}
            {older.length > 0 && (
              <li>
                <button
                  type="button"
                  aria-expanded={olderOpen}
                  onClick={() => setOlderOpen((open) => !open)}
                  title="Chats with no activity for two weeks"
                  className="mt-1 flex w-full items-center gap-1 rounded px-2 py-1.5 text-left text-xs font-medium text-zinc-500 hover:bg-zinc-900 hover:text-zinc-300"
                >
                  <ChevronRightIcon
                    className={`size-3 transition-transform ${olderOpen ? "rotate-90" : ""}`}
                  />
                  Older ({older.length})
                </button>
              </li>
            )}
            {olderOpen && older.map(historyRow)}
          </ul>
        </aside>
      )}

      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex shrink-0 items-center gap-0.5 border-b border-zinc-800 bg-zinc-950 px-1">
          {!historyOpen && (
            <button
              type="button"
              onClick={() => setHistoryOpen(true)}
              aria-label="Show chat history"
              title="Show chat history"
              className="shrink-0 rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
            >
              <PanelLeftOpenIcon className="size-4" />
            </button>
          )}
          <div
            role="tablist"
            aria-label="Open chats"
            className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto"
          >
            {state.tabs.map((t) => {
              const isActiveTab = t.id === state.activeId;
              const status = statuses[t.id];
              const label = tabLabel(t, sessions);
              return (
                <div
                  key={t.id}
                  role="presentation"
                  className={`group flex shrink-0 items-center gap-1 border-b-2 px-2 py-1 text-xs ${
                    isActiveTab
                      ? "border-indigo-400 text-zinc-100"
                      : status?.awaitingApproval
                        ? "border-transparent text-amber-300 hover:text-amber-200"
                        : "border-transparent text-zinc-400 hover:text-zinc-200"
                  }`}
                >
                  <button
                    type="button"
                    role="tab"
                    id={`chat-tab-${t.id}`}
                    aria-controls={`chat-tabpanel-${t.id}`}
                    aria-selected={isActiveTab}
                    onClick={() => setState((prev) => ({ ...prev, activeId: t.id }))}
                    title={status?.awaitingApproval ? `${label} — needs your approval` : label}
                    className="flex max-w-48 items-center gap-1 truncate"
                  >
                    {status?.awaitingApproval ? (
                      <span className="text-amber-400">●</span>
                    ) : status?.busy ? (
                      <span className="animate-pulse text-emerald-400">●</span>
                    ) : null}
                    <span className="truncate">{label}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => closeChatTab(t)}
                    aria-label={`Close ${label}`}
                    title="Close tab"
                    className={`rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200 ${
                      isActiveTab ? "" : "opacity-0 group-hover:opacity-100"
                    }`}
                  >
                    <XIcon className="size-3" />
                  </button>
                </div>
              );
            })}
          </div>
          <button
            type="button"
            onClick={newTab}
            aria-label="New chat"
            title="New chat"
            className="shrink-0 rounded p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <PlusIcon className="size-4" />
          </button>
        </div>

        <div className="min-h-0 flex-1">
          {state.tabs.map((t) => {
            const isActiveTab = t.id === state.activeId;
            return (
              <div
                key={t.id}
                role="tabpanel"
                id={`chat-tabpanel-${t.id}`}
                aria-labelledby={`chat-tab-${t.id}`}
                className={isActiveTab ? "h-full" : "hidden"}
              >
                <ChatTabPanel
                  tabId={t.id}
                  title={tabLabel(t, sessions)}
                  onScreen={active && isActiveTab}
                  covered={deleting !== null}
                  pendingSessionId={
                    t.sessionId && pendingLoads.has(t.sessionId) ? t.sessionId : null
                  }
                  onLoadConsumed={consumeLoad}
                  requestedArtifactId={isActiveTab ? requestedArtifactId : null}
                  onArtifactRequestConsumed={onArtifactRequestConsumed}
                  onSessionChange={handleTabSessionChange}
                  onStatusChange={handleTabStatusChange}
                />
              </div>
            );
          })}
        </div>
      </div>

      {deleting && (
        <ConfirmDialog
          title={`Delete “${deleting.title ?? UNTITLED}”?`}
          confirmLabel="Delete"
          busyLabel="Deleting…"
          opener={deleteButton.current}
          onConfirm={() => deleteChat(deleting.id)}
          onClose={() => setDeleting(null)}
        >
          Deletes the chat and its messages for good. Anything Yarvis scheduled to do in this chat
          is cancelled. Tasks, artifacts and memories made in it are kept.
        </ConfirmDialog>
      )}
    </div>
  );
}

/**
 * Binds a `ChatPanel`'s callbacks to its tab, so they stay stable across
 * renders. Memoized, so a status change in one tab doesn't re-render every
 * other tab's thread.
 */
const ChatTabPanel = memo(function ChatTabPanel({
  tabId,
  title,
  onScreen,
  covered,
  pendingSessionId,
  onLoadConsumed,
  requestedArtifactId,
  onArtifactRequestConsumed,
  onSessionChange,
  onStatusChange,
}: {
  tabId: string;
  title: string;
  onScreen: boolean;
  covered: boolean;
  pendingSessionId: string | null;
  onLoadConsumed: (sessionId: string) => void;
  requestedArtifactId: string | null;
  onArtifactRequestConsumed: () => void;
  onSessionChange: (tabId: string, sessionId: string | null) => void;
  onStatusChange: (tabId: string, status: ChatPanelStatus) => void;
}) {
  const handleLoadConsumed = useCallback(() => {
    if (pendingSessionId) onLoadConsumed(pendingSessionId);
  }, [onLoadConsumed, pendingSessionId]);
  const sessionChanged = useCallback(
    (sessionId: string | null) => onSessionChange(tabId, sessionId),
    [onSessionChange, tabId],
  );
  const statusChanged = useCallback(
    (status: ChatPanelStatus) => onStatusChange(tabId, status),
    [onStatusChange, tabId],
  );
  return (
    <ChatPanel
      title={title}
      active={onScreen}
      covered={covered}
      focusOnShow
      showSessionControls={false}
      requestedSessionId={pendingSessionId}
      onRequestConsumed={handleLoadConsumed}
      requestedArtifactId={requestedArtifactId}
      onArtifactRequestConsumed={onArtifactRequestConsumed}
      onSessionChange={sessionChanged}
      onStatusChange={statusChanged}
    />
  );
});
