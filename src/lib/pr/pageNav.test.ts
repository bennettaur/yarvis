import { describe, expect, it } from "bun:test";
import { filterPrs, nextUnviewedFile, stepSelection } from "./pageNav";
import type { PrSummary } from "./types";

function pr(number: number, title: string, author = "octo", repo = "widgets"): PrSummary {
  return {
    ref: { provider: "github", owner: "acme", repo, number },
    title,
    url: `https://github.com/acme/${repo}/pull/${number}`,
    author,
    draft: false,
    state: "open",
    createdAt: "",
    updatedAt: "",
  };
}

describe("filterPrs", () => {
  const prs = [
    pr(12, "Fix the parser"),
    pr(7, "Add tabs", "Dana"),
    pr(9, "Fix tabs", "kim", "api"),
  ];
  const numbers = (query: string) =>
    filterPrs(prs, query).map((p) => (p.ref.provider === "github" ? p.ref.number : 0));

  it("matches title, repo, author and #number, ignoring case", () => {
    expect(numbers("PARSER")).toEqual([12]);
    expect(numbers("acme/api")).toEqual([9]);
    expect(numbers("dana")).toEqual([7]);
    expect(numbers("#12")).toEqual([12]);
  });

  it("needs every word, in any order and field", () => {
    expect(numbers("tabs fix")).toEqual([9]);
    expect(numbers("tabs nobody")).toEqual([]);
  });

  it("keeps everything for a blank query", () => {
    expect(numbers("  ")).toEqual([12, 7, 9]);
  });
});

describe("stepSelection", () => {
  const items = ["a", "b", "c"];

  it("steps and holds at either end", () => {
    expect(stepSelection(items, "a", 1)).toBe("b");
    expect(stepSelection(items, "c", 1)).toBe("c");
    expect(stepSelection(items, "a", -1)).toBe("a");
  });

  it("starts from an end when the pick is missing", () => {
    expect(stepSelection(items, null, 1)).toBe("a");
    expect(stepSelection(items, "gone", -1)).toBe("c");
    expect(stepSelection([], "a", 1)).toBeNull();
  });
});

describe("nextUnviewedFile", () => {
  const order = ["a", "b", "c"];

  it("looks after the current file, then wraps to the top", () => {
    expect(nextUnviewedFile(order, new Set(["b"]), "a")).toBe("c");
    expect(nextUnviewedFile(order, new Set(["c"]), "b")).toBe("a");
  });

  it("starts at the top with no file picked, or one no longer listed", () => {
    expect(nextUnviewedFile(order, new Set(["a"]), null)).toBe("b");
    expect(nextUnviewedFile(order, new Set(), "gone")).toBe("a");
  });

  it("is null when every file is viewed", () => {
    expect(nextUnviewedFile(order, new Set(order), "a")).toBeNull();
  });
});
