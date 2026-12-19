import { useState } from "react";
import { ERROR_REPORT_REPO, gatherErrorReport } from "../lib/errorReport";
import { type DisplayError, formatError } from "../lib/errors";
import type { IssueRepo, IssueSummary } from "../lib/issues/types";
import GithubCreateIssueModal from "./issue/GithubCreateIssueModal";
import { Button } from "./ui/button";

// The dialog picks from a list of repos; a report has exactly one target.
const REPORT_REPOS: IssueRepo[] = [
  {
    id: "yarvis-error-report",
    owner: ERROR_REPORT_REPO.owner,
    repo: ERROR_REPORT_REPO.repo,
    name: ERROR_REPORT_REPO.repo,
  },
];

/**
 * "Report this error": gathers the context a maintainer needs and opens the
 * create-issue dialog on Yarvis's repo, prefilled. Nothing is filed until the
 * user presses Create there, after reading and editing the text.
 */
export default function ReportErrorButton({
  error,
  view,
}: {
  error: DisplayError;
  /** Where the error was shown, as the nav names it. */
  view: string;
}) {
  const [gathering, setGathering] = useState(false);
  const [draft, setDraft] = useState<{ title: string; body: string } | null>(null);
  const [filed, setFiled] = useState<IssueSummary | null>(null);
  const [gatherError, setGatherError] = useState<string | null>(null);

  const prepareReport = async () => {
    setGathering(true);
    setGatherError(null);
    try {
      setDraft(await gatherErrorReport(view, error));
    } catch (e) {
      setGatherError(formatError(e).message);
    } finally {
      setGathering(false);
    }
  };

  return (
    <>
      {filed ? (
        <span className="text-xs text-zinc-400">Reported as {filed.displayId}</span>
      ) : (
        <Button
          variant="outline"
          size="xs"
          onClick={() => void prepareReport()}
          disabled={gathering}
        >
          {gathering ? "Preparing report…" : "Report this error"}
        </Button>
      )}
      {gatherError && <span className="text-xs text-red-400">{gatherError}</span>}
      {draft && (
        <GithubCreateIssueModal
          repos={REPORT_REPOS}
          heading="Report this error"
          initialTitle={draft.title}
          initialBody={draft.body}
          notice={
            <>
              This files a public issue on{" "}
              <code className="text-zinc-300">
                {ERROR_REPORT_REPO.owner}/{ERROR_REPORT_REPO.repo}
              </code>{" "}
              with your GitHub account. Tokens, keys, passwords, email addresses and your user name
              were removed, but repo names, paths, hostnames and log lines can remain: read the text
              and edit it before you create it.
            </>
          }
          onClose={() => setDraft(null)}
          onCreated={setFiled}
        />
      )}
    </>
  );
}
