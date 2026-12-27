import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { AttentionNavTarget } from "../lib/attention";
import { clearResourceCache } from "../lib/resourceCache";
import type { ReportEntry, VerificationReportDetail } from "../lib/verificationReports";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import ReflectPanel from "./ReflectPanel";

const PR: AttentionNavTarget = { type: "pr", owner: "acme", repo: "web", number: 7 };

const entry = (id: string, openedAt: string | null): ReportEntry => ({
  id,
  periodStart: "2026-03-02T12:00:00Z",
  periodEnd: "2026-03-09T12:00:00Z",
  startDate: "2026-03-02",
  endDate: "2026-03-09",
  openedAt,
});

const detail = (id: string): VerificationReportDetail => ({
  id,
  summary: `Summary of ${id}`,
  prs: [{ label: "acme/web#7", target: PR }],
  checks: [
    {
      section: "bugs",
      label: "Bugs",
      real: 1,
      rejected: 0,
      ignored: 1,
      notOpened: 0,
      unknown: 0,
    },
  ],
  silentChecks: ["Performance"],
  failedChecks: ["Security"],
  items: [
    {
      section: "bugs",
      title: "Retry drops the last item",
      path: "src/a.ts",
      line: 4,
      pr: "acme/web#7",
      outcome: "ignored",
    },
    {
      section: "bugs",
      title: "Token is written to the log",
      path: null,
      line: null,
      pr: "acme/web#7",
      outcome: "real",
    },
  ],
  agreement: [
    { label: "Risk level", answered: 12, agreed: 9, percent: 75, tooHigh: 2, tooLow: 1 },
    { label: "Impact", answered: 3, agreed: 3, percent: null, tooHigh: 0, tooLow: 0 },
    { label: "Claims", answered: 0, agreed: 0, percent: null, tooHigh: 0, tooLow: 0 },
  ],
  reasons: [
    { check: "Bugs", pr: "acme/web#7", title: "Token is written", reason: "It's a test token" },
  ],
  missed: [{ pr: "acme/web#7", path: "src/z.ts", line: 40, comment: "Round this up" }],
  ownPrs: [
    {
      label: "acme/api#9",
      target: { type: "pr", owner: "acme", repo: "api", number: 9 },
    },
  ],
  reviewersFound: [
    {
      pr: "acme/api#9",
      author: "octocat",
      path: "src/q.ts",
      line: 12,
      comment: "This drops the last page",
    },
  ],
  commentsUnread: unread,
  accountsUnread: unread.length > 3 ? ["GitHub"] : [],
  suggestions: {
    state: "done",
    error: null,
    leftOut: { named: 0, repeated: 0, unsupported: 0, overLimit: 0 },
    costUsd: null,
    items: [],
  },
});

let reports: ReportEntry[] = [];
let opened: string[] = [];
let schedules: string[] = [];
let makeFails = false;
let unread: string[] = [];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const mounted: (() => void)[] = [];

beforeEach(() => {
  stubSidecarApi({
    sidecarFetch: async (path: string, init: RequestInit = {}) => {
      const rest = path.replace("/api/verification-reports", "");
      if (rest === "/settings") {
        if (init.method !== "PUT") return json({ schedule: "off" });
        const body = JSON.parse(init.body as string);
        schedules.push(body.schedule);
        return json(body);
      }
      if (rest === "" && init.method === "POST") {
        if (makeFails) return json({ error: "Nothing decided yet" }, 409);
        reports = [entry("made", null), ...reports];
        return json({ id: "made" });
      }
      if (rest === "") return json({ reports });
      if (rest.endsWith("/opened")) {
        const id = rest.split("/")[1] ?? "";
        opened.push(id);
        reports = reports.map((r) =>
          r.id === id ? { ...r, openedAt: "2026-03-09T13:00:00Z" } : r,
        );
        return json({ ok: true });
      }
      if (rest.endsWith("/comments")) {
        unread = [];
        return json({ ok: true });
      }
      return json(detail(rest.slice(1)));
    },
  });
});

afterEach(() => {
  for (const unmount of mounted.splice(0)) unmount();
  clearResourceCache();
  reports = [];
  opened = [];
  schedules = [];
  makeFails = false;
  unread = [];
});

afterAll(resetSidecarApi);

async function mountPage(requestedReportId: string | null = null) {
  const prs: AttentionNavTarget[] = [];
  const page = (requested: string | null) =>
    createElement(ReflectPanel, {
      requestedReportId: requested,
      onRequestConsumed: () => rerender(page(null)),
      onOpen: (target) => prs.push(target),
    });
  let rerender: (next: ReturnType<typeof page>) => void = () => {};
  const mount = await mountForInteraction(page(null), 0);
  rerender = mount.rerender;
  mounted.push(mount.unmount);
  if (requestedReportId) rerender(page(requestedReportId));
  const button = (text: string) =>
    [...mount.host.querySelectorAll("button")].find((b) => b.textContent?.includes(text));
  const shows = (text: string) =>
    waitFor(() => mount.host.textContent?.includes(text) ?? false, text);
  return { host: mount.host, button, shows, prs };
}

const UNREAD = '[aria-label="Not opened yet"]';

describe("ReflectPanel", () => {
  it("shows the newest report and marks only that one opened", async () => {
    reports = [entry("new", null), entry("old", null)];
    const { host, shows } = await mountPage();
    await shows("Summary of new");
    await waitFor(() => host.querySelectorAll(UNREAD).length === 1, "the dot to go");
    expect(opened).toEqual(["new"]);
  });

  it("opens the report a bell item asked for", async () => {
    reports = [entry("new", "2026-03-09T13:00:00Z"), entry("old", null)];
    const { host, shows } = await mountPage("old");
    await shows("Summary of old");
    await waitFor(() => host.querySelectorAll(UNREAD).length === 0, "the dot to go");
    expect(opened).toEqual(["old"]);
  });

  it("lists a check's problems, real ones first, each opening its PR", async () => {
    reports = [entry("new", "2026-03-09T13:00:00Z")];
    const { host, button, shows, prs } = await mountPage();
    await shows("Summary of new");
    expect(host.textContent).not.toContain("Retry drops the last item");
    button("Bugs")?.click();
    await shows("Retry drops the last item");
    const items = [...host.querySelectorAll("td li")].map((li) => li.textContent);
    expect(items[0]).toStartWith("Real: Token is written to the log");
    expect(items[1]).toStartWith("Ignored: Retry drops the last item");
    button("acme/web#7")?.click();
    expect(prs).toEqual([PR]);
  });

  it("gives a percentage only with enough answers, and leaves out empty outcomes", async () => {
    reports = [entry("new", "2026-03-09T13:00:00Z")];
    const { host, shows } = await mountPage();
    await shows("agreed with 9 of 12 (75%), 2 too harsh, 1 too lenient");
    expect(host.textContent).toContain("Impact: agreed with 3 of 3Your comments");
    expect(host.textContent).not.toContain("Claims");
    expect(host.textContent).toContain("Raised nothing: Performance.");
    expect(host.textContent).toContain("Didn't finish on some commit: Security.");
    const folds = [...host.querySelectorAll("details")];
    expect(folds.map((d) => d.open)).toEqual([false, false, false]);
    expect(folds.at(-1)?.querySelector("summary")?.textContent).toBe("Reasons you wrote (1)");
    const heads = [...host.querySelectorAll("th")].map((th) => th.textContent);
    expect(heads).toEqual(["Check", "Real", "Rejected", "Ignored"]);
  });

  it("names a scheduled report by its days, and one made by hand also by its time", async () => {
    const byHand = { ...entry("hand", null), startDate: null, endDate: null };
    reports = [byHand, entry("due", "2026-03-09T13:00:00Z")];
    const { host, shows } = await mountPage();
    await shows("Summary of hand");
    const labels = [...host.querySelectorAll("aside li")].map((li) => li.textContent);
    expect(labels[0]).toMatch(/^Mar 2 to Mar 9, \d+:00/);
    expect(labels[1]).toBe("Mar 2 to Mar 8");
  });

  it("makes a report when asked and shows it", async () => {
    const { button, shows } = await mountPage();
    await shows("Make one now");
    button("Make one now")?.click();
    await shows("Summary of made");
    await waitFor(() => opened.includes("made"), "the report to count as opened");
  });

  it("says why no report could be made", async () => {
    makeFails = true;
    const { host, button, shows } = await mountPage();
    await shows("Make one now");
    button("Make one now")?.click();
    await waitFor(() => !!host.querySelector('[role="alert"]'), "the reason");
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("Nothing decided yet");
  });

  it("folds the user's comments where the report showed nothing", async () => {
    reports = [entry("new", "2026-03-09T13:00:00Z")];
    const { host, shows } = await mountPage();
    await shows("Your comments where the report showed nothing (1)");
    const fold = [...host.querySelectorAll("details")].find((d) =>
      d.textContent?.includes("Round this up"),
    );
    expect(fold?.open).toBe(false);
    expect(fold?.textContent).toContain("acme/web#7src/z.ts:40");
    expect(host.textContent).not.toContain("Couldn't read");
  });

  it("folds what reviewers found on the user's own PRs, with who wrote it", async () => {
    reports = [entry("new", "2026-03-09T13:00:00Z")];
    const { host, shows } = await mountPage();
    await shows("What reviewers found on your PRs where the report showed nothing (1)");
    const fold = [...host.querySelectorAll("details")].find((d) =>
      d.textContent?.includes("This drops the last page"),
    );
    expect(fold?.open).toBe(false);
    expect(fold?.textContent).toContain("octocat on acme/api#9src/q.ts:12");
    const link = [...(fold?.querySelectorAll("button") ?? [])].map((b) => b.textContent);
    expect(link).toEqual(["acme/api#9"]);
  });

  it("names the PRs whose comments it couldn't read, and reads them again", async () => {
    reports = [entry("new", "2026-03-09T13:00:00Z")];
    unread = ["acme/web#8"];
    const { host, button, shows } = await mountPage();
    await shows("Couldn't read all the comments on acme/web#8.");
    expect(host.textContent).not.toContain("Couldn't sign in");
    button("Try again")?.click();
    await waitFor(() => !host.textContent?.includes("Couldn't read"), "the comments to be read");
  });

  it("folds a long list of PRs it couldn't read and says once that sign-in failed", async () => {
    reports = [entry("new", "2026-03-09T13:00:00Z")];
    unread = ["acme/web#1", "acme/web#2", "acme/web#3", "acme/web#4"];
    const { host, shows } = await mountPage();
    await shows("Couldn't read all the comments on 4 PRs");
    expect(host.textContent?.split("Couldn't sign in to GitHub.")).toHaveLength(2);
    const fold = [...host.querySelectorAll("details")].find((d) =>
      d.textContent?.includes("acme/web#4"),
    );
    expect(fold?.open).toBe(false);
  });

  it("saves how often to make one", async () => {
    const { host } = await mountPage();
    host.querySelector<HTMLButtonElement>('[aria-label="Report settings"]')?.click();
    await waitFor(() => host.querySelector("select")?.disabled === false, "the schedule");
    const select = host.querySelector("select") as HTMLSelectElement;
    Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set?.call(
      select,
      "weekly",
    );
    select.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => schedules.length === 1 && select.value === "weekly", "the save");
    expect(schedules).toEqual(["weekly"]);
  });
});
