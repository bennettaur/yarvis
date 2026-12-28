import { useState } from "react";
import type { NewRoutine, NightShiftMode } from "../../lib/headsDown";

const EMPTY_FORM = {
  name: "",
  description: "",
  once: false,
  every: "1d",
  workingHours: false,
  nightShift: "run" as NightShiftMode,
  tools: "",
  body: "",
};

/** A new routine, written to the user's routines folder. */
export default function RoutineForm({
  onSave,
  onCancel,
}: {
  onSave: (routine: NewRoutine) => Promise<void>;
  onCancel: () => void;
}) {
  const [form, setForm] = useState(EMPTY_FORM);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = <K extends keyof typeof EMPTY_FORM>(key: K, value: (typeof EMPTY_FORM)[K]) =>
    setForm((f) => ({ ...f, [key]: value }));

  const submit = async () => {
    setBusy(true);
    setError(null);
    const tools = form.tools
      .split(",")
      .map((t) => t.trim())
      .filter(Boolean);
    try {
      await onSave({
        name: form.name.trim(),
        description: form.description.trim(),
        ...(form.once ? { once: true } : { every: form.every.trim() }),
        workingHours: form.workingHours || undefined,
        nightShift: form.nightShift === "run" ? undefined : form.nightShift,
        tools: tools.length ? tools : undefined,
        body: form.body,
      });
      setForm(EMPTY_FORM);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const inputClass = "rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm";
  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <div className="grid gap-3 sm:grid-cols-[14rem_1fr]">
        <label className="space-y-1 text-xs text-zinc-400">
          Name
          <input
            value={form.name}
            onChange={(e) => set("name", e.target.value.toLowerCase())}
            placeholder="check-release"
            aria-label="Routine name"
            className={`${inputClass} block w-full font-mono`}
          />
        </label>
        <label className="space-y-1 text-xs text-zinc-400">
          Description
          <input
            value={form.description}
            onChange={(e) => set("description", e.target.value)}
            placeholder="One line, shown in this list"
            aria-label="Routine description"
            className={`${inputClass} block w-full`}
          />
        </label>
      </div>
      <div className="flex flex-wrap items-center gap-4 text-sm text-zinc-300">
        <label className="flex items-center gap-2">
          <input
            type="radio"
            name="routine-schedule"
            checked={!form.once}
            onChange={() => set("once", false)}
          />
          Repeats every
          <input
            value={form.every}
            onChange={(e) => set("every", e.target.value)}
            disabled={form.once}
            aria-label="Repeats every"
            title="Such as 30m, 3h or 1d. 15m to 30d."
            className={`${inputClass} w-20 disabled:opacity-50`}
          />
        </label>
        <label className="flex items-center gap-2">
          <input
            type="radio"
            name="routine-schedule"
            checked={form.once}
            onChange={() => set("once", true)}
          />
          Once, on the next pass with room
        </label>
        <label className="flex items-center gap-2">
          <input
            type="checkbox"
            checked={form.workingHours}
            onChange={(e) => set("workingHours", e.target.checked)}
          />
          Working hours only
        </label>
        <label className="flex items-center gap-2">
          Night shift
          <select
            value={form.nightShift}
            onChange={(e) => set("nightShift", e.target.value as typeof form.nightShift)}
            aria-label="Night shift"
            className={inputClass}
          >
            <option value="run">runs as usual</option>
            <option value="slow">runs less often</option>
            <option value="skip">skipped</option>
          </select>
        </label>
      </div>
      <label className="block space-y-1 text-xs text-zinc-400">
        Tools it uses (optional, comma-separated names from the Tool manager)
        <input
          value={form.tools}
          onChange={(e) => set("tools", e.target.value)}
          placeholder="slack_read_channel, list_events"
          aria-label="Routine tools"
          className={`${inputClass} block w-full font-mono`}
        />
      </label>
      <label className="block space-y-1 text-xs text-zinc-400">
        What a pass should do, in your own words
        <textarea
          value={form.body}
          onChange={(e) => set("body", e.target.value)}
          rows={6}
          placeholder="Read the #releases channel since yesterday and leave me a note in the bell listing what shipped. If nothing shipped, count it as done."
          aria-label="Routine instructions"
          className={`${inputClass} block w-full`}
        />
      </label>
      <p className="text-xs text-zinc-500">
        A pass runs this with nobody watching. Anything that reaches other people still waits for
        your approval. You can also ask the assistant in a chat to write one for you.
      </p>
      <div className="flex items-center gap-3">
        <button
          type="submit"
          disabled={busy || !form.name.trim() || !form.description.trim() || !form.body.trim()}
          className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
        >
          Save routine
        </button>
        <button
          type="button"
          onClick={onCancel}
          className="text-sm text-zinc-400 hover:text-zinc-200"
        >
          Cancel
        </button>
        {error && <span className="text-xs text-red-400">{error}</span>}
      </div>
    </form>
  );
}
