import { useState } from "react";
import { type JobStatus, listJobs, runJob } from "../../lib/agents";
import { formatWhen } from "../../lib/automations";
import { useCachedResource } from "../../lib/resourceCache";
import { everyLabel, formatRelativeTime } from "../../lib/time";
import { useRefreshWhenDue } from "./useRefreshWhenDue";

const BUILT_IN_JOBS_KEY = "jobs:built-in";

const NO_JOBS: JobStatus[] = [];

/** The scheduler looks once a minute, so nothing runs more often than that. */
const runsEveryMinute = (schedule: JobStatus["schedule"]) =>
  schedule.kind === "interval" && schedule.everyMs <= 60_000;

function describeSchedule(schedule: JobStatus["schedule"]): string {
  if (schedule.kind === "daily") return `daily around ${String(schedule.hour).padStart(2, "0")}:00`;
  if (runsEveryMinute(schedule)) return "every minute";
  return `every ${everyLabel(schedule.everyMs / 60_000)}`;
}

/** When it next runs. Nothing for one that runs every minute, which is always about to. */
function describeNext({ schedule, due, nextRunAt }: JobStatus): string {
  if (runsEveryMinute(schedule)) return "";
  if (due) return ", due now";
  return nextRunAt ? `, next ${formatWhen(nextRunAt)}` : "";
}

/** The jobs Yarvis ships as code, folded, since they need the user only when one fails. */
export default function BuiltInJobs() {
  const { data, error: loadError, refresh } = useCachedResource(BUILT_IN_JOBS_KEY, listJobs);
  const jobs = data ?? NO_JOBS;
  useRefreshWhenDue(
    jobs.map((job) => (runsEveryMinute(job.schedule) ? null : job.nextRunAt)),
    () => void refresh(),
  );
  const [busy, setBusy] = useState<string | null>(null);
  const [outcome, setOutcome] = useState<string | null>(null);
  const failed = jobs.filter((job) => job.lastStatus === "error").length;

  const trigger = async (name: string) => {
    setBusy(name);
    setOutcome(null);
    try {
      const result = await runJob(name);
      setOutcome(`${name}: ${result.status}${result.detail ? `, ${result.detail}` : ""}`);
      await refresh();
    } catch (e) {
      setOutcome(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  if (loadError && !data) {
    return <p className="text-sm text-red-400">Couldn't load built-in jobs: {loadError}</p>;
  }
  if (jobs.length === 0) return null;
  return (
    <details>
      <summary className="cursor-pointer text-xs text-zinc-500">
        Built-in jobs ({jobs.length})
        {failed > 0 && <span className="text-red-400">, {failed} failed</span>}
      </summary>
      {outcome && <p className="mt-2 text-xs text-zinc-400">{outcome}</p>}
      <ul className="mt-2 divide-y divide-zinc-800 rounded-lg border border-zinc-800">
        {jobs.map((job) => (
          <li key={job.name} className="px-3 py-2 text-xs text-zinc-500">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
              <span className="min-w-40 flex-1 truncate font-mono text-sm text-zinc-200">
                {job.name}
              </span>
              <span className="shrink-0">
                {describeSchedule(job.schedule)}
                {describeNext(job)}
              </span>
              <span
                className={`w-40 shrink-0 truncate ${job.lastStatus === "error" ? "text-red-400" : ""}`}
              >
                {job.running
                  ? "running"
                  : job.lastFinishedAt
                    ? `${job.lastStatus} ${formatRelativeTime(job.lastFinishedAt)}`
                    : "never run"}
              </span>
              <button
                type="button"
                disabled={busy === job.name || job.running}
                onClick={() => void trigger(job.name)}
                aria-label={`Run ${job.name} now`}
                className="shrink-0 rounded-md border border-zinc-700 px-2 py-0.5 text-zinc-300 hover:bg-zinc-800 disabled:opacity-40"
              >
                {busy === job.name ? "Running…" : "Run now"}
              </button>
            </div>
            <p className="mt-1">{job.description}</p>
            {job.lastError && <p className="mt-1 break-words text-red-400">{job.lastError}</p>}
          </li>
        ))}
      </ul>
    </details>
  );
}
