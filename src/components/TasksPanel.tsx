import { useCallback, useMemo, useState } from "react";
import { localDay } from "../lib/localDay";
import { requestNewWorkspace } from "../lib/nav";
import { useCachedResource } from "../lib/resourceCache";
import {
  completeTask,
  createTask,
  deleteTask,
  listTasks,
  type Task,
  type TaskOwner,
  type TaskPriority,
  type TaskStage,
  updateTask,
} from "../lib/tasks";
import { useWip } from "../lib/useWip";
import type { WipItem } from "../lib/wip";
import LoadingIndicator from "./LoadingIndicator";
import RefreshingIndicator from "./RefreshingIndicator";
import WipList from "./WipList";

/** How many finished tasks the Done section shows for each owner. */
const DONE_LIMIT = 30;

/** Whose tasks the panel shows. */
type OwnerFilter = "mine" | "yarvis" | "all";

const OWNER_FILTERS: { key: OwnerFilter; label: string }[] = [
  { key: "mine", label: "Mine" },
  { key: "yarvis", label: "Yarvis" },
  { key: "all", label: "All" },
];

const STAGE_LABEL: Record<TaskStage, string> = {
  in_progress: "In progress",
  blocked: "Blocked",
  wont_do: "Won't do",
};

const STAGE_COLOR: Record<TaskStage, string> = {
  in_progress: "bg-indigo-900 text-indigo-200",
  blocked: "bg-amber-900 text-amber-200",
  wont_do: "bg-zinc-800 text-zinc-500",
};

const PRIORITY_COLOR: Record<TaskPriority, string> = {
  urgent: "text-red-400",
  high: "text-amber-400",
  medium: "text-zinc-400",
  low: "text-zinc-600",
};

/** Stable identity so an unloaded resource doesn't re-render the sections. */
const NO_TASKS: Task[] = [];

/** One owner's open and recently finished tasks; nothing is loaded when `shown` is false. */
function useOwnerTasks(owner: TaskOwner, shown: boolean) {
  const open = useCachedResource<Task[]>(shown ? `tasks:open:${owner}` : null, () =>
    listTasks({ status: "open", owner }),
  );
  const done = useCachedResource<Task[]>(shown ? `tasks:done:${owner}` : null, () =>
    listTasks({ status: "done", owner, limit: DONE_LIMIT }),
  );
  const { refresh: refreshOpen } = open;
  const { refresh: refreshDone } = done;
  const refresh = useCallback(async () => {
    if (shown) await Promise.all([refreshOpen(), refreshDone()]);
  }, [shown, refreshOpen, refreshDone]);
  return {
    open: open.data ?? NO_TASKS,
    done: done.data ?? NO_TASKS,
    loading: open.loading,
    refreshing: open.refreshing || done.refreshing,
    error: open.error ?? done.error,
    refresh,
  };
}

/** Friendly date label for a task's target date, relative to today. */
function describeDate(target: string): string {
  const today = localDay();
  if (target === today) return "Today";
  const t = new Date(`${target}T00:00:00`);
  const now = new Date(`${today}T00:00:00`);
  const diff = Math.round((t.getTime() - now.getTime()) / 86_400_000);
  if (diff === 1) return "Tomorrow";
  if (diff === -1) return "Yesterday";
  if (diff > 1 && diff < 7) return t.toLocaleDateString(undefined, { weekday: "long" });
  if (diff < 0) return `${-diff}d ago`;
  return t.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function isOverdue(target: string | null): boolean {
  if (!target) return false;
  return target < localDay();
}

export interface TaskGroups {
  overdue: Task[];
  today: Task[];
  /** Daily tasks dated after today. */
  upcoming: Task[];
  /** Weekly tasks and undated daily ones, unless overdue. */
  weekly: Task[];
  /**
   * What coding agents added, whatever its date, so a busy agent can't bury
   * what the user planned.
   */
  fromAgents: Task[];
}

/**
 * Sorts open tasks into the panel's groups. Every task lands in exactly one, so
 * none drops off the panel. A daily task dated after today, which the
 * assistant's tools can create, goes under Upcoming.
 */
export function groupTasks(tasks: Task[], todayDate: string): TaskGroups {
  const groups: TaskGroups = {
    overdue: [],
    today: [],
    upcoming: [],
    weekly: [],
    fromAgents: [],
  };
  for (const task of tasks) {
    if (task.reporter === "agent") groups.fromAgents.push(task);
    else if (task.targetDate && task.targetDate < todayDate) groups.overdue.push(task);
    else if (task.scope === "weekly" || !task.targetDate) groups.weekly.push(task);
    else if (task.targetDate === todayDate) groups.today.push(task);
    else groups.upcoming.push(task);
  }
  return groups;
}

/**
 * The name to suggest for a task's workspace. It heads the instructions the
 * workspace's sessions load, so an agent's title stays out of it.
 */
function workspaceNameFor(task: Task): string {
  return task.reporter === "agent" ? `Task ${task.id.slice(0, 8)}` : task.title;
}

interface TaskActions {
  onComplete: (id: string) => void;
  onReopen: (id: string) => void;
  onDelete: (id: string) => void;
}

/** Who added a task, when it wasn't the user. */
function reporterLabel(task: Task): string | null {
  if (task.owner === "yarvis" || task.reporter === "user") return null;
  if (task.reporter === "yarvis") return "Added by Yarvis";
  return `Added by ${task.reporterName ?? "a coding agent"}`;
}

/** The line under a title, and the last few notes of its progress log. */
function TaskDetails({ task }: { task: Task }) {
  // The user knows what their own notes say; someone else's need reading.
  const notes = task.reporter === "user" ? null : task.notes;
  const parts = [
    task.priority && (
      <span key="priority" className={PRIORITY_COLOR[task.priority]}>
        {task.priority}
      </span>
    ),
    task.dueAt && <span key="due">due {new Date(task.dueAt).toLocaleDateString()}</span>,
    reporterLabel(task) && <span key="reporter">{reporterLabel(task)}</span>,
    notes && (
      <span key="notes" className="line-clamp-2" title={notes}>
        {notes}
      </span>
    ),
  ].filter(Boolean);
  // What a blocked task is waiting on is in its latest notes.
  const progress = task.status === "open" ? task.progress.slice(-3) : [];
  if (parts.length === 0 && progress.length === 0) return null;
  return (
    <div className="mt-0.5 space-y-0.5 text-xs text-zinc-500">
      {parts.length > 0 && <div className="flex flex-wrap gap-x-2">{parts}</div>}
      {progress.map((note) => (
        <p key={`${note.at}:${note.text}`} className="break-words">
          {new Date(note.at).toLocaleDateString()} — {note.text}
        </p>
      ))}
    </div>
  );
}

function TaskRow({
  task,
  showOwner,
  onComplete,
  onReopen,
  onDelete,
}: { task: Task; showOwner?: boolean } & TaskActions) {
  const done = task.status === "done";
  const overdue = !done && isOverdue(task.targetDate);
  const canWorkOn = !done && task.owner === "user";
  return (
    <li className="group flex items-start gap-3 rounded-md px-2 py-2 transition-colors hover:bg-zinc-800/40">
      <button
        type="button"
        onClick={() => (done ? onReopen(task.id) : onComplete(task.id))}
        aria-label={done ? "Reopen task" : "Mark complete"}
        title={done ? "Reopen" : undefined}
        className={`flex h-5 w-5 shrink-0 items-center justify-center rounded-full border transition-colors ${
          done
            ? "border-emerald-500 bg-emerald-500/20 text-emerald-300"
            : "border-zinc-600 text-transparent hover:border-indigo-400 hover:text-indigo-300"
        }`}
      >
        <svg viewBox="0 0 16 16" className="h-3 w-3" aria-hidden="true">
          <path
            d="M3.5 8.5l3 3 6-6"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </button>
      <div className="min-w-0 flex-1">
        <p
          className={`truncate text-sm ${done ? "text-zinc-500 line-through" : "text-zinc-100"}`}
          title={task.title}
        >
          {task.title}
        </p>
        <TaskDetails task={task} />
      </div>
      {showOwner && (
        <span className="shrink-0 rounded bg-zinc-800 px-1.5 py-0.5 text-xs text-zinc-400">
          {task.owner === "yarvis" ? "Yarvis" : "Mine"}
        </span>
      )}
      {task.stage && (
        <span className={`shrink-0 rounded px-1.5 py-0.5 text-xs ${STAGE_COLOR[task.stage]}`}>
          {STAGE_LABEL[task.stage]}
        </span>
      )}
      {task.targetDate && (
        <span
          className={`shrink-0 rounded px-1.5 py-0.5 text-xs ${
            overdue
              ? "bg-red-900/40 text-red-200"
              : task.targetDate === localDay()
                ? "bg-indigo-900/40 text-indigo-200"
                : "bg-zinc-800 text-zinc-400"
          }`}
        >
          {describeDate(task.targetDate)}
        </span>
      )}
      {canWorkOn && (
        <>
          <button
            type="button"
            onClick={() => requestNewWorkspace({ name: workspaceNameFor(task), taskId: task.id })}
            aria-label="Create workspace for this task"
            title="Create workspace"
            className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-zinc-500 opacity-0 transition-opacity hover:text-indigo-300 focus:opacity-100 group-hover:opacity-100"
          >
            <svg viewBox="0 0 16 16" className="h-3.5 w-3.5" aria-hidden="true">
              <path
                d="M2 4a1 1 0 0 1 1-1h4l1.5 1.5H13a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V4Z"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.5"
                strokeLinejoin="round"
              />
              <path
                d="M8 7v4M6 9h4"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.5"
                strokeLinecap="round"
              />
            </svg>
          </button>
          <button
            type="button"
            onClick={() =>
              requestNewWorkspace({
                name: workspaceNameFor(task),
                taskId: task.id,
                startWork: true,
              })
            }
            aria-label="Start work on this task"
            title="Start work"
            className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-zinc-500 opacity-0 transition-opacity hover:text-indigo-300 focus:opacity-100 group-hover:opacity-100"
          >
            <svg viewBox="0 0 16 16" className="h-3.5 w-3.5" aria-hidden="true">
              <path d="M5 3.5v9l7-4.5-7-4.5Z" fill="currentColor" />
            </svg>
          </button>
        </>
      )}
      <button
        type="button"
        onClick={() => onDelete(task.id)}
        aria-label="Delete task"
        className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-zinc-600 opacity-0 transition-opacity hover:text-red-400 focus:opacity-100 group-hover:opacity-100"
      >
        <svg viewBox="0 0 16 16" className="h-3.5 w-3.5" aria-hidden="true">
          <path
            d="M4 4l8 8M12 4l-8 8"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
          />
        </svg>
      </button>
    </li>
  );
}

function TaskGroup({
  title,
  caption,
  tasks,
  showOwner,
  actions,
  accent,
}: {
  title: string;
  caption?: string;
  tasks: Task[];
  showOwner?: boolean;
  actions: TaskActions;
  accent: "indigo" | "violet" | "emerald" | "zinc";
}) {
  const accentBar: Record<typeof accent, string> = {
    indigo: "bg-indigo-500",
    violet: "bg-violet-500",
    emerald: "bg-emerald-500",
    zinc: "bg-zinc-600",
  };
  return (
    <section className="overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900/50">
      <header className="flex items-center gap-3 border-b border-zinc-800 px-5 py-3">
        <span aria-hidden="true" className={`h-5 w-1 rounded-full ${accentBar[accent]}`} />
        <div className="min-w-0 flex-1">
          <h2 className="text-sm font-semibold text-zinc-100">{title}</h2>
          {caption && <p className="text-xs text-zinc-500">{caption}</p>}
        </div>
        <span className="rounded-full bg-zinc-800 px-2 py-0.5 text-xs text-zinc-400">
          {tasks.length}
        </span>
      </header>
      {tasks.length === 0 ? (
        <p className="px-5 py-4 text-sm text-zinc-600">Nothing here yet.</p>
      ) : (
        <ul className="divide-y divide-zinc-800/60 px-2 py-1">
          {tasks.map((t) => (
            <TaskRow key={t.id} task={t} showOwner={showOwner} {...actions} />
          ))}
        </ul>
      )}
    </section>
  );
}

/**
 * The attention bar's In progress list without the tasks, which have groups of
 * their own on this page.
 */
function InProgressSection({ onOpen }: { onOpen: (item: WipItem) => void }) {
  const { wip, unavailable, error, loading, refresh } = useWip(true);
  // A task can hold the workspace linked to it, which still belongs here.
  const items = wip
    .flatMap((item) => (item.source === "task" ? (item.related ?? []) : [item]))
    .map((item) => ({ ...item, related: item.related?.filter((r) => r.source !== "task") }));
  if (items.length === 0 && unavailable.length === 0 && !error) return null;

  return (
    <section className="overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900/50">
      <header className="flex items-center gap-3 border-b border-zinc-800 px-5 py-3">
        <span aria-hidden="true" className="h-5 w-1 rounded-full bg-zinc-600" />
        <div className="min-w-0 flex-1">
          <h2 className="text-sm font-semibold text-zinc-100">In progress</h2>
          <p className="text-xs text-zinc-500">
            Pull requests, tickets and workspaces you have open
          </p>
        </div>
        <span className="rounded-full bg-zinc-800 px-2 py-0.5 text-xs text-zinc-400">
          {items.length}
        </span>
      </header>
      <WipList
        items={items}
        unavailable={unavailable}
        error={error}
        refreshing={loading}
        onOpen={onOpen}
        onRefresh={refresh}
      />
    </section>
  );
}

export default function TasksPanel({
  onOpenWip,
}: {
  /** Opens an in-progress item. Without it, as in an Omni widget, only tasks show. */
  onOpenWip?: (item: WipItem) => void;
}) {
  const [title, setTitle] = useState("");
  const [scope, setScope] = useState<"daily" | "weekly">("daily");

  const [filter, setFilter] = useState<OwnerFilter>("mine");
  const showMine = filter !== "yarvis";
  const showYarvis = filter !== "mine";
  const mine = useOwnerTasks("user", showMine);
  const yarvis = useOwnerTasks("yarvis", showYarvis);
  const { refresh: refreshMine } = mine;
  const { refresh: refreshYarvis } = yarvis;
  const refresh = useCallback(async () => {
    await Promise.all([refreshMine(), refreshYarvis()]);
  }, [refreshMine, refreshYarvis]);
  const error = mine.error ?? yarvis.error;

  const onAdd = useCallback(async () => {
    const trimmed = title.trim();
    if (!trimmed) return;
    await createTask({
      title: trimmed,
      scope,
      targetDate: scope === "daily" ? localDay() : null,
    });
    setTitle("");
    await refresh();
  }, [title, scope, refresh]);

  const actions = useMemo<TaskActions>(() => {
    const thenRefresh = (act: (id: string) => Promise<unknown>) => async (id: string) => {
      await act(id);
      await refresh();
    };
    return {
      onComplete: thenRefresh(completeTask),
      onReopen: thenRefresh((id) => updateTask(id, { status: "open" })),
      onDelete: thenRefresh(deleteTask),
    };
  }, [refresh]);

  const { overdue, today, upcoming, weekly, fromAgents } = useMemo(
    () => groupTasks(mine.open, localDay()),
    [mine.open],
  );
  const done = useMemo(
    () =>
      [...(showMine ? mine.done : []), ...(showYarvis ? yarvis.done : [])].sort((a, b) =>
        (b.completedAt ?? "").localeCompare(a.completedAt ?? ""),
      ),
    [showMine, showYarvis, mine.done, yarvis.done],
  );

  return (
    <div className="mx-auto max-w-3xl space-y-5">
      <div className="flex items-center gap-2">
        <fieldset className="mr-auto flex gap-1" aria-label="Whose tasks">
          {OWNER_FILTERS.map(({ key, label }) => (
            <button
              type="button"
              key={key}
              aria-pressed={filter === key}
              onClick={() => setFilter(key)}
              className={`rounded-md border px-2.5 py-1 text-sm ${
                filter === key
                  ? "border-indigo-500 bg-zinc-800 text-zinc-100"
                  : "border-zinc-700 text-zinc-400 hover:bg-zinc-800"
              }`}
            >
              {label}
            </button>
          ))}
        </fieldset>
        <RefreshingIndicator active={mine.refreshing || yarvis.refreshing} />
      </div>
      {showMine && (
        <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-3 shadow-sm">
          <div className="flex gap-2">
            <input
              value={title}
              placeholder="Add a task..."
              aria-label="New task"
              onChange={(e) => setTitle(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") void onAdd();
              }}
              className="flex-1 rounded-md border border-zinc-700 bg-zinc-800 px-3 py-2 text-sm outline-none transition-colors focus:border-indigo-500"
            />
            <select
              value={scope}
              aria-label="Task scope"
              onChange={(e) => setScope(e.target.value as "daily" | "weekly")}
              className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-2 text-sm outline-none focus:border-indigo-500"
            >
              <option value="daily">Today</option>
              <option value="weekly">This week</option>
            </select>
            <button
              onClick={() => void onAdd()}
              className="rounded-md bg-indigo-600 px-4 py-2 text-sm font-medium text-white shadow-sm transition-colors hover:bg-indigo-500"
            >
              Add
            </button>
          </div>
        </div>
      )}

      {mine.loading || yarvis.loading ? (
        <LoadingIndicator label="Loading tasks…" />
      ) : (
        <>
          {showMine && (
            <>
              {overdue.length > 0 && (
                <TaskGroup
                  title="Overdue"
                  caption="Carry over or complete to clear"
                  tasks={overdue}
                  actions={actions}
                  accent="zinc"
                />
              )}
              <TaskGroup title="Today" tasks={today} actions={actions} accent="indigo" />
              {upcoming.length > 0 && (
                <TaskGroup
                  title="Upcoming"
                  caption="Due on a later day"
                  tasks={upcoming}
                  actions={actions}
                  accent="indigo"
                />
              )}
              <TaskGroup
                title="This week"
                caption="No fixed day"
                tasks={weekly}
                actions={actions}
                accent="violet"
              />
              {fromAgents.length > 0 && (
                <TaskGroup
                  title="From coding agents"
                  caption="Work a coding session left for you or a later session"
                  tasks={fromAgents}
                  actions={actions}
                  accent="zinc"
                />
              )}
              {onOpenWip && <InProgressSection onOpen={onOpenWip} />}
            </>
          )}
          {showYarvis && (
            <TaskGroup
              title="Yarvis's tasks"
              caption="What the assistant has taken on itself"
              tasks={yarvis.open}
              actions={actions}
              accent="emerald"
            />
          )}
          {done.length > 0 && (
            <TaskGroup
              title="Done"
              caption="Recently finished. Click the check to reopen one."
              tasks={done}
              showOwner={filter === "all"}
              actions={actions}
              accent="zinc"
            />
          )}
        </>
      )}

      {error && <p className="text-sm text-red-400">{error}</p>}
    </div>
  );
}
