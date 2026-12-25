import type { MergeMethod } from "./types";

/** Human labels for the merge strategies, mirroring GitHub's own wording. */
export const MERGE_METHOD_LABEL: Record<MergeMethod, string> = {
  MERGE: "Create a merge commit",
  SQUASH: "Squash and merge",
  REBASE: "Rebase and merge",
};

/** Why a merge is refused while no commit on screen can pin it. */
export const NO_REVIEWED_COMMIT = "There's no reviewed commit to merge yet.";
