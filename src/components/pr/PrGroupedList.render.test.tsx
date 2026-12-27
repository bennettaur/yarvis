import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { PrRef, PrStatus, PrSummary } from "../../lib/pr/types";
import { resetPrCache, stubPrCache } from "../../test/prFiles";
import { renderToHtml } from "../../test/render";

// Each row reads CI state through usePrStatus (a sidecar-backed resource).
// Stub it so the list renders without a transport.
let statusData: PrStatus | null = null;
let statusError: string | null = null;
stubPrCache({
  usePrStatus: () => ({
    data: statusData,
    error: statusError,
    loading: false,
    refreshing: false,
    refresh: async () => {},
  }),
});
afterAll(resetPrCache);

const {
  default: PrGroupedList,
  groupByRepo,
  useCollapsedRepos,
  visiblePrOrder,
} = await import("./PrGroupedList");

const COLLAPSED_STORAGE_KEY = "yarvis.prs.collapsedRepos";

function pr(owner: string, number: number, createdAt: string): PrSummary {
  const ref: PrRef = { provider: "github", owner, repo: "widgets", number };
  return {
    ref,
    title: `PR ${owner}#${number}`,
    url: `https://github.com/${owner}/widgets/pull/${number}`,
    author: "them",
    draft: false,
    state: "open",
    createdAt,
    updatedAt: createdAt,
  };
}

const listProps = {
  isStarred: () => false,
  onToggleStar: () => {},
  onReview: () => {},
  onMenu: () => {},
};

function Listed({ prs, selectedKey }: { prs: PrSummary[]; selectedKey: string | null }) {
  const collapsedRepos = useCollapsedRepos();
  return createElement(PrGroupedList, { prs, selectedKey, collapsedRepos, ...listProps });
}

const render = (prs: PrSummary[], selectedKey: string | null = null) =>
  renderToHtml(createElement(Listed, { prs, selectedKey }));

beforeEach(() => {
  localStorage.removeItem(COLLAPSED_STORAGE_KEY);
  statusData = null;
  statusError = null;
});

describe("groupByRepo", () => {
  it("groups by display repo, newest first within and across groups", () => {
    const groups = groupByRepo([
      pr("acme", 1, "2026-07-01T00:00:00Z"),
      pr("other", 2, "2026-07-05T00:00:00Z"),
      pr("acme", 3, "2026-07-03T00:00:00Z"),
    ]);
    expect(groups.map((g) => g.repo)).toEqual(["other/widgets", "acme/widgets"]);
    expect(groups[1]!.prs.map((p) => p.ref)).toMatchObject([{ number: 3 }, { number: 1 }]);
  });
});

describe("visiblePrOrder", () => {
  it("walks the rows as drawn, skipping folded repos", () => {
    const prs = [
      { ...pr("acme", 2, "2026-07-02T00:00:00Z"), baseRef: "one", headRef: "two" },
      { ...pr("acme", 1, "2026-07-01T00:00:00Z"), baseRef: "main", headRef: "one" },
      pr("other", 3, "2026-07-05T00:00:00Z"),
      pr("folded", 4, "2026-07-06T00:00:00Z"),
    ];
    expect(visiblePrOrder(prs, new Set(["folded/widgets"])).map((p) => p.title)).toEqual([
      "PR other#3",
      "PR acme#1",
      "PR acme#2",
    ]);
  });
});

describe("PrGroupedList", () => {
  it("says the CI state is unknown when it couldn't be read", async () => {
    statusError = "rate limited";
    const html = await render([pr("acme", 1, "2026-07-01T00:00:00Z")]);
    expect(html).toContain("CI unknown");
    expect(html).toContain("Couldn't read this PR's checks: rate limited");
  });

  it("keeps the last CI state it read when a later read fails", async () => {
    statusError = "rate limited";
    statusData = {
      headSha: "abc",
      mergeable: true,
      mergeableState: "clean",
      checks: { total: 1, success: 1, failure: 0, pending: 0 },
    };
    const html = await render([pr("acme", 1, "2026-07-01T00:00:00Z")]);
    expect(html).toContain("CI passing");
    expect(html).not.toContain("CI unknown");
  });

  it("marks the row the arrow keys are on", async () => {
    const html = await render(
      [pr("acme", 1, "2026-07-01T00:00:00Z"), pr("acme", 2, "2026-07-02T00:00:00Z")],
      "gh:acme/widgets/1",
    );
    expect(html.match(/aria-current="true"/g)?.length).toBe(1);
  });

  it("renders an empty state when there is nothing to show", async () => {
    expect(await render([])).toContain("None.");
  });

  it("shows each repo header with its PR count, expanded by default", async () => {
    const html = await render([
      pr("acme", 1, "2026-07-01T00:00:00Z"),
      pr("acme", 2, "2026-07-02T00:00:00Z"),
    ]);
    expect(html).toContain("acme/widgets");
    expect(html).toContain("(2)");
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain("PR acme#1");
  });

  it("hides the rows of a repo the user has collapsed", async () => {
    localStorage.setItem(COLLAPSED_STORAGE_KEY, JSON.stringify(["acme/widgets"]));
    const html = await render([
      pr("acme", 1, "2026-07-01T00:00:00Z"),
      pr("other", 2, "2026-07-02T00:00:00Z"),
    ]);
    expect(html).toContain('aria-expanded="false"');
    expect(html).not.toContain("PR acme#1");
    // A different repo's collapse state is independent.
    expect(html).toContain("PR other#2");
  });

  it("draws a stack's layers indented under its bottom PR", async () => {
    const html = await render([
      { ...pr("acme", 2, "2026-07-02T00:00:00Z"), baseRef: "one", headRef: "two" },
      { ...pr("acme", 1, "2026-07-01T00:00:00Z"), baseRef: "main", headRef: "one" },
    ]);
    expect(html).toContain("stack of 2");
    expect(html.indexOf("PR acme#1")).toBeLessThan(html.indexOf("PR acme#2"));
    expect(html).toContain("↳");
  });

  it("shows no stack badge on PRs that are not stacked", async () => {
    const html = await render([
      { ...pr("acme", 1, "2026-07-01T00:00:00Z"), baseRef: "main", headRef: "one" },
    ]);
    expect(html).not.toContain("stack of");
  });

  it("does not nest PRs from different repos that share branch names", async () => {
    const html = await render([
      { ...pr("acme", 2, "2026-07-02T00:00:00Z"), baseRef: "one", headRef: "two" },
      { ...pr("other", 1, "2026-07-01T00:00:00Z"), baseRef: "main", headRef: "one" },
    ]);
    expect(html).not.toContain("stack of");
  });

  it("ignores a corrupt collapse record rather than failing to render", async () => {
    localStorage.setItem(COLLAPSED_STORAGE_KEY, "not json");
    const html = await render([pr("acme", 1, "2026-07-01T00:00:00Z")]);
    expect(html).toContain("PR acme#1");
  });
});
