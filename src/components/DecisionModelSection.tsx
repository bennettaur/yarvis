import { type ReactNode, useCallback, useEffect, useState } from "react";
import { listProviders, type ProviderInfo } from "../lib/chat";
import {
  DEFAULT_DECISION_MODEL_CONFIG,
  type DecisionMode,
  type DecisionModelConfig,
  getDecisionModelConfig,
  saveDecisionModelConfig,
} from "../lib/decisionModel";
import { modelTakesEffort, withModel } from "../lib/effort";
import DecisionEvals from "./DecisionEvals";
import DecisionPlayground from "./DecisionPlayground";
import DecisionRecords from "./DecisionRecords";
import EffortSelect from "./EffortSelect";

/**
 * Which model answers quick judgements, the features that ask it, and a
 * playground for trying it. Only models tagged `decision` in the model
 * catalogue are offered.
 */

const FIELD =
  "w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500";

const MODES: Record<DecisionMode, string> = { off: "Off", trial: "Trial", on: "On" };
const ALL_MODES = ["off", "trial", "on"] as const;
const TRIAL_MODES = ["off", "trial"] as const;

/** A use that can be tried before it acts, or only tried. */
function ModeSetting<Mode extends DecisionMode>({
  title,
  modes,
  mode,
  disabled,
  onChange,
  children,
}: {
  title: string;
  modes: readonly Mode[];
  mode: Mode;
  disabled: boolean;
  onChange: (mode: Mode) => void;
  children: ReactNode;
}) {
  return (
    <label className="block text-sm text-zinc-300">
      <span className="flex items-center justify-between gap-2">
        {title}
        <select
          className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm outline-none focus:border-zinc-500 disabled:opacity-50"
          aria-label={title}
          value={mode}
          disabled={disabled}
          onChange={(e) => onChange(e.target.value as Mode)}
        >
          {modes.map((m) => (
            <option key={m} value={m}>
              {MODES[m]}
            </option>
          ))}
        </select>
      </span>
      <span className="block text-xs text-zinc-600">{children}</span>
    </label>
  );
}

export default function DecisionModelSection() {
  const [config, setConfig] = useState<DecisionModelConfig>(DEFAULT_DECISION_MODEL_CONFIG);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [playgroundOpen, setPlaygroundOpen] = useState(false);
  const [recordsOpen, setRecordsOpen] = useState(false);
  const [evalsOpen, setEvalsOpen] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const [saved, catalog] = await Promise.all([
        getDecisionModelConfig(),
        listProviders("decision"),
      ]);
      setConfig(saved);
      setProviders(catalog.filter((p) => p.models.length > 0));
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const save = useCallback(
    async (patch: Partial<DecisionModelConfig>) => {
      const previous = config;
      setConfig((prev) => ({ ...prev, ...patch }));
      try {
        setConfig(await saveDecisionModelConfig(patch));
        setError(null);
      } catch (e) {
        // A value left on screen next to an error would look saved when it wasn't.
        setConfig(previous);
        setError(e instanceof Error ? e.message : String(e));
      }
    },
    [config],
  );

  const selection = config.model;
  const modelsFor = (providerId: string) =>
    providers.find((p) => p.id === providerId)?.models ?? [];
  // A saved model that lost its `decision` tag or its key is ignored by the
  // server. Showing it as such beats a picker silently showing "None".
  const stale =
    selection !== null &&
    (!providers.find((p) => p.id === selection.provider)?.available ||
      !modelsFor(selection.provider).some((m) => m.id === selection.model));

  return (
    <section>
      <h2 className="mb-2 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Decision model
      </h2>
      <p className="mb-3 text-sm text-zinc-500">
        A model that makes quick judgements for the rest of the app. Whenever it fails or is unsure,
        the app does what it would without it. Tag a model with{" "}
        <code className="text-zinc-400">decision</code> in the model catalogue to offer it here.
      </p>

      <div className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/50 p-3">
        <div className="grid grid-cols-2 gap-2">
          <select
            aria-label="Decision model provider"
            className={FIELD}
            value={selection?.provider ?? ""}
            onChange={(e) => {
              const provider = e.target.value;
              const model = provider ? (modelsFor(provider)[0]?.id ?? "") : "";
              void save({ model: model ? { provider, model } : null });
            }}
          >
            <option value="">None</option>
            {stale && selection && !providers.some((p) => p.id === selection.provider) && (
              <option value={selection.provider}>{selection.provider} (unavailable)</option>
            )}
            {providers.map((p) => (
              <option key={p.id} value={p.id} disabled={!p.available}>
                {p.label}
                {p.available ? "" : " (no key)"}
              </option>
            ))}
          </select>
          <select
            aria-label="Decision model"
            className={FIELD}
            value={selection?.model ?? ""}
            disabled={!selection?.provider}
            onChange={(e) => {
              if (!selection?.provider) return;
              void save({ model: withModel(providers, selection, e.target.value) });
            }}
          >
            {stale && selection && <option value={selection.model}>{selection.model}</option>}
            {modelsFor(selection?.provider ?? "").map((m) => (
              <option key={m.id} value={m.id}>
                {m.id}
              </option>
            ))}
          </select>
        </div>
        {selection && modelTakesEffort(providers, selection.provider, selection.model) && (
          <div className="grid grid-cols-2 gap-2">
            <EffortSelect
              className={FIELD}
              ariaLabel="Decision model effort"
              value={selection.effort}
              onChange={(effort) => void save({ model: { ...selection, effort } })}
            />
            <p className="self-center text-xs text-zinc-500">
              A review runs before each MCP tool call it judges, so a low effort keeps it quick.
            </p>
          </div>
        )}
        {stale && (
          <p className="text-xs text-amber-400">
            This model is no longer tagged decision or its provider has no key, so the features
            below are off until you pick another.
          </p>
        )}

        <ModeSetting
          title="Auto mode for tool approvals"
          modes={ALL_MODES}
          mode={config.autoApproveTools}
          disabled={!selection}
          onChange={(autoApproveTools) => void save({ autoApproveTools })}
        >
          Before a chat asks you to approve a tool call, the decision model checks whether it
          matches what you asked for and is neither risky nor destructive. When it is on and sure,
          an MCP tool call runs without asking. Otherwise you are asked, and the prompt shows its
          verdict. Built-in tools and spoken turns always ask. On trial, everything asks. Each
          review sends your message, recent conversation and tool results to the decision model,
          including spoken turns, meetings and pages from the Chrome side panel. Pick one you trust
          with them; a local model keeps them on this machine.
        </ModeSetting>

        <ModeSetting
          title="Auto mode for heads-down mode"
          modes={ALL_MODES}
          mode={config.autoApproveHeadsDown}
          disabled={!selection}
          onChange={(autoApproveHeadsDown) => void save({ autoApproveHeadsDown })}
        >
          When it is on and heads-down mode wants to call an MCP tool you haven't allowed, it can go
          ahead without asking if you approved this exact call before, or your last three answers
          for that tool on the Heads down page were approvals, and the decision model says the call
          fits what you asked for and isn't risky or destructive. Built-in actions always ask. Calls
          approved this way are listed on the Heads down page and never count as your approval next
          time. On trial, everything asks. Either way, each approval shows the model's verdict, so
          every call that asks is sent to it.
        </ModeSetting>

        <label className="flex items-start gap-2 text-sm text-zinc-300">
          <input
            type="checkbox"
            className="mt-1"
            checked={config.routeComplexity}
            disabled={!selection}
            onChange={(e) => void save({ routeComplexity: e.target.checked })}
          />
          <span>
            Pick a model tier for specialists
            <span className="block text-xs text-zinc-600">
              When a specialist names no model or complexity tier of its own, the decision model
              reads the task it was given and picks the low, medium or max tier. Otherwise it runs
              on the default chat model, and so does a specialist that acts unattended. The task
              text is sent to the decision model.
            </span>
          </span>
        </label>

        <label className="flex items-start gap-2 text-sm text-zinc-300">
          <input
            type="checkbox"
            className="mt-1"
            checked={config.pickSpecialists}
            disabled={!selection}
            onChange={(e) => void save({ pickSpecialists: e.target.checked })}
          />
          <span>
            Pick specialists for delegated work
            <span className="block text-xs text-zinc-600">
              The assistant can ask which specialist fits a task, and the decision model picks one
              from their descriptions. The assistant then names it to run it, so an approval prompt
              always shows which one. If none clearly fits, the assistant picks for itself. A
              specialist that acts unattended is never picked; it runs only when named. The task
              text is sent to the decision model.
            </span>
          </span>
        </label>

        <label className="flex items-start gap-2 text-sm text-zinc-300">
          <input
            type="checkbox"
            className="mt-1"
            checked={config.checkWebPages}
            disabled={!selection}
            onChange={(e) => void save({ checkWebPages: e.target.checked })}
          />
          <span>
            Check web pages the assistant reads
            <span className="block text-xs text-zinc-600">
              When the assistant fetches a web page, the decision model says whether it looks like a
              prompt injection or a malicious page. A flagged page is still read, with a warning to
              you and the assistant. This only adds to the built-in checks, and a page it finds
              nothing in can still be unsafe. The page's text, title and site name are sent to the
              decision model, in several calls for a long page, which can take up to 8 seconds.
            </span>
          </span>
        </label>

        <ModeSetting
          title="Keep unimportant notifications quiet"
          modes={ALL_MODES}
          mode={config.triageAttention}
          disabled={!selection}
          onChange={(triageAttention) => void save({ triageAttention })}
        >
          The decision model judges finished work and what the assistant reports back, such as a
          scheduled task's result, and one that can wait comes in without a notification. It still
          shows in the attention bar. Everything else always notifies, questions and approvals
          included. While it decides, a notification can arrive up to 8 seconds late. The item's
          title and text are sent to the decision model.
        </ModeSetting>

        <ModeSetting
          title="Save facts and replace outdated memories"
          modes={ALL_MODES}
          mode={config.decideMemory}
          disabled={!selection}
          onChange={(decideMemory) => void save({ decideMemory })}
        >
          After each message you type in chat, the decision model checks whether it holds a fact
          worth keeping. If it does, and the assistant didn't change its memory on that turn, your
          chat model writes the fact down and it is saved. When the assistant remembers a fact in
          chat, the decision model also checks whether it replaces a similar stored one. The old one
          is kept, marked as replaced. Your messages and similar memories are sent to the decision
          model.
        </ModeSetting>

        <ModeSetting
          title="Review triage"
          modes={TRIAL_MODES}
          mode={config.reviewTriage}
          disabled={!selection}
          onChange={(reviewTriage) => void save({ reviewTriage })}
        >
          After a report's malicious intent check finishes, the decision model says whether each
          tripwire it was given looks harmless. The report doesn't change. Up to 20 tripwires a
          check are sent to the decision model, each with the code around it, but not the pull
          request's description. The answers and the code sent are kept in the database for about 30
          days. This can only be tried for now.
        </ModeSetting>

        <p className="text-xs text-zinc-600">
          Trial shows what the decision model would have done, without doing it: on the prompt for
          an approval, and under past decisions for notifications, memories and review triage.
        </p>

        <button
          type="button"
          onClick={() => setRecordsOpen((open) => !open)}
          className="block text-xs text-zinc-500 underline hover:text-zinc-300"
        >
          {recordsOpen ? "Hide past decisions" : "Show past decisions"}
        </button>
        {recordsOpen && <DecisionRecords />}

        {selection && (
          <>
            <button
              type="button"
              onClick={() => setPlaygroundOpen((open) => !open)}
              className="text-xs text-zinc-500 underline hover:text-zinc-300"
            >
              {playgroundOpen ? "Hide the playground" : "Try a decision"}
            </button>
            {playgroundOpen && <DecisionPlayground />}
            <button
              type="button"
              onClick={() => setEvalsOpen((open) => !open)}
              className="block text-xs text-zinc-500 underline hover:text-zinc-300"
            >
              {evalsOpen ? "Hide the approval test" : "Test its approvals"}
            </button>
            {evalsOpen && (
              // Results are the model's, so another model starts over.
              <DecisionEvals key={`${selection.provider}/${selection.model}/${selection.effort}`} />
            )}
          </>
        )}
      </div>

      {error && <p className="mt-2 text-sm text-red-400">{error}</p>}
    </section>
  );
}
