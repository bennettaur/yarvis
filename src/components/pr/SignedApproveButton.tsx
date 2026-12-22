import { useState } from "react";
import type { PrRef } from "../../lib/pr/types";
import { type SignedMerge, submitSignedApproval, useCanSignHere } from "../../lib/securityKeys";
import SignApprovalDialog from "../SignApprovalDialog";

const MERGE_OUTCOME: Record<SignedMerge["state"], string> = {
  // The header's own badge says whether auto-merge is still on.
  armed: "Signed and approved",
  merged: "Signed and merged",
  refused: "Signed, not set to merge",
};

/**
 * Approves a PR with a security key: the yarvis bot approves the signed commit
 * and sets it to squash-merge, which also works on the user's own PRs. Shown
 * only where a registered key can sign.
 */
export default function SignedApproveButton({
  prRef,
  reviewedHead,
  refusal,
  disabled,
  onApproved,
}: {
  prRef: Extract<PrRef, { provider: "github" }>;
  /** The commit on screen; without one there is nothing reviewed to sign. */
  reviewedHead?: string;
  /** Why there is no reviewed commit, when the page knows. */
  refusal?: string;
  disabled: boolean;
  onApproved: () => void;
}) {
  const canSign = useCanSignHere();
  // The commit on screen at the click. The page can reload to a newer one
  // behind the dialog, which the user hasn't read.
  const [signingHead, setSigningHead] = useState<string | null>(null);
  const [approved, setApproved] = useState<{ head: string; merge: SignedMerge } | null>(null);

  if (!canSign) return null;
  if (approved && approved.head === reviewedHead) {
    const { merge } = approved;
    return (
      <span
        role="status"
        title={merge.state === "refused" ? merge.reason : undefined}
        className="rounded-md border border-emerald-700 bg-emerald-950/60 px-3 py-1.5 text-xs font-medium text-emerald-200"
      >
        {MERGE_OUTCOME[merge.state]}
        {merge.state === "refused" && <span className="sr-only">: {merge.reason}</span>}
      </span>
    );
  }
  return (
    <>
      <button
        type="button"
        disabled={disabled || !reviewedHead}
        title={
          reviewedHead
            ? "Sign an approval of this commit with your security key, and set it to squash-merge if the base branch's rules allow"
            : (refusal ?? "There's no reviewed commit to sign yet")
        }
        onClick={() => setSigningHead(reviewedHead ?? null)}
        className="rounded-md border border-emerald-700 px-3 py-1.5 text-xs font-medium text-emerald-200 transition-colors hover:bg-emerald-950 disabled:opacity-50"
      >
        Approve with key
      </button>
      {signingHead && (
        <SignApprovalDialog
          owner={prRef.owner}
          repo={prRef.repo}
          number={prRef.number}
          reviewedHead={signingHead}
          effect="The yarvis bot takes the PR out of draft, approves this commit and squash-merges it once its checks pass."
          onSigned={async (signature) => {
            setApproved(await submitSignedApproval(signature));
            setSigningHead(null);
            onApproved();
          }}
          onClose={() => setSigningHead(null)}
        />
      )}
    </>
  );
}
