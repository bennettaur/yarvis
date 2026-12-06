import { useCallback, useEffect, useRef, useState } from "react";
import { getHealth, retryStartup } from "../../lib/api";

type Phase = "connecting" | "migrating" | "ready" | "error";

const STATUS_MESSAGE: Record<"connecting" | "migrating", string> = {
  connecting: "Connecting to the local service…",
  migrating: "Preparing your database…",
};

// How long to wait before offering an escape hatch, so a stuck or very slow
// boot never traps the user (a migration that keeps failing, say).
const SLOW_AFTER_MS = 6000;

function BootSpinner() {
  return (
    <span className="inline-block h-6 w-6 animate-spin rounded-full border-2 border-zinc-700 border-t-indigo-400" />
  );
}

/**
 * Gates the app behind a loading screen until the server reports ready
 * (`/health` `ready: true`). The server applies database migrations on
 * startup; this surfaces that as "Preparing your database…" and lets the user
 * retry or continue if it stalls or fails. Retry after a failure asks the
 * server to run the migrations again.
 */
export default function BootGate({
  children,
  slowAfterMs = SLOW_AFTER_MS,
}: {
  children: React.ReactNode;
  slowAfterMs?: number;
}) {
  const [phase, setPhase] = useState<Phase>("connecting");
  const [detail, setDetail] = useState<string | null>(null);
  const [slow, setSlow] = useState(false);
  const [attempt, setAttempt] = useState(0);
  // The poll must stop here, or its next failed check puts the boot screen back over the app.
  const continuedAnyway = useRef(false);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new attempt starts the poll again
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const h = await getHealth();
        if (cancelled || continuedAnyway.current) return;
        if (h.ready === false) {
          if (h.phase === "error") {
            setDetail(h.error ?? "Database migration failed.");
            setPhase("error");
            return; // Stop polling; wait for the user to retry or continue.
          }
          setPhase("migrating");
        } else {
          setPhase("ready");
          return;
        }
      } catch {
        // Server not reachable yet (still starting); keep waiting.
        if (cancelled || continuedAnyway.current) return;
        setPhase("connecting");
      }
      timer = setTimeout(poll, 500);
    };
    void poll();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [attempt]);

  useEffect(() => {
    if (phase === "ready" || phase === "error") return;
    const t = setTimeout(() => setSlow(true), slowAfterMs);
    return () => clearTimeout(t);
  }, [phase, slowAfterMs]);

  // The server keeps retrying while the database is unreachable, but a
  // migration that failed waits for this request before it runs again.
  const retry = useCallback(async () => {
    setDetail(null);
    setSlow(false);
    setPhase("connecting");
    try {
      await retryStartup();
    } catch {
      // The poll shows whatever state the server is in, the failure included.
    }
    setAttempt((a) => a + 1);
  }, []);

  const proceed = useCallback(() => {
    continuedAnyway.current = true;
    setPhase("ready");
  }, []);

  if (phase === "ready") return <>{children}</>;

  return (
    <div className="flex h-screen flex-col items-center justify-center gap-5 bg-zinc-950 text-zinc-100">
      <div className="text-lg font-semibold tracking-tight">Yarvis</div>
      {phase === "error" ? (
        <div className="flex max-w-sm flex-col items-center gap-3 text-center">
          <p className="text-sm text-red-400">Couldn't start the local service.</p>
          {detail && <p className="break-words text-xs text-zinc-500">{detail}</p>}
          <div className="flex gap-2">
            <button
              onClick={() => void retry()}
              className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-medium hover:bg-indigo-500"
            >
              Retry
            </button>
            <button
              onClick={proceed}
              className="rounded-md border border-zinc-700 px-4 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800"
            >
              Continue anyway
            </button>
          </div>
        </div>
      ) : (
        <div className="flex flex-col items-center gap-3 text-center">
          <BootSpinner />
          <p className="text-sm text-zinc-400">{STATUS_MESSAGE[phase]}</p>
          {slow && (
            <button
              onClick={proceed}
              className="text-xs text-zinc-500 underline hover:text-zinc-300"
            >
              Continue anyway
            </button>
          )}
        </div>
      )}
    </div>
  );
}
