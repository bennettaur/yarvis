import { useEffect, useState } from "react";
import { SidecarError } from "../lib/api";
import {
  type Approval,
  answerApproval,
  endSigningGrant,
  getMyDevice,
  getSshAgentStatus,
  listApprovals,
} from "../lib/auth";
import { invalidate, SIDECAR_FRESHNESS, useCachedResource } from "../lib/resourceCache";
import { onServerEvent } from "../lib/serverEvents";
import { VaultUnlockForm } from "./shell/VaultGate";

const APPROVALS_KEY = "server:approvals";
export const SIGNING_KEY = "server:ssh-agent";
/** The same key `DevicesSection` reads this device under, so both share it. */
const ME_KEY = "server:devices:me";

const BUTTON = "rounded-md border px-2.5 py-1 text-xs disabled:opacity-50";

/**
 * How long an approval may cover later requests, when it offers that. The Mac
 * and Android apps copy these in their `SigningGrant`.
 */
const GRANT_DURATIONS = [
  { secs: 60 * 60, label: "1 hour" },
  { secs: 4 * 60 * 60, label: "4 hours" },
  { secs: 8 * 60 * 60, label: "8 hours" },
];

/** The events that can start or end a signing grant. */
const SIGNING_EVENTS = [
  "approval.answered",
  "ssh_agent.grant_started",
  "ssh_agent.grant_ended",
  "vault.locked",
  "vault.unlocked",
];

export const formatClockTime = (ms: number) =>
  new Date(ms).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });

/**
 * The pending approvals and the signing agent's state, kept current from the
 * server's events. Shared by the approvals list and the top bar's padlock.
 */
export function useApprovals() {
  const approvals = useCachedResource(APPROVALS_KEY, listApprovals, SIDECAR_FRESHNESS);
  const signing = useCachedResource(SIGNING_KEY, getSshAgentStatus, SIDECAR_FRESHNESS);
  const myDevice = useCachedResource(ME_KEY, getMyDevice, SIDECAR_FRESHNESS);
  // Ending a grant needs the approve scope; without it the server answers 403.
  const canStop = myDevice.data?.scopes.includes("approve") ?? false;

  useEffect(() => {
    const reload = () => invalidate(APPROVALS_KEY);
    const reloadSigning = () => invalidate(SIGNING_KEY);
    const offs = [
      onServerEvent("approval.requested", reload),
      onServerEvent("approval.answered", reload),
      ...SIGNING_EVENTS.map((kind) => onServerEvent(kind, reloadSigning)),
    ];
    return () => {
      for (const off of offs) off();
    };
  }, []);

  const grantEnds = signing.data?.grantEndsAt;
  const [now, setNow] = useState(() => Date.now());
  // Re-render when the grant runs out, so it doesn't stay on screen after.
  useEffect(() => {
    if (grantEnds === undefined) return;
    const timer = setTimeout(() => setNow(Date.now()), Math.max(0, grantEnds - Date.now()));
    return () => clearTimeout(timer);
  }, [grantEnds]);
  const grantActive = grantEnds !== undefined && grantEnds > now;

  return {
    approvals,
    signing,
    pending: approvals.data ?? [],
    canStop,
    /** When signing without asking ends, while it is allowed; otherwise undefined. */
    grantEnds: grantActive ? grantEnds : undefined,
  };
}

/** Whether an approval's buttons work yet: each waits `armingMs` after it first shows. */
function useArming(ids: string[], armingMs: number): (id: string) => boolean {
  const [armed, setArmed] = useState<ReadonlySet<string>>(() => new Set());
  const key = ids.join(",");
  useEffect(() => {
    if (armingMs <= 0 || !key) return;
    const timers = key
      .split(",")
      .map((id) => setTimeout(() => setArmed((all) => new Set(all).add(id)), armingMs));
    return () => {
      for (const timer of timers) clearTimeout(timer);
    };
  }, [key, armingMs]);
  return (id) => armingMs <= 0 || armed.has(id);
}

/**
 * What the server is waiting on the user to allow, such as signing a commit.
 * Any device with the approve scope can answer, and the first answer wins.
 * A signature can also be approved for a while, which this shows until it
 * ends. `armingMs` holds each request's buttons for that long after it shows,
 * for a copy that can appear under the pointer.
 */
export default function ApprovalsList({ armingMs = 0 }: { armingMs?: number }) {
  const { approvals, signing, pending, canStop, grantEnds } = useApprovals();
  const grantActive = grantEnds !== undefined;
  const isArmed = useArming(
    pending.map((a) => a.id),
    armingMs,
  );
  const [busyId, setBusyId] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);
  /** What's typed in each approval's custom minutes field, by approval id. */
  const [customMinutes, setCustomMinutes] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);

  const answer = async (approval: Approval, approve: boolean, allowForSecs?: number) => {
    setError(null);
    setBusyId(approval.id);
    try {
      await answerApproval(approval.id, approve, allowForSecs);
    } catch (e) {
      // A 409 means another device answered first; the reload below shows it.
      if (!(e instanceof SidecarError && e.status === 409)) {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      setBusyId(null);
      invalidate(APPROVALS_KEY);
      if (allowForSecs !== undefined) invalidate(SIGNING_KEY);
    }
  };

  const stopGrant = async () => {
    setError(null);
    setStopping(true);
    try {
      await endSigningGrant();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setStopping(false);
      // Even after a failure: the grant may have ended some other way.
      invalidate(SIGNING_KEY);
    }
  };

  // With the secrets kept outside the vault, nothing else asks for the vault
  // passphrase, so signing is unlocked here.
  const signingVault = signing.data?.vault;

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">Approvals</h2>
      <p className="mb-4 text-xs text-zinc-500">
        Actions the server waits on you to allow. The first device to answer decides.
      </p>
      {(error ?? approvals.error ?? signing.error) && (
        <p className="mb-3 text-sm text-red-400" role="alert">
          {error ?? approvals.error ?? signing.error}
        </p>
      )}
      {signingVault === "locked" && (
        <div className="mb-3 rounded-md border border-zinc-800 px-3 py-3">
          <VaultUnlockForm
            prompt="Commit signing is locked. Unlock the vault with its own passphrase, not your sign-in one, to sign commits."
            onUnlocked={() => invalidate(SIGNING_KEY)}
          />
        </div>
      )}
      {signingVault === "uninitialized" && (
        <p className="mb-3 text-sm text-zinc-400">
          Commit signing needs a vault for its key. Run{" "}
          <code className="text-zinc-200">yarvis-server vault init</code> on the server.
        </p>
      )}
      {grantEnds !== undefined && (
        <div className="mb-3 flex items-center gap-3 rounded-md border border-amber-800 bg-amber-950/40 px-3 py-2">
          <span className="min-w-0 flex-1 text-sm text-amber-200">
            Signing commits without asking until {formatClockTime(grantEnds)}
          </span>
          {canStop && (
            <button
              type="button"
              className={`${BUTTON} border-amber-700 text-amber-200 hover:bg-amber-900`}
              disabled={stopping}
              onClick={() => void stopGrant()}
            >
              Stop
            </button>
          )}
        </div>
      )}
      {pending.length === 0 && !approvals.loading && !grantActive && (
        <p className="text-xs text-zinc-500">Nothing is waiting.</p>
      )}
      <ul className="space-y-2">
        {pending.map((approval) => {
          // While its answer is out, or before it has been on screen for `armingMs`.
          const held = busyId === approval.id || !isArmed(approval.id);
          const maxAllowForSecs = approval.maxAllowForSecs ?? 0;
          const offeredDurations = GRANT_DURATIONS.filter((d) => d.secs <= maxAllowForSecs);
          const maxMinutes = Math.floor(maxAllowForSecs / 60);
          const typedMinutes = customMinutes[approval.id] ?? "";
          const minutes = Number(typedMinutes);
          const customValid = /^\d+$/.test(typedMinutes) && minutes >= 1 && minutes <= maxMinutes;
          return (
            <li key={approval.id} className="rounded-md border border-zinc-800 px-3 py-2">
              <div className="flex items-center gap-3">
                <span className="min-w-0 flex-1 text-sm">
                  <span className="block break-all text-zinc-200">{approval.summary}</span>
                  <span className="block text-xs text-zinc-500">{approval.kind}</span>
                </span>
                <button
                  type="button"
                  className={`${BUTTON} border-emerald-700 text-emerald-300 hover:bg-emerald-950`}
                  disabled={held}
                  onClick={() => void answer(approval, true)}
                >
                  Approve
                </button>
                <button
                  type="button"
                  className={`${BUTTON} border-zinc-700 text-zinc-300 hover:bg-zinc-800`}
                  disabled={held}
                  onClick={() => void answer(approval, false)}
                >
                  Deny
                </button>
              </div>
              {maxMinutes >= 1 && (
                <form
                  className="mt-2 flex flex-wrap items-center gap-2 text-xs text-zinc-500"
                  onSubmit={(e) => {
                    e.preventDefault();
                    // Enter submits even while Allow is disabled.
                    if (customValid && !held) void answer(approval, true, minutes * 60);
                  }}
                >
                  <span>Approve and stop asking for</span>
                  {offeredDurations.map((d) => (
                    <button
                      key={d.secs}
                      type="button"
                      className={`${BUTTON} border-zinc-700 text-zinc-300 hover:bg-zinc-800`}
                      disabled={held}
                      onClick={() => void answer(approval, true, d.secs)}
                    >
                      {d.label}
                    </button>
                  ))}
                  <span>or</span>
                  <input
                    type="number"
                    min={1}
                    max={maxMinutes}
                    step={1}
                    placeholder={`1–${maxMinutes}`}
                    aria-label="Custom minutes"
                    value={typedMinutes}
                    disabled={held}
                    onChange={(e) =>
                      setCustomMinutes((all) => ({ ...all, [approval.id]: e.target.value }))
                    }
                    className="w-16 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-xs text-zinc-200 outline-none focus:border-zinc-500"
                  />
                  <span>min</span>
                  <button
                    type="submit"
                    className={`${BUTTON} border-zinc-700 text-zinc-300 hover:bg-zinc-800`}
                    disabled={held || !customValid}
                  >
                    Allow
                  </button>
                </form>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
