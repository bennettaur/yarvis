import { ensureOk, sidecarFetch } from "./api";

/**
 * Client for the prompts the assistant scheduled for itself in a chat
 * (`/api/scheduled-tasks`). The title and prompt are written by a model, so
 * they are shown as plain text.
 */

export interface ScheduledTask {
  id: string;
  sessionId: string;
  title: string;
  prompt: string;
  dueAt: string;
  createdAt: string;
  /** Goes to the next heads-down pass after `dueAt` instead of running in its chat. */
  wakesPass: boolean;
}

const PATH = "/api/scheduled-tasks";

/** The tasks of every chat that haven't run yet, soonest first. */
export async function listScheduledTasks(): Promise<ScheduledTask[]> {
  const res = await sidecarFetch(PATH);
  await ensureOk(res, `GET ${PATH}`);
  return ((await res.json()) as { tasks: ScheduledTask[] }).tasks;
}

export async function cancelScheduledTask(id: string): Promise<void> {
  const res = await sidecarFetch(`${PATH}/${id}`, { method: "DELETE" });
  await ensureOk(res, `DELETE ${PATH}/${id}`);
}
