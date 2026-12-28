import { effectiveRisk, runsByRating } from "../lib/mcp";
import type { PromptTool } from "../lib/usePromptTool";
import RiskControl from "./RiskControl";
import ServerText from "./ServerText";
import ServerTrust from "./ServerTrust";

/**
 * The risk and server trust of the tool an approval prompt is about, set right
 * there. They decide about later calls, never the one that is waiting.
 */
export default function PromptToolTags({
  prompt,
  armed = true,
}: {
  prompt: PromptTool;
  /** False while a click may have been aimed at something else; the controls wait for it. */
  armed?: boolean;
}) {
  const { tool, current, busy, error } = prompt;
  if (tool === undefined && !error) return null;
  return (
    <div className="mt-2 space-y-1 text-xs">
      {tool && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
          <RiskControl tool={tool} disabled={busy || !armed || !current} onSet={prompt.setRisk} />
          {tool.server && (
            <ServerTrust server={tool.server} disabled={busy || !armed} onSet={prompt.setTrusted} />
          )}
        </div>
      )}
      {tool?.description && (
        <p className="max-h-20 overflow-auto whitespace-pre-wrap break-words text-zinc-400">
          <span className="text-zinc-500">Its server says: </span>
          <ServerText text={tool.description} />
        </p>
      )}
      {tool && current && <p className="text-zinc-500">{effectOf(tool)}</p>}
      {tool && !current && (
        <p className="text-amber-300">
          This tool may have changed since the call was made. Set its risk in the Tool manager.
        </p>
      )}
      {tool === null && <p className="text-amber-300">Its server no longer lists this tool.</p>}
      {error && (
        <p role="alert" className="text-red-400">
          {error}
        </p>
      )}
    </div>
  );
}

function effectOf(tool: NonNullable<PromptTool["tool"]>): string {
  if (effectiveRisk(tool) === "high") {
    return "High risk: heads-down mode always asks, even if you allowed it there.";
  }
  if (runsByRating(tool, tool.server)) {
    return "Later calls run without asking. This one still needs your answer.";
  }
  return "Asks each time, unless you allow it, or confirm it as read on a server you trust. This call still needs your answer.";
}
