import { useEffect, useRef, useState } from "react";
import {
  enqueueFactoryRun,
  FACTORY_CACHE_KEYS,
  type FactoryConfig,
  type FactoryRequest,
  type FactoryRun,
  type FactoryTiming,
  getFactoryConfig,
  getFactoryTiming,
  listFactoryRequests,
  listFactoryRuns,
  moveFactoryRun,
  pastBuilds,
  saveFactoryConfig,
} from "../../lib/factory";
import { listRepos, type Repo } from "../../lib/repos";
import { useCachedResource } from "../../lib/resourceCache";
import { type FactoryLine, getSettings, type Settings } from "../../lib/settings";
import RefreshingIndicator from "../RefreshingIndicator";
import { errorText, NO_REQUESTS, NO_SLOW } from "./board";
import FactoryBoard from "./FactoryBoard";
import FactoryRequests from "./FactoryRequests";
import FactoryRunPage from "./FactoryRunPage";
import FeedSkips from "./FeedSkips";
import ShapingRunPage from "./ShapingRunPage";
import ShapingSection from "./ShapingSection";
import StageTimes from "./StageTimes";

/**
 * The Factory page: the form that queues a ticket, the requests waiting on
 * the user, and the board of runs by line and stage. Opening a run shows its
 * page. The server runs everything; this page queues, reorders and shows.
 */

/** Builds finish on the server's minute tick, so the board re-reads on its own. */
const POLL_MS = 10_000;

const NO_RUNS: FactoryRun[] = [];
const NO_REPOS: Repo[] = [];
const NO_LINES: FactoryLine[] = [];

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
  /** Answers whether the number was saved. */
  onSave: (value: number) => Promise<boolean>;
}) {
  const [draft, setDraft] = useState(String(value));
  const lastSaved = useRef(value);
  // A number being typed stays when a reload brings a different saved one.
  useEffect(() => {
    const previous = String(lastSaved.current);
    lastSaved.current = value;
    setDraft((typed) => (typed === previous ? String(value) : typed));
  }, [value]);
  const commit = async () => {
    const next = Number(draft);
    if (Number.isInteger(next) && next >= min && next <= max && next !== value) {
      // Show the number as it is saved, so a typed "090" becomes "90".
      setDraft(String(next));
      if (await onSave(next)) return;
      // Go back to the saved number, unless another was typed meanwhile.
      setDraft((typed) => (typed === String(next) ? String(lastSaved.current) : typed));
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
        onBlur={() => void commit()}
        onKeyDown={(e) => {
          if (e.key === "Enter") void commit();
        }}
      />
    </label>
  );
}

export default function FactoryPanel({
  onOpenWorkspace,
  onOpenHeadsDown,
  requestedRunId,
  onRequestConsumed,
}: {
  onOpenWorkspace: (workspaceId: string) => void;
  /** Opens the Heads down page, where a run's ship stream is. */
  onOpenHeadsDown: () => void;
  /** A run to open, from a bell item. */
  requestedRunId?: string | null;
  onRequestConsumed?: () => void;
}) {
  const runsRes = useCachedResource<FactoryRun[]>(FACTORY_CACHE_KEYS.runs, listFactoryRuns);
  const requestsRes = useCachedResource<FactoryRequest[]>(
    FACTORY_CACHE_KEYS.requests,
    listFactoryRequests,
  );
  const timingRes = useCachedResource<FactoryTiming>(FACTORY_CACHE_KEYS.timing, getFactoryTiming);
  const configRes = useCachedResource<FactoryConfig>(FACTORY_CACHE_KEYS.config, getFactoryConfig);
  const reposRes = useCachedResource<Repo[]>(FACTORY_CACHE_KEYS.repos, listRepos);
  const settingsRes = useCachedResource<Settings>(FACTORY_CACHE_KEYS.settings, getSettings);
  const runs = runsRes.data ?? NO_RUNS;
  const requests = requestsRes.data ?? NO_REQUESTS;
  const [openRunId, setOpenRunId] = useState<string | null>(null);
  const [openShapingId, setOpenShapingId] = useState<string | null>(null);

  useEffect(() => {
    if (!requestedRunId) return;
    setOpenShapingId(null);
    setOpenRunId(requestedRunId);
    onRequestConsumed?.();
  }, [requestedRunId, onRequestConsumed]);
  const repos = reposRes.data ?? NO_REPOS;
  const lines = settingsRes.data?.factoryLines ?? NO_LINES;
  const warningAt = settingsRes.data?.factoryInFlightWarning ?? null;

  const [lineId, setLineId] = useState("");
  const [repoId, setRepoId] = useState("");
  const [kind, setKind] = useState<"issue" | "description">("issue");
  const [number, setNumber] = useState("");
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const { refresh } = runsRes;
  const { refresh: refreshTiming } = timingRes;
  // The run page polls its own run, and refreshes the list after an action.
  useEffect(() => {
    if (openRunId) return;
    const timer = setInterval(() => {
      void refresh();
      void refreshTiming();
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [refresh, refreshTiming, openRunId]);

  // Until the user picks, the form queues on the first line, for the first of
  // that line's repos. A line only builds in its own repos, so the repo list
  // follows the line.
  const chosenLine = lines.find((l) => l.id === lineId) ?? lines[0];
  const lineRepos = chosenLine ? repos.filter((r) => chosenLine.repos.includes(r.id)) : NO_REPOS;
  const chosenRepo = lineRepos.find((r) => r.id === repoId)?.id ?? lineRepos[0]?.id ?? "";

  const building = runs.filter((r) => r.status === "building" && !pastBuilds(r));
  const buildingOn = (id: string) => building.filter((r) => r.lineId === id).length;
  const overWarning = warningAt !== null && building.length > warningAt;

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
      if (!chosenLine) return;
      const source = kind === "issue" ? { number: Number(number) } : { title, description };
      await enqueueFactoryRun({ lineId: chosenLine.id, repoId: chosenRepo, ...source });
      setNumber("");
      setTitle("");
      setDescription("");
    });
  const canQueue = kind === "issue" ? number !== "" : title.trim() !== "";

  /** Answers whether the config was saved. */
  const setConfig = async (next: FactoryConfig) => {
    let saved = false;
    await act(async () => {
      try {
        await saveFactoryConfig(next);
        saved = true;
      } finally {
        // After an error too, since the server may still have saved it.
        await configRes.refresh();
      }
    });
    return saved;
  };

  const config = configRes.data;

  if (openRunId) {
    return (
      <FactoryRunPage
        runId={openRunId}
        onBack={() => setOpenRunId(null)}
        onOpenWorkspace={onOpenWorkspace}
        onOpenHeadsDown={onOpenHeadsDown}
        onChanged={() => Promise.all([refresh(), requestsRes.refresh()])}
      />
    );
  }

  if (openShapingId) {
    return (
      <ShapingRunPage
        runId={openShapingId}
        onBack={() => setOpenShapingId(null)}
        onOpenWorkspace={onOpenWorkspace}
        onOpenBuild={setOpenRunId}
      />
    );
  }

  return (
    <div className="mx-auto max-w-4xl space-y-6">
      <header className="flex flex-wrap items-center gap-3">
        <h1 className="text-lg font-semibold text-zinc-100">Factory</h1>
        <RefreshingIndicator active={runsRes.refreshing} />
        {config ? (
          <div className="ml-auto flex items-center gap-3 text-sm text-zinc-400">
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
              {config.paused ? "Resume factory" : "Pause factory"}
            </button>
          </div>
        ) : null}
      </header>

      <ShapingSection onOpen={setOpenShapingId} />

      <p className="text-sm text-zinc-500">
        Queue a GitHub issue, or describe work that has no issue, and the factory builds it: a
        planner writes acceptance criteria, your line approves them or asks you to, then a builder
        writes the code in a workspace of its own and opens a draft PR. A PR reviewer checks it
        against the criteria and sends fixes back, then a ship stream carries it. It stays a draft
        until you mark it ready and merge it, unless its line merges its own PRs.
        {config?.paused ? " Paused: queued tickets wait until you resume." : ""}
      </p>

      {lines.length > 0 ? (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-zinc-400">
          <span className={overWarning ? "font-medium text-amber-400" : "text-zinc-300"}>
            {building.length} building
            {warningAt !== null ? ` (warning past ${warningAt})` : ""}
          </span>
          {lines.map((line) => {
            const count = buildingOn(line.id);
            const over = count > line.inFlight.limit;
            return (
              <span key={line.id} className={over ? "text-amber-400" : undefined}>
                {line.name}: {count}/{line.inFlight.limit}
                {line.inFlight.mode === "warn" ? " (warn)" : ""}
              </span>
            );
          })}
        </div>
      ) : settingsRes.data ? (
        <p className="text-sm text-amber-400">
          Add a factory line in Settings → Repositories → Factory lines before queueing. A line says
          which repos it builds in, with which harness, and how many at once.
        </p>
      ) : null}

      <form
        className="flex flex-wrap items-end gap-2 rounded-xl border border-zinc-800 bg-zinc-900/50 p-4"
        onSubmit={(e) => {
          e.preventDefault();
          void queue();
        }}
      >
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Line
          <select
            className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={chosenLine?.id ?? ""}
            onChange={(e) => setLineId(e.target.value)}
          >
            {lines.map((line) => (
              <option key={line.id} value={line.id}>
                {line.name}
              </option>
            ))}
          </select>
        </label>
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Repo
          <select
            className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={chosenRepo}
            onChange={(e) => setRepoId(e.target.value)}
          >
            {lineRepos.map((repo) => (
              <option key={repo.id} value={repo.id}>
                {repo.owner}/{repo.repo}
              </option>
            ))}
          </select>
        </label>
        <label className="flex flex-col gap-1 text-xs text-zinc-400">
          Ticket
          <select
            className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
            value={kind}
            onChange={(e) => setKind(e.target.value === "description" ? "description" : "issue")}
          >
            <option value="issue">GitHub issue</option>
            <option value="description">Description</option>
          </select>
        </label>
        {kind === "issue" ? (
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
        ) : (
          <label className="flex min-w-48 flex-1 flex-col gap-1 text-xs text-zinc-400">
            Title
            <input
              className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
              value={title}
              maxLength={256}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="What to build"
            />
          </label>
        )}
        <button
          type="submit"
          className="rounded-lg bg-indigo-600 px-3 py-1.5 text-sm text-white hover:bg-indigo-500 disabled:opacity-50"
          disabled={busy || !chosenLine || !chosenRepo || !canQueue}
        >
          Queue
        </button>
        {kind === "description" ? (
          <label className="flex basis-full flex-col gap-1 text-xs text-zinc-400">
            Description
            <textarea
              className="min-h-24 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
              value={description}
              maxLength={65536}
              onChange={(e) => setDescription(e.target.value)}
              placeholder="What it should do, and how you'll know it works"
            />
            <span className="text-zinc-500">
              On a repo that isn't private, the title and the plan written from it are public once
              the PR opens.
            </span>
          </label>
        ) : null}
      </form>

      <FactoryRequests onAnswered={refresh} />

      {error ? <p className="text-sm text-red-400">{error}</p> : null}
      {runsRes.error ? <p className="text-sm text-red-400">{runsRes.error}</p> : null}

      {runs.length === 0 && !runsRes.loading ? (
        <p className="text-sm text-zinc-500">Nothing queued yet.</p>
      ) : null}

      <FactoryBoard
        runs={runs}
        lines={lines}
        requests={requests}
        slow={timingRes.data?.slow ?? NO_SLOW}
        busy={busy}
        onOpen={setOpenRunId}
        onMove={(id, direction) => void act(() => moveFactoryRun(id, direction))}
      />

      <StageTimes stages={timingRes.data?.stages ?? []} />

      <FeedSkips lines={lines} />
    </div>
  );
}
