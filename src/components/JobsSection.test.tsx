import { afterAll, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, renderToHtml, textOf, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

const JOBS = [
  {
    name: "consolidate-events",
    description: "Every four hours, summarize the activity events not yet folded into memory.",
    schedule: { kind: "interval", everyMs: 4 * 60 * 60 * 1000 },
    lastStartedAt: "2026-08-24T12:00:00.000Z",
    lastFinishedAt: "2026-08-24T12:00:04.000Z",
    lastStatus: "ok",
    lastError: null,
    running: false,
    due: false,
  },
  {
    name: "cc-session-digest",
    description: "Overnight, summarize new or extended Claude Code sessions.",
    schedule: { kind: "daily", hour: 2 },
    lastStartedAt: null,
    lastFinishedAt: null,
    lastStatus: null,
    lastError: null,
    running: false,
    due: true,
  },
];

const CONFIG = {
  config: { ccDigestEnabled: false, ccDigestProjectDirs: [], ccDigestAllWorkspaces: false },
  availableProjectDirs: [{ dir: "-Users-me-dev-app", path: "/Users/me/dev/app" }],
};

let stored = CONFIG.config;

stubSidecarApi({
  getHealth: async () => ({
    status: "ok",
    service: "sidecar",
    uptimeMs: 0,
    ready: true,
    phase: "ready" as const,
  }),
  getStatus: async () => ({
    service: "sidecar",
    databaseConfigured: true,
    providers: { anthropic: false, gemini: false, cerebras: false, huggingface: false },
  }),
  getDbHealth: async () => ({ configured: true, reachable: true }),
  streamSSE: async function* streamSSE() {},
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if (init?.method === "PUT") stored = JSON.parse(String(init.body));
    const body = path.includes("/config") ? { ...CONFIG, config: stored } : { jobs: JOBS };
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  },
});

const JobsSection = (await import("./JobsSection")).default;

describe("JobsSection", () => {
  it("renders each job's schedule in plain words", async () => {
    const text = textOf(await renderToHtml(createElement(JobsSection)));
    expect(text).toContain("every 4h");
    expect(text).toContain("daily around 02:00");
  });

  it("distinguishes a job that has run from one that never has", async () => {
    const text = textOf(await renderToHtml(createElement(JobsSection)));
    expect(text).toContain("ok");
    expect(text).toContain("never run");
    expect(text).toContain("due");
  });

  it("says the transcript digest is off and why, before offering projects", async () => {
    const html = await renderToHtml(createElement(JobsSection));
    const text = textOf(html);
    expect(text).toContain("Summarize my Claude Code sessions each night");
    expect(text).toContain("sent to your configured LLM provider");
    // Off, so the project list stays hidden until it is enabled.
    expect(text).not.toContain("/Users/me/dev/app");
    expect(html).toContain("checkbox");
  });

  it("offers all workspaces as a separate choice that says it covers future ones", async () => {
    stored = { ...CONFIG.config, ccDigestEnabled: true };
    const { host, unmount } = await mountForInteraction(createElement(JobsSection));
    try {
      const choice = [...host.querySelectorAll("label")].find((label) =>
        label.textContent?.includes("All Yarvis workspaces, including new ones"),
      );
      const box = choice?.querySelector("input");
      expect(box?.checked).toBe(false);
      expect(choice?.textContent).toContain("every workspace you create from now on");
      expect(host.textContent).toContain("none chosen, so nothing is digested");

      box?.click();
      await waitFor(() => box?.checked === true, "the choice to be saved");
      expect(stored).toEqual({
        ccDigestEnabled: true,
        ccDigestProjectDirs: [],
        ccDigestAllWorkspaces: true,
      });
      expect(host.textContent).not.toContain("nothing is digested");
    } finally {
      unmount();
      stored = CONFIG.config;
    }
  });
});

afterAll(resetSidecarApi);
