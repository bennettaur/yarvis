import { useState } from "react";
import type { PrRef } from "../../lib/pr/types";
import { type SignedMerge, submitSignedApproval, useCanSignHere } from "../../lib/securityKeys";
import SignApprovalDialog from "../SignApprovalDialog";

const MERGE_OUTCOME: Record<SignedMerge["state"], string> = {
  armed: "Signed, merges once its checks pass",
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
  disabled,
  onApproved,
}: {
  prRef: Extract<PrRef, { provider: "github" }>;
  /** The commit on screen; without one there is nothing reviewed to sign. */
  reviewedHead?: string;
  disabled: boolean;
  onApproved: () => void;
}) {
  const canSign = useCanSignHere();
  const [open, setOpen] = useState(false);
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
            ? "Sign an approval of this commit with your security key, and squash-merge it once its checks pass"
            : "There's no reviewed commit to sign yet"
        }
        onClick={() => setOpen(true)}
        className="rounded-md border border-emerald-700 px-3 py-1.5 text-xs font-medium text-emerald-200 transition-colors hover:bg-emerald-950 disabled:opacity-50"
      >
        Approve with key
      </button>
      {open && (
        <SignApprovalDialog
          owner={prRef.owner}
          repo={prRef.repo}
          number={prRef.number}
          reviewedHead={reviewedHead}
          onSigned={async (signature) => {
            setApproved(await submitSignedApproval(signature));
            setOpen(false);
            onApproved();
          }}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}
