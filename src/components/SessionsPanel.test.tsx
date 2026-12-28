import { afterEach, describe, expect, it, mock } from "bun:test";
import { createElement } from "react";
import { firstPaintOf, mountForInteraction, renderToHtml, typeInto, waitFor } from "../test/render";
import SessionsPanel from "./SessionsPanel";

const PROJECT = { dir: "proj", path: "/work/proj", sessionCount: 2 };
const SESSIONS = [
  { id: "s1", title: "Fix the flaky test", gitBranch: "main", messageCount: 4, updatedAt: null },
  { id: "s2", title: "Write the docs", gitBranch: "docs", messageCount: 2, updatedAt: null },
];
let projects: (typeof PROJECT)[] = [PROJECT];
let sessions: typeof SESSIONS = SESSIONS;
let failure: string | null = null;
/** The project whose sessions fail to load. */
let failingDir: string | null = null;
let plansFailure: string | null = null;
let plans: { name: string; title: string; updatedAt: string }[] = [];
/** Set by a test that wants opening a transcript or a plan to fail. */
let openFailure: string | null = null;
/** Set by a test that wants the first project's sessions to wait. */
let firstLoad: Promise<void> | null = null;

mock.module("../lib/cc", () => ({
  listProjects: async () => {
    if (failure) throw new Error(failure);
    return projects;
  },
  listSessions: async (dir: string) => {
    if (firstLoad && dir === "proj") await firstLoad;
    if (dir === failingDir) throw new Error("sessions unreadable");
    if (dir === "docs") return [SESSIONS[1]];
    return sessions;
  },
  listPlans: async () => {
    if (plansFailure) throw new Error(plansFailure);
    return plans;
  },
  getTranscript: async () => {
    if (openFailure) throw new Error(openFailure);
    return [{ role: "user", text: "hello there" }];
  },
  getPlan: async () => {
    if (openFailure) throw new Error(openFailure);
    return { content: "the plan's text" };
  },
}));

afterEach(() => {
  projects = [PROJECT];
  sessions = SESSIONS;
  failure = null;
  failingDir = null;
  plansFailure = null;
  plans = [];
  openFailure = null;
  firstLoad = null;
});

describe("SessionsPanel", () => {
  it("shows a loading indicator until the sessions arrive", async () => {
    const cold = firstPaintOf(createElement(SessionsPanel));
    expect(cold.text).toContain("Loading sessions…");
    cold.unmount();

    const html = await renderToHtml(createElement(SessionsPanel));
    expect(html).not.toContain("Loading sessions…");
    expect(html).toContain("Fix the flaky test");
  });

  it("filters the project's sessions", async () => {
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      const search = host.querySelector<HTMLInputElement>('[aria-label="Search sessions"]');
      if (!search) throw new Error("no search box");
      typeInto(search, "docs");
      await waitFor(() => !host.textContent?.includes("Fix the flaky test"), "the filter");
      expect(host.textContent).toContain("Write the docs");
      typeInto(search, "nothing like it");
      await waitFor(
        () => host.textContent?.includes("No sessions match your search.") ?? false,
        "the empty state",
      );
    } finally {
      unmount();
    }
  });

  it("says when there are no projects, sessions or plans", async () => {
    sessions = [];
    expect(await renderToHtml(createElement(SessionsPanel))).toContain(
      "No sessions in this project.",
    );

    projects = [];
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      expect(host.textContent).toContain("No Claude Code projects found.");
      [...host.querySelectorAll("button")].find((b) => b.textContent === "Plans")?.click();
      await waitFor(() => host.textContent?.includes("No saved plans.") ?? false, "the plans");
    } finally {
      unmount();
    }
  });

  it("shows a failed read rather than claiming there are no projects", async () => {
    failure = "server not ready";
    const html = await renderToHtml(createElement(SessionsPanel));
    expect(html).toContain("server not ready");
    expect(html).not.toContain("No Claude Code projects found.");
  });

  function pick(host: HTMLElement, dir: string) {
    const picker = host.querySelector("select") as HTMLSelectElement;
    picker.value = dir;
    picker.dispatchEvent(new Event("change", { bubbles: true }));
  }

  it("hides only the failed list's empty state, until the project changes", async () => {
    sessions = [];
    plansFailure = "plans unreadable";
    projects = [PROJECT, { dir: "other", path: "/work/other", sessionCount: 0 }];
    failingDir = "proj";
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      const says = (text: string) => host.textContent?.includes(text) ?? false;
      await waitFor(() => says("sessions unreadable"), "the error");
      expect(says("plans unreadable")).toBe(false);
      expect(says("No sessions in this project.")).toBe(false);

      pick(host, "other");
      await waitFor(() => says("No sessions in this project."), "the empty state");
      expect(says("sessions unreadable")).toBe(false);

      [...host.querySelectorAll("button")].find((b) => b.textContent === "Plans")?.click();
      await waitFor(() => !says("No sessions in this project."), "the plans tab");
      expect(says("plans unreadable")).toBe(true);
      expect(says("No saved plans.")).toBe(false);
    } finally {
      unmount();
    }
  });

  it("drops the last project's sessions when the next one's can't be read", async () => {
    projects = [PROJECT, { dir: "other", path: "/work/other", sessionCount: 0 }];
    failingDir = "other";
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      const says = (text: string) => host.textContent?.includes(text) ?? false;
      await waitFor(() => says("Fix the flaky test"), "the sessions");
      pick(host, "other");
      await waitFor(() => says("sessions unreadable"), "the error");
      expect(says("Fix the flaky test")).toBe(false);
      expect(says("No sessions in this project.")).toBe(false);

      [...host.querySelectorAll("button")].find((b) => b.textContent === "Plans")?.click();
      await waitFor(() => says("No saved plans."), "the plans tab");
      expect(says("sessions unreadable")).toBe(false);
    } finally {
      unmount();
    }
  });

  it("keeps the picked project's sessions when the first load answers late", async () => {
    projects = [PROJECT, { dir: "docs", path: "/work/docs", sessionCount: 1 }];
    let release = () => {};
    firstLoad = new Promise((resolve) => {
      release = resolve;
    });
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      const says = (text: string) => host.textContent?.includes(text) ?? false;
      await waitFor(() => host.querySelector("select") !== null, "the projects");
      pick(host, "docs");
      release();
      await waitFor(() => says("Write the docs"), "the picked project's sessions");
      expect(says("Fix the flaky test")).toBe(false);
    } finally {
      unmount();
    }
  });

  it("clears a failure to open a session or a plan once one opens", async () => {
    plans = [{ name: "p1", title: "Ship it", updatedAt: "2026-01-01" }];
    openFailure = "file is gone";
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      const says = (text: string) => host.textContent?.includes(text) ?? false;
      const press = (label: string) =>
        [...host.querySelectorAll("button")].find((b) => b.textContent?.includes(label))?.click();
      await waitFor(() => says("Fix the flaky test"), "the sessions");
      press("Fix the flaky test");
      await waitFor(() => says("file is gone"), "the transcript's error");
      openFailure = null;
      press("Fix the flaky test");
      await waitFor(() => says("hello there"), "the transcript");
      expect(says("file is gone")).toBe(false);

      openFailure = "plan is gone";
      press("Plans");
      await waitFor(() => says("Ship it"), "the plans");
      press("Ship it");
      await waitFor(() => says("plan is gone"), "the plan's error");
      openFailure = null;
      press("Ship it");
      await waitFor(() => says("the plan's text"), "the plan");
      expect(says("plan is gone")).toBe(false);
    } finally {
      unmount();
    }
  });

  it("shows each tab only its own errors", async () => {
    failure = "projects unreadable";
    plansFailure = "plans unreadable";
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      const says = (text: string) => host.textContent?.includes(text) ?? false;
      await waitFor(() => says("projects unreadable"), "the projects error");
      expect(says("plans unreadable")).toBe(false);

      [...host.querySelectorAll("button")].find((b) => b.textContent === "Plans")?.click();
      await waitFor(() => says("plans unreadable"), "the plans error");
      expect(says("projects unreadable")).toBe(false);
    } finally {
      unmount();
    }
  });
});
