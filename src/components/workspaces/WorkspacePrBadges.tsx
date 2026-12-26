import { prGlanceBadge, prGlanceCounts } from "../../lib/prGlance";
import type { WorkspaceSummaryPr } from "../../lib/workspaces";

/** More badges than this are hard to read at a glance. */
const MAX_PR_BADGES = 5;

/**
 * One badge per PR in a workspace, for the list row beside the workspace
 * status. Multi-repo workspaces get one per repo with a PR, in list order, so
 * a single failing repo is still visible. Past {@link MAX_PR_BADGES} PRs it
 * shows a count per state instead.
 */
export default function WorkspacePrBadges({ prs }: { prs: WorkspaceSummaryPr[] }) {
  if (prs.length === 0) return null;
  if (prs.length > MAX_PR_BADGES) {
    return (
      <span className="flex items-center gap-1.5">
        {prGlanceCounts(prs).map(({ glance, icon, status, className, count }) => (
          <span
            key={glance}
            role="img"
            title={`${status}: ${count}`}
            aria-label={`${status}: ${count}`}
            className={`text-xs leading-none ${className}`}
          >
            {icon} {count}
          </span>
        ))}
      </span>
    );
  }
  return (
    <span className="flex items-center gap-1">
      {prs.map((pr) => {
        const badge = prGlanceBadge(pr);
        return (
          <span
            key={`${pr.repoName}#${pr.prNumber}`}
            role="img"
            title={badge.label}
            aria-label={badge.label}
            className={`text-xs leading-none ${badge.className}`}
          >
            {badge.icon}
          </span>
        );
      })}
    </span>
  );
}
