import type { RegistryTool, ToolConsent } from "../lib/mcp";
import ServerText from "./ServerText";

const allowedIn = (t: RegistryTool) =>
  t.resetChat && t.resetHeadsDown ? "chat and heads-down" : t.resetChat ? "chat" : "heads-down";

/** The schema a tool declares: part of what the user is about to allow. */
export function ToolArguments({ tool }: { tool: RegistryTool }) {
  return (
    <details className="mt-1 text-xs text-zinc-500">
      <summary className="cursor-pointer">Arguments it takes</summary>
      <pre className="mt-1 max-h-40 overflow-auto whitespace-pre-wrap break-all">
        <ServerText text={JSON.stringify(tool.inputSchema, null, 2) ?? ""} />
      </pre>
    </details>
  );
}

/**
 * The tools that went back to asking because their server changed them. One
 * notice for all of them, gone once the user has decided about each.
 */
export default function ToolConsentResetNotice({
  tools,
  serverName,
  busy,
  onDecide,
}: {
  tools: RegistryTool[];
  serverName: (tool: RegistryTool) => string;
  busy: boolean;
  /** Sets each kind of consent on just the tools that lost it. */
  onDecide: (changes: { tools: RegistryTool[]; consent: ToolConsent }[]) => void;
}) {
  const reset = tools.filter((t) => t.resetChat || t.resetHeadsDown);
  if (reset.length === 0) return null;
  const decide = (allow: boolean) => {
    const changes: { tools: RegistryTool[]; consent: ToolConsent }[] = [
      { tools: reset.filter((t) => t.resetChat), consent: { chat: allow ? "auto" : "ask" } },
      { tools: reset.filter((t) => t.resetHeadsDown), consent: { headsDown: allow } },
    ];
    onDecide(changes.filter((change) => change.tools.length > 0));
  };
  return (
    <section
      aria-label="Tools that ask again"
      className="mb-4 rounded-lg border border-amber-500/30 bg-amber-500/5 p-3"
    >
      <p className="text-sm text-zinc-100">
        {reset.length === 1 ? "1 tool asks" : `${reset.length} tools ask`} again, because the server
        changed what it says the tool does or takes.
      </p>
      <p className="mt-1 text-xs text-zinc-400">
        The text below comes from the servers, not from Yarvis. Read it before you allow a tool
        again.
      </p>
      <ul className="mt-2 max-h-72 space-y-2 overflow-auto">
        {reset.map((t) => (
          <li key={t.id} className="rounded-md bg-zinc-950 p-2 text-xs">
            <div className="text-zinc-400">
              <span className="break-all font-mono text-zinc-100">
                <ServerText text={t.name} />
              </span>{" "}
              on {serverName(t)} · was allowed in {allowedIn(t)}
            </div>
            <blockquote className="mt-1 whitespace-pre-wrap break-words border-l border-zinc-700 pl-2 text-zinc-300">
              {t.description ? <ServerText text={t.description} /> : "No description."}
            </blockquote>
            <ToolArguments tool={t} />
          </li>
        ))}
      </ul>
      <div className="mt-3 flex flex-wrap gap-2">
        <button
          type="button"
          disabled={busy}
          onClick={() => decide(false)}
          className="rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
        >
          Keep asking
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => decide(true)}
          className="rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
        >
          Allow again where they were
        </button>
      </div>
    </section>
  );
}
