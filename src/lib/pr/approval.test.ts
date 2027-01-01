import { describe, expect, it } from "bun:test";
import { approvalNotice, requireOpenedCommit } from "./approval";

const A = "a".repeat(40);
const B = "b".repeat(40);

describe("approvalNotice", () => {
  it("says nothing while the PR is at the commit the form was opened at", () => {
    expect(approvalNotice("github", A, A, false)).toBeNull();
    // The diff is being read again, so what's on screen isn't known.
    expect(approvalNotice("github", A, null, false)).toBeNull();
    expect(approvalNotice("github", undefined, B, true)).toBeNull();
  });

  it("names the commit once the page shows another, or the provider has newer ones", () => {
    for (const notice of [
      approvalNotice("github", A, B, false),
      approvalNotice("github", A, A, true),
    ])
      expect(notice).toContain("Your approval goes on aaaaaaa only");
  });

  it("says an Azure vote can't leave the newer commits out", () => {
    expect(approvalNotice("azure", A, B, false)).toContain(
      "Yarvis refuses this one unless aaaaaaa",
    );
  });
});

describe("requireOpenedCommit", () => {
  it("refuses a form opened before any commit was loaded", () => {
    expect(() => requireOpenedCommit({ headSha: null })).toThrow("open it again");
    expect(requireOpenedCommit({ headSha: A })).toEqual({ headSha: A });
  });
});
