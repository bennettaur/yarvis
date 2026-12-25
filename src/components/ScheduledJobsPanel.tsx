import { useEffect, useRef, useState } from "react";
import { listSpecialists, type Specialist } from "../lib/agents";
import { invalidate, useCachedResource } from "../lib/resourceCache";
import {
  canRunJobNow,
  createScheduledJob,
  deleteScheduledJob,
  emptyJobInput,
  filterJobs,
  jobDraftIsDirty,
  jobInputFrom,
  jobIsRunning,
  keepJobEdits,
  listScheduledJobRuns,
  listScheduledJobs,
  runScheduledJob,
  type ScheduledJobInput,
  type ScheduledJobRun,
  type ScheduledJobStatus,
  updateScheduledJob,
} from "../lib/scheduledJobs";
import JobEditor from "./jobs/JobEditor";
import JobRowMenu from "./jobs/JobRowMenu";
import JobRunList from "./jobs/JobRunList";
import RefreshingIndicator from "./RefreshingIndicator";
import ConfirmDialog from "./review/ConfirmDialog";

/**
 * Scheduled agent jobs: the user's own prompts, on a cron schedule, run by
 * either the in-app assistant or a headless Claude Code session.
 *
 * A panel rather than a Settings section because the history is the point. The
 * jobs the app ships as code are configuration — is the nightly digest running —
 * and stay in Settings; these produce output the user comes back to read.
 */

const JOBS_KEY = "jobs:agent-jobs";
/** How often the list is read again while a job in it is running. */
const RUNNING_POLL_MS = 5000;
const runsKey = (id: string) => `jobs:agent-jobs:${id}:runs`;

/** What the editor can switch to: a saved job, or a blank one. */
type EditorTarget = { kind: "job"; id: string } | { kind: "new" };

const NO_JOBS: ScheduledJobStatus[] = [];
const NO_RUNS: ScheduledJobRun[] = [];
const NO_SPECIALISTS: Specialist[] = [];

function describeNext(status: ScheduledJobStatus): string {
  if (!status.cronValid) return "schedule not understood";
  if (!status.job.enabled) return "paused";
  if (!status.nextRunAt) return "no further runs";
  return `next ${new Date(status.nextRunAt).toLocaleString()}`;
}

export default function ScheduledJobsPanel() {
  const jobsRes = useCachedResource<ScheduledJobStatus[]>(JOBS_KEY, listScheduledJobs);
  const specialistsRes = useCachedResource<Specialist[]>("jobs:specialists", async () =>
    // A decision specialist picks an option; it can't run a job's prompt.
    (await listSpecialists()).specialists.filter((s) => s.enabled && s.kind !== "decision"),
  );
  const jobs = jobsRes.data ?? NO_JOBS;

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [draft, setDraft] = useState<ScheduledJobInput | null>(null);
  // What the editor opened with, to tell whether the draft holds edits.
  const baseline = useRef<ScheduledJobInput | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [runNotice, setRunNotice] = useState<string | null>(null);

  const [listError, setListError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  // Jobs whose Run now is waiting on its run here.
  const [startedHere, setStartedHere] = useState<ReadonlySet<string>>(new Set());
  const [menu, setMenu] = useState<{
    id: string;
    x: number;
    y: number;
    opener: HTMLElement;
  } | null>(null);
  // A switch held while the user decides whether to drop their edits.
  const [pendingSwitch, setPendingSwitch] = useState<EditorTarget | null>(null);
  const [pendingDelete, setPendingDelete] = useState<ScheduledJobStatus | null>(null);
  // The job open now, for a run, save or delete that answers after the user
  // moved on.
  const openId = useRef<string | null>(null);
  // Counts editor openings and closings, so a save that answers after the user
  // moved on leaves the editor they moved to alone.
  const editorGeneration = useRef(0);
  // The same count, as the editor's key: saving a new job keeps its fields, and
  // the focus in them, where a key of the job's id would replace them.
  const [editorKey, setEditorKey] = useState(0);
  // The job the editor's Delete is waiting on.
  const deleting = useRef<string | null>(null);

  // A run on the schedule ends without telling this page, and Run now stays off
  // until the list says it did.
  const anyRunning = jobs.some((s) => s.running);
  const refreshJobs = jobsRes.refresh;
  useEffect(() => {
    if (!anyRunning) return;
    // One read at a time: a refresh drops the answer to the one before it, so on
    // a slow link overlapping reads would never show any.
    let reading = false;
    const timer = setInterval(async () => {
      if (reading) return;
      reading = true;
      await refreshJobs();
      reading = false;
    }, RUNNING_POLL_MS);
    return () => clearInterval(timer);
  }, [anyRunning, refreshJobs]);

  const visibleJobs = filterJobs(jobs, query);
  const statusOf = (id: string) => jobs.find((s) => s.job.id === id);
  const canRunNow = (id: string) => canRunJobNow(statusOf(id), startedHere);
  const openStatus = selectedId ? statusOf(selectedId) : undefined;

  const runsRes = useCachedResource<ScheduledJobRun[]>(
    selectedId ? runsKey(selectedId) : null,
    // The key is null whenever there is no selection, so the loader only runs
    // with one — but it closes over the state, not the key, hence the guard.
    async () => (selectedId ? listScheduledJobRuns(selectedId) : []),
  );

  // The open job's history gains its result when a run on the schedule ends.
  // Order matters: `runsRes` has to let go of the old key first. Otherwise a
  // switch would load the new job's runs into the old job's entry.
  const openIsRunning = openStatus?.running ?? false;
  useEffect(() => {
    if (!selectedId || !openIsRunning) return;
    return () => invalidate(runsKey(selectedId));
  }, [selectedId, openIsRunning]);

  // `refresh` invalidates its own key first, so there is nothing to clear here.
  const reloadJobs = () => {
    setListError(null);
    return jobsRes.refresh();
  };

  /** Says which job the editor holds. Not a new opening, so the draft stays. */
  const setOpenJob = (id: string | null, input: ScheduledJobInput | null) => {
    openId.current = id;
    setSelectedId(id);
    baseline.current = input;
  };

  const openEditor = (id: string | null, input: ScheduledJobInput | null) => {
    editorGeneration.current += 1;
    setEditorKey(editorGeneration.current);
    setOpenJob(id, input);
    setDraft(input);
    setError(null);
    setRunNotice(null);
  };

  const closeEditor = () => openEditor(null, null);

  const switchTo = (to: EditorTarget) => {
    if (to.kind === "new") {
      openEditor(null, emptyJobInput());
      return;
    }
    const status = statusOf(to.id);
    if (status) openEditor(to.id, jobInputFrom(status.job));
  };

  /** Opens a job or a blank one, first asking whether to drop unsaved edits. */
  const requestSwitch = (to: EditorTarget) => {
    if (to.kind === "job" && to.id === selectedId) return;
    if (jobDraftIsDirty(draft, baseline.current)) setPendingSwitch(to);
    else switchTo(to);
  };

  const save = async () => {
    if (!draft) return;
    const generation = editorGeneration.current;
    setSaving(true);
    setError(null);
    try {
      const saved = selectedId
        ? await updateScheduledJob(selectedId, draft)
        : await createScheduledJob(draft);
      const stillOpen = generation === editorGeneration.current;
      if (stillOpen || saved.id === openId.current) {
        const input = jobInputFrom(saved);
        // What the editor holds if nothing was typed since Save: the draft sent,
        // or, for a job left and opened again meanwhile, its values before it.
        const untouched = stillOpen ? draft : (baseline.current ?? draft);
        setOpenJob(saved.id, input);
        setDraft((current) => current && keepJobEdits(current, untouched, input));
      }
      await reloadJobs();
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      if (generation === editorGeneration.current) setError(message);
      else setListError(message);
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    // A second click while it runs would report a job that is already gone.
    if (!selectedId || deleting.current === selectedId) return;
    const id = selectedId;
    deleting.current = id;
    try {
      await deleteScheduledJob(id);
      if (id === openId.current) closeEditor();
      await reloadJobs();
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      if (id === openId.current) setError(message);
      else setListError(message);
    } finally {
      if (deleting.current === id) deleting.current = null;
    }
  };

  /** Delete from the row's menu, once confirmed. The job may or may not be the open one. */
  const removeFromList = async (id: string) => {
    await deleteScheduledJob(id);
    if (id === openId.current) closeEditor();
    setPendingDelete(null);
    await reloadJobs();
  };

  // Answers only when the run ends. The notice is for the open job; a run
  // started from another row's menu reports a failed request with the list.
  const runNow = async (id: string) => {
    setStartedHere((ids) => new Set(ids).add(id));
    if (id === openId.current) setRunNotice("Running…");
    try {
      const outcome = await runScheduledJob(id);
      if (id === openId.current) {
        setRunNotice(
          outcome.status === "busy"
            ? "Already running."
            : outcome.status === "error"
              ? `Failed: ${outcome.detail ?? "no detail"}`
              : "Finished.",
        );
      }
      invalidate(runsKey(id));
      await reloadJobs();
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      if (id === openId.current) setRunNotice(message);
      else setListError(message);
    } finally {
      setStartedHere((ids) => new Set([...ids].filter((other) => other !== id)));
    }
  };

  return (
    <div className="grid gap-6 lg:grid-cols-[20rem_1fr]">
      <section className="space-y-3">
        <div className="flex items-center gap-2">
          <h2 className="text-sm font-medium uppercase tracking-wide text-zinc-500">Jobs</h2>
          <RefreshingIndicator active={jobsRes.refreshing} />
          <button
            type="button"
            className="ml-auto rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600"
            onClick={() => requestSwitch({ kind: "new" })}
          >
            New job
          </button>
        </div>
        <input
          type="search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="Search jobs"
          aria-label="Search jobs"
          className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-sm text-zinc-100 placeholder:text-zinc-600 focus:border-zinc-600 focus:outline-none"
        />
        {listError ? <p className="text-sm text-red-400">{listError}</p> : null}
        {jobsRes.error ? <p className="text-sm text-red-400">{jobsRes.error}</p> : null}
        {jobs.length === 0 && !jobsRes.loading ? (
          <p className="text-sm text-zinc-500">
            No scheduled jobs yet. A job is a prompt, a schedule, and the agent that runs it.
          </p>
        ) : null}
        {jobs.length > 0 && visibleJobs.length === 0 ? (
          <p className="text-sm text-zinc-500">No jobs match your search.</p>
        ) : null}
        <ul className="space-y-2">
          {visibleJobs.map((status) => (
            <li key={status.job.id}>
              <button
                type="button"
                className={`w-full rounded-xl border px-3 py-2 text-left ${
                  status.job.id === selectedId
                    ? "border-indigo-700 bg-indigo-950/30"
                    : "border-zinc-800 bg-zinc-900/50 hover:border-zinc-700"
                }`}
                onClick={() => requestSwitch({ kind: "job", id: status.job.id })}
                onContextMenu={(e) => {
                  e.preventDefault();
                  setMenu({
                    id: status.job.id,
                    x: e.clientX,
                    y: e.clientY,
                    opener: e.currentTarget,
                  });
                }}
              >
                <div className="flex items-center gap-2">
                  <span className="truncate text-sm text-zinc-100">{status.job.name}</span>
                  {jobIsRunning(status, startedHere) ? (
                    <span className="text-xs text-amber-400">running</span>
                  ) : status.lastRun ? (
                    <span
                      title="Result of the most recent run."
                      className={`text-xs ${
                        status.lastRun.status === "error" ? "text-red-400" : "text-emerald-400"
                      }`}
                    >
                      {status.lastRun.status}
                    </span>
                  ) : null}
                </div>
                <div className="mt-0.5 flex items-center gap-2 text-xs text-zinc-500">
                  <span>{status.job.target.kind === "yarvis" ? "Yarvis" : "Claude Code"}</span>
                  <span>·</span>
                  <span className="truncate">{describeNext(status)}</span>
                </div>
              </button>
            </li>
          ))}
        </ul>
      </section>

      <section className="space-y-4">
        {draft ? (
          <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
            <JobEditor
              key={editorKey}
              value={draft}
              specialists={specialistsRes.data ?? NO_SPECIALISTS}
              savedId={selectedId}
              saving={saving}
              error={error}
              onChange={setDraft}
              onSave={save}
              onCancel={closeEditor}
              onDelete={remove}
            />
          </div>
        ) : (
          <p className="text-sm text-zinc-500">Pick a job to see its runs, or create one.</p>
        )}

        {selectedId ? (
          <div className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
            <div className="flex items-center gap-2">
              <h2 className="text-sm font-medium uppercase tracking-wide text-zinc-500">
                Run history
              </h2>
              <RefreshingIndicator active={runsRes.refreshing} />
              <button
                type="button"
                className="ml-auto rounded-lg bg-zinc-800 px-3 py-1.5 text-sm text-zinc-100 enabled:hover:bg-zinc-700 disabled:opacity-50"
                disabled={!canRunNow(selectedId)}
                title={
                  openStatus && jobIsRunning(openStatus, startedHere)
                    ? "Already running."
                    : "Run this job now, off its schedule"
                }
                onClick={() => runNow(selectedId)}
              >
                Run now
              </button>
            </div>
            {runNotice ? <p className="text-sm text-zinc-400">{runNotice}</p> : null}
            {runsRes.error ? <p className="text-sm text-red-400">{runsRes.error}</p> : null}
            <JobRunList runs={runsRes.data ?? NO_RUNS} />
          </div>
        ) : null}
      </section>

      {menu ? (
        <JobRowMenu
          key={`${menu.id}:${menu.x}:${menu.y}`}
          x={menu.x}
          y={menu.y}
          opener={menu.opener}
          canRun={canRunNow(menu.id)}
          onRun={() => void runNow(menu.id)}
          onEdit={() => requestSwitch({ kind: "job", id: menu.id })}
          onDelete={() => setPendingDelete(statusOf(menu.id) ?? null)}
          onClose={() => setMenu(null)}
        />
      ) : null}
      {pendingSwitch ? (
        <ConfirmDialog
          title="Discard unsaved changes?"
          confirmLabel="Discard changes"
          busyLabel="Discard changes"
          cancelLabel="Keep editing"
          onConfirm={async () => {
            setPendingSwitch(null);
            switchTo(pendingSwitch);
          }}
          onClose={() => setPendingSwitch(null)}
        >
          Your edits to this job haven't been saved.
        </ConfirmDialog>
      ) : null}
      {pendingDelete ? (
        <ConfirmDialog
          title={`Delete “${pendingDelete.job.name}”?`}
          confirmLabel="Delete"
          busyLabel="Deleting…"
          onConfirm={() => removeFromList(pendingDelete.job.id)}
          onClose={() => setPendingDelete(null)}
        >
          This can't be undone.
        </ConfirmDialog>
      ) : null}
    </div>
  );
}
