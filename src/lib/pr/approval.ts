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
  const reopen = "load and read them, then close this form and open it again.";
  return provider === "azure"
    ? `The PR has commits other than ${sha}, which you opened this form at. An Azure DevOps vote covers the whole PR, so Yarvis won't send one from here. To approve, ${reopen}`
    : `The PR has commits other than ${sha}, which you opened this form at. Your approval goes on ${sha} only. To approve the others, ${reopen}`;
}
