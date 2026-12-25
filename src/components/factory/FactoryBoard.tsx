import {
  currentTickets,
  type FactoryRequest,
  type FactoryRun,
  hasManyTickets,
  type SlowStay,
  ticketRef,
} from "../../lib/factory";
import type { FactoryLine } from "../../lib/settings";
import {
  BOARD_COLUMNS,
  boardLanes,
  columnOf,
  NO_REQUESTS,
  NO_SLOW,
  STATUS_CLASS,
  slowNote,
  ticketClass,
  ticketLabel,
  waitingOn,
} from "./board";

/** One grid column per board column. */
const COLUMNS_STYLE = {
  gridTemplateColumns: `repeat(${BOARD_COLUMNS.length}, minmax(0, 1fr))`,
};

function RunCard({
  run,
  open,
  slow,
  onOpen,
  move,
}: {
  run: FactoryRun;
  open: FactoryRequest[];
  /** Where the run, or a ticket of it, is taking longer than usual. */
  slow: SlowStay[];
  onOpen: (runId: string) => void;
  /** Set on a queued run: moves it within its priority. */
  move?: { up: (() => void) | null; down: (() => void) | null };
}) {
  const needsYou = open.length > 0;
  const many = hasManyTickets(run);
  return (
    <li
      className={`rounded-lg border bg-zinc-900/70 px-2 py-1.5 text-xs ${
        needsYou ? "border-amber-700" : "border-zinc-800"
      }`}
    >
      <button
        type="button"
        className="block w-full text-left"
        onClick={() => onOpen(run.id)}
        title={run.sourceTitle}
      >
        <span className="block text-zinc-500">{ticketRef(run)}</span>
        <span className="line-clamp-2 text-zinc-100">{run.sourceTitle}</span>
        <span
          className={`mt-0.5 block ${needsYou ? "font-medium text-amber-400" : STATUS_CLASS[run.status]}`}
        >
          {waitingOn(run, open)}
        </span>
        {slow.map((stay) => (
          <span key={`${stay.ticketId}:${stay.stage}`} className="block text-amber-400">
            Slower than usual: {slowNote(stay)}
          </span>
        ))}
      </button>
      {many ? (
        <ul aria-label="Tickets" className="mt-1 space-y-0.5 border-zinc-800 border-t pt-1">
          {currentTickets(run).map((ticket) => (
            <li key={ticket.id} className="text-zinc-400">
              {ticket.repoName}
              {ticket.number ? ` ticket ${ticket.number}` : ""}:{" "}
              <span className={ticketClass(ticket)}>
                {ticketLabel(
                  ticket,
                  open.filter((r) => r.ticketId === ticket.id),
                  run.tickets,
                )}
              </span>
              {ticket.prUrl ? (
                <a
                  href={ticket.prUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="ml-1 text-emerald-300 hover:text-emerald-200"
                >
                  PR #{ticket.prNumber}
                </a>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}
      {(run.prUrl && !many) || move ? (
        <div className="mt-1 flex items-center gap-1">
          {run.prUrl && !many ? (
            <a
              href={run.prUrl}
              target="_blank"
              rel="noreferrer"
              className="text-emerald-300 hover:text-emerald-200"
            >
              PR #{run.prNumber}
            </a>
          ) : null}
          {move ? (
            <span className="ml-auto flex">
              <button
                type="button"
                aria-label="Move up"
                className="px-1 text-zinc-400 hover:text-zinc-100 disabled:opacity-30"
                disabled={!move.up}
                onClick={() => move.up?.()}
              >
                ↑
              </button>
              <button
                type="button"
                aria-label="Move down"
                className="px-1 text-zinc-400 hover:text-zinc-100 disabled:opacity-30"
                disabled={!move.down}
                onClick={() => move.down?.()}
              >
                ↓
              </button>
            </span>
          ) : null}
        </div>
      ) : null}
    </li>
  );
}

/**
 * The board: one swimlane per line, one column per stage, each run a card in
 * its stage's column saying what it waits on. A card with an open request is
 * outlined, since that run waits on the user.
 */
export default function FactoryBoard({
  runs,
  lines,
  requests,
  slow,
  busy,
  onOpen,
  onMove,
}: {
  runs: FactoryRun[];
  lines: FactoryLine[];
  /** The open requests, from every run. */
  requests: FactoryRequest[];
  /** What is taking longer than usual, from every run. */
  slow: SlowStay[];
  busy: boolean;
  onOpen: (runId: string) => void;
  onMove: (runId: string, direction: "up" | "down") => void;
}) {
  const openFor = new Map<string, FactoryRequest[]>();
  for (const request of requests) {
    openFor.set(request.runId, [...(openFor.get(request.runId) ?? []), request]);
  }
  const slowFor = new Map<string, SlowStay[]>();
  for (const stay of slow) {
    slowFor.set(stay.runId, [...(slowFor.get(stay.runId) ?? []), stay]);
  }
  // The server only swaps a run with a neighbour of the same priority, so the
  // arrows are bounded the same way.
  const queuedAt = (priority: number) =>
    runs.filter((r) => r.status === "queued" && r.priority === priority);
  const moveFor = (run: FactoryRun) => {
    if (run.status !== "queued") return undefined;
    const peers = queuedAt(run.priority);
    const place = peers.indexOf(run);
    return {
      up: busy || place <= 0 ? null : () => onMove(run.id, "up"),
      down: busy || place === peers.length - 1 ? null : () => onMove(run.id, "down"),
    };
  };

  return (
    <div className="overflow-x-auto">
      <div className="min-w-[72rem] space-y-4">
        <div className="grid gap-2 text-xs font-medium text-zinc-400" style={COLUMNS_STYLE}>
          {BOARD_COLUMNS.map((column) => (
            <div key={column.id}>{column.label}</div>
          ))}
        </div>
        {boardLanes(runs, lines).map((lane) => (
          <section key={lane.key} aria-label={`${lane.name} line`} className="space-y-1">
            <h3 className="text-xs font-semibold text-zinc-300">{lane.name}</h3>
            <div
              className="grid gap-2 rounded-xl border border-zinc-800 bg-zinc-950/40 p-2"
              style={COLUMNS_STYLE}
            >
              {BOARD_COLUMNS.map((column) => (
                <ul key={column.id} aria-label={column.label} className="min-h-8 space-y-1.5">
                  {lane.runs
                    .filter((run) => columnOf(run) === column.id)
                    .map((run) => (
                      <RunCard
                        key={run.id}
                        run={run}
                        open={openFor.get(run.id) ?? NO_REQUESTS}
                        slow={slowFor.get(run.id) ?? NO_SLOW}
                        onOpen={onOpen}
                        move={moveFor(run)}
                      />
                    ))}
                </ul>
              ))}
            </div>
          </section>
        ))}
      </div>
    </div>
  );
}
