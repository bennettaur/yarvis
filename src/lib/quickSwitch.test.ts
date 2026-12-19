import { describe, expect, it } from "bun:test";
import {
  MAX_SWITCH_ROWS,
  matchScore,
  rankSwitchItems,
  reviewItems,
  type SwitchItem,
  tabItems,
  workspaceItems,
} from "./quickSwitch";
import type { ReviewWorkspaceSummary } from "./reviewWorkspaces/api";
import type { WorkspaceSummary } from "./workspaces";

function workspace(id: string, name: string, extra: Partial<WorkspaceSummary> = {}) {
  return {
    id,
    name,
    slug: name.toLowerCase().replace(/\s+/g, "-"),
    status: "active",
    rootPath: `/ws/${id}`,
    summary: null,
    mergedPrUrl: null,
    error: null,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-01T00:00:00Z",
    archivedAt: null,
    repoNames: ["yarvis"],
    prs: [],
    lastActiveAt: null,
    ...extra,
  } as WorkspaceSummary;
}

function review(id: string, name: string, prTitles: string[]): ReviewWorkspaceSummary {
  return {
    id,
    name,
    status: "active",
    error: null,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-01T00:00:00Z",
    lastOpenedAt: null,
    askClaudeRepoConfig: false,
    prs: prTitles.map((title, i) => ({
      id: `${id}-pr${i}`,
      workspaceId: id,
      refKey: `github:acme/api#${i + 10}`,
      ref: { provider: "github", owner: "acme", repo: "api", number: i + 10 },
      title,
      author: "octo",
      headRef: null,
      baseRef: null,
      colorIndex: i,
      position: i,
      status: "ready",
      error: null,
      worktreePath: "",
      worktreeStatus: "ready",
      headSha: null,
      baseSha: null,
      mergeBaseSha: null,
      setupConsent: null,
      setupStatus: null,
      addedAt: "2026-12-01T00:00:00Z",
    })),
  } as ReviewWorkspaceSummary;
}

const WORKSPACES = [
  workspace("w1", "Auth token refresh"),
  workspace("w2", "Calendar sync fix", {
    repoNames: ["yarvis", "infra"],
    prs: [
      {
        repoName: "yarvis",
        prNumber: 812,
        prState: "open",
        isDraft: false,
        mergeable: null,
        checkRollup: "none",
        reviewDecision: null,
      },
    ],
  }),
  workspace("w3", "Old work", { status: "archived" }),
];
const REVIEWS = [review("r1", "Friday reviews", ["Speed up the PR poller", "Fix login redirect"])];

const items = (): SwitchItem[] => [
  ...workspaceItems(WORKSPACES),
  ...reviewItems(REVIEWS),
  ...tabItems(),
];
const titles = (rows: SwitchItem[]) => rows.map((r) => r.title);

describe("workspaceItems", () => {
  it("leaves archived workspaces out and lists repos and PRs as searchable text", () => {
    const rows = workspaceItems(WORKSPACES);
    expect(titles(rows)).toEqual(["Auth token refresh", "Calendar sync fix"]);
    expect(rows[1]?.subtitle).toBe("yarvis · infra · PR yarvis#812");
    expect(rows[1]?.keywords).toContain("yarvis#812");
  });
});

describe("reviewItems", () => {
  it("gives the review workspace and each of its PRs a row", () => {
    const rows = reviewItems(REVIEWS);
    expect(rows.map((r) => r.label)).toEqual(["Review", "PR", "PR"]);
    expect(rows[1]?.target).toEqual({ kind: "review", id: "r1", prId: "r1-pr0" });
    expect(rows[1]?.subtitle).toBe("acme/api#10 · in Friday reviews");
  });
});

describe("matchScore", () => {
  const item = workspaceItems(WORKSPACES)[1] as SwitchItem;

  it("needs every typed word to appear somewhere", () => {
    expect(matchScore(item, ["calendar", "fix"])).not.toBeNull();
    expect(matchScore(item, ["calendar", "auth"])).toBeNull();
  });

  it("ranks a title prefix over a word start over a substring over a keyword", () => {
    expect(matchScore(item, ["cal"])).toBe(4);
    expect(matchScore(item, ["sync"])).toBe(3);
    expect(matchScore(item, ["ync"])).toBe(2);
    expect(matchScore(item, ["infra"])).toBe(1);
  });
});

describe("rankSwitchItems", () => {
  it("finds a review PR by words from its title", () => {
    const rows = rankSwitchItems(items(), "poller", [], null);
    expect(rows[0]?.title).toBe("Speed up the PR poller");
    expect(rows[0]?.target).toEqual({ kind: "review", id: "r1", prId: "r1-pr0" });
  });

  it("finds a workspace by its PR number", () => {
    expect(titles(rankSwitchItems(items(), "812", [], null))).toEqual(["Calendar sync fix"]);
  });

  it("matches views by name", () => {
    const rows = rankSwitchItems(items(), "settings", [], null);
    expect(rows[0]?.target).toEqual({ kind: "tab", tab: "settings" });
  });

  it("puts the previous place first and the one on screen after the other recents", () => {
    const rows = rankSwitchItems(
      items(),
      "",
      [
        { kind: "workspace", id: "w2" },
        { kind: "review", id: "r1" },
        { kind: "workspace", id: "w1" },
      ],
      { kind: "workspace", id: "w2" },
    );
    expect(titles(rows).slice(0, 3)).toEqual([
      "Friday reviews",
      "Auth token refresh",
      "Calendar sync fix",
    ]);
  });

  it("leads with the last place visited when nothing is on screen", () => {
    const rows = rankSwitchItems(items(), "", [{ kind: "workspace", id: "w2" }], null);
    expect(rows[0]?.title).toBe("Calendar sync fix");
  });

  it("keeps review PRs out of the list until something is typed", () => {
    const rows = rankSwitchItems(items(), "", [], null);
    expect(rows.some((r) => r.label === "PR")).toBe(false);
  });

  it("breaks a score tie by recency", () => {
    const rows = rankSwitchItems(
      [...workspaceItems([workspace("a", "Fix one"), workspace("b", "Fix two")])],
      "fix",
      [{ kind: "workspace", id: "b" }],
      null,
    );
    expect(titles(rows)).toEqual(["Fix two", "Fix one"]);
  });

  it("skips a recent place that no longer exists, such as an archived workspace", () => {
    const rows = rankSwitchItems(
      items(),
      "",
      [
        { kind: "workspace", id: "w3" },
        { kind: "workspace", id: "w2" },
      ],
      null,
    );
    expect(rows[0]?.title).toBe("Calendar sync fix");
    expect(titles(rows)).not.toContain("Old work");
  });

  it("treats a query of only spaces as empty", () => {
    expect(rankSwitchItems(items(), "   ", [], null)).toEqual(
      rankSwitchItems(items(), "", [], null),
    );
  });

  it("caps the list", () => {
    const many = workspaceItems(
      Array.from({ length: MAX_SWITCH_ROWS + 10 }, (_, i) => workspace(`m${i}`, `Work ${i}`)),
    );
    expect(rankSwitchItems(many, "work", [], null)).toHaveLength(MAX_SWITCH_ROWS);
  });
});
