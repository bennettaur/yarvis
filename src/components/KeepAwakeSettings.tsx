import { useEffect, useState } from "react";
import { getKeepAwakeConfig, type KeepAwakeConfig, saveKeepAwakeConfig } from "../lib/keepAwake";

function Check({
  label,
  hint,
  checked,
  disabled,
  onChange,
}: {
  label: string;
  hint: string;
  checked: boolean;
  disabled: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <label className="flex cursor-pointer items-start gap-3 py-2">
      <input
        type="checkbox"
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
        className="mt-0.5 h-4 w-4 accent-indigo-500"
      />
      <span>
        <span className="block text-sm text-zinc-100">{label}</span>
        <span className="block text-xs text-zinc-500">{hint}</span>
      </span>
    </label>
  );
}

/**
 * How the Keep awake switch in the nav keeps the server's Mac up, and whether heads-down mode
 * turns it on by itself. Shown in Settings and on the Heads down page; each tick saves at once.
 */
export default function KeepAwakeSettings() {
  const [config, setConfig] = useState<KeepAwakeConfig | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getKeepAwakeConfig()
      .then(setConfig)
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, []);

  const save = async (next: KeepAwakeConfig) => {
    setSaving(true);
    setError(null);
    try {
      setConfig(await saveKeepAwakeConfig(next));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="space-y-1 rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">Keep awake</h2>
      <p className="text-xs text-zinc-500">
        The Keep awake button in the nav stops the Mac Yarvis's server runs on from sleeping while
        idle, so its agents keep working. Closing a laptop's lid still puts it to sleep, and it
        turns off when the server stops.
      </p>
      {config && (
        <>
          <Check
            label="Keep the display on too"
            hint="Otherwise the screen can still turn off and lock while Yarvis keeps working."
            checked={config.keepDisplayOn}
            disabled={saving}
            onChange={(keepDisplayOn) => void save({ ...config, keepDisplayOn })}
          />
          <Check
            label="Keep awake while heads-down mode runs"
            hint="Turns on by itself while a heads-down run is going, and off once it stops or pauses."
            checked={config.duringHeadsDown}
            disabled={saving}
            onChange={(duringHeadsDown) => void save({ ...config, duringHeadsDown })}
          />
        </>
      )}
      {error && <p className="text-xs text-red-400">{error}</p>}
    </section>
  );
}
