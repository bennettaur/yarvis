import { CheckIcon, ShieldAlertIcon, XIcon } from "lucide-react";
import { useEffect, useState } from "react";
import type { PendingApproval } from "../lib/chat";
import { effectiveRisk } from "../lib/mcp";
import { AUTO_OPEN_ARMING_MS } from "../lib/useArmed";
import { usePromptTool } from "../lib/usePromptTool";
import DecisionReviewNote from "./DecisionReviewNote";
import PromptToolTags from "./PromptToolTags";
import ServerText from "./ServerText";
import { Button } from "./ui/button";

/** How long a newly promoted call is immune to the keyboard shortcuts (ms). */
const ARMING_MS = 400;

/**
 * The approve/deny prompt for pending MCP tool calls: one bar above the thread
 * showing the front of the queue with a count, rather than a card per call
 * inside it, so several waiting calls don't push the conversation off screen.
 *
 * `A` and `D` answer the front of the queue, with two guards. The bar must be
 * on screen — Omni Chat stays mounted while hidden and its turn keeps running,
 * so an unscoped shortcut would approve a call the user cannot see. And a call
 * that has just moved to the front is briefly not answerable, so a keypress
 * meant for the previous one can't land on the tool that replaced it.
 *
 * "Always allow" is offered only for MCP tools, and only when the caller can
 * store the decision: a built-in's confirmation depends on how the turn was
 * composed, which is not a preference to record.
 */
export default function ToolApprovalBar({
  approvals,
  onRespond,
  onAlwaysAllow,
  visible = true,
  shortcuts = true,
}: {
  approvals: PendingApproval[];
  onRespond: (id: string, approved: boolean) => void;
  /**
   * Records standing consent for the tool, in chat and, when `headsDownToo`, in
   * heads-down mode. Then approves this call.
   */
  onAlwaysAllow?: (approval: PendingApproval, headsDownToo?: boolean) => void | Promise<void>;
  /**
   * False while the host is mounted but this bar isn't on screen — a hidden
   * Omni Chat or Chat tab keeps streaming, and its shortcuts must not answer for it.
   */
  visible?: boolean;
  /**
   * False for a copy floating over other pages, where the user's focus is on
   * something else and a stray `A` must not approve a call. Such a copy
   * doesn't offer heads-down consent either.
   */
  shortcuts?: boolean;
}) {
  const [showArgs, setShowArgs] = useState(false);
  const [armed, setArmed] = useState(false);
  const current = approvals[0];
  const shortcutsLive = visible && shortcuts;
  const mcpTool = current?.toolId?.startsWith("mcp:") ? current.toolId : null;
  const prompt = usePromptTool(visible ? mcpTool : null, current?.contentHash);

  // Also re-arms on coming back into view: a call that arrived while the host
  // was hidden would otherwise be answerable the instant it first appears.
  // A floating copy appears on its own, wherever the pointer is, so it waits
  // as long as the other prompts that open unasked.
  // biome-ignore lint/correctness/useExhaustiveDependencies: re-arm per call
  useEffect(() => {
    setArmed(false);
    if (!visible) return;
    const timer = setTimeout(() => setArmed(true), shortcuts ? ARMING_MS : AUTO_OPEN_ARMING_MS);
    return () => clearTimeout(timer);
  }, [current?.id, visible, shortcuts]);

  // Answer without leaving the composer. Ignored while the user is typing, so
  // an "a" in a sentence never approves anything.
  useEffect(() => {
    if (!current || !shortcutsLive || !armed) return;
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const typing =
        target?.tagName === "INPUT" ||
        target?.tagName === "TEXTAREA" ||
        // Selects jump to an option by its first letter.
        target?.tagName === "SELECT" ||
        target?.isContentEditable === true;
      if (typing || e.metaKey || e.ctrlKey || e.altKey) return;
      const key = e.key.toLowerCase();
      if (key !== "a" && key !== "d") return;
      e.preventDefault();
      onRespond(current.id, key === "a");
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [current, onRespond, shortcutsLive, armed]);

  // Each decision brings the next call forward; its arguments are its own to open.
  // A call that comes with a reason opens them: a convincing story shouldn't
  // be what the user approves on, without seeing what the call does.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reset per call
  useEffect(() => setShowArgs(Boolean(current?.reason)), [current?.id]);

  if (!current) return null;
  // Not offered once the tool is known to differ from the one asked about.
  const canRemember = onAlwaysAllow && mcpTool && (prompt.current || prompt.tool === undefined);
  // A refusal is reported in the chat, which a floating copy is away from. The
  // tool read again says here that it changed.
  const remember = async (headsDownToo?: boolean) => {
    const saving = onAlwaysAllow?.(current, headsDownToo);
    if (!saving) return;
    await saving;
    prompt.reload();
  };
  const highRisk = prompt.tool ? effectiveRisk(prompt.tool) === "high" : false;
  // A URL is the part of a fetch worth judging, since its query string can carry
  // data out, so it is shown in full rather than behind the arguments toggle.
  const url = (current.args as { url?: unknown } | null | undefined)?.url;
  // A heads-down routine's body reaches every later pass as the user's own
  // words, so it is shown as text to read, not left in a JSON blob. A built-in's
  // id is its bare name; an MCP tool's always has a server prefix.
  const routine = current.toolId === "save_heads_down_routine" ? asRoutineArgs(current.args) : null;
  const specialist = current.toolId === "create_specialist" ? asSpecialistArgs(current.args) : null;
  const readsBrowser =
    current.toolId === "delegate" &&
    (current.args as { browser?: unknown } | null)?.browser === true;

  return (
    <div
      // Only the floating copy ignores clicks until armed; in the chat the user
      // is already looking at the bar.
      inert={!shortcuts && !armed}
      aria-busy={!shortcuts && !armed}
      className="rounded-xl border border-amber-700/60 bg-amber-950/40 px-3 py-2 text-sm shadow-sm"
    >
      <div className="flex flex-wrap items-center gap-2">
        <ShieldAlertIcon aria-hidden="true" className="size-4 text-amber-400" />
        <span className="text-xs uppercase tracking-wide text-amber-400">Approve?</span>
        {/* The floating copy is narrow and has no chat around it, so it shows the whole name. */}
        <span className={`min-w-0 text-zinc-100 ${shortcuts ? "truncate" : "break-all"}`}>
          <span className="font-medium">{current.name}</span>
          {current.server && <span className="text-zinc-400"> on {current.server}</span>}
        </span>
        {approvals.length > 1 && (
          <span className="text-xs text-zinc-400">+{approvals.length - 1} waiting</span>
        )}
        {current.args !== undefined && current.args !== null && (
          <Button
            variant="ghost"
            size="xs"
            onClick={() => setShowArgs((v) => !v)}
            aria-expanded={showArgs}
            title="Show or hide the arguments this call will run with."
          >
            {showArgs ? "Hide arguments" : "Arguments"}
          </Button>
        )}
      </div>
      {/* Deny sits across the card from the approving buttons, so neither is hit by mistake. */}
      <div className="mt-2 flex items-center justify-between gap-2">
        <Button
          variant="outline"
          size="xs"
          onClick={() => onRespond(current.id, false)}
          title={
            shortcuts ? "Deny this call (press D when not typing in a field)." : "Deny this call."
          }
        >
          <XIcon />
          Deny {shortcuts && <kbd className="font-sans text-zinc-500">D</kbd>}
        </Button>
        <div className="flex items-center gap-2">
          {canRemember && (
            <Button
              variant="outline"
              size="xs"
              onClick={() => void remember()}
              title="Approve this call and skip the prompt for this tool on future typed turns (not spoken ones). Heads-down mode still asks."
            >
              Always allow in chat
            </Button>
          )}
          {/* The floating copy has no chat around it to judge the tool by, and
              nobody watches heads-down mode, so only the chat itself offers this.
              A high-risk tool asks there whatever is allowed. */}
          {canRemember && shortcuts && !highRisk && (
            <Button
              variant="outline"
              size="xs"
              onClick={() => void remember(true)}
              title="Approve this call, and let both your typed chat turns and heads-down mode call this tool without asking."
            >
              Always allow in chat and heads-down
            </Button>
          )}
          <Button
            size="xs"
            onClick={() => onRespond(current.id, true)}
            title={
              shortcuts
                ? "Approve this call (press A when not typing in a field)."
                : "Approve this call."
            }
          >
            <CheckIcon />
            Approve {shortcuts && <kbd className="font-sans text-indigo-200">A</kbd>}
          </Button>
        </div>
      </div>
      <PromptToolTags prompt={prompt} />
      {current.workspace && (
        <p className="mt-1 break-words text-xs text-zinc-300">
          <span className="text-zinc-500">Workspace: </span>
          <ServerText text={current.workspace} />
        </p>
      )}
      {typeof url === "string" && (
        <div className="mt-1 break-all font-mono text-xs text-amber-200">{url}</div>
      )}
      {readsBrowser && (
        <p className="mt-1 text-xs text-amber-200">
          This run may read the pages open in your signed-in Chrome.
        </p>
      )}
      {routine && <RoutinePreview routine={routine} />}
      {specialist && <SpecialistPreview specialist={specialist} />}
      {current.reason && (
        <p className="mt-1 text-xs text-zinc-300">
          <span className="text-zinc-500">The assistant says: </span>
          {current.reason}
        </p>
      )}
      <DecisionReviewNote review={current.decisionReview} />
      {showArgs && (
        <pre className="mt-2 max-h-40 overflow-auto whitespace-pre-wrap break-all rounded-md bg-zinc-950/70 p-2 text-xs text-zinc-400">
          {JSON.stringify(current.args, null, 2)}
        </pre>
      )}
    </div>
  );
}

interface RoutineArgs {
  name?: string;
  description?: string;
  every?: string;
  once?: boolean;
  replace?: boolean;
  tools?: string[];
  config?: Record<string, string | string[]>;
  body?: string;
}

function asRoutineArgs(args: unknown): RoutineArgs | null {
  return args && typeof args === "object" ? (args as RoutineArgs) : null;
}

/** The routine a save would write, laid out to be read before approving. */
function RoutinePreview({ routine }: { routine: RoutineArgs }) {
  const config = Object.entries(routine.config ?? {});
  return (
    <div className="mt-2 space-y-1 rounded-md bg-zinc-950/70 p-2 text-xs text-zinc-300">
      <p>
        <span className="font-mono text-zinc-100">{routine.name}</span>
        {routine.replace && (
          <span className="text-amber-300"> replaces the routine of this name</span>
        )}
        <span className="text-zinc-500"> · {routine.once ? "once" : `every ${routine.every}`}</span>
      </p>
      {routine.description && <p className="text-zinc-400">{routine.description}</p>}
      {routine.tools && routine.tools.length > 0 && (
        <p className="text-zinc-500">
          Tools: <span className="font-mono text-zinc-300">{routine.tools.join(", ")}</span>
        </p>
      )}
      {config.map(([key, value]) => (
        <p key={key} className="text-zinc-500">
          <span className="font-mono">{key}</span>:{" "}
          <span className="text-zinc-300">{Array.isArray(value) ? value.join(", ") : value}</span>
        </p>
      ))}
      <p className="text-zinc-500">Every pass that runs it is told:</p>
      <pre className="max-h-64 overflow-auto whitespace-pre-wrap font-sans text-zinc-200">
        {routine.body}
      </pre>
    </div>
  );
}

interface SpecialistArgs {
  name?: string;
  description?: string;
  tools?: string[];
  prompt?: string;
  fromOutsideContent?: boolean;
}

function asSpecialistArgs(args: unknown): SpecialistArgs | null {
  return args && typeof args === "object" ? (args as SpecialistArgs) : null;
}

/** Everything a new specialist's file would hold, laid out to be read before approving. */
function SpecialistPreview({ specialist }: { specialist: SpecialistArgs }) {
  return (
    <div className="mt-2 space-y-1 rounded-md bg-zinc-950/70 p-2 text-xs text-zinc-300">
      {specialist.fromOutsideContent && (
        <p className="text-amber-300">
          This chat has read text other people wrote. Check that this is something you want.
        </p>
      )}
      <p>
        <span className="font-mono text-zinc-100">{specialist.name}</span>
        <span className="text-zinc-500"> · new specialist</span>
      </p>
      <p className="text-zinc-400">{specialist.description}</p>
      <p className="text-zinc-500">
        Tools:{" "}
        <span className="font-mono text-zinc-300">{specialist.tools?.join(", ") || "none"}</span>
      </p>
      <p className="text-zinc-500">Every run of it is told:</p>
      <pre className="max-h-64 overflow-auto whitespace-pre-wrap font-sans text-zinc-200">
        {specialist.prompt}
      </pre>
    </div>
  );
}
