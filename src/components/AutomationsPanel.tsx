import { useCallback, useEffect, useRef, useState } from "react";
import { listSpecialists, type Specialist } from "../lib/agents";
import {
  buildAutomations,
  needsPass,
  type AutomationRow as Row,
  shipsOff,
} from "../lib/automations";
import {
  createQuickTask,
  createRoutine,
  deleteRoutine,
  getHeadsDownState,
  HEADS_DOWN_CACHE_KEYS,
  listRoutines,
  listWorkStreams,
  type RoutinesResponse,
  reloadRoutines,
  setRoutineEnabled,
  updateWorkStream,
} from "../lib/headsDown";
import { requestOpenPlace } from "../lib/nav";
import { invalidate, primeCache, type Resource, useCachedResource } from "../lib/resourceCache";
import {
  canRunJobNow,
  createScheduledJob,
  deleteScheduledJob,
  emptyJobInput,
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
  setScheduledJobEnabled,
  updateScheduledJob,
  withSavedJob,
} from "../lib/scheduledJobs";
import { cancelScheduledTask, listScheduledTasks } from "../lib/scheduledTasks";
import { searchMatches } from "../lib/searchMatch";
import { useWorkspaceNames } from "../lib/workspaceMentions";
import AutomationRow from "./automations/AutomationRow";
import BuiltInJobs from "./automations/BuiltInJobs";
import ChatTaskDetail from "./automations/ChatTaskDetail";
import PassRefresh from "./automations/PassRefresh";
import RoutineDetail from "./automations/RoutineDetail";
import RoutineForm from "./automations/RoutineForm";
import { useRefreshWhenDue } from "./automations/useRefreshWhenDue";
import WatchDetail from "./automations/WatchDetail";
import WatchForm from "./automations/WatchForm";
import JobEditor from "./jobs/JobEditor";
import JobRowMenu from "./jobs/JobRowMenu";
import JobRunList from "./jobs/JobRunList";
import RefreshingIndicator from "./RefreshingIndicator";
import ConfirmDialog from "./review/ConfirmDialog";

/**
 * Everything that runs without the user, soonest first: their scheduled jobs,
 * heads-down routines and watches, and what the assistant scheduled in a chat.
 * Each source is read on its own, so one that fails says so beside the rest.
 */

const JOBS_KEY = "jobs:agent-jobs";
/** How often the list is read again while a job in it is running. */
const RUNNING_POLL_MS = 5000;
const runsKey = (id: string) => `jobs:agent-jobs:${id}:runs`;

const TASKS_KEY = "automations:chat-tasks";

const NEW_KINDS = [
  { id: "job", label: "Job", hint: "A prompt on a cron schedule. Every run's answer is kept." },
  { id: "routine", label: "Routine", hint: "Something heads-down passes keep doing for you." },
  { id: "watch", label: "Watch", hint: "One thing heads down looks for and tells you about once." },
] as const;

type NewKind = (typeof NEW_KINDS)[number]["id"];

/** What the pane beside the list can switch to: a saved job, another row, or a blank form. */
type EditorTarget =
  { kind: "job"; id: string } | { kind: "row"; key: string } | { kind: "new"; what: NewKind };

/** What the ✕ on a row does, or null for a shipped routine, which can only be turned off. */
function cancelActionOf({
  source,
}: Row): { label: string; busy: string; body: string; keep: string } | null {
  switch (source.kind) {
    case "job":
      return { label: "Delete", busy: "Deleting…", body: "This can't be undone.", keep: "Cancel" };
    case "routine":
      return source.routine.path
        ? {
            label: "Delete",
            busy: "Deleting…",
            body: `This deletes ${source.routine.path}. If it replaced a shipped routine, the shipped one comes back.`,
            keep: "Cancel",
          }
        : null;
    case "watch":
      return { label: "Drop", busy: "Dropping…", body: "It won't be checked again.", keep: "Keep" };
    case "task":
      return { label: "Cancel", busy: "Cancelling…", body: "It won't run.", keep: "Keep" };
  }
}

const NO_JOBS: ScheduledJobStatus[] = [];
const NO_RUNS: ScheduledJobRun[] = [];
const NO_SPECIALISTS: Specialist[] = [];

/** One source's failure, with a way to try only that one again. */
function LoadError({ what, resource }: { what: string; resource: Resource<unknown> }) {
  if (!resource.error) return null;
  return (
    <p className="text-sm text-red-400">
      Couldn't load {what}: {resource.error}{" "}
      <button type="button" className="underline" onClick={() => void resource.refresh()}>
        Retry
      </button>
    </p>
  );
}

export default function AutomationsPanel() {
  const jobsRes = useCachedResource<ScheduledJobStatus[]>(JOBS_KEY, listScheduledJobs);
  const specialistsRes = useCachedResource<Specialist[]>("jobs:specialists", async () =>
    // A decision specialist picks an option; it can't run a job's prompt.
    (await listSpecialists()).specialists.filter((s) => s.enabled && s.kind !== "decision"),
  );
  const jobs = jobsRes.data ?? NO_JOBS;
  const routinesRes = useCachedResource(HEADS_DOWN_CACHE_KEYS.routines, listRoutines);
  const streamsRes = useCachedResource(HEADS_DOWN_CACHE_KEYS.streams, listWorkStreams);
  const headsDownRes = useCachedResource(HEADS_DOWN_CACHE_KEYS.state, getHeadsDownState);
  const tasksRes = useCachedResource(TASKS_KEY, listScheduledTasks);
  const lists = [jobsRes, routinesRes, streamsRes, tasksRes];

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
  const [pendingCancel, setPendingCancel] = useState<Row | null>(null);
  // What asked for either of those, which gets focus back from the confirm dialog.
  const confirmOpener = useRef<HTMLElement | null>(null);
  // The row open in the pane when it isn't a job, and the kind of a blank form.
  const [openKey, setOpenKey] = useState<string | null>(null);
  const [newKind, setNewKind] = useState<NewKind | null>(null);
  // Whether the open routine or watch form has been typed in.
  const formTouched = useRef(false);
  const noteDraft = useCallback((typed: boolean) => {
    formTouched.current = typed;
  }, []);
  const pane = useRef<HTMLElement>(null);
  const newButton = useRef<HTMLButtonElement>(null);
  // What opened the pane, which gets focus back when it closes. WebKit doesn't
  // focus a pressed button, so the focused element isn't reliably it.
  const opener = useRef<HTMLElement | null>(null);
  const [reloadingFiles, setReloadingFiles] = useState(false);
  // Rows whose switch is being saved.
  const [switching, setSwitching] = useState<ReadonlySet<string>>(new Set());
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

  const refreshRoutines = routinesRes.refresh;
  const refreshStreams = streamsRes.refresh;
  const refreshHeadsDown = headsDownRes.refresh;
  const refreshTasks = tasksRes.refresh;
  /** What a heads-down pass can change. */
  const refreshPassLists = () => {
    void refreshRoutines();
    void refreshStreams();
    void refreshHeadsDown();
    void refreshTasks();
  };

  const rows = buildAutomations({
    jobs,
    jobIsRunning: (status) => jobIsRunning(status, startedHere),
    routines: routinesRes.data?.routines ?? [],
    maxRoutinesPerPass: routinesRes.data?.maxRoutinesPerPass ?? 0,
    streams: streamsRes.data ?? [],
    tasks: tasksRes.data ?? [],
    workspaceNames: useWorkspaceNames(),
    headsDown: headsDownRes.data,
  });
  useRefreshWhenDue(
    rows.map((row) => row.nextAt),
    () => {
      void refreshJobs();
      refreshPassLists();
    },
  );
  const visible = rows.filter(({ title, label, source }) =>
    searchMatches(query, [
      title,
      label,
      source.kind === "job" ? source.status.job.description : null,
      source.kind === "routine" ? source.routine.description : null,
    ]),
  );
  const on = visible.filter((row) => row.on);
  const off = visible.filter((row) => !row.on);
  const openRow = openKey ? rows.find((row) => row.key === openKey) : undefined;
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
    if (id) setNewKind(null);
  };

  const openEditor = (id: string | null, input: ScheduledJobInput | null) => {
    editorGeneration.current += 1;
    setEditorKey(editorGeneration.current);
    setOpenJob(id, input);
    setDraft(input);
    setOpenKey(null);
    setNewKind(null);
    formTouched.current = false;
    setError(null);
    setRunNotice(null);
  };

  const closeEditor = () => openEditor(null, null);

  const switchTo = (to: EditorTarget) => {
    if (to.kind === "new") {
      openEditor(null, to.what === "job" ? emptyJobInput() : null);
      setNewKind(to.what);
      return;
    }
    if (to.kind === "row") {
      openEditor(null, null);
      setOpenKey(to.key);
      return;
    }
    const status = statusOf(to.id);
    if (status) openEditor(to.id, jobInputFrom(status.job));
  };

  /** Closes the editor a save was sent from, unless the user has moved on since. */
  const closeIfStill = (generation: number) => {
    if (generation === editorGeneration.current) closeEditor();
  };

  /** Saves a blank form and closes it. Once the user has moved on, a failure shows with the list. */
  const saveForm = async (write: () => Promise<void>) => {
    const generation = editorGeneration.current;
    try {
      await write();
      closeIfStill(generation);
    } catch (e) {
      if (generation === editorGeneration.current) throw e;
      setListError(e instanceof Error ? e.message : String(e));
    }
  };

  /** Opens a row or a blank form, first asking whether to drop unsaved edits.
   *  `asked` is the control pressed, where that isn't where the pane closes to. */
  const requestSwitch = (to: EditorTarget, from?: HTMLElement, asked = from) => {
    if (to.kind === "job" && to.id === selectedId) return;
    if (to.kind === "row" && to.key === openKey) return;
    if (to.kind === "new" && to.what === newKind) return;
    if (from) opener.current = from;
    if (formTouched.current || jobDraftIsDirty(draft, baseline.current)) {
      confirmOpener.current = asked ?? null;
      setPendingSwitch(to);
    } else switchTo(to);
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
      primeCache<ScheduledJobStatus[]>(JOBS_KEY, (listed) => withSavedJob(listed ?? jobs, saved));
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

  const primeRoutines = (data: RoutinesResponse) =>
    primeCache(HEADS_DOWN_CACHE_KEYS.routines, data);

  /** The ✕ on a row, once confirmed. The row may or may not be the open one. */
  const cancelRow = async ({ key, source }: Row) => {
    const generation = editorGeneration.current;
    if (source.kind === "job") {
      const { id } = source.status.job;
      await deleteScheduledJob(id);
      if (id === openId.current) closeEditor();
    } else if (source.kind === "routine") {
      primeRoutines(await deleteRoutine(source.routine.name));
    } else if (source.kind === "watch") {
      await updateWorkStream(source.stream.id, { status: "dropped" });
    } else {
      try {
        await cancelScheduledTask(source.task.id);
      } catch (e) {
        // It may have run since the list was read.
        void tasksRes.refresh();
        throw e;
      }
    }
    if (key === openKey) closeIfStill(generation);
    setPendingCancel(null);
    if (source.kind === "job") await reloadJobs();
    if (source.kind === "watch") await streamsRes.refresh();
    if (source.kind === "task") await tasksRes.refresh();
  };

  /** Holds a row's controls while something is saved for it, and says when that fails. */
  const saveRow = async (key: string, write: () => Promise<void>) => {
    setSwitching((keys) => new Set(keys).add(key));
    setListError(null);
    try {
      await write();
    } catch (e) {
      setListError(e instanceof Error ? e.message : String(e));
    } finally {
      setSwitching((keys) => new Set([...keys].filter((other) => other !== key)));
    }
  };

  const toggleRow = ({ key, source }: Row) =>
    saveRow(key, async () => {
      if (source.kind === "job") {
        const { job } = source.status;
        const enabled = !job.enabled;
        await setScheduledJobEnabled(job.id, enabled);
        // The open editor keeps its other edits, and its own save must not undo this.
        if (job.id === openId.current) {
          if (baseline.current) baseline.current = { ...baseline.current, enabled };
          setDraft((current) => current && { ...current, enabled });
        }
        await reloadJobs();
      } else if (source.kind === "routine") {
        primeRoutines(await setRoutineEnabled(source.routine.name, !source.routine.enabled));
      } else if (source.kind === "watch") {
        await updateWorkStream(source.stream.id, { paused: source.stream.pausedAt === null });
        await streamsRes.refresh();
      }
    });

  const finishWatch = (key: string, id: string) => {
    const generation = editorGeneration.current;
    return saveRow(key, async () => {
      await updateWorkStream(id, { status: "done" });
      closeIfStill(generation);
      await streamsRes.refresh();
    });
  };

  const reloadRoutineFiles = async () => {
    setReloadingFiles(true);
    setListError(null);
    try {
      primeRoutines(await reloadRoutines());
    } catch (e) {
      setListError(e instanceof Error ? e.message : String(e));
    } finally {
      setReloadingFiles(false);
    }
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

  const paneOpen = draft !== null || newKind !== null || openRow !== undefined;
  // biome-ignore lint/correctness/useExhaustiveDependencies: editorKey changes when the pane opens something else
  useEffect(() => {
    if (paneOpen) {
      if (!pane.current?.contains(document.activeElement)) pane.current?.focus();
      return;
    }
    // Focus the closed pane held falls to the body. Anywhere else, the user put it there.
    if (!opener.current || document.activeElement !== document.body) return;
    (opener.current.isConnected ? opener.current : newButton.current)?.focus();
    opener.current = null;
  }, [paneOpen, editorKey]);

  const cancelAction = pendingCancel && cancelActionOf(pendingCancel);
  const loading = lists.some((list) => list.loading);
  const waitsForHeadsDown = headsDownRes.data?.run === null && on.some(needsPass);

  const renderRows = (shown: Row[]) => (
    <ul className="@container divide-y divide-zinc-800 rounded-lg border border-zinc-800 bg-zinc-900/50">
      {shown.map((row) => {
        const jobId = row.source.kind === "job" ? row.source.status.job.id : null;
        return (
          <AutomationRow
            key={row.key}
            row={row}
            open={jobId ? jobId === selectedId : row.key === openKey}
            busy={switching.has(row.key)}
            note={
              row.source.kind === "routine" && shipsOff(row.source.routine)
                ? row.source.routine.description
                : undefined
            }
            cancelLabel={cancelActionOf(row)?.label ?? null}
            onOpen={(e) =>
              requestSwitch(
                jobId ? { kind: "job", id: jobId } : { kind: "row", key: row.key },
                e.currentTarget,
              )
            }
            onToggle={row.source.kind === "task" ? undefined : () => void toggleRow(row)}
            onCancel={(e) => {
              confirmOpener.current = e.currentTarget;
              setPendingCancel(row);
            }}
            onContextMenu={
              jobId
                ? (e) => {
                    e.preventDefault();
                    setMenu({ id: jobId, x: e.clientX, y: e.clientY, opener: e.currentTarget });
                  }
                : undefined
            }
          />
        );
      })}
    </ul>
  );

  return (
    <div className={paneOpen ? "grid gap-6 lg:grid-cols-2" : ""}>
      <PassRefresh onChanged={refreshPassLists} />
      <section className="min-w-0 space-y-3">
        <div className="flex items-center gap-2">
          <h2 className="text-sm font-medium uppercase tracking-wide text-zinc-500">Automations</h2>
          <RefreshingIndicator active={lists.some((list) => list.refreshing)} />
          <button
            ref={newButton}
            type="button"
            className="ml-auto rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600"
            onClick={(e) => requestSwitch({ kind: "new", what: "job" }, e.currentTarget)}
          >
            New
          </button>
        </div>
        <input
          type="search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="Search automations"
          aria-label="Search automations"
          className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-sm text-zinc-100 placeholder:text-zinc-600 focus:border-zinc-600 focus:outline-none"
        />
        {listError ? <p className="text-sm text-red-400">{listError}</p> : null}
        <LoadError what="scheduled jobs" resource={jobsRes} />
        <LoadError what="routines" resource={routinesRes} />
        <LoadError what="watches" resource={streamsRes} />
        <LoadError what="chat tasks" resource={tasksRes} />
        <LoadError what="when heads down runs next" resource={headsDownRes} />
        {waitsForHeadsDown ? (
          <p className="text-sm text-amber-300">
            Heads down is off, so routines and watches won't run.{" "}
            <button
              type="button"
              className="underline"
              onClick={() => requestOpenPlace({ kind: "tab", tab: "heads-down" })}
            >
              Open Heads down
            </button>
          </p>
        ) : null}
        {rows.length === 0 && !loading && lists.every((list) => !list.error) ? (
          <p className="text-sm text-zinc-500">Nothing is scheduled yet.</p>
        ) : null}
        {rows.length > 0 && visible.length === 0 ? (
          <p className="text-sm text-zinc-500">Nothing matches your search.</p>
        ) : null}
        {on.length > 0 ? renderRows(on) : null}
        {loading ? <p className="text-sm text-zinc-500">Loading…</p> : null}
        {off.length > 0 ? (
          <details open={query !== "" || undefined}>
            <summary className="mb-2 cursor-pointer text-xs text-zinc-500">
              Off ({off.length})
            </summary>
            {off.some((row) => row.source.kind === "routine" && shipsOff(row.source.routine)) ? (
              <p className="mb-2 text-xs text-zinc-500">
                Most shipped routines start off because they need setup or reach other people. Open
                one to read what it needs before you turn it on.
              </p>
            ) : null}
            {renderRows(off)}
          </details>
        ) : null}
        {routinesRes.data?.problems.map((problem) => (
          <p key={problem.path} className="break-words text-xs text-red-400">
            {problem.path}: {problem.message}
          </p>
        ))}
        {routinesRes.data ? (
          <p className="break-words text-xs text-zinc-500">
            Routines are files in <span className="font-mono">{routinesRes.data.userDir}</span>.{" "}
            <button
              type="button"
              disabled={reloadingFiles}
              className="underline hover:text-zinc-300 disabled:opacity-50"
              onClick={() => void reloadRoutineFiles()}
            >
              Reload files
            </button>
          </p>
        ) : null}
        <BuiltInJobs />
      </section>

      {paneOpen ? (
        <section
          ref={pane}
          tabIndex={-1}
          aria-label="Details"
          className="min-w-0 space-y-4 outline-none max-lg:order-first lg:sticky lg:top-0 lg:max-h-[calc(100vh-3rem)] lg:self-start lg:overflow-y-auto"
        >
          {newKind ? (
            <fieldset className="space-y-1 text-sm text-zinc-300">
              <legend className="sr-only">Kind</legend>
              <div className="flex gap-4">
                {NEW_KINDS.map(({ id, label }) => (
                  <label key={id} className="flex items-center gap-2">
                    <input
                      type="radio"
                      name="automation-kind"
                      checked={newKind === id}
                      onChange={(e) =>
                        requestSwitch({ kind: "new", what: id }, undefined, e.currentTarget)
                      }
                    />
                    {label}
                  </label>
                ))}
              </div>
              <p className="text-xs text-zinc-500">
                {NEW_KINDS.find(({ id }) => id === newKind)?.hint}
              </p>
            </fieldset>
          ) : null}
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
          ) : null}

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
          {newKind === "routine" || newKind === "watch" ? (
            <div
              className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5"
              onChange={() => {
                formTouched.current = true;
              }}
            >
              {newKind === "routine" ? (
                <RoutineForm
                  onSave={(routine) =>
                    saveForm(async () => primeRoutines(await createRoutine(routine)))
                  }
                  onCancel={closeEditor}
                />
              ) : (
                <WatchForm
                  onSave={(title, focus) =>
                    saveForm(async () => {
                      await createQuickTask({
                        kind: "watch",
                        title,
                        focus,
                        priority: "medium",
                        links: [],
                      });
                      void streamsRes.refresh();
                    })
                  }
                  onCancel={closeEditor}
                />
              )}
            </div>
          ) : null}

          {openRow ? (
            <div className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
              <div className="flex items-start gap-3">
                <h2 className="min-w-0 flex-1 break-words text-sm font-medium text-zinc-100">
                  {openRow.title}
                </h2>
                <button
                  type="button"
                  className="text-sm text-zinc-400 hover:text-zinc-200"
                  onClick={closeEditor}
                >
                  Close
                </button>
              </div>
              {openRow.source.kind === "routine" ? (
                <RoutineDetail routine={openRow.source.routine} />
              ) : openRow.source.kind === "watch" ? (
                <WatchDetail
                  key={openRow.key}
                  stream={openRow.source.stream}
                  busy={switching.has(openRow.key)}
                  onDone={() => {
                    if (openRow.source.kind === "watch")
                      void finishWatch(openRow.key, openRow.source.stream.id);
                  }}
                  onChanged={() => void streamsRes.refresh()}
                  onDraft={noteDraft}
                />
              ) : openRow.source.kind === "task" ? (
                <ChatTaskDetail task={openRow.source.task} />
              ) : null}
            </div>
          ) : null}
        </section>
      ) : null}

      {menu ? (
        <JobRowMenu
          key={`${menu.id}:${menu.x}:${menu.y}`}
          x={menu.x}
          y={menu.y}
          opener={menu.opener}
          canRun={canRunNow(menu.id)}
          onRun={() => void runNow(menu.id)}
          onEdit={() => requestSwitch({ kind: "job", id: menu.id }, menu.opener)}
          onDelete={() => {
            confirmOpener.current = menu.opener;
            setPendingCancel(
              rows.find((r) => r.source.kind === "job" && r.source.status.job.id === menu.id) ??
                null,
            );
          }}
          onClose={() => setMenu(null)}
        />
      ) : null}
      {pendingSwitch ? (
        <ConfirmDialog
          title="Discard unsaved changes?"
          confirmLabel="Discard changes"
          busyLabel="Discard changes"
          cancelLabel="Keep editing"
          opener={confirmOpener.current}
          onConfirm={async () => {
            setPendingSwitch(null);
            switchTo(pendingSwitch);
          }}
          onClose={() => setPendingSwitch(null)}
        >
          What you typed hasn't been saved.
        </ConfirmDialog>
      ) : null}
      {pendingCancel && cancelAction ? (
        <ConfirmDialog
          title={`${cancelAction.label} “${pendingCancel.title}”?`}
          confirmLabel={cancelAction.label}
          busyLabel={cancelAction.busy}
          cancelLabel={cancelAction.keep}
          opener={confirmOpener.current}
          onConfirm={() => cancelRow(pendingCancel)}
          onClose={() => setPendingCancel(null)}
        >
          {cancelAction.body}
        </ConfirmDialog>
      ) : null}
    </div>
  );
}
