import type { Routine } from "../../lib/headsDown";
import { everyLabel, formatRelativeTime } from "../../lib/time";

/** How often it runs, and when it is allowed to. */
function describeCadence(r: Routine): string {
  const parts = [r.once ? "once" : `every ${everyLabel(r.everyMinutes)}`];
  if (r.workingHoursOnly) parts.push("working hours");
  if (r.nightShift !== "run") parts.push(`${r.nightShift} at night`);
  return parts.join(", ");
}

/** What a routine does and where it comes from. */
export default function RoutineDetail({ routine: r }: { routine: Routine }) {
  const configEntries = Object.entries(r.config);
  return (
    <div className="space-y-2 text-xs text-zinc-500">
      <p className="text-sm text-zinc-300">{r.description}</p>
      <p>
        {describeCadence(r)}
        {r.enabled && !r.lastDoneAt && ", not done in the last 30 days"}
      </p>
      {r.heldBy === "retry" && (
        <p className="text-amber-300">
          Didn't finish last time; tries again {formatRelativeTime(r.dueAt)}.
        </p>
      )}
      {!r.enabled && r.source === "builtin" && !r.enabledByDefault && (
        <p>
          Ships turned off. It may need setup or reach other people, so read what it does before you
          turn it on.
        </p>
      )}
      {r.tools.length > 0 && (
        <p>
          Tools: <span className="font-mono text-zinc-300">{r.tools.join(", ")}</span>
        </p>
      )}
      {configEntries.length > 0 && (
        <div>
          Settings:
          <ul className="ml-3">
            {configEntries.map(([key, value]) => (
              <li key={key}>
                <span className="font-mono">{key}</span>:{" "}
                <span className="text-zinc-300">
                  {Array.isArray(value) ? value.join(", ") : value}
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}
      <p>What a pass is told to do:</p>
      <pre className="whitespace-pre-wrap rounded bg-zinc-950/60 p-2 font-sans text-zinc-300">
        {r.body}
      </pre>
      {r.path ? (
        <p className="break-all font-mono">{r.path}</p>
      ) : (
        <p>
          Shipped with Yarvis. To change what it does, save a routine with the same name in your
          routines folder; it replaces this one.
        </p>
      )}
    </div>
  );
}
