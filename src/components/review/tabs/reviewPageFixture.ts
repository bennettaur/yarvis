import { createElement } from "react";
import { type ReviewPageInput, reviewPage } from "../../../lib/reviewWorkspaces/reviewPage";
import {
  type ChecklistItem,
  REPORT_SECTIONS,
  type ReportSection,
  SECTION_LABEL,
  type VerificationReport,
} from "../../../lib/reviewWorkspaces/verification";
import VerificationReportView from "./VerificationReportView";

const HEAD = "head1234";

/** A finished run of a section, at the PR's head unless `current` is false. */
function ranItem(section: ReportSection, current = true): ChecklistItem {
  const run = {
    id: `run-${section}`,
    status: "succeeded" as const,
    live: false,
    headSha: current ? HEAD : "older567",
    current,
    error: null,
    costUsd: null,
    startedAt: "2026-09-29T10:00:00Z",
    finishedAt: "2026-09-29T10:05:00Z",
  };
  return {
    section,
    theme: "correctness",
    label: SECTION_LABEL[section],
    description: "",
    latest: run,
    result: run,
  };
}

/** Every section run at the PR's head, or only those in `current` with the rest at an older one. */
const ranItems = (current?: ReadonlySet<string>): ChecklistItem[] =>
  REPORT_SECTIONS.map((s) => ranItem(s, current?.has(s) ?? true));

export const pageOf = (report: VerificationReport | null, input: Partial<ReviewPageInput> = {}) =>
  reviewPage({ report, evidence: null, items: ranItems(), headSha: HEAD, ...input });

/** The report view as the tab shows it, with every check run at the PR's head. */
export function reportView({
  currentSections,
  input,
  ...props
}: Omit<Parameters<typeof VerificationReportView>[0], "page"> & {
  currentSections?: ReadonlySet<string>;
  input?: Partial<ReviewPageInput>;
}) {
  const page = pageOf(props.report, {
    items: ranItems(currentSections),
    upstack: props.upstack,
    ...input,
  });
  return createElement(VerificationReportView, { ...props, page });
}
