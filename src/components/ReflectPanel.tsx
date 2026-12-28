import { useCallback, useEffect, useState } from "react";
import type { AttentionNavTarget } from "../lib/attention";
import { requestOpenPlace } from "../lib/nav";
import { pollWhileVisible } from "../lib/pollWhileVisible";
import { invalidate, primeCache, useCachedResource } from "../lib/resourceCache";
import {
  getReport,
  getReportSchedule,
  listReports,
  makeReport,
  markReportOpened,
  REPORTS_KEY,
  type ReportEntry,
  type ReportSchedule,
  reportKey,
  saveReportSchedule,
} from "../lib/verificationReports";
import LoadingIndicator from "./LoadingIndicator";
import ReportView from "./reflect/ReportView";
import { Button } from "./ui/button";

const SUGGESTIONS_POLL_MS = 3000;
const SCHEDULE_KEY = `${REPORTS_KEY}:schedule`;

const day = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });

const time = new Intl.DateTimeFormat(undefined, { timeStyle: "short" });

/** The first and last day, and when one made by hand was made, since a day can have several. */
function periodLabel({ periodStart, periodEnd, startDate, endDate }: ReportEntry): string {
  if (startDate && endDate) {
    const last = new Date(`${endDate}T00:00`);
    last.setDate(last.getDate() - 1);
    return `${day.format(new Date(`${startDate}T00:00`))} to ${day.format(last)}`;
  }
  const made = new Date(periodEnd);
  return `${day.format(new Date(periodStart))} to ${day.format(made)}, ${time.format(made)}`;
}

const messageOf = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** How well PR verification has been doing, a report per period. */
export default function ReflectPanel({
  requestedReportId,
  onRequestConsumed,
  onOpen,
}: {
  requestedReportId: string | null;
  onRequestConsumed: () => void;
  onOpen: (target: AttentionNavTarget) => void;
}) {
  const reports = useCachedResource(REPORTS_KEY, listReports);
  const schedule = useCachedResource(SCHEDULE_KEY, getReportSchedule);
  const [pickedId, setPickedId] = useState<string | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [making, setMaking] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const selectedId = pickedId ?? reports.data?.[0]?.id ?? null;
  const report = useCachedResource(selectedId && reportKey(selectedId), () =>
    getReport(selectedId as string),
  );

  useEffect(() => {
    if (!requestedReportId) return;
    setPickedId(requestedReportId);
    // The report may be newer than the list on screen.
    invalidate(REPORTS_KEY);
    onRequestConsumed();
  }, [requestedReportId, onRequestConsumed]);

  const shownId = report.data?.id ?? null;
  const isUnread = reports.data?.some((r) => r.id === shownId && !r.openedAt) ?? false;
  useEffect(() => {
    if (!shownId || !isUnread) return;
    markReportOpened(shownId)
      .then(() => invalidate(REPORTS_KEY))
      .catch((e) => setError(messageOf(e)));
  }, [shownId, isUnread]);

  const isSuggesting = report.data?.suggestions.state === "running";
  const refreshReport = report.refresh;
  useEffect(() => {
    if (!isSuggesting) return;
    return pollWhileVisible(refreshReport, SUGGESTIONS_POLL_MS, { immediate: false });
  }, [isSuggesting, refreshReport]);

  const makeOne = useCallback(async () => {
    setMaking(true);
    setError(null);
    try {
      setPickedId(await makeReport());
      invalidate(REPORTS_KEY);
      setSettingsOpen(false);
    } catch (e) {
      setError(messageOf(e));
    } finally {
      setMaking(false);
    }
  }, []);

  const changeSchedule = async (next: ReportSchedule) => {
    setError(null);
    try {
      primeCache(SCHEDULE_KEY, await saveReportSchedule(next));
    } catch (e) {
      setError(messageOf(e));
    }
  };

  const problem = error ?? reports.error ?? report.error ?? schedule.error;
  return (
    <div className="flex h-full">
      <aside className="w-56 shrink-0 overflow-y-auto border-r border-zinc-800 p-3">
        <div className="mb-2 flex items-center justify-between">
          <h1 className="text-sm font-medium text-zinc-200">Reflect</h1>
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label="Report settings"
            aria-expanded={settingsOpen}
            onClick={() => setSettingsOpen((open) => !open)}
          >
            ⚙
          </Button>
        </div>
        {settingsOpen && (
          <div className="mb-3 space-y-2 rounded-md border border-zinc-800 p-2 text-xs text-zinc-400">
            <label className="block space-y-1">
              <span>Make a report</span>
              <select
                className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-1.5 py-1 text-zinc-200"
                value={schedule.data ?? "off"}
                disabled={schedule.data === null}
                onChange={(e) => void changeSchedule(e.target.value as ReportSchedule)}
              >
                <option value="off">Only when I ask</option>
                <option value="weekly">Every week</option>
                <option value="biweekly">Every two weeks</option>
              </select>
            </label>
            <Button variant="outline" size="xs" disabled={making} onClick={() => void makeOne()}>
              {making ? "Making…" : "Make one now"}
            </Button>
            <button
              type="button"
              className="block underline hover:text-zinc-200"
              onClick={() => requestOpenPlace({ kind: "tab", tab: "jobs" })}
            >
              Reflection routines in Automations
            </button>
          </div>
        )}
        <ul className="space-y-0.5">
          {reports.data?.map((entry) => (
            <li key={entry.id}>
              <button
                type="button"
                aria-current={entry.id === selectedId}
                className={`flex w-full items-center gap-1.5 rounded-md px-2 py-1 text-left text-sm ${
                  entry.id === selectedId
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-400 hover:text-zinc-200"
                }`}
                onClick={() => setPickedId(entry.id)}
              >
                {periodLabel(entry)}
                {!entry.openedAt && (
                  <span
                    role="img"
                    aria-label="Not opened yet"
                    className="size-1.5 rounded-full bg-indigo-400"
                  />
                )}
              </button>
            </li>
          ))}
        </ul>
      </aside>
      <div className="min-w-0 flex-1 overflow-y-auto p-6">
        {problem && (
          <p role="alert" className="mb-3 text-sm text-red-400">
            {problem}
          </p>
        )}
        {report.data ? (
          <ReportView
            key={report.data.id}
            report={report.data}
            onChanged={refreshReport}
            onOpen={onOpen}
          />
        ) : reports.data?.length === 0 ? (
          <div className="space-y-3 text-sm text-zinc-400">
            <p>
              A report shows which PR checks found real problems, which were noise, and how often
              you agreed.
            </p>
            {!settingsOpen && (
              <Button size="sm" disabled={making} onClick={() => void makeOne()}>
                {making ? "Making…" : "Make one now"}
              </Button>
            )}
          </div>
        ) : (
          !problem && <LoadingIndicator className="text-sm text-zinc-500" />
        )}
      </div>
    </div>
  );
}
