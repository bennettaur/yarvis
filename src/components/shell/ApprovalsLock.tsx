import { useEffect, useRef, useState } from "react";
import { endSigningGrant } from "../../lib/auth";
import { invalidate } from "../../lib/resourceCache";
import ApprovalsList, { formatClockTime, SIGNING_KEY, useApprovals } from "../ApprovalsList";
import { Icon } from "./icons";

/**
 * The top bar's padlock for server approvals. Closed while every commit
 * signature asks first, open while signing is allowed for a while; clicking
 * it open locks it again. A new request opens the approvals popover on its
 * own, since a `git commit` waits on the answer, and the popover closes again
 * once nothing is waiting.
 */
export default function ApprovalsLock() {
  const { signing, pending, canStop, grantEnds, grantActive } = useApprovals();
  const [open, setOpen] = useState(false);
  const [locking, setLocking] = useState(false);
  const [lockError, setLockError] = useState<string | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);

  const seenIds = useRef(new Set<string>());
  const openedForRequest = useRef(false);
  const pendingIds = pending.map((a) => a.id).join(",");
  useEffect(() => {
    const ids = pendingIds ? pendingIds.split(",") : [];
    if (ids.some((id) => !seenIds.current.has(id))) {
      openedForRequest.current = true;
      setOpen(true);
    } else if (ids.length === 0 && openedForRequest.current) {
      // Answered: the popover came up for the request, so it goes with it.
      openedForRequest.current = false;
      setOpen(false);
    }
    seenIds.current = new Set(ids);
  }, [pendingIds]);

  useEffect(() => {
    if (!open) return;
    const close = () => {
      openedForRequest.current = false;
      setOpen(false);
    };
    const onPointer = (e: MouseEvent) => {
      if (!rootRef.current?.contains(e.target as Node)) close();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
    };
    document.addEventListener("mousedown", onPointer);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onPointer);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  // A server without the signing agent answers 404, which reads as null.
  if (!signing.data && pending.length === 0) return null;

  const waiting = pending.length;
  const lockNow = grantActive && canStop && waiting === 0;

  const lock = async () => {
    setLockError(null);
    setLocking(true);
    try {
      await endSigningGrant();
    } catch (e) {
      setLockError(e instanceof Error ? e.message : String(e));
      setOpen(true);
    } finally {
      setLocking(false);
      invalidate(SIGNING_KEY);
    }
  };

  const label =
    waiting > 0
      ? `${waiting} approval${waiting === 1 ? "" : "s"} waiting`
      : grantActive && grantEnds !== undefined
        ? `Signing commits without asking until ${formatClockTime(grantEnds)}${canStop ? ". Click to lock." : ""}`
        : "Commit signing asks every time";

  return (
    <div ref={rootRef}>
      <button
        type="button"
        onClick={() => {
          if (lockNow) void lock();
          else setOpen((o) => !o);
        }}
        disabled={locking}
        title={label}
        aria-label={label}
        aria-expanded={open}
        className={`relative flex h-7 w-7 items-center justify-center transition-colors disabled:opacity-50 ${
          grantActive || waiting > 0
            ? "text-amber-300 hover:text-amber-100"
            : "text-zinc-400 hover:text-zinc-100"
        }`}
      >
        <Icon name={grantActive ? "unlock" : "lock"} className="h-4.5 w-4.5" />
        {waiting > 0 && (
          <span className="absolute -right-1 -top-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-amber-400 px-1 text-[10px] font-semibold leading-none text-zinc-950">
            {waiting > 9 ? "9+" : waiting}
          </span>
        )}
      </button>
      {open && (
        // Fixed, because the top bar clips what overflows it.
        <div className="fixed right-4 top-14 z-40 w-96 max-w-[92vw] rounded-xl bg-zinc-950 shadow-xl">
          {lockError && (
            <p className="px-5 pt-3 text-sm text-red-400" role="alert">
              {lockError}
            </p>
          )}
          <ApprovalsList />
        </div>
      )}
    </div>
  );
}
