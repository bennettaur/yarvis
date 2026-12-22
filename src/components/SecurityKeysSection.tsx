import { useState } from "react";
import { getMyDevice } from "../lib/auth";
import { writeClipboard } from "../lib/clipboard";
import { invalidatePrefix, SIDECAR_FRESHNESS, useCachedResource } from "../lib/resourceCache";
import {
  exportSecurityKeys,
  listSecurityKeys,
  registerSecurityKey,
  revokeSecurityKey,
  SECURITY_KEYS_KEY,
  SECURITY_KEYS_PREFIX,
  type SecurityKey,
  securityKeysUnavailable,
} from "../lib/securityKeys";
import { DEVICES_ME_KEY } from "./DevicesSection";

const BUTTON =
  "rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

const day = (ms: number) => new Date(ms).toLocaleDateString();

/** The hardware keys that sign pull request approvals. */
export default function SecurityKeysSection() {
  const me = useCachedResource(DEVICES_ME_KEY, getMyDevice, SIDECAR_FRESHNESS);
  const isAdmin = me.data?.scopes.includes("admin") ?? false;
  const keys = useCachedResource(
    isAdmin ? SECURITY_KEYS_KEY : null,
    listSecurityKeys,
    SIDECAR_FRESHNESS,
  );
  const [name, setName] = useState("");
  const [busy, setBusy] = useState<"add" | "copy" | SecurityKey["id"] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const unavailable = securityKeysUnavailable();

  if (!isAdmin) return null;

  const run = async (what: NonNullable<typeof busy>, action: () => Promise<unknown>) => {
    setBusy(what);
    setError(null);
    setCopied(false);
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };

  const add = () =>
    run("add", async () => {
      await registerSecurityKey(name.trim());
      setName("");
      invalidatePrefix(SECURITY_KEYS_PREFIX);
    });

  const revoke = (key: SecurityKey) => {
    if (
      !confirm(`Revoke ${key.name}? This can't be undone: the key would have to be added anew.`)
    ) {
      return;
    }
    void run(key.id, async () => {
      await revokeSecurityKey(key.id);
      invalidatePrefix(SECURITY_KEYS_PREFIX);
    });
  };

  const copyKeyFile = () =>
    run("copy", async () => {
      await writeClipboard(`${JSON.stringify(await exportSecurityKeys(), null, 2)}\n`);
      setCopied(true);
    });

  const active = (keys.data ?? []).filter((k) => !k.revokedAt);
  const problem = error ?? keys.error;

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Security keys
      </h2>
      <p className="mb-4 text-xs text-zinc-500">
        A YubiKey or Google Titan that signs your pull request approvals, so an approval needs your
        touch and the key's PIN. A key signs only from the address it was added on. Add two, so
        losing one doesn't lock you out.
      </p>

      {problem && (
        <p className="mb-3 text-sm text-red-400" role="alert">
          {problem}
        </p>
      )}

      <ul className="mb-4 divide-y divide-zinc-800 rounded-md border border-zinc-800">
        {active.map((key) => (
          <li key={key.id} className="flex items-center gap-3 px-3 py-2 text-sm">
            <span className="min-w-0 flex-1">
              <span className="block truncate text-zinc-200">{key.name}</span>
              <span className="block text-xs text-zinc-500">
                {key.vendor} · works on {key.rpId} · added {day(key.createdAt)} ·{" "}
                {key.lastUsedAt ? `last used ${day(key.lastUsedAt)}` : "never used"}
              </span>
            </span>
            <button
              type="button"
              className={BUTTON}
              disabled={busy !== null}
              onClick={() => revoke(key)}
            >
              {busy === key.id ? "Revoking…" : "Revoke"}
            </button>
          </li>
        ))}
        {active.length === 0 && keys.data !== null && (
          <li className="px-3 py-2 text-xs text-zinc-500">No security keys.</li>
        )}
      </ul>

      {unavailable ? (
        <p className="text-xs text-zinc-500">{unavailable}</p>
      ) : (
        <form
          className="flex flex-wrap items-end gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            void add();
          }}
        >
          <label className="text-xs text-zinc-400">
            <span className="mb-1 block uppercase tracking-wide">Key name</span>
            <input
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="Work YubiKey"
              className="w-48 rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 text-sm text-zinc-100"
            />
          </label>
          <button type="submit" className={BUTTON} disabled={busy !== null || !name.trim()}>
            {busy === "add" ? "Waiting for your key…" : "Add key"}
          </button>
        </form>
      )}

      {active.length > 0 && (
        <p className="mt-4 text-xs text-zinc-500">
          <button
            type="button"
            className={BUTTON}
            disabled={busy !== null}
            onClick={() => void copyKeyFile()}
          >
            {copied ? "Copied" : "Copy public keys"}
          </button>{" "}
          For a repo whose CI checks the signatures itself. They hold nothing secret.
        </p>
      )}
    </section>
  );
}
