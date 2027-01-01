import type { PrRef, SeenCommits } from "./types";

const NOTHING_OPENED =
  "No commit was loaded when you opened this form. Close it and open it again to approve the one on screen.";

/** The commits an approval goes to: the ones on screen when its form was opened. */
export function requireOpenedCommit(opened: SeenCommits | null | undefined): SeenCommits {
  if (!opened?.headSha) throw new Error(NOTHING_OPENED);
  return opened;
}

/**
 * What an open approval form says once the PR has commits its reader may not
 * have seen, or null. `shown` is the head on screen now, and `newCommits`
 * whether the provider has commits past it.
 */
export function approvalNotice(
  provider: PrRef["provider"],
  opened: string | null | undefined,
  shown: string | null | undefined,
  newCommits: boolean,
): string | null {
  if (!opened || (!newCommits && (!shown || shown === opened))) return null;
  const sha = opened.slice(0, 7);
  const effect =
    provider === "azure"
      ? `An Azure DevOps vote covers the whole PR, so Yarvis refuses this one unless ${sha} is still the latest commit.`
      : `Your approval goes on ${sha} only.`;
  return `The PR has moved on from ${sha}, the commit you opened this form at. ${effect} To approve the latest commits, bring them in and read them, then close this form and open it again.`;
}
