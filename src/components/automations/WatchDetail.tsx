import type { ListedWorkStream } from "../../lib/headsDown";
import { showInvisible } from "../../lib/hiddenText";
import { everyLabel } from "../../lib/time";
import StreamComments from "../headsDown/StreamComments";
import { StreamLinks } from "../headsDown/StreamList";

const noDetail = () => {};

/** What a watch looks for, what the last check saw, and a place to tell it more. */
export default function WatchDetail({
  stream,
  onChanged,
}: {
  stream: ListedWorkStream;
  onChanged: () => void;
}) {
  return (
    <div className="space-y-2 text-xs text-zinc-500">
      <p className="whitespace-pre-wrap text-sm text-zinc-300">
        {showInvisible(stream.watchCondition ?? "")}
      </p>
      <p>
        {stream.watchEveryMinutes !== null && `every ${everyLabel(stream.watchEveryMinutes)}`}
        {stream.expiresAt && ` until ${new Date(stream.expiresAt).toLocaleString()}`}
      </p>
      {stream.waitingOn && (
        <p>
          Last check: <span className="text-zinc-300">{showInvisible(stream.waitingOn)}</span>
        </p>
      )}
      <StreamLinks links={stream.links} />
      <StreamComments stream={stream} armed onChanged={onChanged} onDetail={noDetail} />
    </div>
  );
}
