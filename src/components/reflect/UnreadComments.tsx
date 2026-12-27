import { useState } from "react";
import { readCommentsAgain } from "../../lib/verificationReports";
import { Button } from "../ui/button";

/** More names than this are folded under their count. */
const MAX_NAMED = 3;

/** The PRs whose comments the report couldn't read, and a way to try again. */
export default function UnreadComments({
  reportId,
  prs,
  accounts,
  onChanged,
}: {
  reportId: string;
  prs: string[];
  accounts: string[];
  onChanged: () => Promise<void>;
}) {
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  if (prs.length === 0) return null;

  const readAgain = async () => {
    setBusy(true);
    setFailure(null);
    try {
      await readCommentsAgain(reportId);
    } catch (e) {
      setFailure(e instanceof Error ? e.message : String(e));
    }
    await onChanged();
    setBusy(false);
  };

  const missing = "Couldn't read all your comments on";
  return (
    <div className="flex items-start gap-2 text-xs text-zinc-500">
      <div>
        {accounts.length > 0 && <p>Couldn't sign in to {accounts.join(" or ")}.</p>}
        {prs.length <= MAX_NAMED ? (
          <p>
            {missing} {prs.join(", ")}.
          </p>
        ) : (
          <details>
            <summary className="cursor-pointer">
              {missing} {prs.length} PRs
            </summary>
            {prs.join(", ")}
          </details>
        )}
        {failure && (
          <p role="alert" className="text-red-400">
            {failure}
          </p>
        )}
      </div>
      <Button variant="outline" size="xs" disabled={busy} onClick={() => void readAgain()}>
        {busy ? "Reading…" : "Try again"}
      </Button>
    </div>
  );
}
