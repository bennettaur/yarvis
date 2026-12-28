import { lazy, type ReactNode, useState } from "react";
import ErrorNotice from "../ErrorNotice";
import { Button } from "../ui/button";

/** Shown where a page would be when its chunk can't be imported. */
function PageLoadFailed({ error }: { error: unknown }) {
  return (
    <div className="p-6">
      <ErrorNotice
        error={{
          message:
            "This page couldn't be loaded. Yarvis may have been updated since you opened it.",
          detail: error instanceof Error ? error.message : String(error),
        }}
        actions={
          <Button variant="outline" size="xs" onClick={() => window.location.reload()}>
            Reload
          </Button>
        }
      />
    </div>
  );
}

/** A page whose code is fetched when first shown, or ahead of that by `preload`. */
export function lazyPage<P extends object | undefined>(
  load: () => Promise<{ default: (props: P) => ReactNode }>,
) {
  let loaded: ((props: P) => ReactNode) | undefined;
  const fetchPage = () =>
    load().then((module) => {
      loaded = module.default;
      return module;
    });
  // A missing chunk (404, or index.html in its place) rejects the import.
  const Deferred = lazy(() =>
    fetchPage().catch((error: unknown) => ({
      default: (_: P): ReactNode => <PageLoadFailed error={error} />,
    })),
  ) as unknown as (props: P) => ReactNode;

  // biome-ignore lint/correctness/noComponentHookFactories: runs once per page at module load, so no render recreates it
  function Page(props: P) {
    // A preloaded page skips `lazy`, which would still show the fallback once.
    // Picked once per mount, since switching later would remount the page.
    const [Component] = useState(() => loaded ?? Deferred);
    // JSX spreads only objects, and a page with all-optional props admits undefined.
    return <Component {...(props as P & object)} />;
  }
  // A failed preload is silent: opening the page imports again and reports a failure.
  Page.preload = () =>
    fetchPage().then(
      () => {},
      () => {},
    );
  return Page;
}

export const AgentFieldPanel = lazyPage(() => import("../field/AgentFieldPanel"));
export const AlarmsPanel = lazyPage(() => import("../AlarmsPanel"));
export const AutomationsPanel = lazyPage(() => import("../AutomationsPanel"));
export const CalendarView = lazyPage(() => import("../calendar/CalendarView"));
export const Dashboard = lazyPage(() => import("../Dashboard"));
export const FactoryPanel = lazyPage(() => import("../factory/FactoryPanel"));
export const IssuesPanel = lazyPage(() => import("../IssuesPanel"));
export const MemoryPanel = lazyPage(() => import("../MemoryPanel"));
export const OmniView = lazyPage(() => import("../omni/OmniView"));
export const ReflectPanel = lazyPage(() => import("../ReflectPanel"));
export const SessionsPanel = lazyPage(() => import("../SessionsPanel"));
export const SettingsPanel = lazyPage(() => import("../SettingsPanel"));
export const VoicePanel = lazyPage(() => import("../voice/VoicePanel"));

export const PAGES = [
  AgentFieldPanel,
  AlarmsPanel,
  AutomationsPanel,
  CalendarView,
  Dashboard,
  FactoryPanel,
  IssuesPanel,
  MemoryPanel,
  OmniView,
  ReflectPanel,
  SessionsPanel,
  SettingsPanel,
  VoicePanel,
];

/** Fetches every lazy page once the browser is idle. The returned cancel works until it starts. */
export function preloadPagesWhenIdle(pages: { preload: () => Promise<void> }[] = PAGES) {
  // One at a time, so the chunks don't crowd out the page's own requests.
  const run = async () => {
    for (const page of pages) await page.preload();
  };
  // WebKit, the Mac window's engine, has no requestIdleCallback.
  if (typeof window.requestIdleCallback === "function") {
    const id = window.requestIdleCallback(() => void run(), { timeout: 5000 });
    return () => window.cancelIdleCallback(id);
  }
  const id = window.setTimeout(() => void run(), 2000);
  return () => window.clearTimeout(id);
}
