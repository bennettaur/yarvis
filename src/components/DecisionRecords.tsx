import { useCallback, useEffect, useState } from "react";
import {
  type DecisionReport,
  getDecisionReport,
  RECORDED_DECISIONS,
  type RecordedDecision,
} from "../lib/decisionModel";

/**
 * What the decision model answered for the uses with a trial mode, beside what
 * really happened, so the user can judge a use before turning it on.
 */

const FIELD =
  "w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500";

const CHOICES: Record<string, string> = {
  interrupt: "Notify",
  quiet: "Keep quiet",
  save: "Save",
  skip: "Skip",
  replace: "Replace",
  keep: "Keep both",
  harmless: "Harmless",
  "look-closer": "Look closer",
};

const OUTCOMES: Record<string, string> = {
  waiting: "still waiting",
  "opened-soon": "read within 5 minutes",
  "opened-later": "read later",
  dismissed: "dismissed",
  settled: "settled without you",
  saved: "the assistant saved a memory",
  "not-saved": "the assistant saved nothing",
  replaced: "replaced",
  "corrected-later": "replaced later",
  "both-kept": "both kept",
  reported: "the check reported something in this file",
  "not-reported": "the check reported nothing in this file",
};

const DETAIL_PREFIX: Record<RecordedDecision, string> = {
  "attention-triage": "",
  "memory-save": "Saved: ",
  "memory-replace": "Older: ",
  "report-tripwire": "",
};

/** A value this build doesn't know shows as it came. */
const choiceLabel = (choice: string | null) =>
  choice === null ? "No answer" : (CHOICES[choice] ?? choice);
const outcomeLabel = (outcome: string | null) =>
  outcome === null ? "nothing to compare" : (OUTCOMES[outcome] ?? outcome);

export default function DecisionRecords() {
  const [decision, setDecision] = useState<RecordedDecision>("attention-triage");
  const [report, setReport] = useState<DecisionReport | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      return { report: await getDecisionReport(decision), error: null };
    } catch (e) {
      return { report: null, error: e instanceof Error ? e.message : String(e) };
    }
  }, [decision]);

  useEffect(() => {
    let current = true;
    setReport(null);
    void load().then((loaded) => {
      if (!current) return;
      setReport(loaded.report);
      setError(loaded.error);
    });
    return () => {
      current = false;
    };
  }, [load]);

  return (
    <div className="space-y-2 border-t border-zinc-800 pt-3">
      <select
        aria-label="Decisions to show"
        className={FIELD}
        value={decision}
        onChange={(e) => setDecision(e.target.value as RecordedDecision)}
      >
        {RECORDED_DECISIONS.map((d) => (
          <option key={d.id} value={d.id}>
            {d.label}
          </option>
        ))}
      </select>
      {error && <p className="text-sm text-red-400">{error}</p>}
      {!report && !error && <p className="text-xs text-zinc-500">Loading…</p>}
      {report && report.records.length === 0 && (
        <p className="text-xs text-zinc-500">
          Nothing recorded in the last 30 days. Decisions show here once this is on trial or on.
        </p>
      )}
      {report && report.records.length > 0 && (
        <>
          <table className="text-xs text-zinc-300">
            <thead className="text-left text-zinc-500">
              <tr>
                <th className="pr-4 font-normal">It answered</th>
                <th className="pr-4 font-normal">What happened</th>
                <th className="text-right font-normal">Times</th>
              </tr>
            </thead>
            <tbody>
              {report.tallies.map((t) => (
                <tr key={`${t.choice}/${t.outcome}`}>
                  <td className="pr-4">{choiceLabel(t.choice)}</td>
                  <td className="pr-4">{outcomeLabel(t.outcome)}</td>
                  <td className="text-right tabular-nums">{t.count}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <ul className="max-h-80 space-y-2 overflow-y-auto text-xs">
            {report.records.map((r) => (
              <li key={r.id} className="border-t border-zinc-800 pt-2">
                <p className="break-words text-zinc-300">{r.subject ?? "(no longer stored)"}</p>
                {r.detail && (
                  <p className="break-words text-zinc-500">
                    {DETAIL_PREFIX[decision]}
                    {r.detail}
                  </p>
                )}
                <p className="text-zinc-400">
                  <strong>{choiceLabel(r.choice)}</strong> · {outcomeLabel(r.outcome)} ·{" "}
                  {r.acted ? "acted on" : r.mode === "trial" ? "trial" : "not acted on"}
                </p>
                <p className="break-words text-zinc-500">
                  {r.reason} ({new Date(r.createdAt).toLocaleString()}, {r.elapsedMs} ms)
                </p>
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  );
}
