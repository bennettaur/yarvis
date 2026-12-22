import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { endSigningGrant } from "../../lib/auth";
import { invalidate } from "../../lib/resourceCache";
import { AUTO_OPEN_ARMING_MS, useArmed } from "../../lib/useArmed";
import ApprovalsList, { formatClockTime, SIGNING_KEY, useApprovals } from "../ApprovalsList";
import { Icon } from "./icons";

/**
 * The top bar's padlock for server approvals. Closed while every commit
 * signature asks first, open while signing is allowed for a while; clicking
 * it open ends that grant. A new request opens the approvals popover on its
 * own, since a `git commit` waits on the answer, and the popover closes again
 * once nothing is waiting.
 */
export default function ApprovalsLock() {
  const { signing, pending, canStop, grantEnds } = useApprovals();
  const [open, setOpen] = useState(false);
  const [endingGrant, setEndingGrant] = useState(false);
  const [endGrantError, setEndGrantError] = useState<string | null>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);

  // A server without the signing agent answers 404, which reads as null.
  const visible = Boolean(signing.data) || pending.length > 0;
  const popoverOpen = open && visible;

  // A click already under way mustn't hide a popover that opened by itself.
  const armed = useArmed(popoverOpen ? "approvals" : null, AUTO_OPEN_ARMING_MS);

  const previousPendingIds = useRef(new Set<string>());
  const openedForRequest = useRef(false);
  // Keyed on a string of ids, so a refetch with the same requests doesn't
  // reopen a popover the user closed.
  const pendingIds = pending.map((a) => a.id).join(",");
  useEffect(() => {
    const ids = pendingIds ? pendingIds.split(",") : [];
    if (ids.some((id) => !previousPendingIds.current.has(id))) {
      openedForRequest.current = true;
      setOpen(true);
    } else if (ids.length === 0 && openedForRequest.current) {
      // Answered: the popover came up for the request, so it goes with it.
      openedForRequest.current = false;
      setOpen(false);
    }
    previousPendingIds.current = new Set(ids);
  }, [pendingIds]);

  const close = useCallback(() => {
    openedForRequest.current = false;
    setEndGrantError(null);
    setOpen(false);
  }, []);

  useEffect(() => {
    if (!popoverOpen) return;
    const inside = (target: EventTarget | null) =>
      [buttonRef.current, popoverRef.current].some((el) => el?.contains(target as Node));
    const onPointerDown = (e: MouseEvent) => {
      if (!inside(e.target) && (armed || !openedForRequest.current)) close();
    };
    // Only from inside the popover: Escape typed in a terminal or editor
    // shouldn't hide a request a `git commit` is waiting on.
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && inside(e.target)) close();
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [popoverOpen, close, armed]);

  if (!visible) return null;

  const waitingCount = pending.length;
  // While a request waits, a click shows it rather than ending the grant.
  const clickEndsGrant = grantEnds !== undefined && canStop && waitingCount === 0;

  const endGrant = async () => {
    setEndGrantError(null);
    setEndingGrant(true);
    try {
      await endSigningGrant();
    } catch (e) {
      setEndGrantError(e instanceof Error ? e.message : String(e));
      // The error shows in the popover.
      setOpen(true);
    } finally {
      setEndingGrant(false);
      // Even after a failure: the grant may have ended some other way.
      invalidate(SIGNING_KEY);
    }
  };

  let label = "Commit signing asks every time";
  if (waitingCount > 0) {
    label = `${waitingCount} approval${waitingCount === 1 ? "" : "s"} waiting`;
  } else if (grantEnds !== undefined) {
    label = `Signing commits without asking until ${formatClockTime(grantEnds)}`;
    if (canStop) label += ". Click to lock.";
  }

  return (
    <>
      <button
        ref={buttonRef}
        type="button"
        onClick={() => {
          if (clickEndsGrant) void endGrant();
          else if (popoverOpen) close();
          else setOpen(true);
        }}
        disabled={endingGrant}
        title={label}
        aria-label={label}
        aria-haspopup="dialog"
        aria-expanded={popoverOpen}
        className={`relative flex h-7 w-7 items-center justify-center transition-colors disabled:opacity-50 ${
          grantEnds !== undefined || waitingCount > 0
            ? "text-amber-300 hover:text-amber-100"
            : "text-zinc-400 hover:text-zinc-100"
        }`}
      >
        <Icon name={grantEnds !== undefined ? "unlock" : "lock"} className="h-4.5 w-4.5" />
        {waitingCount > 0 && (
          <span className="absolute -right-1 -top-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-amber-400 px-1 text-[10px] font-semibold leading-none text-zinc-950">
            {waitingCount > 9 ? "9+" : waitingCount}
          </span>
        )}
      </button>
      {popoverOpen &&
        // On the body, because the top bar is its own stacking context: inside
        // it, the page below would paint over the popover.
        createPortal(
          <div
            ref={popoverRef}
            role="dialog"
            aria-label="Approvals"
            className="fixed right-4 top-14 z-40 w-96 max-w-[92vw] rounded-xl bg-zinc-950 shadow-xl"
          >
            {endGrantError && (
              <p className="px-5 pt-3 text-sm text-red-400" role="alert">
                {endGrantError}
              </p>
            )}
            {/* It can appear under the pointer, so its buttons wait a moment. */}
            <ApprovalsList armingMs={AUTO_OPEN_ARMING_MS} />
          </div>,
          document.body,
        )}
    </>
  );
}
