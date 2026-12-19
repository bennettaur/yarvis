import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { CheckItem, PrRef } from "../../lib/pr/types";
import { mountForInteraction, renderToHtml, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import { ChecksList } from "./PrChecks";

const asked: string[] = [];
let reply: { status: number; body: unknown } = { status: 200, body: null };

// The transport is stubbed rather than lib/pr/checkLog, so the query that
// client builds stays under test.
stubSidecarApi({
  sidecarFetch: async (path: string) => {
    asked.push(path);
    return new Response(JSON.stringify(reply.body), { status: reply.status });
  },
});

afterAll(resetSidecarApi);

const check = (over: Partial<CheckItem> = {}): CheckItem => ({
  name: "build",
  status: "COMPLETED",
  conclusion: "SUCCESS",
  url: null,
  ...over,
});

const render = (checks: CheckItem[], unavailable?: boolean) =>
  renderToHtml(createElement(ChecksList, { checks, unavailable }));

describe("ChecksList", () => {
  it("says there are no checks when the provider reported none", async () => {
    expect(await render([])).toContain("No checks reported.");
  });

  // "No checks reported" would read as a PR with no CI, when the token simply
  // wasn't allowed to see it.
  it("says the token can't read checks rather than that there are none", async () => {
    const html = await render([], true);
    expect(html).not.toContain("No checks reported.");
    expect(html).toContain("can't read this pull request's checks");
  });

  it("still lists the checks it could read, with a note that some are missing", async () => {
    const html = await render([check({ name: "ci/legacy" })], true);
    expect(html).toContain("ci/legacy");
    expect(html).toContain("can't read this pull request's checks");
  });
});

const github: PrRef = { provider: "github", owner: "octo", repo: "repo", number: 3 };
const azure: PrRef = { provider: "azure", org: "o", project: "p", repo: "r", prId: 3 };

const viewLog = (host: HTMLElement) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === "View log");

describe("ChecksList logs", () => {
  let unmount = () => {};

  beforeEach(() => {
    asked.length = 0;
  });

  afterEach(() => unmount());

  /** `null` mounts the list with no PR, as a host that can't name one does. */
  async function mount(checks: CheckItem[], prRef: PrRef | null = github) {
    const mounted = await mountForInteraction(
      createElement(ChecksList, { checks, prRef: prRef ?? undefined }),
    );
    unmount = mounted.unmount;
    return mounted.host;
  }

  it("offers a log only for a failed GitHub check run", async () => {
    const failed = check({ name: "test", conclusion: "FAILURE", checkRunId: 7 });
    expect(viewLog(await mount([failed]))).toBeDefined();
    unmount();
    expect(viewLog(await mount([check({ checkRunId: 8 })]))).toBeUndefined();
    unmount();
    // A commit status has no run to read.
    expect(viewLog(await mount([check({ conclusion: "FAILURE" })]))).toBeUndefined();
    unmount();
    expect(viewLog(await mount([failed], azure))).toBeUndefined();
    unmount();
    expect(viewLog(await mount([failed], null))).toBeUndefined();
  });

  it("shows the failing step's output when asked", async () => {
    reply = {
      status: 200,
      body: {
        logs: [
          {
            checkRunId: 7,
            name: "test",
            url: null,
            step: "Run tests",
            log: "test b ... FAILED",
            truncated: true,
            unavailable: null,
          },
        ],
        omitted: 0,
      },
    };
    const host = await mount([check({ name: "test", conclusion: "FAILURE", checkRunId: 7 })]);
    viewLog(host)?.click();
    await waitFor(() => host.querySelector("[data-testid=check-log]") !== null, "the log");
    expect(asked).toEqual([
      "/api/pr/check-log?provider=github&owner=octo&repo=repo&number=3&checkRunId=7",
    ]);
    const log = host.querySelector("[data-testid=check-log]")?.textContent ?? "";
    expect(log).toContain("Run tests");
    expect(log).toContain("last lines only");
    expect(log).toContain("test b ... FAILED");
  });

  it("says why a check has no log", async () => {
    reply = {
      status: 200,
      body: {
        logs: [
          {
            checkRunId: 7,
            name: "codecov",
            url: null,
            step: null,
            log: null,
            truncated: false,
            unavailable: "This check wasn't run by GitHub Actions",
          },
        ],
        omitted: 0,
      },
    };
    const host = await mount([check({ conclusion: "FAILURE", checkRunId: 7 })]);
    viewLog(host)?.click();
    await waitFor(() => (host.textContent ?? "").includes("GitHub Actions"), "the reason");
  });

  it("shows the server's refusal", async () => {
    reply = { status: 400, body: { error: "github token not configured" } };
    const host = await mount([check({ conclusion: "FAILURE", checkRunId: 7 })]);
    viewLog(host)?.click();
    await waitFor(() => host.querySelector("[role=alert]") !== null, "the error");
    expect(host.querySelector("[role=alert]")?.textContent).toContain("github token");
  });
});
