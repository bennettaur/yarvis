import type { McpServer } from "../lib/mcp";

/** Whether the user trusts an MCP server, where it runs, and changing that. */
export default function ServerTrust({
  server,
  disabled,
  onSet,
}: {
  server: McpServer;
  disabled: boolean;
  onSet: (trusted: boolean) => void;
}) {
  const address = server.url ?? [server.command, ...server.args].join(" ");
  return (
    <span className="inline-flex min-w-0 flex-wrap items-center gap-2 text-xs">
      <label className="flex items-center gap-1.5 text-zinc-300">
        <input
          type="checkbox"
          checked={server.trusted}
          disabled={disabled}
          onChange={(e) => onSet(e.target.checked)}
          aria-label={`Trust ${server.name}`}
          title="Tools you confirmed as read run without asking on a server you trust. Changing its address or command takes the trust away."
        />
        <span className={server.trusted ? "text-emerald-400" : "text-amber-300"}>
          {server.trusted ? "Trusted server" : "Untrusted server"}
        </span>
      </label>
      <span className="break-all font-mono text-zinc-500">{address}</span>
    </span>
  );
}
