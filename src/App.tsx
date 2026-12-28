import type { UnlistenFn } from "@tauri-apps/api/event";
import { Suspense, useCallback, useEffect, useRef, useState } from "react";
import AlarmTakeover from "./components/AlarmTakeover";
import AttentionAutoClear from "./components/attention/AttentionAutoClear";
import AttentionPanel from "./components/attention/AttentionPanel";
import AttentionToasts from "./components/attention/AttentionToasts";
import PermissionRequestModal from "./components/attention/PermissionRequestModal";
import QuestionDialog from "./components/attention/QuestionDialog";
import { type OpenedBy, useAnswerDialogs } from "./components/attention/useAnswerDialogs";
import ChatTabs from "./components/ChatTabs";
import ClipboardPalette from "./components/clipboard/ClipboardPalette";
import FloatingApprovals from "./components/FloatingApprovals";
import FieldPrompts, { isFieldPrompt } from "./components/field/FieldPrompts";
import HeadsDownPanel from "./components/headsDown/HeadsDownPanel";
import HeadsDownQuestionDialog from "./components/headsDown/HeadsDownQuestionDialog";
import MergeAlert from "./components/headsDown/MergeAlert";
import LoadingIndicator from "./components/LoadingIndicator";
import OmniChat from "./components/omnichat/OmniChat";
import SetupGuide from "./components/onboarding/SetupGuide";
import Tour from "./components/onboarding/Tour";
import PrsPanel from "./components/PrsPanel";
import QuickSwitcher from "./components/quickSwitch/QuickSwitcher";
import ReviewPanel from "./components/ReviewPanel";
import AppShell from "./components/shell/AppShell";
import {
  AgentFieldPanel,
  AlarmsPanel,
  AutomationsPanel,
  CalendarView,
  Dashboard,
  FactoryPanel,
  IssuesPanel,
  MemoryPanel,
  OmniView,
  preloadPagesWhenIdle,
  ReflectPanel,
  SessionsPanel,
  SettingsPanel,
  VoicePanel,
} from "./components/shell/lazyPages";
import { ACTIVE_TAB_KEY, type Tab, tabLabel } from "./components/shell/nav";
import { isQuickSwitchShortcut } from "./components/shell/shortcuts";
import {
  attentionSurfaceOf,
  TERMINAL_SURFACE_KEY,
} from "./components/shell/terminalTabs/sessionIds";
import TerminalTabs from "./components/shell/terminalTabs/TerminalTabs";
import { useTabShortcuts } from "./components/shell/useTabShortcuts";
import TasksPanel from "./components/TasksPanel";
import WorkspacesPanel from "./components/WorkspacesPanel";
import { useRingingAlarms } from "./lib/alarmStore";
import type { AppPlace } from "./lib/appPlace";
import type { AttentionItem } from "./lib/attention";
import { getViewedScope, shouldAutoOpen } from "./lib/attentionScope";
import {
  markAttention,
  onAttentionArrived,
  onAttentionNotificationClicked,
} from "./lib/attentionStore";
import { onClipboardSummon } from "./lib/clipboard";
import { core, localFeaturesAvailable } from "./lib/core";
import type { IssueSummary } from "./lib/issues/types";
import {
  type NewWorkspaceRequest,
  type OpenReviewRequest,
  type OpenWorkspaceRequest,
  useNewWorkspaceListener,
  useOpenArtifactListener,
  useOpenPlaceListener,
  useOpenPrListener,
  useOpenReviewListener,
  useOpenWorkspaceListener,
} from "./lib/nav";
import { notify } from "./lib/notify";
import { onOmniChatSummon } from "./lib/omniChat";
import { useOmniChatContext } from "./lib/omniChatContext";
import { OmniChatOverlayProvider } from "./lib/omniChatOverlay";
import { shouldAutoOpenSetupGuide } from "./lib/onboarding";
import type { PrSummary } from "./lib/pr/types";
import type { SettingsTabKey } from "./lib/settingsTabs";
import { AUTO_OPEN_ARMING_MS } from "./lib/useArmed";
import { useAttentionBarOpen } from "./lib/useAttentionBarOpen";
import { useTelegramSecurityAlerts } from "./lib/useTelegramSecurityAlerts";
import { useWip } from "./lib/useWip";
import type { WipItem } from "./lib/wip";

export default function App() {
  const [tab, setTab] = useState<Tab>(() => {
    const saved = localStorage.getItem(ACTIVE_TAB_KEY) as Tab | null;
    return saved ?? "chat";
  });
  // Drives the nav badge; AlarmTakeover owns the full-screen overlay itself.
  const ringingAlarms = useRingingAlarms();

  useEffect(() => {
    localStorage.setItem(ACTIVE_TAB_KEY, tab);
  }, [tab]);
  const [omniChatOpen, setOmniChatOpen] = useState(false);
  const [clipboardOpen, setClipboardOpen] = useState(false);
  const [quickSwitchOpen, setQuickSwitchOpen] = useState(false);
  const closeQuickSwitch = useCallback(() => setQuickSwitchOpen(false), []);
  const [attention, setAttention] = useState<string | null>(null);
  const {
    open: attentionBarOpen,
    setOpen: setAttentionBarOpen,
    collapseIfCoveringPage,
  } = useAttentionBarOpen();
  const dialogs = useAnswerDialogs();
  const { questionItem, headsDownItem, permissionItem } = dialogs;
  const {
    wip,
    unavailable: wipUnavailable,
    error: wipError,
    loading: wipLoading,
    refresh: refreshWip,
  } = useWip(attentionBarOpen);
  // A PR another view (workspaces, omni) has asked us to open. PrsPanel reads
  // this on mount/change, selects the PR, and we clear it. One-shot, not
  // persisted — refreshing the app drops it.
  const [requestedPr, setRequestedPr] = useState<PrSummary | null>(null);
  // A workspace another view (Issues "Start work") has asked us to open, with an
  // optional Claude prompt to launch. WorkspacesPanel consumes and clears it.
  const [requestedWorkspace, setRequestedWorkspace] = useState<OpenWorkspaceRequest | null>(null);
  const [requestedChatSession, setRequestedChatSession] = useState<string | null>(null);
  const clearRequestedChatSession = useCallback(() => setRequestedChatSession(null), []);
  // An artifact a link outside any chat asked to show beside the Chat tab's conversation.
  const [requestedArtifact, setRequestedArtifact] = useState<string | null>(null);
  const clearRequestedArtifact = useCallback(() => setRequestedArtifact(null), []);
  // A request to open the New Workspace form pre-filled (Tasks "Create workspace" /
  // "Start work"). WorkspacesPanel consumes and clears it.
  const [requestedNewWorkspace, setRequestedNewWorkspace] = useState<NewWorkspaceRequest | null>(
    null,
  );
  // A review workspace another view (the classic PR page) asked us to show.
  // ReviewPanel consumes and clears it.
  const [requestedReview, setRequestedReview] = useState<OpenReviewRequest | null>(null);
  // An issue the attention/WIP panel asked us to open. IssuesPanel consumes it.
  const [requestedIssue, setRequestedIssue] = useState<IssueSummary | null>(null);
  // A verification report a bell item asked us to open. ReflectPanel consumes it.
  const [requestedReport, setRequestedReport] = useState<string | null>(null);
  const clearRequestedReport = useCallback(() => setRequestedReport(null), []);
  // A factory run a bell item asked us to open. FactoryPanel consumes it.
  const [requestedFactoryRun, setRequestedFactoryRun] = useState<string | null>(null);
  const clearRequestedFactoryRun = useCallback(() => setRequestedFactoryRun(null), []);
  // A PTY session on the standalone Terminal tab that an attention item asked us
  // to bring into view. The terminal surface consumes and clears it.
  const [requestedTerminalSession, setRequestedTerminalSession] = useState<string | null>(null);
  // A Settings tab asked for by a `yarvis://settings/...` link or the setup
  // guide's Open buttons. SettingsPanel consumes and clears it.
  const [requestedSettingsTab, setRequestedSettingsTab] = useState<SettingsTabKey | null>(null);
  const [setupGuideOpen, setSetupGuideOpen] = useState(false);
  const [tourOpen, setTourOpen] = useState(false);
  const clearRequestedSettingsTab = useCallback(() => setRequestedSettingsTab(null), []);

  useTabShortcuts(tab, setTab);

  useEffect(() => preloadPagesWhenIdle(), []);

  // Capture phase, like the other window-level shortcuts, so the Terminal's
  // xterm doesn't swallow the combo first.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!isQuickSwitchShortcut(e)) return;
      e.preventDefault();
      // Holding the keys would otherwise flicker it open and shut.
      if (e.repeat) return;
      setQuickSwitchOpen((open) => !open);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  const handleOpenPr = useCallback((pr: PrSummary) => {
    setRequestedPr(pr);
    setTab("prs");
    // A link clicked in the Omni Chat overlay would otherwise navigate behind it.
    setOmniChatOpen(false);
  }, []);
  useOpenPrListener(handleOpenPr);

  const handleOpenArtifact = useCallback((id: string) => {
    setRequestedArtifact(id);
    setTab("chat");
  }, []);
  useOpenArtifactListener(handleOpenArtifact);

  const handleOpenWorkspace = useCallback((request: OpenWorkspaceRequest) => {
    setRequestedWorkspace(request);
    setTab("workspaces");
  }, []);
  useOpenWorkspaceListener(handleOpenWorkspace);

  const handleOpenReview = useCallback((request: OpenReviewRequest) => {
    setRequestedReview(request);
    setTab("review");
  }, []);
  useOpenReviewListener(handleOpenReview);
  const clearRequestedReview = useCallback(() => setRequestedReview(null), []);

  const handleNewWorkspace = useCallback((request: NewWorkspaceRequest) => {
    setRequestedNewWorkspace(request);
    setTab("workspaces");
  }, []);
  useNewWorkspaceListener(handleNewWorkspace);

  const startTour = useCallback(() => {
    setOmniChatOpen(false);
    setTourOpen(true);
  }, []);

  // Set while the guide is up because Yarvis opened it, not the user.
  const [setupAutoOpened, setSetupAutoOpened] = useState(false);

  const openSetupGuide = useCallback(() => {
    setOmniChatOpen(false);
    setSetupGuideOpen(true);
  }, []);

  const handleOpenPlace = useCallback((place: AppPlace) => {
    // A link clicked in the Omni Chat overlay would otherwise navigate behind it.
    setOmniChatOpen(false);
    switch (place.kind) {
      case "setup":
        setSetupGuideOpen(true);
        break;
      case "tour":
        setTourOpen(true);
        break;
      case "settings":
        setRequestedSettingsTab(place.tab);
        setTab("settings");
        break;
      case "tab":
        setTab(place.tab);
        break;
    }
  }, []);
  useOpenPlaceListener(handleOpenPlace);

  // On launch, open the setup guide if it has never been closed and the
  // database or a chat provider is missing. BootGate holds the app until the
  // server answers, so a failure here is a real one; it opens nothing, and the
  // Help menu still reaches the guide.
  useEffect(() => {
    shouldAutoOpenSetupGuide()
      .then((open) => {
        if (!open) return;
        setSetupAutoOpened(true);
        setSetupGuideOpen(true);
      })
      .catch((e) => console.error("[onboarding] setup check failed:", e));
  }, []);

  // Surface Telegram unlock/failed/lockout activity as OS notifications, app-wide.
  useTelegramSecurityAlerts();

  // Baseline context: every view contributes at least its tab name, so Omni
  // Chat always knows roughly where the user is even before a view is wired up.
  useOmniChatContext(
    "tab",
    () => ({ source: "tab", summary: `Viewing the ${tabLabel(tab)} tab` }),
    [tab],
  );

  // Read the latest open state from event handlers without re-subscribing.
  const openRef = useRef(omniChatOpen);
  useEffect(() => {
    openRef.current = omniChatOpen;
  }, [omniChatOpen]);

  const openOmniChat = useCallback(() => {
    setAttention(null);
    setOmniChatOpen(true);
  }, []);

  // Routes a nav target to the right tab/overlay, selecting the exact item where
  // the destination supports it. `title` (when known) seeds the detail view's
  // header until it re-fetches. Shared by both panel streams.
  const navigateTo = useCallback(
    (target: WipItem["navTarget"], title?: string) => {
      if (!target) return;
      if (localFeaturesAvailable()) {
        void core("focus_main_window").catch((e) => {
          console.error("[app] focus_main_window failed:", e);
        });
      }
      collapseIfCoveringPage();
      switch (target.type) {
        case "workspace-claude":
        case "workspace":
          setRequestedWorkspace({ id: target.workspaceId });
          setTab("workspaces");
          break;
        case "terminal": {
          // Route by the surface that owns the session, not by the workspace:
          // a Claude run started in the standalone Terminal tab picks up a
          // workspace's hook config and so carries a workspaceId it doesn't
          // live in. Only these two surfaces are reachable — the workspaces
          // view and the Terminal tab — so anything else falls back to the
          // workspace, which at least lands the user nearby.
          const surface = attentionSurfaceOf(target.sessionKey);
          if (surface === "terminal") {
            setRequestedTerminalSession(target.sessionKey);
            setTab("terminal");
          } else if (target.workspaceId) {
            setRequestedWorkspace({ id: target.workspaceId, focusSessionKey: target.sessionKey });
            setTab("workspaces");
          }
          break;
        }
        case "chat":
          if (target.sessionId) {
            setRequestedChatSession(target.sessionId);
            setTab("chat");
          } else {
            openOmniChat();
          }
          break;
        case "pr":
        case "azure-pr":
          // The detail view fetches from `ref`; the rest is a minimal seed.
          setRequestedPr({
            ref:
              target.type === "pr"
                ? {
                    provider: "github",
                    owner: target.owner,
                    repo: target.repo,
                    number: target.number,
                  }
                : {
                    provider: "azure",
                    org: target.org,
                    project: target.project,
                    repo: target.repo,
                    prId: target.prId,
                  },
            title: title ?? "",
            url: "",
            author: "",
            draft: false,
            state: "open",
            createdAt: "",
            updatedAt: "",
          });
          setTab("prs");
          break;
        case "issue":
          // The detail view re-fetches from (provider, sourceKey, externalId).
          setRequestedIssue({
            provider:
              target.provider === "jira" || target.provider === "azure"
                ? target.provider
                : "github",
            sourceKey: target.sourceKey,
            sourceLabel: target.sourceKey,
            externalId: target.externalId,
            displayId: `#${target.externalId}`,
            title: title ?? "",
            url:
              target.provider === "github"
                ? `https://github.com/${target.sourceKey}/issues/${target.externalId}`
                : "",
            state: "open",
            author: "",
            assignees: [],
            labels: [],
            createdAt: "",
            updatedAt: "",
            commentCount: 0,
          });
          setTab("issues");
          break;
        case "task":
          setTab("tasks");
          break;
        case "heads-down":
          setTab("heads-down");
          break;
        case "factory":
          setRequestedFactoryRun(target.runId);
          setTab("factory");
          break;
        case "verification-report":
          setRequestedReport(target.reportId);
          setTab("reflect");
          break;
        case "artifact":
          handleOpenArtifact(target.id);
          break;
        case "review-workspace":
          handleOpenReview({ workspaceId: target.workspaceId, prId: target.prId, tab: target.tab });
          break;
      }
    },
    [openOmniChat, handleOpenReview, handleOpenArtifact, collapseIfCoveringPage],
  );

  const openDialog = dialogs.open;
  const openAttentionItem = useCallback(
    (item: AttentionItem, by: OpenedBy = "click") => {
      // A prompt or question is answered where the user already is. The item
      // stays pending until it is answered, which resolves it on the server.
      if (openDialog(item, by)) return;
      void markAttention(item.id, "read");
      navigateTo(item.navTarget, item.title);
    },
    [navigateTo, openDialog],
  );

  // A prompt or question from the workspace on screen opens straight away,
  // unless an overlay is already open. Opening would replace or close it while
  // the user is in it; the item still waits on the bell.
  const overlayOpen =
    dialogs.anyOpen ||
    omniChatOpen ||
    clipboardOpen ||
    quickSwitchOpen ||
    setupGuideOpen ||
    tourOpen;
  const overlayOpenRef = useRef(false);
  useEffect(() => {
    overlayOpenRef.current = overlayOpen;
  }, [overlayOpen]);
  const autoOpenedId = useRef<string | null>(null);

  // The toasts ask this about the same arrival, before or after the effect
  // below has opened its dialog, so an item already opened still counts.
  const opensItself = useCallback(
    (item: AttentionItem) =>
      autoOpenedId.current === item.id ||
      (!overlayOpenRef.current && shouldAutoOpen(getViewedScope(), item)),
    [],
  );

  useEffect(
    () =>
      onAttentionArrived((item) => {
        if (!opensItself(item)) return;
        // Claimed now: a second item can arrive before the state change commits.
        overlayOpenRef.current = true;
        autoOpenedId.current = item.id;
        openAttentionItem(item, "auto");
      }),
    [openAttentionItem, opensItself],
  );

  // Clicking an item's OS notification opens it as clicking its row in the
  // bell would. One already answered or dismissed only takes the user there.
  // A dialog opens as "auto": the window comes up under a pointer that was
  // aimed at the banner, so it needs the longer guard against a stray click.
  useEffect(
    () =>
      onAttentionNotificationClicked((item, stillPending) => {
        if (stillPending) openAttentionItem(item, "auto");
        else navigateTo(item.navTarget, item.title);
      }),
    [openAttentionItem, navigateTo],
  );

  const closeQuestion = dialogs.closeQuestion;
  const openQuestionSession = useCallback(
    (item: AttentionItem) => {
      closeQuestion();
      navigateTo(item.navTarget, item.title);
    },
    [navigateTo, closeQuestion],
  );

  const openPermissionSession = useCallback(
    (item: AttentionItem) => {
      void markAttention(item.id, "read");
      navigateTo(item.navTarget, item.title);
    },
    [navigateTo],
  );

  const openHeadsDownPage = useCallback(() => navigateTo({ type: "heads-down" }), [navigateTo]);

  // The Agent Field shows prompts on the page, so nothing else pops up for them there.
  const shownOnPage = useCallback(
    (item: AttentionItem) => tab === "field" && isFieldPrompt(item),
    [tab],
  );

  const openWipItem = useCallback(
    (item: WipItem) => navigateTo(item.navTarget, item.title),
    [navigateTo],
  );

  // The agent flagged it needs the user. If they aren't already looking at the
  // overlay, raise a badge + an OS notification.
  const handleAttention = useCallback(
    (reason: string) => {
      if (openRef.current) return;
      setAttention(reason);
      void notify("Yarvis", reason, openOmniChat);
    },
    [openOmniChat],
  );

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    onOmniChatSummon(() => openOmniChat()).then((u) => {
      unlisten = u;
    });
    return () => unlisten?.();
  }, [openOmniChat]);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    onClipboardSummon(() => setClipboardOpen(true)).then((u) => {
      unlisten = u;
    });
    return () => unlisten?.();
  }, []);

  return (
    <OmniChatOverlayProvider value={omniChatOpen}>
      <AppShell
        tab={tab}
        onTabChange={setTab}
        onOpenOmniChat={openOmniChat}
        onOpenClipboard={() => setClipboardOpen(true)}
        attentionBarOpen={attentionBarOpen}
        onToggleAttentionBar={() => setAttentionBarOpen(!attentionBarOpen)}
        onOpenSetupGuide={openSetupGuide}
        onStartTour={startTour}
        attentionPending={attention !== null || ringingAlarms.length > 0}
        attentionBar={
          <AttentionPanel
            open={attentionBarOpen}
            onCollapse={() => setAttentionBarOpen(false)}
            onOpenAttention={openAttentionItem}
            wip={wip}
            wipUnavailable={wipUnavailable}
            wipError={wipError}
            wipLoading={wipLoading}
            onOpenWip={openWipItem}
            onRefreshWip={refreshWip}
            onOpenAlarms={() => {
              setTab("alarms");
              collapseIfCoveringPage();
            }}
          />
        }
        floating={
          <>
            <AttentionToasts
              barOpen={attentionBarOpen}
              covered={overlayOpen}
              opensItself={opensItself}
              shownOnPage={shownOnPage}
              onOpen={openAttentionItem}
            />
            {/* Shown only while something waits on an answer, from whichever tab is open. */}
            {tab !== "field" && (
              <FloatingApprovals
                hideHeadsDown={tab === "heads-down"}
                onOpenHeadsDown={openAttentionItem}
              />
            )}
          </>
        }
      >
        {/* Chat stays mounted while another tab is showing, so a turn keeps
            streaming instead of being cancelled by the unmount. */}
        <div className={tab === "chat" ? "h-full" : "hidden"}>
          <ChatTabs
            active={tab === "chat"}
            requestedSessionId={requestedChatSession}
            onRequestConsumed={clearRequestedChatSession}
            requestedArtifactId={requestedArtifact}
            onArtifactRequestConsumed={clearRequestedArtifact}
          />
        </div>
        <Suspense fallback={<LoadingIndicator className="p-6 text-sm text-zinc-500" />}>
          {/* Omni fills the region and manages its own layout; page-like views
              scroll as a padded document. Chat is rendered above. */}
          {tab === "chat" ? null : tab === "omni" ? (
            <OmniView />
          ) : tab === "terminal" ? (
            <TerminalTabs
              storageKey={TERMINAL_SURFACE_KEY}
              focusSessionKey={requestedTerminalSession}
              onFocusSessionHandled={() => setRequestedTerminalSession(null)}
            />
          ) : tab === "workspaces" ? (
            <WorkspacesPanel
              requested={requestedWorkspace}
              onRequestConsumed={() => setRequestedWorkspace(null)}
              requestedNew={requestedNewWorkspace}
              onNewRequestConsumed={() => setRequestedNewWorkspace(null)}
              onOpenFactoryRun={(runId) => navigateTo({ type: "factory", runId })}
            />
          ) : tab === "prs" ? (
            // PRs owns its scroll so the PR detail view can pin a static header
            // at the top and let only the body scroll under it (rather than
            // sharing the catch-all p-6 wrapper's scroll, which leaves a gap
            // above a `sticky` header).
            <PrsPanel
              requestedPr={requestedPr}
              onRequestConsumed={() => setRequestedPr(null)}
              persistPlace
            />
          ) : tab === "review" ? (
            // Review lays out its own nav, tabs and scroll panes, like Workspaces.
            <ReviewPanel requested={requestedReview} onRequestConsumed={clearRequestedReview} />
          ) : tab === "reflect" ? (
            // Reflect scrolls its list and its report apart.
            <ReflectPanel
              requestedReportId={requestedReport}
              onRequestConsumed={clearRequestedReport}
              onOpen={navigateTo}
            />
          ) : tab === "field" ? (
            // Full bleed: the field draws edge to edge and has no scroll.
            <AgentFieldPanel
              prompts={
                <FieldPrompts
                  openInDialog={questionItem ?? headsDownItem ?? permissionItem}
                  covered={overlayOpen || ringingAlarms.length > 0}
                  onOpenQuestionSession={openQuestionSession}
                  onOpenPermissionSession={openPermissionSession}
                  onOpenHeadsDown={openHeadsDownPage}
                />
              }
            />
          ) : tab === "issues" ? (
            // Issues owns its scroll so the issue detail view can pin a header and
            // scroll only its body, matching the PRs tab.
            <IssuesPanel
              requested={requestedIssue}
              onRequestConsumed={() => setRequestedIssue(null)}
            />
          ) : (
            <div className="h-full overflow-y-auto p-6">
              {tab === "tasks" && <TasksPanel onOpenWip={openWipItem} />}
              {tab === "memory" && <MemoryPanel />}
              {tab === "calendar" && <CalendarView />}
              {tab === "alarms" && <AlarmsPanel />}
              {tab === "jobs" && <AutomationsPanel />}
              {tab === "sessions" && <SessionsPanel />}
              {tab === "heads-down" && <HeadsDownPanel />}
              {tab === "factory" && (
                <FactoryPanel
                  onOpenWorkspace={(workspaceId) => navigateTo({ type: "workspace", workspaceId })}
                  onOpenHeadsDown={() => setTab("heads-down")}
                  requestedRunId={requestedFactoryRun}
                  onRequestConsumed={clearRequestedFactoryRun}
                />
              )}
              {tab === "voice" && <VoicePanel />}
              {tab === "dashboard" && <Dashboard />}
              {tab === "settings" && (
                <SettingsPanel
                  requestedTab={requestedSettingsTab}
                  onRequestConsumed={clearRequestedSettingsTab}
                />
              )}
            </div>
          )}
        </Suspense>
      </AppShell>

      <OmniChat
        open={omniChatOpen}
        onClose={() => setOmniChatOpen(false)}
        onAttention={handleAttention}
      />

      <ClipboardPalette open={clipboardOpen} onClose={() => setClipboardOpen(false)} />

      <QuickSwitcher open={quickSwitchOpen} onClose={closeQuickSwitch} />

      <QuestionDialog
        item={questionItem}
        onClose={dialogs.closeQuestion}
        onDone={dialogs.finishQuestion}
        onOpenSession={openQuestionSession}
        armingMs={dialogs.armingMs}
      />

      <HeadsDownQuestionDialog
        item={headsDownItem}
        onClose={dialogs.closeHeadsDown}
        armingMs={dialogs.armingMs}
        onOpenPage={() => {
          dialogs.closeHeadsDown();
          openHeadsDownPage();
        }}
      />

      <PermissionRequestModal
        sessionKey={permissionItem?.sessionKey ?? null}
        title={permissionItem?.title ?? ""}
        onClose={dialogs.closePermission}
        onDone={dialogs.finishPermission}
        armingMs={dialogs.armingMs}
        onGoToSession={() => {
          if (!permissionItem) return;
          dialogs.closePermission();
          openPermissionSession(permissionItem);
        }}
      />

      <AttentionAutoClear />

      <MergeAlert
        onOpen={(item) => {
          void markAttention(item.id, "read");
          navigateTo(item.navTarget, item.title);
        }}
        onNavigate={navigateTo}
      />

      <AlarmTakeover />

      <SetupGuide
        open={setupGuideOpen}
        onClose={() => {
          setSetupGuideOpen(false);
          setSetupAutoOpened(false);
        }}
        armingMs={setupAutoOpened ? AUTO_OPEN_ARMING_MS : 0}
        onNavigate={handleOpenPlace}
        onStartTour={startTour}
      />

      <Tour open={tourOpen} onClose={() => setTourOpen(false)} onTabChange={setTab} />
    </OmniChatOverlayProvider>
  );
}
