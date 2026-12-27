import { useEffect, useRef, useState } from "react";
import { useAttentionItems } from "../../lib/attentionStore";
import { useFind } from "../../lib/find/useFind";
import FindBar from "../find/FindBar";
import ApprovalsLock from "./ApprovalsLock";
import NavRail from "./NavRail";
import { type Tab, tabLabel } from "./nav";
import { waitingByTab } from "./navAttention";
import ShortcutsOverlay from "./ShortcutsOverlay";
import { isCheatSheetShortcut } from "./shortcuts";
import TopBar from "./TopBar";
import { useShortcutHints } from "./useShortcutHints";

/**
 * Full-viewport desktop shell: a slim left icon rail, a thin top bar, a
 * full-bleed content region that owns its own scroll, and the attention bar on
 * the right. Replaces the old centered, max-width card column.
 *
 * The shell also hosts find-on-page (Cmd+F), scoped to the content region so a
 * search runs over the view the user is looking at rather than the nav chrome,
 * and the keyboard cheat sheet (Cmd+/), which every view can be reached from.
 */
export default function AppShell({
  tab,
  onTabChange,
  onOpenOmniChat,
  onOpenClipboard,
  attentionBarOpen,
  onToggleAttentionBar,
  onOpenSetupGuide,
  onStartTour,
  attentionPending,
  attentionBar,
  floating,
  children,
}: {
  tab: Tab;
  onTabChange: (tab: Tab) => void;
  onOpenOmniChat: () => void;
  onOpenClipboard: () => void;
  attentionBarOpen: boolean;
  onToggleAttentionBar: () => void;
  onOpenSetupGuide: () => void;
  onStartTour: () => void;
  attentionPending: boolean;
  /** The sidebar on the right, beside the page. */
  attentionBar: React.ReactNode;
  /** Pop-ups stacked in the page's bottom right corner, clear of the attention bar. */
  floating: React.ReactNode;
  children: React.ReactNode;
}) {
  const contentRef = useRef<HTMLElement>(null);
  const find = useFind(contentRef);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const showHints = useShortcutHints();
  const waiting = waitingByTab(useAttentionItems());

  // Capture phase, like the other window-level shortcuts, so the Terminal's
  // xterm doesn't swallow the combo first.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!isCheatSheetShortcut(e)) return;
      e.preventDefault();
      setShortcutsOpen((open) => !open);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  return (
    <div className="flex h-screen overflow-hidden bg-zinc-950 text-zinc-100">
      <NavRail
        tab={tab}
        onTabChange={onTabChange}
        onOpenOmniChat={onOpenOmniChat}
        onOpenClipboard={onOpenClipboard}
        onOpenShortcuts={() => setShortcutsOpen(true)}
        onOpenSetupGuide={onOpenSetupGuide}
        onStartTour={onStartTour}
        attentionPending={attentionPending}
        waiting={waiting}
        showHints={showHints}
      />
      <div className="flex min-w-0 flex-1 flex-col">
        <TopBar
          title={tabLabel(tab)}
          attentionBarOpen={attentionBarOpen}
          onToggleAttentionBar={onToggleAttentionBar}
        >
          <ApprovalsLock />
        </TopBar>
        <div className="relative flex min-h-0 flex-1">
          <div className="relative min-w-0 flex-1">
            <main ref={contentRef} className="h-full overflow-hidden">
              {children}
            </main>
            <FindBar find={find} />
            <div className="absolute right-4 bottom-4 z-40 flex w-96 max-w-[92%] flex-col gap-2">
              {floating}
            </div>
          </div>
          {attentionBar}
        </div>
      </div>
      <ShortcutsOverlay open={shortcutsOpen} onClose={() => setShortcutsOpen(false)} />
    </div>
  );
}
