import { ChevronDown, ChevronRight, Maximize2, Minimize2 } from "lucide-react";
import { useState } from "react";
import { workLabel } from "../../lib/liveSessions";
import { type Teammate, useTeammates } from "../../lib/teammates";
import LoadingIndicator from "../LoadingIndicator";
import { usePersistedBoolean, usePersistedRatio } from "../SplitPane";
import TerminalPanel from "../TerminalPanel";

/** A card folded to its header, or stretched across the tab. */
type CardState = "folded" | "wide";

/** Kept here because the tab unmounts whenever another one is selected. */
const cardStates = new Map<string, CardState>();

/**
 * The workspace's agent team: each teammate's real terminal in a card. tmux
 * decides a terminal's columns and rows, so a wider card means bigger text.
 */
export default function WorkspaceTeammates({ workspaceId }: { workspaceId: string }) {
  const { data, error } = useTeammates(workspaceId);
  const [rowLayout, setRowLayout] = usePersistedBoolean("yarvis.teammates.row", false);
  // In pixels: the hook keeps any number.
  const [cardWidth, setCardWidth] = usePersistedRatio("yarvis.teammates.cardWidth", 520);

  if (!data) {
    return error ? (
      <p className="p-4 text-sm text-red-400">{error}</p>
    ) : (
      <LoadingIndicator className="p-4 text-sm text-zinc-500" label="Loading teammates…" />
    );
  }
  if (data.teammates.length === 0) {
    return (
      <p className="p-4 text-sm text-zinc-500">
        {data.tmuxMissing
          ? "An agent team is running, but the Yarvis server can't find tmux to show it with. Install tmux on the server's machine."
          : 'No agent team found in this workspace. Teammates that Claude Code starts in split panes show up here. That takes "teammateMode": "tmux" in its settings.'}
      </p>
    );
  }
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex shrink-0 items-center gap-3 border-b border-zinc-800 px-3 py-1.5 text-xs text-zinc-400">
        <fieldset className="flex overflow-hidden rounded border border-zinc-700">
          <legend className="sr-only">Layout</legend>
          {[false, true].map((value) => (
            <button
              key={String(value)}
              type="button"
              aria-pressed={rowLayout === value}
              onClick={() => setRowLayout(value)}
              className={`px-2 py-0.5 ${rowLayout === value ? "bg-zinc-700 text-zinc-100" : "hover:bg-zinc-800"}`}
            >
              {value ? "Row" : "Grid"}
            </button>
          ))}
        </fieldset>
        <label className="flex items-center gap-2">
          Card size
          <input
            type="range"
            min={280}
            max={1200}
            step={20}
            value={cardWidth}
            onChange={(e) => setCardWidth(Number(e.target.value))}
          />
        </label>
      </div>
      <div
        // Always scrollable: a scrollbar that came and went would change the
        // cards' width, and with it their height, over and over.
        className={`min-h-0 flex-1 overflow-x-auto overflow-y-scroll p-3${rowLayout ? "flex items-start gap-3" : "grid auto-rows-max content-start items-start gap-3"}`}
        style={
          rowLayout
            ? undefined
            : { gridTemplateColumns: `repeat(auto-fill, minmax(min(${cardWidth}px, 100%), 1fr))` }
        }
      >
        {data.teammates.map((teammate) => (
          <TeammateCard
            key={teammate.id}
            teammate={teammate}
            rowWidth={rowLayout ? cardWidth : null}
          />
        ))}
      </div>
    </div>
  );
}

function TeammateCard({ teammate, rowWidth }: { teammate: Teammate; rowWidth: number | null }) {
  const [state, setState] = useState(() => cardStates.get(teammate.id));
  const toggle = (to: CardState) => {
    const next = state === to ? undefined : to;
    if (next) cardStates.set(teammate.id, next);
    else cardStates.delete(teammate.id);
    setState(next);
  };
  const folded = state === "folded";
  const wide = state === "wide";
  const name = teammate.name ?? "Teammate";
  const status = [
    teammate.work ? workLabel(teammate.work) : "No activity reported yet",
    teammate.lastAction,
    teammate.model,
  ]
    .filter(Boolean)
    .join(" · ");
  const Chevron = folded ? ChevronRight : ChevronDown;
  const Resize = wide ? Minimize2 : Maximize2;
  return (
    <section
      aria-label={name}
      className={`min-w-0 overflow-hidden rounded-lg border border-zinc-800 focus-within:border-indigo-500 ${rowWidth === null ? "" : "shrink-0"}`}
      style={
        rowWidth === null
          ? { gridColumn: wide ? "1 / -1" : undefined }
          : { width: wide ? "100%" : rowWidth }
      }
    >
      <div className="flex items-center gap-2 bg-zinc-900 px-2 py-1 text-xs">
        <button
          type="button"
          aria-expanded={!folded}
          onClick={() => toggle("folded")}
          className="flex min-w-0 flex-1 items-center gap-1 text-left"
        >
          <Chevron aria-hidden className="h-3 w-3 shrink-0 text-zinc-500" />
          <span className="shrink-0 font-medium text-zinc-200">{name}</span>
          <span className="truncate text-zinc-500" title={status}>
            {status}
          </span>
        </button>
        <button
          type="button"
          aria-label={wide ? `Shrink ${name}` : `Show ${name} at full width`}
          title={wide ? "Shrink" : "Full width"}
          onClick={() => toggle("wide")}
          className="shrink-0 rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
        >
          <Resize aria-hidden className="h-3 w-3" />
        </button>
      </div>
      {!folded && teammate.scrolledInTmux && (
        <p role="status" className="bg-amber-950/40 px-2 py-1 text-xs text-amber-300">
          Scrolled back in a tmux window. Typing here does nothing until that window leaves
          scrollback (press q there).
        </p>
      )}
      {/* Unmounted while folded, which leaves the teammate running. */}
      {!folded && <TerminalPanel sessionId={teammate.id} embedded serverSized takesFocus={false} />}
    </section>
  );
}
