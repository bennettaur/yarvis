import { useState } from "react";
import {
  getScorecard,
  HEADS_DOWN_CACHE_KEYS,
  type Scorecard,
  type WeekScore,
} from "../../lib/headsDown";
import { useCachedResource } from "../../lib/resourceCache";
import { formatDuration } from "../../lib/time";

/** "3 of 12 (25%)", or a dash when there was nothing to count. */
function share(count: number, total: number): string {
  if (total === 0) return "–";
  return `${count} of ${total} (${Math.round((count / total) * 100)}%)`;
}

function streamsClosed(week: WeekScore): string {
  if (!week.tokens) return String(week.streamsClosed);
  const perMillion = week.streamsClosed / (week.tokens / 1_000_000);
  return `${week.streamsClosed} (${perMillion.toFixed(1)} per 1M tokens)`;
}

const ROWS: { label: string; hint?: string; value: (week: WeekScore) => string }[] = [
  { label: "Passes", value: (w) => String(w.passes) },
  { label: "Failed", value: (w) => share(w.failedPasses, w.passes) },
  {
    label: "Changed nothing",
    hint: "Finished, but only looked things up or its actions were refused. An MCP call that reported an error may still count as a change.",
    value: (w) => share(w.idlePasses, w.passes),
  },
  {
    label: "Invalid tool calls",
    hint: "A tool it didn't have, or arguments the tool doesn't take",
    value: (w) => share(w.invalidCalls, w.calls),
  },
  {
    label: "Asked you again",
    hint: "Questions and approvals it had already put to you",
    value: (w) => share(w.repeatQuestions, w.questions),
  },
  {
    label: "Your usual time to answer",
    hint: "Half your answers came sooner",
    value: (w) =>
      w.medianAnswerSeconds === null
        ? "–"
        : `${formatDuration(Math.round(w.medianAnswerSeconds))} (${w.answers} answered)`,
  },
  {
    label: "Decision model approved",
    hint: "With auto mode on trial or on, of the calls that still asked you. It left the rest to you.",
    value: (w) => share(w.modelApproved, w.modelApproved + w.modelAsked),
  },
  {
    label: "You denied those",
    hint: "Of the calls it approved, counting only the ones you've answered",
    value: (w) => share(w.modelApprovedDenied, w.modelApprovedAnswered),
  },
  { label: "Work streams done", value: streamsClosed },
];

const CELL = "whitespace-nowrap px-3 py-1 text-right tabular-nums";

/** The tool's own name, out of a registry id such as `mcp:<server>:<tool>`. */
const toolName = (id: string) => (id.startsWith("mcp:") ? id.split(":").slice(2).join(":") : id);

function WeekHeadings({ title, weeks }: { title: string; weeks: WeekScore[] }) {
  return (
    <thead className="text-zinc-500">
      <tr>
        <th className="py-1 pr-3 text-left font-normal">{title}</th>
        {weeks.map((week, i) => (
          <th key={week.start} className={`${CELL} font-normal`}>
            {i === weeks.length - 1
              ? "This week"
              : new Date(`${week.start}T00:00:00`).toLocaleDateString(undefined, {
                  month: "short",
                  day: "numeric",
                })}
          </th>
        ))}
      </tr>
    </thead>
  );
}

/** How heads-down mode has been doing over the last few weeks, loaded once opened. */
export default function WeeklyScorecard() {
  const [open, setOpen] = useState(false);
  return (
    <div className="space-y-2">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        className="text-xs text-zinc-500 underline hover:text-zinc-300"
      >
        {open ? "Hide week by week" : "Show week by week"}
      </button>
      {open && <ScorecardTables />}
    </div>
  );
}

function ScorecardTables() {
  const { data, error } = useCachedResource<Scorecard>(
    HEADS_DOWN_CACHE_KEYS.scorecard,
    getScorecard,
  );
  if (error) return <p className="text-xs text-red-400">{error}</p>;
  if (!data) return <p className="text-xs text-zinc-500">Loading…</p>;
  const { weeks, tools } = data;
  return (
    <div className="space-y-3 overflow-x-auto text-xs text-zinc-300">
      <table aria-label="Weekly scorecard">
        <WeekHeadings title="Week of" weeks={weeks} />
        <tbody>
          {ROWS.map((row) => (
            <tr key={row.label}>
              <td className="py-1 pr-3" title={row.hint}>
                {row.label}
              </td>
              {weeks.map((week) => (
                <td key={week.start} className={CELL}>
                  {row.value(week)}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {tools.length > 0 && (
        <table aria-label="Approvals you denied">
          <WeekHeadings title="Approvals you denied" weeks={weeks} />
          <tbody>
            {tools.map((row) => (
              <tr key={row.tool}>
                <td className="py-1 pr-3" title={row.tool}>
                  {toolName(row.tool)}
                </td>
                {row.weeks.map((week, i) => (
                  <td key={weeks[i].start} className={CELL}>
                    {share(week.denied, week.answered)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}
