import {
  effectiveRisk,
  type RegistryTool,
  riskierSuggestion,
  TOOL_RISKS,
  type ToolRisk,
} from "../lib/mcp";

const BUTTON =
  "rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";

/** An MCP tool's risk, whether it is the app's suggestion or the user's word, and setting it. */
export default function RiskControl({
  tool,
  disabled,
  onSet,
}: {
  tool: Pick<RegistryTool, "name" | "suggestedRisk" | "confirmedRisk">;
  disabled: boolean;
  onSet: (risk: ToolRisk) => void;
}) {
  const risk = effectiveRisk(tool);
  if (!risk) return null;
  const confirmed = tool.confirmedRisk !== null;
  const riskier = riskierSuggestion(tool);
  return (
    <span className="inline-flex flex-wrap items-center gap-2">
      <select
        value={risk}
        disabled={disabled}
        aria-label={`Risk of ${tool.name}`}
        title={TOOL_RISKS.find((r) => r.value === risk)?.hint}
        onChange={(e) => onSet(e.target.value as ToolRisk)}
        className={`rounded-md border bg-zinc-800 px-2 py-1 text-xs outline-none focus:border-zinc-500 ${
          risk === "high" ? "border-red-500/60 text-red-200" : "border-zinc-700"
        }`}
      >
        {TOOL_RISKS.map(({ value, label }) => (
          <option key={value} value={value}>
            Risk: {label}
          </option>
        ))}
      </select>
      <span className={`text-xs ${confirmed ? "text-emerald-400" : "text-amber-300"}`}>
        {confirmed ? "confirmed" : "suggested"}
      </span>
      {riskier && (
        <span title={riskier.hint} className="text-xs text-amber-300">
          suggested: {riskier.label}
        </span>
      )}
      {!confirmed && (
        <button
          type="button"
          disabled={disabled}
          onClick={() => onSet(risk)}
          aria-label={`Confirm the risk of ${tool.name}`}
          className={BUTTON}
        >
          Confirm
        </button>
      )}
    </span>
  );
}
