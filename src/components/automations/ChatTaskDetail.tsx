import { showInvisible } from "../../lib/hiddenText";
import type { ScheduledTask } from "../../lib/scheduledTasks";

/** What the assistant told itself to do. A model wrote it, so it is never rendered as markdown. */
export default function ChatTaskDetail({ task }: { task: ScheduledTask }) {
  return (
    <div className="space-y-2 text-xs text-zinc-500">
      <p>
        Scheduled by the assistant on {new Date(task.createdAt).toLocaleString()}, to run{" "}
        {task.wakesPass ? "in a heads-down pass" : "in the chat it came from"}.
      </p>
      <pre className="whitespace-pre-wrap break-words rounded bg-zinc-950/60 p-2 font-sans text-zinc-300">
        {showInvisible(task.prompt)}
      </pre>
    </div>
  );
}
