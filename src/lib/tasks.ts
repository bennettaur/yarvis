import { ensureOk, sidecarFetch } from "./api";

/** Whose job a task is: the user's, or one the assistant took on itself. */
export type TaskOwner = "user" | "yarvis";

/** Who wrote a task down. "agent" is a coding agent, over the MCP endpoint. */
export type TaskReporter = "user" | "yarvis" | "agent";

/** How far along a task is, when someone has said. `wont_do` only fits a done one. */
export type TaskStage = "in_progress" | "blocked" | "wont_do";

export type TaskPriority = "urgent" | "high" | "medium" | "low";

export interface ProgressNote {
  at: string;
  text: string;
}

export interface Task {
  id: string;
  title: string;
  status: "open" | "done";
  scope: "daily" | "weekly";
  targetDate: string | null;
  notes: string | null;
  sourceSessionId: string | null;
  createdAt: string;
  completedAt: string | null;
  owner: TaskOwner;
  reporter: TaskReporter;
  /** What a coding agent calls itself, such as "claude-code". Unverified. */
  reporterName: string | null;
  stage: TaskStage | null;
  priority: TaskPriority | null;
  dueAt: string | null;
  /** Oldest first. */
  progress: ProgressNote[];
}

export interface TaskFilter {
  /** The user's own tasks when left out. */
  owner?: TaskOwner;
  limit?: number;
  status?: "open" | "done";
  scope?: "daily" | "weekly";
  targetDate?: string;
}

export interface CreateTaskInput {
  title: string;
  scope: "daily" | "weekly";
  targetDate?: string | null;
  notes?: string | null;
}

export async function listTasks(filter: TaskFilter = {}): Promise<Task[]> {
  const params = new URLSearchParams();
  if (filter.owner) params.set("owner", filter.owner);
  if (filter.limit) params.set("limit", String(filter.limit));
  if (filter.status) params.set("status", filter.status);
  if (filter.scope) params.set("scope", filter.scope);
  if (filter.targetDate) params.set("targetDate", filter.targetDate);
  const qs = params.toString();
  const res = await sidecarFetch(`/api/tasks${qs ? `?${qs}` : ""}`);
  await ensureOk(res, "list tasks");
  return res.json();
}

export async function createTask(input: CreateTaskInput): Promise<Task> {
  const res = await sidecarFetch("/api/tasks", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  await ensureOk(res, "create task");
  return res.json();
}

export async function completeTask(id: string): Promise<Task> {
  const res = await sidecarFetch(`/api/tasks/${id}/complete`, { method: "POST" });
  await ensureOk(res, "complete task");
  return res.json();
}

export async function updateTask(
  id: string,
  patch: Partial<Pick<Task, "title" | "status" | "scope" | "targetDate" | "notes">>,
): Promise<Task> {
  const res = await sidecarFetch(`/api/tasks/${id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await ensureOk(res, "update task");
  return res.json();
}

export async function deleteTask(id: string): Promise<Task> {
  const res = await sidecarFetch(`/api/tasks/${id}`, { method: "DELETE" });
  await ensureOk(res, "delete task");
  return res.json();
}

export async function rolloverTasks(
  fromDate: string,
  toDate: string,
): Promise<{ moved: number; tasks: Task[] }> {
  const res = await sidecarFetch("/api/tasks/rollover", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ fromDate, toDate }),
  });
  await ensureOk(res, "rollover");
  return res.json();
}
