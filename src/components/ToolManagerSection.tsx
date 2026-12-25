import { useCallback, useEffect, useMemo, useState } from "react";
import { type DisplayError, formatError } from "../lib/errors";
import {
  listAgentTools,
  listMcpServers,
  type McpServer,
  type RegistryTool,
  setToolSettings,
  setToolsConsent,
  type ToolApproval,
  type ToolConsent,
  type ToolPolicy,
} from "../lib/mcp";
import ErrorNotice from "./ErrorNotice";
import ServerText from "./ServerText";
import ToolConsentResetNotice, { ToolArguments } from "./ToolConsentResetNotice";

const POLICY_HINTS: Record<ToolPolicy, string> = {
  always: "Always loaded into the agent's context on every turn.",
  search: "Not loaded by default; the agent finds it with search_tools and mounts it when needed.",
  disabled: "Hidden from the agent entirely.",
};

const CHAT_HINTS: Record<ToolApproval, string> = {
  ask: "Chat asks you before every call to this tool.",
  auto: "Chat runs it without asking, on turns you typed rather than spoke.",
};

const headsDownHint = (allowed: boolean) =>
  allowed
    ? "Heads-down mode calls it without asking, except for calls that always need you, such as a merge outside working hours."
    : "Heads-down mode asks you before every call to this tool.";

const BUTTON =
  "rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";
const FIELD =
  "rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-xs outline-none focus:border-zinc-500";

/** What the bulk buttons set, in the order they show. */
const BULK_ACTIONS: { label: string; consent: ToolConsent }[] = [
  { label: "Allow in chat", consent: { chat: "auto" } },
  { label: "Allow in heads-down", consent: { headsDown: true } },
  { label: "Allow in both", consent: { chat: "auto", headsDown: true } },
  { label: "Ask everywhere", consent: { chat: "ask", headsDown: false } },
];

/**
 * The unified Tool Manager: lists every tool the agent can use — built-in and
 * MCP-sourced — grouped by source, and lets the user set each tool's policy
 * (always mounted, available via search, or disabled) and, for MCP tools,
 * whether chat and heads-down mode ask before calling it, one tool at a time or
 * for the ticked ones together. Changes take effect on the next chat turn; no
 * restart needed. Each group starts collapsed so a server with dozens of tools
 * doesn't turn the tab into a long scroll.
 *
 * Standing consent is offered for MCP tools only. A built-in's confirmation is
 * decided by how the turn was composed — a spoken turn was never proof-read —
 * which is not something a stored preference should be able to waive.
 */
export default function ToolManagerSection() {
  const [tools, setTools] = useState<RegistryTool[]>([]);
  const [servers, setServers] = useState<McpServer[]>([]);
  const [error, setError] = useState<DisplayError | null>(null);
  const [search, setSearch] = useState("");
  const [serverFilter, setServerFilter] = useState("");
  // The hash each tool had when it was ticked, so one that changes under the
  // selection drops out of it.
  const [ticked, setTicked] = useState<ReadonlyMap<string, string>>(new Map());
  const [busy, setBusy] = useState(false);
  const [skipped, setSkipped] = useState<string[]>([]);

  const refresh = useCallback(async () => {
    try {
      const [registry, mcpServers] = await Promise.all([listAgentTools(), listMcpServers()]);
      setTools(registry);
      setServers(mcpServers);
      setError(null);
    } catch (e) {
      setError(formatError(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const updatePolicy = useCallback(async (id: string, policy: ToolPolicy) => {
    try {
      const updated = await setToolSettings(id, { policy });
      setTools((prev) =>
        // Only the policy: the rest may describe a tool the user hasn't seen.
        prev.map((t) => (t.id === id ? { ...t, policy: updated.policy } : t)),
      );
    } catch (e) {
      setError(formatError(e));
    }
  }, []);

  /** Saves consent changes and reloads the list. Returns whether all were saved. */
  const saveConsent = useCallback(
    async (changes: { tools: RegistryTool[]; consent: ToolConsent }[]) => {
      setBusy(true);
      setSkipped([]);
      const names = new Set<string>();
      let failure: DisplayError | null = null;
      try {
        for (const { tools: wanted, consent } of changes) {
          const { changed, missing } = await setToolsConsent(wanted, consent);
          const skippedIds = new Set([...changed, ...missing]);
          for (const t of wanted) if (skippedIds.has(t.id)) names.add(t.name);
        }
      } catch (e) {
        failure = formatError(e);
      }
      // After a failure too: an earlier change in the list may have been saved.
      await refresh();
      setSkipped([...names]);
      if (failure) setError(failure);
      setBusy(false);
      return failure === null;
    },
    [refresh],
  );

  const groups = useMemo(() => {
    const serverName = new Map(servers.map((s) => [s.id, s.name]));
    const wanted = search.trim().toLowerCase();
    const shown = tools.filter(
      (t) =>
        (!serverFilter || t.serverId === serverFilter) &&
        (!wanted || `${t.name}\n${t.description}`.toLowerCase().includes(wanted)),
    );
    const builtins = shown.filter((t) => t.source === "builtin");
    const byServer = new Map<string, RegistryTool[]>();
    for (const t of shown) {
      if (t.source !== "mcp" || !t.serverId) continue;
      const list = byServer.get(t.serverId) ?? [];
      list.push(t);
      byServer.set(t.serverId, list);
    }
    const mcpGroups = [...byServer.entries()].map(([id, list]) => ({
      id,
      title: serverName.get(id) ?? "Unknown server",
      tools: list,
    }));
    return { builtins, mcpGroups };
  }, [tools, servers, search, serverFilter]);

  const filtering = search.trim() !== "" || serverFilter !== "";
  const isTicked = (t: RegistryTool) => ticked.get(t.id) === t.contentHash;
  // Only what the filter shows: a ticked tool it hides isn't acted on.
  const picked = groups.mcpGroups.flatMap((g) => g.tools).filter(isTicked);
  const tick = (which: RegistryTool[], on: boolean) =>
    setTicked((prev) => {
      const next = new Map(prev);
      for (const t of which) {
        if (on) next.set(t.id, t.contentHash);
        else next.delete(t.id);
      }
      return next;
    });
  const applyToPicked = async (consent: ToolConsent) => {
    if (await saveConsent([{ tools: picked, consent }])) tick(picked, false);
  };

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Tool manager
      </h2>
      <p className="mb-4 text-xs text-zinc-500">
        Control how each tool is exposed to the agent. <strong>Always</strong> keeps it in context;{" "}
        <strong>Search</strong> makes it discoverable on demand; <strong>Disabled</strong> hides it.
        An MCP tool asks before every call unless you allow it, in chat and in heads-down mode
        separately. Tick tools to change several at once.
      </p>

      {error && <ErrorNotice error={error} onDismiss={() => setError(null)} className="mb-3" />}

      {skipped.length > 0 && (
        <p role="status" className="mb-3 break-words text-xs text-amber-300">
          Not changed, because the server changed or removed them since this list was read:{" "}
          {skipped.map((name, i) => (
            <span key={name}>
              {i > 0 && ", "}
              <span className="font-mono">
                <ServerText text={name} />
              </span>
            </span>
          ))}
          . Check them in the list and try again.
        </p>
      )}

      <ToolConsentResetNotice
        tools={tools}
        serverName={(t) => servers.find((s) => s.id === t.serverId)?.name ?? "an unknown server"}
        busy={busy}
        onDecide={(changes) => void saveConsent(changes)}
      />

      {tools.length > 0 && (
        <div className="mb-3 flex flex-wrap items-center gap-2">
          <input
            type="search"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Search tools"
            aria-label="Search tools"
            className={`min-w-0 flex-1 ${FIELD}`}
          />
          <select
            value={serverFilter}
            onChange={(e) => setServerFilter(e.target.value)}
            aria-label="Server"
            className={FIELD}
          >
            <option value="">All tools</option>
            {servers.map((s) => (
              <option key={s.id} value={s.id}>
                {s.name}
              </option>
            ))}
          </select>
        </div>
      )}

      {picked.length > 0 && (
        <fieldset className="mb-3 flex flex-wrap items-center gap-2 rounded-lg border border-zinc-700 px-3 py-2">
          <legend className="px-1 text-xs text-zinc-400">
            {picked.length} {picked.length === 1 ? "tool" : "tools"} ticked
          </legend>
          {BULK_ACTIONS.map(({ label, consent }) => (
            <button
              key={label}
              type="button"
              disabled={busy}
              onClick={() => void applyToPicked(consent)}
              className={BUTTON}
            >
              {label}
            </button>
          ))}
          <p className="w-full text-xs text-zinc-500">
            Heads-down calls already waiting for you still need their own answer.
          </p>
        </fieldset>
      )}

      {tools.length === 0 ? (
        <p className="text-xs text-zinc-500">No tools registered yet.</p>
      ) : (
        <div className="space-y-3">
          <ToolGroup
            title="Built-in"
            tools={groups.builtins}
            open={filtering}
            onPolicy={updatePolicy}
          />
          {groups.mcpGroups.map((g) => (
            <ToolGroup
              key={g.id}
              title={g.title}
              tools={g.tools}
              open={filtering}
              onPolicy={updatePolicy}
              consentControls={{
                busy,
                isTicked,
                onTick: tick,
                onSet: (t, consent) => void saveConsent([{ tools: [t], consent }]),
              }}
            />
          ))}
          {groups.builtins.length === 0 && groups.mcpGroups.length === 0 && (
            <p className="text-xs text-zinc-500">No tools match.</p>
          )}
        </div>
      )}
    </section>
  );
}

function ToolGroup({
  title,
  tools,
  open,
  onPolicy,
  consentControls,
}: {
  title: string;
  tools: RegistryTool[];
  /** Opened while a filter is on, so what it found is in view. */
  open: boolean;
  onPolicy: (id: string, policy: ToolPolicy) => void;
  /** Present for MCP groups: a built-in has no standing consent to set. */
  consentControls?: {
    busy: boolean;
    isTicked: (tool: RegistryTool) => boolean;
    onTick: (tools: RegistryTool[], on: boolean) => void;
    onSet: (tool: RegistryTool, consent: ToolConsent) => void;
  };
}) {
  const [expanded, setExpanded] = useState(open);
  useEffect(() => setExpanded(open), [open]);
  if (tools.length === 0) return null;
  // Shown in the header so a collapsed group still says which tools skip the prompt.
  const inChat = consentControls ? tools.filter((t) => t.approval === "auto").length : 0;
  const inHeadsDown = consentControls ? tools.filter((t) => t.headsDown).length : 0;
  const allTicked = consentControls !== undefined && tools.every(consentControls.isTicked);
  return (
    <details className="group" open={expanded} onToggle={(e) => setExpanded(e.currentTarget.open)}>
      <summary className="mb-2 flex cursor-pointer list-none items-center gap-2 text-xs font-medium uppercase tracking-wide text-zinc-500">
        <span
          aria-hidden="true"
          className="text-zinc-600 transition-transform group-open:rotate-90"
        >
          ▶
        </span>
        {title}
        <span className="font-normal normal-case text-zinc-600">
          · {tools.length} {tools.length === 1 ? "tool" : "tools"}
        </span>
        {inChat > 0 && (
          <span className="font-normal normal-case text-amber-500">· {inChat} allowed in chat</span>
        )}
        {inHeadsDown > 0 && (
          <span className="font-normal normal-case text-amber-500">
            · {inHeadsDown} allowed in heads-down
          </span>
        )}
      </summary>
      {expanded && consentControls && (
        <label className="mb-2 flex items-center gap-2 px-3 text-xs text-zinc-400">
          <input
            type="checkbox"
            checked={allTicked}
            onChange={(e) => consentControls.onTick(tools, e.target.checked)}
          />
          Tick {tools.length === 1 ? "the tool" : `all ${tools.length} tools`} shown here
        </label>
      )}
      <div className="space-y-2">
        {/* A closed group's rows would still render on every keystroke in the search. */}
        {(expanded ? tools : []).map((t) => {
          const ticked = consentControls?.isTicked(t) ?? false;
          return (
            <div
              key={t.id}
              className="flex items-center justify-between gap-3 rounded-lg border border-zinc-800 px-3 py-2"
            >
              {consentControls && (
                <input
                  type="checkbox"
                  checked={ticked}
                  aria-label={`Tick ${t.name}`}
                  onChange={(e) => consentControls.onTick([t], e.target.checked)}
                />
              )}
              <div className="min-w-0 flex-1">
                <div className="truncate text-sm text-zinc-100">
                  <ServerText text={t.name} />
                </div>
                {t.description && (
                  // In full once ticked: it is what the user is about to allow.
                  <div
                    className={`text-xs text-zinc-500 ${
                      ticked ? "max-h-40 overflow-auto whitespace-pre-wrap break-words" : "truncate"
                    }`}
                  >
                    <ServerText text={t.description} />
                  </div>
                )}
                {ticked && <ToolArguments tool={t} />}
              </div>
              <div className="flex shrink-0 flex-wrap items-center justify-end gap-2">
                {consentControls && (
                  <>
                    <select
                      value={t.approval}
                      disabled={consentControls.busy}
                      aria-label={`Chat approval for ${t.name}`}
                      title={CHAT_HINTS[t.approval]}
                      onChange={(e) =>
                        consentControls.onSet(t, { chat: e.target.value as ToolApproval })
                      }
                      className={FIELD}
                    >
                      <option value="ask">Chat: ask</option>
                      <option value="auto">Chat: allowed</option>
                    </select>
                    <select
                      value={t.headsDown ? "allowed" : "ask"}
                      disabled={consentControls.busy}
                      aria-label={`Heads-down approval for ${t.name}`}
                      title={headsDownHint(t.headsDown)}
                      onChange={(e) =>
                        consentControls.onSet(t, { headsDown: e.target.value === "allowed" })
                      }
                      className={FIELD}
                    >
                      <option value="ask">Heads-down: ask</option>
                      <option value="allowed">Heads-down: allowed</option>
                    </select>
                  </>
                )}
                <select
                  value={t.policy}
                  aria-label={`Policy for ${t.name}`}
                  title={POLICY_HINTS[t.policy]}
                  onChange={(e) => onPolicy(t.id, e.target.value as ToolPolicy)}
                  className={FIELD}
                >
                  <option value="always">Always</option>
                  <option value="search">Search</option>
                  <option value="disabled">Disabled</option>
                </select>
              </div>
            </div>
          );
        })}
      </div>
    </details>
  );
}
