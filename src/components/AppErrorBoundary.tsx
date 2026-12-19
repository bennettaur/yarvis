import { Component, type ErrorInfo, type ReactNode } from "react";
import { type DisplayError, formatError } from "../lib/errors";
import ErrorNotice from "./ErrorNotice";
import ReportErrorButton from "./ReportErrorButton";
import { ACTIVE_TAB_KEY, NAV_ITEMS, type Tab, tabLabel } from "./shell/nav";
import { Button } from "./ui/button";

/** The error with the component stack added to its detail. */
function withComponentStack(error: DisplayError, componentStack: string): DisplayError {
  const stack = `Component stack:${componentStack}`;
  return { ...error, detail: error.detail ? `${error.detail}\n\n${stack}` : stack };
}

/**
 * The last line of defence: a render error anywhere below would otherwise
 * unmount the whole app and leave a blank window. Shows what broke, with
 * Reload and Report this error, so the failure can be filed rather than lost.
 */
export default class AppErrorBoundary extends Component<
  { children: ReactNode },
  { error: DisplayError | null }
> {
  state: { error: DisplayError | null } = { error: null };

  static getDerivedStateFromError(error: unknown) {
    return { error: formatError(error) };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error("[app] render failed", error, info.componentStack);
    // The component stack says which part of the page broke, which the error's
    // own stack (minified in a packaged build) often can't. It only arrives
    // here, after getDerivedStateFromError has already set the state.
    const { componentStack } = info;
    if (componentStack) {
      this.setState(({ error: shown }) => ({
        error: shown && withComponentStack(shown, componentStack),
      }));
    }
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="flex h-screen items-center justify-center bg-zinc-950 p-6 text-zinc-100">
        <div className="w-full max-w-xl space-y-3">
          <h1 className="text-base font-medium">Something went wrong</h1>
          <ErrorNotice
            error={error}
            actions={
              <>
                <Button variant="outline" size="xs" onClick={() => window.location.reload()}>
                  Reload
                </Button>
                <ReportErrorButton error={error} view={currentView()} />
              </>
            }
          />
        </div>
      </div>
    );
  }
}

/** The page the user was on, from the tab `App` saves as it changes. */
function currentView(): string {
  const tab = localStorage.getItem(ACTIVE_TAB_KEY);
  return NAV_ITEMS.some((item) => item.id === tab) ? tabLabel(tab as Tab) : "unknown";
}
