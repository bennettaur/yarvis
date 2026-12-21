import { describe, expect, it } from "bun:test";
import { RECENT_PRS_LIMIT, recentPrsFrom } from "./recentlyViewed";

const viewed = (number: number, title = `PR ${number}`) => ({
  payload: {
    ref: { provider: "github", owner: "octo", repo: "repo", number },
    title,
    url: `https://github.com/octo/repo/pull/${number}`,
  },
});

describe("recentPrsFrom", () => {
  it("lists each PR once, at its newest view", () => {
    const prs = recentPrsFrom([viewed(2, "Renamed"), viewed(1), viewed(2, "Old name")]);

    expect(prs.map((pr) => pr.title)).toEqual(["Renamed", "PR 1"]);
  });

  it(`keeps the newest ${RECENT_PRS_LIMIT}`, () => {
    const prs = recentPrsFrom(Array.from({ length: 15 }, (_, i) => viewed(i + 1)));

    expect(prs).toHaveLength(RECENT_PRS_LIMIT);
    expect(prs[0]?.title).toBe("PR 1");
  });

  it("takes the title from an older view when the newest has none", () => {
    const prs = recentPrsFrom([viewed(1, ""), viewed(2, ""), viewed(1, "Loaded")]);

    expect(prs.map((pr) => pr.title)).toEqual(["Loaded", "PR #2"]);
  });

  it("skips events whose payload doesn't name a PR", () => {
    const bad = [{ payload: null }, { payload: { title: "no ref" } }];

    expect(recentPrsFrom([...bad, viewed(3)]).map((pr) => pr.title)).toEqual(["PR 3"]);
  });
});
