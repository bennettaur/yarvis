import { useCallback, useEffect, useState } from "react";
import {
  deleteSecret,
  listSecretStatus,
  SECRETS,
  type SecretKey,
  type SecretStatus,
  setSecret,
} from "../lib/keychain";
import { clearResourceCache } from "../lib/resourceCache";
import { StatusDot } from "./Dashboard";
import DatabaseUrlRow from "./DatabaseUrlRow";
import { GithubSignIn } from "./GithubSignIn";
import { MaskedInput } from "./MaskedInput";

/**
 * Manages the built-in app secrets (provider API keys, GitHub token, Google
 * OAuth client secret), and shows the database URL, which isn't one of them. Values live in whichever store
 * `SecretBackendSection` selects; a change takes effect on the server's next
 * call. Telegram's secrets have their own dedicated `TelegramSection`, and the
 * related non-secret settings live in `IntegrationSettingsSection`.
 */
export default function KeychainSection() {
  const [secrets, setSecrets] = useState<SecretStatus[]>([]);
  const [inputs, setInputs] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setSecrets(await listSecretStatus());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // A store can refuse a write — a locked 1Password, a dismissed Touch ID
  // prompt — so both of these report rather than leaving the user looking at a
  // cleared field that never saved. The input is cleared only once the write
  // has actually landed.
  const onSave = useCallback(
    async (key: SecretKey) => {
      const value = inputs[key]?.trim();
      if (!value) return;
      setError(null);
      try {
        await setSecret(key, value);
        setInputs((prev) => ({ ...prev, [key]: "" }));
        // Every cached answer was given under the credentials that just
        // changed, including which providers are configured at all, which the
        // PR tab holds for ten minutes.
        clearResourceCache();
        await refresh();
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    },
    [inputs, refresh],
  );

  const onClear = useCallback(
    async (key: SecretKey) => {
      setError(null);
      try {
        await deleteSecret(key);
        clearResourceCache();
        await refresh();
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    },
    [refresh],
  );

  // The server already stored the token and uses it from the next call.
  const onGithubSignedIn = useCallback(async () => {
    clearResourceCache();
    await refresh();
  }, [refresh]);

  const isPresent = (key: SecretKey) => secrets.find((s) => s.key === key)?.present ?? false;

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">Secrets</h2>
      <p className="mb-4 text-xs text-zinc-500">
        Stored in whichever secret store is selected above. Changes take effect right away.
      </p>
      <div className="space-y-5">
        <DatabaseUrlRow />
        {SECRETS.map((meta) => (
          <div key={meta.key}>
            <div className="mb-1 flex items-center justify-between">
              <label className="text-sm font-medium">{meta.label}</label>
              <span className="flex items-center gap-1.5 text-xs text-zinc-400">
                <StatusDot state={isPresent(meta.key)} />
                {isPresent(meta.key) ? "set" : "not set"}
              </span>
            </div>
            <p className="mb-2 text-xs text-zinc-500">{meta.help}</p>
            {meta.key === "github_token" && <GithubSignIn onSignedIn={onGithubSignedIn} />}
            <div className="flex gap-2">
              <MaskedInput
                value={inputs[meta.key] ?? ""}
                placeholder={meta.placeholder}
                onChange={(v) => setInputs((prev) => ({ ...prev, [meta.key]: v }))}
              />
              <button
                onClick={() => void onSave(meta.key)}
                className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium hover:bg-indigo-500"
              >
                Save
              </button>
              <button
                onClick={() => void onClear(meta.key)}
                disabled={!isPresent(meta.key)}
                className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-40"
              >
                Clear
              </button>
            </div>
          </div>
        ))}
      </div>
      {error && (
        <p className="mt-3 text-sm text-red-400">
          {error} — invoke commands require the app to run under Tauri.
        </p>
      )}
    </section>
  );
}
