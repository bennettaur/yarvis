import type { StageTime } from "../../lib/factory";
import { formatDuration } from "../../lib/time";
import { TIMED_STAGE_LABEL } from "./board";

/** How long each line's work took in each stage lately, slowest first. */
export default function StageTimes({ stages }: { stages: StageTime[] }) {
  if (stages.length === 0) return null;
  const lines = [...new Set(stages.map((s) => s.lineId))];
  const cell = "px-2 py-1 text-right";
  return (
    <details>
      <summary className="cursor-pointer text-sm font-semibold text-zinc-200">
        Where time goes
      </summary>
      <p className="mt-1 text-xs text-zinc-500">
        The last 30 days. Waiting for your answer overlaps the stages it happened in.
      </p>
      {lines.map((id) => {
        const rows = stages.filter((s) => s.lineId === id);
        const name = rows[0].lineName ?? id;
        return (
          <table key={id} aria-label={`Times on ${name}`} className="mt-2 text-xs text-zinc-300">
            <thead className="text-zinc-500">
              <tr>
                <th className="py-1 pr-2 text-left font-semibold text-zinc-300">{name}</th>
                <th className={`${cell} font-normal`}>Half take under</th>
                <th className={`${cell} font-normal`}>Longest</th>
                <th className={`${cell} font-normal`}>Times</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => (
                <tr key={row.stage}>
                  <td className="py-1 pr-2">{TIMED_STAGE_LABEL[row.stage]}</td>
                  <td className={cell}>{formatDuration(Math.round(row.medianSeconds))}</td>
                  <td className={cell}>{formatDuration(Math.round(row.longestSeconds))}</td>
                  <td className={cell}>{row.stays}</td>
                </tr>
              ))}
            </tbody>
          </table>
        );
      })}
    </details>
  );
}
