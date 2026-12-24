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

mock.module("../lib/cc", () => ({
  listProjects: async () => {
    if (failure) throw new Error(failure);
    return projects;
  },
  listSessions: async (dir: string) => {
    if (dir === failingDir) throw new Error("sessions unreadable");
    return sessions;
  },
  listPlans: async () => {
    if (plansFailure) throw new Error(plansFailure);
    return [];
  },
  getTranscript: async () => [],
  getPlan: async () => ({ content: "" }),
}));

afterEach(() => {
  projects = [PROJECT];
  sessions = SESSIONS;
  failure = null;
  failingDir = null;
  plansFailure = null;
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

  it("drops the last project's sessions when the next one's fail to load", async () => {
    projects = [PROJECT, { dir: "other", path: "/work/other", sessionCount: 1 }];
    failingDir = "other";
    const { host, unmount } = await mountForInteraction(createElement(SessionsPanel));
    try {
      const says = (text: string) => host.textContent?.includes(text) ?? false;
      const pick = (dir: string) => {
        const picker = host.querySelector("select") as HTMLSelectElement;
        picker.value = dir;
        picker.dispatchEvent(new Event("change", { bubbles: true }));
      };
      await waitFor(() => says("Fix the flaky test"), "the first project's sessions");

      pick("other");
      await waitFor(() => says("sessions unreadable") && !says("Loading sessions…"), "the error");
      expect(says("Fix the flaky test")).toBe(false);
      expect(says("No sessions in this project.")).toBe(false);

      pick("proj");
      await waitFor(() => says("Fix the flaky test"), "the sessions again");
      expect(says("sessions unreadable")).toBe(false);
    } finally {
      unmount();
    }
  });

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

      const picker = host.querySelector("select") as HTMLSelectElement;
      picker.value = "other";
      picker.dispatchEvent(new Event("change", { bubbles: true }));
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
