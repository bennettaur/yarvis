import { describe, expect, it } from "bun:test";
import type { WorkspaceSummaryPr } from "../../lib/workspaces";
import { renderToHtml } from "../../test/render";
import WorkspacePrBadges from "./WorkspacePrBadges";

const PR: WorkspaceSummaryPr = {
  repoName: "web",
  prNumber: 12,
  prState: "open",
  isDraft: false,
  mergeable: "clean",
  checkRollup: "success",
  reviewDecision: "approved",
};

describe("WorkspacePrBadges", () => {
  it("badges every repo's PR, so one failing repo isn't hidden by a passing one", async () => {
    const html = await renderToHtml(
      <WorkspacePrBadges
        prs={[PR, { ...PR, repoName: "api", prNumber: 3, checkRollup: "failure" }]}
      />,
    );

    expect(html).toContain("web #12 ready to merge");
    expect(html).toContain("api #3 checks failing");
  });

  it("separates a PR held behind a merge rule from one ready to merge", async () => {
    const html = await renderToHtml(
      <WorkspacePrBadges
        prs={[PR, { ...PR, repoName: "api", prNumber: 3, mergeable: "blocked" }]}
      />,
    );

    expect(html).toContain("web #12 ready to merge");
    expect(html).toContain("api #3 approved");
    expect(html).toContain("★");
    expect(html).toContain("✓");
  });

  it("counts per state once badges would crowd out the row", async () => {
    const prs = Array.from({ length: 9 }, (_, i) => ({
      ...PR,
      prNumber: i + 1,
      checkRollup: i < 2 ? ("failure" as const) : ("success" as const),
    }));
    const html = await renderToHtml(<WorkspacePrBadges prs={prs} />);

    expect(html).toContain("checks failing: 2");
    expect(html).toContain("ready to merge: 7");
    expect(html).not.toContain("web #1 ");
  });

  it("keeps one badge per PR while they still fit", async () => {
    const prs = Array.from({ length: 8 }, (_, i) => ({ ...PR, prNumber: i + 1 }));
    const html = await renderToHtml(<WorkspacePrBadges prs={prs} />);

    expect(html).toContain("web #8 ready to merge");
    expect(html).not.toContain("ready to merge: ");
  });

  it("renders nothing for a workspace with no PR yet", async () => {
    expect(await renderToHtml(<WorkspacePrBadges prs={[]} />)).toBe("");
  });
});
