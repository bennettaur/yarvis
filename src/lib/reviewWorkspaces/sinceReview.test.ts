import { describe, expect, it } from "bun:test";
import { seenAtHead } from "./sinceReview";

describe("seenAtHead", () => {
  const pr = { headSha: "b".repeat(40), baseSha: "c".repeat(40), mergeBaseSha: "d".repeat(40) };

  it("keeps the PR's bases while the content is at its head", () => {
    expect(seenAtHead(pr, pr.headSha)).toEqual(pr);
  });

  it("names the content's commit alone once the PR has moved past it", () => {
    expect(seenAtHead(pr, "a".repeat(40))).toEqual({ headSha: "a".repeat(40) });
  });

  it("falls back to the PR's commits before anything is read", () => {
    expect(seenAtHead(pr, undefined)).toEqual(pr);
  });
});
