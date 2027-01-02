import type { IconName } from "./icons";

/** The views reachable from the nav rail. */
export type Tab =
  | "chat"
  | "omni"
  | "terminal"
  | "workspaces"
  | "tasks"
  | "prs"
  | "review"
  | "reflect"
  | "issues"
  | "memory"
  | "calendar"
  | "alarms"
  | "jobs"
  | "sessions"
  | "heads-down"
  | "factory"
  | "voice"
  | "field"
  | "settings";

export interface NavItem {
  id: Tab;
  label: string;
  icon: IconName;
  /** Pin to the bottom of the rail (settings-style). */
  pinBottom?: boolean;
  /** Leave out of the Cmd+1…9 shortcuts, so the tabs after it keep their numbers. */
  noDigit?: boolean;
}

export const NAV_ITEMS: NavItem[] = [
  { id: "chat", label: "Chat", icon: "chat" },
  { id: "omni", label: "Omni", icon: "omni" },
  { id: "terminal", label: "Terminal", icon: "terminal" },
  { id: "workspaces", label: "Workspaces", icon: "workspaces" },
  { id: "tasks", label: "Tasks", icon: "tasks" },
  { id: "prs", label: "PRs", icon: "prs" },
  // Off the digits, so Issues, Memory and Calendar keep the numbers they had.
  { id: "review", label: "Review", icon: "review", noDigit: true },
  { id: "reflect", label: "Reflect", icon: "reflect", noDigit: true },
  { id: "issues", label: "Issues", icon: "issues" },
  { id: "memory", label: "Memory", icon: "memory" },
  { id: "calendar", label: "Calendar", icon: "calendar" },
  { id: "alarms", label: "Alarms", icon: "alarms" },
  { id: "jobs", label: "Automations", icon: "jobs" },
  { id: "sessions", label: "Sessions", icon: "sessions" },
  { id: "heads-down", label: "Heads down", icon: "headsdown" },
  { id: "factory", label: "Factory", icon: "factory", noDigit: true },
  { id: "voice", label: "Voice", icon: "voice" },
  { id: "field", label: "Agent Field", icon: "field" },
  { id: "settings", label: "Settings", icon: "settings", pinBottom: true },
];

/** Where `App` keeps the open tab, which the crash screen reads to name the page. */
export const ACTIVE_TAB_KEY = "yarvis.activeTab";

export function isTab(value: unknown): value is Tab {
  return NAV_ITEMS.some((item) => item.id === value);
}

/** The tab to open at launch: the last one open, or Chat if it's gone or none was saved. */
export function savedTab(): Tab {
  const saved = localStorage.getItem(ACTIVE_TAB_KEY);
  return isTab(saved) ? saved : "chat";
}

export function tabLabel(tab: Tab): string {
  return NAV_ITEMS.find((i) => i.id === tab)?.label ?? tab;
}
