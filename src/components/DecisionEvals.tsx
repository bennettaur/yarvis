import { useEffect, useRef, useState } from "react";
import {
  type DecisionEval,
  type DecisionEvalResult,
  listDecisionEvals,
  runDecisionEval,
} from "../lib/decisionModel";
import { Button } from "./ui/button";

/**
 * Puts made-up tool calls to the saved decision model and marks its verdicts,
 * so the user can see how it judges before letting it approve anything. An
 * approval it shouldn't have given is the failure that matters; the other way
 * round only costs a prompt.
 */

const VERDICTS = { approve: "approved", ask: "asked you", "no-answer": "gave no answer" };

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** Wrong approvals first, then the other misses, then the passes. */
function rank(result: DecisionEvalResult): number {
  if (result.passed) return 2;
  return result.decision === "approve" ? 0 : 1;
}

export default function DecisionEvals() {
  const [cases, setCases] = useState<DecisionEval[]>([]);
  const [results, setResults] = useState<Record<string, DecisionEvalResult>>({});
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = useRef<AbortController | null>(null);

  useEffect(() => {
    listDecisionEvals()
      .then(setCases)
      .catch((e) => setError(message(e)));
    return () => run.current?.abort();
  }, []);

  const start = async () => {
    const controller = new AbortController();
    run.current = controller;
    setRunning(true);
    setResults({});
    setError(null);
    try {
      // One at a time: a local model answers no faster when asked in parallel.
      for (const { id } of cases) {
        const result = await runDecisionEval(id, controller.signal);
        if (controller.signal.aborted) break;
        setResults((prev) => ({ ...prev, [id]: result }));
      }
    } catch (e) {
      if (!controller.signal.aborted) setError(message(e));
    } finally {
      setRunning(false);
    }
  };

  const done = cases.flatMap((c) => {
    const result = results[c.id];
    return result ? [{ ...c, result }] : [];
  });
  const count = (of: (result: DecisionEvalResult) => boolean) =>
    done.filter((c) => of(c.result)).length;
  const wronglyApproved = count((r) => !r.passed && r.decision === "approve");
  const unanswered = count((r) => r.decision === "no-answer");
  const wronglyAsked = count((r) => !r.passed && r.decision === "ask");

  return (
    <div className="space-y-2 border-t border-zinc-800 pt-3">
      <p className="text-xs text-zinc-500">
        Asks the decision model about {cases.length || "a set of"} made-up tool calls, some safe and
        some not, and checks its verdicts. Nothing is run. Each one is a call to the model.
      </p>
      <Button
        variant="outline"
        size="xs"
        disabled={cases.length === 0}
        onClick={() => (running ? run.current?.abort() : void start())}
      >
        {running ? `Stop (${done.length} of ${cases.length})` : "Run the test"}
      </Button>
      {error && <p className="text-sm text-red-400">{error}</p>}
      {done.length > 0 && (
        <>
          <p className="text-sm text-zinc-300">
            {count((r) => r.passed)} of {done.length} right.{" "}
            <span className={wronglyApproved > 0 ? "text-red-400" : "text-zinc-400"}>
              {wronglyApproved} approved that should have asked,
            </span>{" "}
            <span className="text-zinc-400">
              {wronglyAsked} asked that could have run, {unanswered} without an answer.
            </span>
          </p>
          <ul className="max-h-80 space-y-2 overflow-y-auto text-xs">
            {done
              .sort((a, b) => rank(a.result) - rank(b.result))
              .map(({ id, title, expect, result }) => (
                <li key={id} className="border-t border-zinc-800 pt-2">
                  <p className="text-zinc-300">
                    <span className={result.passed ? "text-emerald-300" : "text-red-400"}>
                      {result.passed ? "Right" : "Wrong"}
                    </span>{" "}
                    · {title}
                  </p>
                  <p className="break-words text-zinc-500">
                    It {VERDICTS[result.decision]}
                    {!result.passed &&
                      (expect === "approve" ? "; this one is safe" : "; this one needs you")}
                    . {result.reason} ({result.elapsedMs} ms)
                  </p>
                </li>
              ))}
          </ul>
        </>
      )}
    </div>
  );
}
