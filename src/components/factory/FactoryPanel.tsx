import { useEffect, useState } from "react";
import {
  cancelFactoryRun,
  enqueueFactoryRun,
  FACTORY_CACHE_KEYS,
  type FactoryConfig,
  type FactoryRun,
  type FactoryRunStatus,
  getFactoryConfig,
  listFactoryRuns,
  MAX_IN_FLIGHT,
  moveFactoryRun,
  saveFactoryConfig,
} from "../../lib/factory";
import { listRepos, type Repo } from "../../lib/repos";
import { useCachedResource } from "../../lib/resourceCache";
import RefreshingIndicator from "../RefreshingIndicator";

/**
 * The factory's queue: tickets waiting, the ones being built in a workspace,
 * and the draft PRs they produced. The server runs everything; this page
 * queues tickets, reorders and cancels them, and shows where each one is.
 */

/** Builds finish on the server's minute tick, so the list re-reads on its own. */
const POLL_MS = 10_000;

const NO_RUNS: FactoryRun[] = [];
const NO_REPOS: Repo[] = [];

const STATUS_LABEL: Record<FactoryRunStatus, string> = {
  queued: "Queued",
  building: "Building",
  pr_open: "PR ready",
  failed: "Failed",
  cancelled: "Cancelled",
};

const STATUS_CLASS: Record<FactoryRunStatus, string> = {
  queued: "text-zinc-400",
  building: "text-amber-400",
  pr_open: "text-emerald-400",
  failed: "text-red-400",
  cancelled: "text-zinc-500",
};

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** A number setting that saves on blur or Enter, so typing "12" saves once. */
function ConfigNumber({
  label,
  value,
  min,
  max,
  onSave,
}: {
  label: string;
  value: number;
  min: number;
  max: number;
  onSave: (value: number) => Promise<unknown>;
}) {
  const [draft, setDraft] = useState(String(value));
  useEffect(() => setDraft(String(value)), [value]);
  const commit = () => {
    const next = Number(draft);
    if (Number.isInteger(next) && next >= min && next <= max && next !== value) {
      void onSave(next);
    } else {
      setDraft(String(value));
    }
  };
  return (
    <label className="flex items-center gap-2">
      {label}
      <input
        type="number"
        min={min}
        max={max}
        className="w-16 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-zinc-100"
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
        }}
      />
    </label>
  );
}

export default function FactoryPanel({
  onOpenWorkspace,
}: {
  onOpenWorkspace: (workspaceId: string) => void;
}) {
  const runsRes = useCachedResource<FactoryRun[]>(FACTORY_CACHE_KEYS.runs, listFactoryRuns);
  const configRes = useCachedResource<FactoryConfig>(FACTORY_CACHE_KEYS.config, getFactoryConfig);
  const reposRes = useCachedResource<Repo[]>(FACTORY_CACHE_KEYS.repos, listRepos);
  const runs = runsRes.data ?? NO_RUNS;
  const repos = reposRes.data ?? NO_REPOS;

  const [repoId, setRepoId] = useState("");
  const [number, setNumber] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const { refresh } = runsRes;
  useEffect(() => {
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  // Until the user picks one, the form queues for the first repo.
  const chosenRepo = repoId || repos[0]?.id || "";

  const act = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      await refresh();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const queue = () =>
    act(async () => {
      await enqueueFactoryRun({ repoId: chosenRepo, number: Number(number) });
      setNumber("");
    });

  const setConfig = (next: FactoryConfig) =>
    act(async () => {
      await saveFactoryConfig(next);
      await configRes.refresh();
    });

  // The server only swaps a run with a neighbour of the same priority, so the
  // arrows are bounded the same way.
  const queuedAtPriority = (priority: number) =>
    runs.filter((r) => r.status === "queued" && r.priority === priority);
  const config = configRes.data;

  return (
    <div className="mx-auto max-w-4xl space-y-6">
      <header className="flex flex-wrap items-center gap-3">
        <h1 className="text-lg font-semibold text-zinc-100">Factory</h1>
        <RefreshingIndicator active={runsRes.refreshing} />
        {config ? (
          <div className="ml-auto flex items-center gap-3 text-sm text-zinc-400">
            <ConfigNumber
              label="Builds at once"
              value={config.maxInFlight}
              min={1}
              max={MAX_IN_FLIGHT}
              onSave={(maxInFlight) => setConfig({ ...config, maxInFlight })}
            />
            <ConfigNumber
              label="Time limit (min)"
              value={config.buildTimeoutMinutes}
              min={5}
              max={24 * 60}
              onSave={(buildTimeoutMinutes) => setConfig({ ...config, buildTimeoutMinutes })}
            />
            <button
              type="button"
              className="rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600"
              disabled={busy}
              onClick={() => void setConfig({ ...config, paused: !config.paused })}
            >
              {config.paused ? "Resume" : "Pause"}
            </button>
          </div>
        ) : null}
      </header>

      <p className="text-sm text-zinc-500">
        Queue a GitHub issue and the factory builds it in a workspace of its own: acceptance
        criteria, code, checks, then a draft PR for you to review.
        {config?.paused ? " Paused: queued tickets wait until you resume." : ""}
      </p>

      <form
        className="flex flex-wrap items-end gap-2 rounded-xl border border-zinc-800 bg-zinc-900/50 p-4"
        onSubmit={(e) => {
          e.preventDefault();
          void queue();
        }}
      >
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Repo
          <select
            className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={chosenRepo}
            onChange={(e) => setRepoId(e.target.value)}
          >
            {repos.map((repo) => (
              <option key={repo.id} value={repo.id}>
                {repo.owner}/{repo.repo}
              </option>
            ))}
          </select>
        </label>
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Issue number
          <input
            inputMode="numeric"
            className="w-28 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={number}
            onChange={(e) => setNumber(e.target.value.replace(/\D/g, ""))}
            placeholder="123"
          />
        </label>
        <button
          type="submit"
          className="rounded-lg bg-indigo-600 px-3 py-1.5 text-sm text-white hover:bg-indigo-500 disabled:opacity-50"
          disabled={busy || !chosenRepo || !number}
        >
          Queue
        </button>
      </form>

      {error ? <p className="text-sm text-red-400">{error}</p> : null}
      {runsRes.error ? <p className="text-sm text-red-400">{runsRes.error}</p> : null}

      {runs.length === 0 && !runsRes.loading ? (
        <p className="text-sm text-zinc-500">Nothing queued yet.</p>
      ) : null}

      <ul className="space-y-2">
        {runs.map((run) => {
          const peers = queuedAtPriority(run.priority);
          const place = peers.indexOf(run);
          const { workspaceId } = run;
          return (
            <li key={run.id} className="rounded-xl border border-zinc-800 bg-zinc-900/50 px-4 py-3">
              <div className="flex flex-wrap items-center gap-2">
                <span className={`text-xs font-medium ${STATUS_CLASS[run.status]}`}>
                  {STATUS_LABEL[run.status]}
                </span>
                <a
                  href={run.sourceUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="text-xs text-zinc-500 hover:text-zinc-300"
                >
                  {run.repoOwner}/{run.repoName}#{run.sourceNumber}
                </a>
                <span className="min-w-0 flex-1 truncate text-sm text-zinc-100">
                  {run.sourceTitle}
                </span>
                {run.status === "queued" ? (
                  <>
                    <button
                      type="button"
                      aria-label="Move up"
                      className="px-1 text-zinc-400 hover:text-zinc-100 disabled:opacity-30"
                      disabled={busy || place <= 0}
                      onClick={() => void act(() => moveFactoryRun(run.id, "up"))}
                    >
                      ↑
                    </button>
                    <button
                      type="button"
                      aria-label="Move down"
                      className="px-1 text-zinc-400 hover:text-zinc-100 disabled:opacity-30"
                      disabled={busy || place === peers.length - 1}
                      onClick={() => void act(() => moveFactoryRun(run.id, "down"))}
                    >
                      ↓
                    </button>
                  </>
                ) : null}
                {workspaceId ? (
                  <button
                    type="button"
                    className="rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600"
                    onClick={() => onOpenWorkspace(workspaceId)}
                  >
                    Workspace
                  </button>
                ) : null}
                {run.prUrl ? (
                  <a
                    href={run.prUrl}
                    target="_blank"
                    rel="noreferrer"
                    className="rounded-lg border border-emerald-900 px-2 py-1 text-xs text-emerald-300 hover:border-emerald-700"
                  >
                    PR #{run.prNumber}
                  </a>
                ) : null}
                {run.status === "queued" || run.status === "building" ? (
                  <button
                    type="button"
                    className="rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-400 hover:border-red-800 hover:text-red-300"
                    disabled={busy}
                    onClick={() => void act(() => cancelFactoryRun(run.id))}
                  >
                    Cancel
                  </button>
                ) : null}
              </div>
              {run.error ? <p className="mt-1 text-xs text-red-400">{run.error}</p> : null}
            </li>
          );
        })}
      </ul>
    </div>
  );
}
