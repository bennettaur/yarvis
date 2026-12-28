import { useEffect, useState } from "react";
import { listProviders, type ProviderInfo } from "../../lib/chat";
import {
  type AllowedTool,
  type HeadsDownConfig,
  type NightShift,
  saveHeadsDownConfig,
  setToolAllowed,
  type WorkingHours,
} from "../../lib/headsDown";

const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const DEFAULT_HOURS: WorkingHours = { days: [1, 2, 3, 4, 5], start: "09:00", end: "17:00" };
const DEFAULT_NIGHT: NightShift = { start: "23:00", end: "07:00" };
const DEFAULT_DAILY_PASSES = 100;
const SELECT = "min-w-0 flex-1 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1";

function NumberField({
  label,
  value,
  onChange,
  min = 1,
  max,
}: {
  label: string;
  value: number;
  onChange: (value: number) => void;
  min?: number;
  max?: number;
}) {
  return (
    <label className="flex items-center justify-between gap-3 text-sm text-zinc-300">
      {label}
      <input
        type="number"
        min={min}
        max={max}
        value={value}
        onChange={(e) => {
          // A cleared or partial field isn't a number; keep the last one.
          const parsed = Number.parseInt(e.target.value, 10);
          if (Number.isFinite(parsed) && parsed >= min && (max === undefined || parsed <= max)) {
            onChange(parsed);
          }
        }}
        className="w-20 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-right"
      />
    </label>
  );
}

/**
 * Which model heads-down passes run on, the user's standing guidance, how often it looks at the
 * work, and when the user works. The working hours are also when it may tag people and merge, and
 * they are kept per machine.
 */
export default function HeadsDownSettings({
  config,
  allowedTools,
  onSaved,
}: {
  config: HeadsDownConfig;
  /** MCP tools it may call without asking; added from an approval, removed here. */
  allowedTools: AllowedTool[];
  onSaved: () => void;
}) {
  const [draft, setDraft] = useState(config);
  // The hours to go back to when "any time" is unticked.
  const [lastHours, setLastHours] = useState<WorkingHours>(config.workingHours ?? DEFAULT_HOURS);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Null until the catalogue loads, so a saved model isn't called unavailable meanwhile.
  const [providers, setProviders] = useState<ProviderInfo[] | null>(null);

  useEffect(() => {
    listProviders("chat")
      .then((catalog) => setProviders(catalog.filter((p) => p.models.length > 0)))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, []);

  useEffect(() => {
    setDraft(config);
    if (config.workingHours) setLastHours(config.workingHours);
  }, [config]);

  const set = <K extends keyof HeadsDownConfig>(key: K, value: HeadsDownConfig[K]) =>
    setDraft((d) => ({ ...d, [key]: value }));
  const hours = draft.workingHours;

  const setHours = (next: WorkingHours) => {
    setLastHours(next);
    set("workingHours", next);
  };

  const modelsFor = (providerId: string) =>
    providers?.find((p) => p.id === providerId)?.models ?? [];
  // A saved model whose provider or catalogue entry is gone still shows, so the
  // picker doesn't claim a different model than the one passes are set to use.
  const savedProviderMissing =
    draft.provider !== null && !providers?.some((p) => p.id === draft.provider);
  const savedModelMissing =
    draft.model !== null && !modelsFor(draft.provider ?? "").some((m) => m.id === draft.model);

  // A pass on a model it can't resolve fails rather than falling back to the default.
  const stale =
    providers !== null &&
    (savedProviderMissing ||
      savedModelMissing ||
      providers.some((p) => p.id === draft.provider && !p.available));

  const setProvider = (provider: string) => {
    const model = modelsFor(provider)[0]?.id;
    setDraft((d) => (model ? { ...d, provider, model } : { ...d, provider: null, model: null }));
  };
  const unavailable = providers ? " (unavailable)" : "";

  const toggleDay = (day: number) => {
    if (!hours) return;
    const days = hours.days.includes(day)
      ? hours.days.filter((d) => d !== day)
      : [...hours.days, day].sort();
    setHours({ ...hours, days });
  };

  const removeTool = async (id: string) => {
    setError(null);
    try {
      await setToolAllowed(id, false);
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const save = async () => {
    setSaving(true);
    setError(null);
    try {
      // Stop turns always-on off on the server while this form may still hold
      // it on, so it is only sent when the user changed it here.
      const { alwaysOn, ...rest } = draft;
      await saveHeadsDownConfig(alwaysOn === config.alwaysOn ? rest : draft);
      onSaved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const night = draft.nightShift;

  return (
    <div className="space-y-3">
      <label className="block space-y-1 text-sm text-zinc-300">
        <span className="flex items-center gap-2">
          <input
            type="checkbox"
            checked={draft.alwaysOn}
            onChange={(e) => set("alwaysOn", e.target.checked)}
          />
          Always on
        </span>
        <span className="block text-xs text-zinc-500">
          Keeps heads-down mode running with no focus, and starts it again after Yarvis restarts.
          Pause still pauses it. Stop turns this off.
        </span>
      </label>

      <div className="space-y-1 text-sm text-zinc-300">
        Model passes run on
        <div className="flex gap-2">
          <select
            aria-label="Heads-down provider"
            value={draft.provider ?? ""}
            onChange={(e) => setProvider(e.target.value)}
            className={SELECT}
          >
            <option value="">Default chat model</option>
            {savedProviderMissing && draft.provider && (
              <option value={draft.provider}>
                {draft.provider}
                {unavailable}
              </option>
            )}
            {providers?.map((p) => (
              <option key={p.id} value={p.id} disabled={!p.available}>
                {p.label}
                {p.available ? "" : " (no key)"}
              </option>
            ))}
          </select>
          <select
            aria-label="Heads-down model"
            value={draft.model ?? ""}
            disabled={!draft.provider}
            onChange={(e) => set("model", e.target.value)}
            className={SELECT}
          >
            {savedModelMissing && draft.model && (
              <option value={draft.model}>
                {draft.model}
                {unavailable}
              </option>
            )}
            {modelsFor(draft.provider ?? "").map((m) => (
              <option key={m.id} value={m.id}>
                {m.id}
              </option>
            ))}
          </select>
        </div>
        {stale && (
          <p className="text-xs text-amber-400">
            This model is no longer in the catalogue or its provider has no key, so passes will fail
            until you pick another.
          </p>
        )}
        <p className="text-xs text-zinc-500">
          Every pass is a full agent turn, so a cheaper model keeps the cost down. The change
          applies from the next pass.
        </p>
      </div>

      <label className="block space-y-1 text-sm text-zinc-300">
        Standing guidance
        <textarea
          value={draft.guidance ?? ""}
          onChange={(e) => set("guidance", e.target.value || null)}
          rows={4}
          maxLength={4000}
          placeholder="e.g. Don't merge PRs between 9:30 and 16:00 ET. Merging is fine on my personal repos at any time."
          aria-label="Standing guidance"
          className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
        />
        <span className="block text-xs text-zinc-500">
          Every pass follows this, on this machine only. It can't override asking you for approval.
        </span>
      </label>

      <NumberField
        label="Shortest sleep between passes (min)"
        value={draft.minSleepMinutes}
        onChange={(v) => set("minSleepMinutes", v)}
      />
      <NumberField
        label="Longest sleep (min)"
        value={draft.maxSleepMinutes}
        onChange={(v) => set("maxSleepMinutes", v)}
      />
      <NumberField
        label="Sleep when there's little to do (min)"
        value={draft.idleSleepMinutes}
        onChange={(v) => set("idleSleepMinutes", v)}
      />
      <NumberField
        label="You count as away after (min)"
        value={draft.userAwayAfterMinutes}
        onChange={(v) => set("userAwayAfterMinutes", v)}
      />
      <NumberField
        label="Longest a pass may run (min, up to 240)"
        value={draft.passTimeoutMinutes}
        max={240}
        onChange={(v) => set("passTimeoutMinutes", v)}
      />
      <NumberField
        label="Routines per pass (0 for none)"
        value={draft.maxRoutinesPerPass}
        // 0 is how routines are turned off; past 10 the server refuses the save.
        min={0}
        max={10}
        onChange={(v) => set("maxRoutinesPerPass", v)}
      />
      <NumberField
        label="Watch production after a ship's deploy (min, 0 for no minimum)"
        value={draft.shipMonitorWindowMinutes}
        min={0}
        max={1440}
        onChange={(v) => set("shipMonitorWindowMinutes", v)}
      />
      <NumberField
        label="Check production every (min, 5 to 240)"
        value={draft.shipCheckEveryMinutes}
        min={5}
        max={240}
        onChange={(v) => set("shipCheckEveryMinutes", v)}
      />

      <div className="space-y-2">
        <label className="flex items-center gap-2 text-sm text-zinc-300">
          <input
            type="checkbox"
            checked={draft.maxPassesPerDay !== null}
            onChange={(e) => set("maxPassesPerDay", e.target.checked ? DEFAULT_DAILY_PASSES : null)}
          />
          Limit passes per day
        </label>
        {draft.maxPassesPerDay !== null && (
          <NumberField
            label="Most passes in a day"
            value={draft.maxPassesPerDay}
            max={1440}
            onChange={(v) => set("maxPassesPerDay", v)}
          />
        )}
        <p className="text-xs text-zinc-500">
          Once it is reached, no pass runs until midnight, even for a message or an answer.
        </p>
      </div>

      <div className="space-y-2 border-t border-zinc-800 pt-3">
        <label className="flex items-center gap-2 text-sm text-zinc-300">
          <input
            type="checkbox"
            checked={night !== null}
            onChange={(e) => set("nightShift", e.target.checked ? DEFAULT_NIGHT : null)}
          />
          Night shift
        </label>
        {night && (
          <>
            <div className="flex items-center gap-2 text-sm text-zinc-300">
              From
              <input
                type="time"
                value={night.start}
                onChange={(e) => set("nightShift", { ...night, start: e.target.value })}
                aria-label="Night shift start"
                className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1"
              />
              to
              <input
                type="time"
                value={night.end}
                onChange={(e) => set("nightShift", { ...night, end: e.target.value })}
                aria-label="Night shift end"
                className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1"
              />
            </div>
            <NumberField
              label="Shortest sleep at night (min)"
              value={draft.nightShiftMinSleepMinutes}
              max={1440}
              onChange={(v) => set("nightShiftMinSleepMinutes", v)}
            />
            <p className="text-xs text-zinc-500">
              Every day. Passes are further apart, and a routine can slow down or skip these hours
              with nightShift in its file.
            </p>
          </>
        )}
      </div>

      <div className="space-y-2 border-t border-zinc-800 pt-3">
        <label className="flex items-center gap-2 text-sm text-zinc-300">
          <input
            type="checkbox"
            checked={hours === null}
            onChange={(e) => set("workingHours", e.target.checked ? null : lastHours)}
          />
          Any time is fine to tag people
        </label>
        {hours && (
          <>
            <div className="flex flex-wrap gap-1">
              {DAYS.map((name, day) => (
                <button
                  key={name}
                  type="button"
                  aria-pressed={hours.days.includes(day)}
                  onClick={() => toggleDay(day)}
                  className={`rounded px-2 py-0.5 text-xs ${
                    hours.days.includes(day)
                      ? "bg-indigo-600 text-white"
                      : "border border-zinc-700 text-zinc-400"
                  }`}
                >
                  {name}
                </button>
              ))}
            </div>
            <div className="flex items-center gap-2 text-sm text-zinc-300">
              From
              <input
                type="time"
                value={hours.start}
                onChange={(e) => setHours({ ...hours, start: e.target.value })}
                aria-label="Working hours start"
                className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1"
              />
              to
              <input
                type="time"
                value={hours.end}
                onChange={(e) => setHours({ ...hours, end: e.target.value })}
                aria-label="Working hours end"
                className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1"
              />
            </div>
            <p className="text-xs text-zinc-500">
              Outside these hours it sleeps longer, and doesn't tag anyone or bump review requests.
              An end at or before the start runs past midnight.
            </p>
          </>
        )}
      </div>

      <div className="space-y-1 border-t border-zinc-800 pt-3 text-sm text-zinc-300">
        MCP tools it may use without asking
        {allowedTools.length === 0 ? (
          <p className="text-xs text-zinc-500">
            None. Allow one from its approval under Needs you.
          </p>
        ) : (
          <ul className="space-y-1">
            {allowedTools.map((tool) => (
              <li key={tool.id} className="flex items-center justify-between gap-2 text-xs">
                <span className="truncate font-mono text-zinc-300" title={tool.id}>
                  {tool.name}
                </span>
                <button
                  type="button"
                  onClick={() => void removeTool(tool.id)}
                  aria-label={`Stop allowing ${tool.name}`}
                  className="text-zinc-500 hover:text-zinc-200"
                >
                  Remove
                </button>
              </li>
            ))}
          </ul>
        )}
        <p className="text-xs text-zinc-500">
          Auto-approval from the Tool manager is for chats you're watching, so it doesn't apply
          here, and a tool that changes has to be allowed again. A high-risk tool (one that deletes,
          deploys, merges, runs commands or messages people) always asks, even when it is listed
          here. A tool you confirmed as read on a server you trust runs without being listed. Every
          other MCP tool waits for your approval.
        </p>
      </div>

      <div className="flex items-center gap-3">
        <button
          type="button"
          disabled={saving}
          onClick={() => void save()}
          className="rounded-md bg-indigo-600 px-3 py-1 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
        >
          Save
        </button>
        {error && <span className="text-xs text-red-400">{error}</span>}
      </div>
    </div>
  );
}
