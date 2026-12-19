import { useEffect, useRef, useState } from "react";
import { type FailedJobLog, fetchCheckLog } from "../../lib/pr/checkLog";
import { refKey } from "../../lib/pr/ref";
import type { PrRef } from "../../lib/pr/types";
import CopyButton from "../CopyButton";
import LoadingIndicator from "../LoadingIndicator";

type Load =
  | { kind: "loading" }
  | { kind: "loaded"; log: FailedJobLog }
  | { kind: "error"; message: string };

/**
 * The failing step's output of one failed check, read through the server: the
 * host GitHub keeps logs on is one an agent's sandbox can't reach, and the
 * page shouldn't need a trip to GitHub to say why a check failed. The server
 * trims it to the step's last lines and redacts credentials.
 */
export default function CheckLog({ prRef, checkRunId }: { prRef: PrRef; checkRunId: number }) {
  const [load, setLoad] = useState<Load>({ kind: "loading" });
  // Keyed on the PR's identity, not the object: a host that re-reads its PR
  // hands over an equal ref each time, which mustn't download the log again.
  const key = refKey(prRef);
  const refForKey = useRef(prRef);
  refForKey.current = prRef;

  // biome-ignore lint/correctness/useExhaustiveDependencies: `key` stands in for `prRef`, read through the ref
  useEffect(() => {
    let live = true;
    setLoad({ kind: "loading" });
    fetchCheckLog(refForKey.current, checkRunId).then(
      (log) => live && setLoad({ kind: "loaded", log }),
      (e) =>
        live && setLoad({ kind: "error", message: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      live = false;
    };
  }, [key, checkRunId]);

  if (load.kind === "loading") {
    return <LoadingIndicator label="Reading the log…" className="text-xs text-zinc-500" />;
  }
  if (load.kind === "error") {
    return (
      <p role="alert" className="text-xs text-red-400">
        {load.message}
      </p>
    );
  }
  const { log } = load;
  if (log.log === null) {
    return <p className="text-xs text-zinc-500">{log.unavailable ?? "No log to show."}</p>;
  }
  return (
    <div data-testid="check-log" className="space-y-1">
      <div className="flex items-center gap-1 text-xs text-zinc-500">
        <span>
          {log.step ? `Step “${log.step}”` : "End of the job's log"}
          {log.truncated ? " · last lines only" : ""}
        </span>
        <CopyButton value={log.log} subject="log" title="Copy the log" />
      </div>
      <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-words rounded-md bg-zinc-950 p-2 font-mono text-xs text-zinc-300">
        {log.log}
      </pre>
    </div>
  );
}
