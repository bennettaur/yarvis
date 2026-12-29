import { Fragment, type ReactNode, useState } from "react";
import type { AttentionNavTarget } from "../../lib/attention";
import type {
  Agreement,
  CheckTally,
  ReportOutcome,
  VerificationReportDetail,
} from "../../lib/verificationReports";
import Suggestions from "./Suggestions";
import UnreadComments from "./UnreadComments";

const OUTCOMES: { id: ReportOutcome; label: string; hint: string; always?: boolean }[] = [
  {
    id: "real",
    label: "Real",
    hint: "You agreed, posted it or sent it to a workspace",
    always: true,
  },
  { id: "rejected", label: "Rejected", hint: "You rejected it or dropped its draft", always: true },
  {
    id: "ignored",
    label: "Ignored",
    hint: "You opened the PR's report and did nothing about it",
    always: true,
  },
  { id: "notOpened", label: "Not opened", hint: "You decided without opening the PR's report" },
  {
    id: "unknown",
    label: "Unknown",
    hint: "From before Yarvis recorded which PRs' reports you opened",
  },
];

function agreementText({ answered, agreed, percent, tooHigh, tooLow }: Agreement): string {
  return [
    `agreed with ${agreed} of ${answered}${percent === null ? "" : ` (${percent}%)`}`,
    tooHigh > 0 && `${tooHigh} too harsh`,
    tooLow > 0 && `${tooLow} too lenient`,
  ]
    .filter(Boolean)
    .join(", ");
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section>
      <h2 className="mb-1.5 text-xs font-medium uppercase tracking-wide text-zinc-500">{title}</h2>
      {children}
    </section>
  );
}

export default function ReportView({
  report,
  onChanged,
  onOpen,
}: {
  report: VerificationReportDetail;
  onChanged: () => Promise<void>;
  onOpen: (target: AttentionNavTarget) => void;
}) {
  const [openCheck, setOpenCheck] = useState<string | null>(null);
  const { checks, silentChecks, failedChecks, items, reasons, missed } = report;
  // Reports made before these were counted don't have them.
  const { ownPrs = [], reviewersFound = [] } = report;
  const answers = report.agreement.filter((row) => row.answered > 0);
  const shown = OUTCOMES.filter((o) => o.always || checks.some((c) => c[o.id] > 0));

  const prLink = (label: string) => {
    const pr = [...report.prs, ...ownPrs].find((p) => p.label === label);
    if (!pr) return label;
    return (
      <button
        type="button"
        className="text-indigo-300 hover:underline"
        onClick={() => onOpen(pr.target)}
      >
        {label}
      </button>
    );
  };

  const place = (path: string, line: number | null) => (
    <span className="ml-1.5 font-mono text-zinc-500">
      {path}
      {line ? `:${line}` : ""}
    </span>
  );

  const itemsOf = (check: CheckTally) =>
    shown.flatMap((outcome) =>
      items.filter((i) => i.section === check.section && i.outcome === outcome.id),
    );

  return (
    <div className="space-y-5 text-sm text-zinc-300">
      <p className="text-base text-zinc-100">{report.summary}</p>

      <Section title="Checks">
        {checks.length > 0 && (
          <table className="w-full max-w-3xl text-left">
            <thead className="text-xs text-zinc-500">
              <tr>
                <th className="py-1 font-normal">Check</th>
                {shown.map((o) => (
                  <th key={o.id} title={o.hint} className="w-24 py-1 text-right font-normal">
                    {o.label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {checks.map((check) => {
                const open = openCheck === check.section;
                return (
                  <Fragment key={check.section}>
                    <tr className="border-t border-zinc-800">
                      <td className="py-1">
                        <button
                          type="button"
                          aria-expanded={open}
                          className="hover:text-zinc-100"
                          onClick={() => setOpenCheck(open ? null : check.section)}
                        >
                          <span
                            aria-hidden="true"
                            className="mr-1.5 inline-block w-3 text-zinc-500"
                          >
                            {open ? "▾" : "▸"}
                          </span>
                          {check.label}
                        </button>
                      </td>
                      {shown.map((o) => (
                        <td
                          key={o.id}
                          className={`py-1 text-right tabular-nums ${check[o.id] === 0 ? "text-zinc-600" : ""}`}
                        >
                          {check[o.id]}
                        </td>
                      ))}
                    </tr>
                    {open && (
                      <tr>
                        <td colSpan={shown.length + 1} className="pb-2 pl-5">
                          <ul className="space-y-1 text-xs">
                            {itemsOf(check).map((item) => (
                              <li key={[item.pr, item.path, item.line, item.title].join(" ")}>
                                <span className="text-zinc-500">
                                  {OUTCOMES.find((o) => o.id === item.outcome)?.label}:
                                </span>{" "}
                                {item.title} <span className="text-zinc-500">in</span>{" "}
                                {prLink(item.pr)}
                                {item.path && place(item.path, item.line)}
                              </li>
                            ))}
                          </ul>
                        </td>
                      </tr>
                    )}
                  </Fragment>
                );
              })}
            </tbody>
          </table>
        )}
        {silentChecks.length > 0 && (
          <p className="mt-1.5 text-xs text-zinc-500">Raised nothing: {silentChecks.join(", ")}.</p>
        )}
        {failedChecks.length > 0 && (
          <p className="mt-1.5 text-xs text-zinc-500">
            Didn't finish on some commit: {failedChecks.join(", ")}.
          </p>
        )}
      </Section>

      {answers.length > 0 && (
        <Section title="Your answers">
          <ul className="space-y-0.5">
            {answers.map((row) => (
              <li key={row.label}>
                <span className="text-zinc-500">{row.label}:</span> {agreementText(row)}
              </li>
            ))}
          </ul>
        </Section>
      )}

      {missed.length > 0 && (
        <details>
          <summary className="cursor-pointer text-xs font-medium uppercase tracking-wide text-zinc-500">
            Your comments where the report showed nothing ({missed.length})
          </summary>
          <ul className="mt-1.5 space-y-1.5">
            {missed.map((m) => (
              <li key={[m.pr, m.path, m.line, m.comment].join(" ")}>
                <p className="line-clamp-2" title={m.comment}>
                  {m.comment}
                </p>
                <span className="text-xs text-zinc-500">
                  {prLink(m.pr)}
                  {place(m.path, m.line)}
                </span>
              </li>
            ))}
          </ul>
        </details>
      )}

      {reviewersFound.length > 0 && (
        <details>
          <summary className="cursor-pointer text-xs font-medium uppercase tracking-wide text-zinc-500">
            What reviewers found on your PRs where the report showed nothing (
            {reviewersFound.length})
          </summary>
          <ul className="mt-1.5 space-y-1.5">
            {reviewersFound.map((f) => (
              <li key={[f.pr, f.author, f.path, f.line, f.comment].join(" ")}>
                <p className="line-clamp-2" title={f.comment}>
                  {f.comment}
                </p>
                <span className="text-xs text-zinc-500">
                  {f.author} on {prLink(f.pr)}
                  {place(f.path, f.line)}
                </span>
              </li>
            ))}
          </ul>
        </details>
      )}
      <UnreadComments
        reportId={report.id}
        prs={report.commentsUnread}
        accounts={report.accountsUnread}
        onChanged={onChanged}
      />

      {reasons.length > 0 && (
        <details>
          <summary className="cursor-pointer text-xs font-medium uppercase tracking-wide text-zinc-500">
            Reasons you wrote ({reasons.length})
          </summary>
          <ul className="mt-1.5 space-y-1.5">
            {reasons.map((r) => (
              <li key={[r.check, r.pr, r.title, r.reason].join(" ")}>
                {r.reason}
                <span className="ml-1.5 text-xs text-zinc-500">
                  {[r.check, r.title].filter(Boolean).join(", ")}, {prLink(r.pr)}
                </span>
              </li>
            ))}
          </ul>
        </details>
      )}

      <Section title="Suggestions">
        <Suggestions
          reportId={report.id}
          suggestions={report.suggestions}
          onChanged={onChanged}
          onOpen={onOpen}
        />
      </Section>
    </div>
  );
}
