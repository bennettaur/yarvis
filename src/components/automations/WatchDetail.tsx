import type { ListedWorkStream } from "../../lib/headsDown";
import { showInvisible } from "../../lib/hiddenText";
import { everyLabel } from "../../lib/time";
import { useWorkspaceNames } from "../../lib/workspaceMentions";
import StreamComments from "../headsDown/StreamComments";
import { StreamLinks } from "../headsDown/StreamList";
import WorkspaceMentionText from "../WorkspaceMentionText";

const noDetail = () => {};

/** What a watch looks for, what the last check saw, and a place to tell it more. */
export default function WatchDetail({
  stream,
  busy,
  onDone,
  onChanged,
  onDraft,
}: {
  stream: ListedWorkStream;
  busy: boolean;
  onDone: () => void;
  onChanged: () => void;
  /** Told whether a comment is typed but not sent. */
  onDraft: (typed: boolean) => void;
}) {
  const names = useWorkspaceNames();
  return (
    <div className="space-y-2 text-xs text-zinc-500">
      <p className="whitespace-pre-wrap text-sm text-zinc-300">
        <WorkspaceMentionText text={showInvisible(stream.watchCondition ?? "")} names={names} />
      </p>
      <p>
        {stream.watchEveryMinutes !== null && `every ${everyLabel(stream.watchEveryMinutes)}`}
        {stream.expiresAt && ` until ${new Date(stream.expiresAt).toLocaleString()}`}
      </p>
      {stream.waitingOn && (
        <p>
          Last check:{" "}
          <span className="text-zinc-300">
            <WorkspaceMentionText text={showInvisible(stream.waitingOn)} names={names} />
          </span>
        </p>
      )}
      <StreamLinks links={stream.links} />
      <StreamComments
        stream={stream}
        armed
        onChanged={onChanged}
        onDetail={noDetail}
        onDraft={onDraft}
      />
      <button
        type="button"
        disabled={busy}
        onClick={onDone}
        aria-label={`Mark ${stream.title} done`}
        className="rounded-md border border-zinc-700 px-2.5 py-1 text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
      >
        Done
      </button>
    </div>
  );
}
