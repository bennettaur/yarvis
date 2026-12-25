import { useLayoutEffect, useState } from "react";
import {
  getSafeToShipHead,
  type ListedWorkStream,
  markSafeToShip,
  prCommitUrl,
  SHIP_STAGE_LABEL,
  SHIP_STAGES,
  unmarkSafeToShip,
  updateWorkStream,
  type WorkStream,
  type WorkStreamLink,
  type WorkStreamPatch,
  type WorkStreamShip,
} from "../../lib/headsDown";
import { requestOpenWorkspace } from "../../lib/nav";
import { openExternal } from "../../lib/url";
import { AUTO_OPEN_ARMING_MS, useArmed } from "../../lib/useArmed";
import { useWorkspaceNames, type WorkspaceNames } from "../../lib/workspaceMentions";
import ConfirmDialog from "../review/ConfirmDialog";
import WorkspaceMentionText from "../WorkspaceMentionText";
import StreamComments from "./StreamComments";

const STATUS_LABEL: Record<WorkStream["status"], string> = {
  active: "Moving",
  "waiting-on-user": "Waiting on you",
  "waiting-on-others": "Waiting on others",
  done: "Done",
  dropped: "Dropped",
};

const STATUS_STYLE: Record<WorkStream["status"], string> = {
  active: "bg-emerald-500/15 text-emerald-300",
  "waiting-on-user": "bg-amber-500/15 text-amber-300",
  "waiting-on-others": "bg-zinc-700/60 text-zinc-300",
  done: "bg-zinc-800 text-zinc-500",
  dropped: "bg-zinc-800 text-zinc-500",
};

const STAGE_STYLE: Record<"done" | "skipped" | "failed" | "current" | "pending", string> = {
  failed: "bg-red-500/15 text-red-300",
  current: "bg-sky-500/15 text-sky-200",
  done: "bg-emerald-500/10 text-emerald-300/80",
  skipped: "bg-zinc-800 text-zinc-500 line-through",
  pending: "bg-zinc-800/60 text-zinc-500",
};

/** A ship stream's stages in order: where it is, and how each finished one went. */
export function ShipStages({ ship }: { ship: WorkStreamShip }) {
  const latestLogEntry = ship.log[ship.log.length - 1];
  return (
    <div className="mt-2">
      <ol className="flex flex-wrap gap-1" aria-label="Ship stages">
        {SHIP_STAGES.filter((stage) => stage !== "done").map((stage) => {
          const result = ship.stages[stage];
          const isCurrent = ship.stage === stage;
          const status = result?.status ?? (isCurrent ? "current" : "pending");
          const style =
            status === "failed"
              ? STAGE_STYLE.failed
              : isCurrent
                ? STAGE_STYLE.current
                : STAGE_STYLE[status];
          return (
            <li
              key={stage}
              aria-current={isCurrent ? "step" : undefined}
              title={status}
              className={`rounded px-1.5 py-0.5 text-[11px] ${style}`}
            >
              {SHIP_STAGE_LABEL[stage]}
              {status === "skipped" ? " (skipped)" : status === "failed" ? " (failed)" : ""}
            </li>
          );
        })}
      </ol>
      {ship.reviewGate && (
        <p className="mt-1 truncate text-xs text-zinc-500" title={ship.reviewGate.note}>
          Review gate {ship.reviewGate.result === "met" ? "met" : "overridden"} at{" "}
          {ship.reviewGate.headSha.slice(0, 7)}: {ship.reviewGate.note}
        </p>
      )}
      {ship.stage === "monitor_production" && ship.monitorUntil && (
        <p className="mt-1 text-xs text-zinc-500">
          Watching production until {new Date(ship.monitorUntil).toLocaleString()}
        </p>
      )}
      {latestLogEntry && (
        <p className="mt-1 truncate text-xs text-zinc-500">
          Last logged ({SHIP_STAGE_LABEL[latestLogEntry.stage]}): {latestLogEntry.text}
        </p>
      )}
    </div>
  );
}

/** What `linkLabel` reads: a saved link, or one Omni Chat proposes before saving. */
export type LinkLabelInput = Pick<WorkStreamLink, "ref"> &
  Partial<Pick<WorkStreamLink, "title" | "state">>;

/**
 * A link's one-line label: what it is and what was last seen of it. A
 * workspace with no title of its own goes by its current name.
 */
export function linkLabel(link: LinkLabelInput, workspaceNames: WorkspaceNames): string {
  const ref = link.ref;
  const kind =
    ref.kind === "review-request"
      ? `review request, sent ${new Date(ref.sentAt).toLocaleString()}`
      : ref.kind;
  const name =
    link.title ||
    (ref.kind === "ticket"
      ? ref.key
      : ref.kind === "pr"
        ? ref.url
        : ref.kind === "workspace"
          ? (workspaceNames.get(ref.workspaceId.toLowerCase()) ?? null)
          : ref.conversation);
  return `${name ? `${kind}: ${name}` : kind}${link.state ? ` · ${link.state}` : ""}`;
}

/** A watch's cadence the way the user wrote it: 30m, 3h, 1d. */
export function everyLabel(minutes: number): string {
  if (minutes % (24 * 60) === 0) return `${minutes / (24 * 60)}d`;
  if (minutes % 60 === 0) return `${minutes / 60}h`;
  return `${minutes}m`;
}

/** Asks before marking the PR safe to ship, naming the commit the mark is for. */
function SafeToShipDialog({
  ship,
  headSha,
  onConfirm,
  onClose,
}: {
  ship: WorkStreamShip;
  headSha: string;
  onConfirm: () => Promise<void>;
  onClose: () => void;
}) {
  const armed = useArmed(headSha, AUTO_OPEN_ARMING_MS);
  const commitUrl = prCommitUrl(ship.url, headSha);
  return (
    <ConfirmDialog
      title={`Mark ${ship.repo}#${ship.number} safe to ship at ${headSha.slice(0, 7)}?`}
      confirmLabel="Mark safe to ship"
      busyLabel="Marking…"
      armed={armed}
      onConfirm={onConfirm}
      onClose={onClose}
    >
      <p>Lets heads-down mode merge and deploy this commit without asking.</p>
      {commitUrl && (
        <button
          type="button"
          onClick={() => openExternal(commitUrl)}
          className="mt-2 text-indigo-300 hover:text-indigo-200"
        >
          View commit {headSha.slice(0, 7)}
        </button>
      )}
    </ConfirmDialog>
  );
}

/** What clicking a link does, when it goes anywhere. */
function linkAction(link: WorkStreamLink): (() => void) | null {
  const ref = link.ref;
  if (ref.kind === "workspace") return () => requestOpenWorkspace({ id: ref.workspaceId });
  const url = ref.kind === "pr" || ref.kind === "ticket" ? ref.url : undefined;
  return url ? () => openExternal(url) : null;
}

function StreamCard({
  stream,
  armed,
  headToMark,
  onHeadToMark,
  onChanged,
  onDetail,
}: {
  stream: ListedWorkStream;
  armed: boolean;
  /** The PR's head the user is being asked to mark safe to ship. */
  headToMark: string | null;
  onHeadToMark: (id: string, headSha: string | null) => void;
  onChanged: () => void;
  onDetail: (id: string, detail: string | null) => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const workspaceNames = useWorkspaceNames();

  const paused = stream.pausedAt !== null;
  const disabled = busy || !armed;

  const snoozed = stream.wakeAt !== null && new Date(stream.wakeAt) > new Date();
  // The "Not before" line goes away as time passes, without the stream changing.
  const detail = error || snoozed ? JSON.stringify([error, snoozed]) : null;
  useLayoutEffect(() => onDetail(stream.id, detail), [onDetail, stream.id, detail]);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const runWrite = (write: () => Promise<unknown>) =>
    run(async () => {
      await write();
      onChanged();
    });
  /** Reads the PR's head and asks about it. Marks nothing yet. */
  const askToMark = () =>
    run(async () => {
      const { headSha } = await getSafeToShipHead(stream.id);
      onHeadToMark(stream.id, headSha);
    });
  const applyPatch = (patch: WorkStreamPatch) => runWrite(() => updateWorkStream(stream.id, patch));
  const shipping =
    stream.ship && stream.ship.stage !== "done" && !["done", "dropped"].includes(stream.status);
  const safeToShip = stream.ship?.safeToShip;
  const prName = stream.ship && `${stream.ship.repo}#${stream.ship.number}`;

  return (
    <li className="rounded-lg border border-zinc-800 bg-zinc-900/60 p-3">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <span className={`rounded px-1.5 py-0.5 text-[11px] ${STATUS_STYLE[stream.status]}`}>
              {STATUS_LABEL[stream.status]}
            </span>
            {paused && (
              <span className="rounded bg-sky-500/15 px-1.5 py-0.5 text-[11px] text-sky-300">
                Paused
              </span>
            )}
            {stream.kind === "watch" && (
              <span className="rounded bg-violet-500/15 px-1.5 py-0.5 text-[11px] text-violet-300">
                Watch
              </span>
            )}
            <span className="text-[11px] uppercase text-zinc-500">{stream.priority}</span>
          </div>
          <div className="mt-1 text-sm font-medium text-zinc-100">{stream.title}</div>
        </div>
        <div className="flex shrink-0 gap-2 text-xs">
          <button
            type="button"
            disabled={disabled}
            onClick={() => void applyPatch({ paused: !paused })}
            aria-label={`${paused ? "Resume" : "Pause"} ${stream.title}`}
            className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
          >
            {paused ? "Resume" : "Pause"}
          </button>
          <button
            type="button"
            disabled={disabled}
            onClick={() => void applyPatch({ status: "done" })}
            aria-label={`Mark ${stream.title} done`}
            className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
          >
            Done
          </button>
          <button
            type="button"
            disabled={disabled}
            onClick={() => void applyPatch({ status: "dropped" })}
            aria-label={`Drop ${stream.title}`}
            className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
          >
            Drop
          </button>
        </div>
      </div>
      {error && <p className="mt-1 text-xs text-red-400">{error}</p>}
      {stream.kind === "watch" && stream.watchCondition && (
        <p className="mt-1 text-xs text-violet-200/80">
          Watching for: {stream.watchCondition}
          {stream.watchEveryMinutes
            ? ` · checks every ${everyLabel(stream.watchEveryMinutes)}`
            : ""}
          {stream.expiresAt ? ` · until ${new Date(stream.expiresAt).toLocaleString()}` : ""}
        </p>
      )}
      {stream.ship && <ShipStages ship={stream.ship} />}
      {shipping && (
        <div className="mt-1 flex items-center gap-2 text-xs">
          <span className="text-zinc-500">{prName}</span>
          {safeToShip ? (
            <>
              <span className="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[11px] text-emerald-300">
                Safe to ship at {safeToShip.headSha.slice(0, 7)}
              </span>
              <button
                type="button"
                disabled={disabled}
                onClick={() => void runWrite(() => unmarkSafeToShip(stream.id))}
                aria-label={`Unmark ${stream.title} safe to ship, ${prName}`}
                className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
              >
                Unmark
              </button>
            </>
          ) : (
            <button
              type="button"
              disabled={disabled}
              onClick={() => void askToMark()}
              aria-label={`Mark ${stream.title} safe to ship, ${prName}`}
              title="Lets heads-down mode merge and deploy the PR's current commit without asking"
              className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
            >
              Mark safe to ship
            </button>
          )}
        </div>
      )}
      {stream.ship && headToMark && (
        <SafeToShipDialog
          ship={stream.ship}
          headSha={headToMark}
          onConfirm={async () => {
            await runWrite(() => markSafeToShip(stream.id, headToMark));
            // Closed on a refusal too: the card says why, and the next press reads the head afresh.
            onHeadToMark(stream.id, null);
          }}
          onClose={() => onHeadToMark(stream.id, null)}
        />
      )}
      {stream.waitingOn && (
        <p className="mt-1 text-xs text-amber-200/80">
          Waiting on: <WorkspaceMentionText text={stream.waitingOn} names={workspaceNames} />
        </p>
      )}
      {stream.nextAction && (
        <p className="mt-1 text-xs text-zinc-400">
          Next: <WorkspaceMentionText text={stream.nextAction} names={workspaceNames} />
        </p>
      )}
      {snoozed && stream.wakeAt && (
        <p className="mt-1 text-xs text-zinc-500">
          Not before {new Date(stream.wakeAt).toLocaleString()}
        </p>
      )}
      {stream.links.length > 0 && (
        <ul className="mt-2 space-y-0.5">
          {stream.links.map((link) => {
            const action = linkAction(link);
            const label = linkLabel(link, workspaceNames);
            return (
              <li key={link.id} className="truncate text-xs text-zinc-400">
                {action ? (
                  <button type="button" onClick={action} className="text-left hover:text-zinc-200">
                    {label}
                  </button>
                ) : (
                  label
                )}
              </li>
            );
          })}
        </ul>
      )}
      <StreamComments stream={stream} armed={armed} onChanged={onChanged} onDetail={onDetail} />
    </li>
  );
}

/** The work streams heads-down mode is pushing, with what each is waiting on. */
export default function StreamList({
  streams,
  loading,
  armed,
  onChanged,
  onDetail,
}: {
  streams: ListedWorkStream[];
  /** Nothing to show yet, so the empty state would be wrong. */
  loading: boolean;
  /** False while a click may have been aimed at something else; the cards' buttons wait for it. */
  armed: boolean;
  onChanged: () => void;
  /**
   * Told what a card shows beyond its stream (an error, the "Not before" line,
   * an open comment box), or null for nothing. A change moves the cards below.
   */
  onDetail: (id: string, detail: string | null) => void;
}) {
  /** One for the whole list, so a confirm step can't arm while hidden behind another card's. */
  const [asking, setAsking] = useState<{ id: string; headSha: string } | null>(null);
  const onHeadToMark = (id: string, headSha: string | null) =>
    setAsking((current) => {
      if (headSha !== null) return { id, headSha };
      return current?.id === id ? null : current;
    });

  if (streams.length === 0) {
    if (loading) return <p className="text-sm text-zinc-500">Loading…</p>;
    return (
      <p className="text-sm text-zinc-500">
        Nothing tracked yet. Plan the work in a chat and the assistant tracks each thread here.
      </p>
    );
  }
  return (
    <ul className="space-y-2">
      {streams.map((stream) => (
        <StreamCard
          key={stream.id}
          stream={stream}
          armed={armed}
          headToMark={asking?.id === stream.id ? asking.headSha : null}
          onHeadToMark={onHeadToMark}
          onChanged={onChanged}
          onDetail={onDetail}
        />
      ))}
    </ul>
  );
}
