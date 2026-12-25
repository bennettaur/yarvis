import { useCallback, useEffect, useMemo, useState } from "react";
import { type DisplayError, formatError } from "../lib/errors";
import {
  effectiveRisk,
  listAgentTools,
  listMcpServers,
  type McpServer,
  type RegistryTool,
  runsByRating,
  setServerTrust,
  setToolSettings,
  setToolsConsent,
  setToolsRisk,
  type ToolApproval,
  type ToolConsent,
  type ToolConsentOutcome,
  type ToolPolicy,
  type ToolRisk,
} from "../lib/mcp";
import ErrorNotice from "./ErrorNotice";
import RiskControl from "./RiskControl";
import ServerText from "./ServerText";
import ServerTrust from "./ServerTrust";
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

const RATING_HINT =
  "Runs without asking whatever is set here, because you confirmed it only reads and you trust its server. Change its risk to have it ask.";

const chatHint = (approval: ToolApproval, byRating: boolean) =>
  byRating && approval === "ask" ? RATING_HINT : CHAT_HINTS[approval];

const headsDownHint = (allowed: boolean, risk: ToolRisk | null, byRating: boolean) =>
  byRating && !allowed
    ? RATING_HINT
    : risk === "high"
      ? "Heads-down mode always asks before a high-risk tool, even when it is allowed here."
      : allowed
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

type RiskFilter = "" | ToolRisk | "unconfirmed";

const RISK_FILTERS: { value: RiskFilter; label: string }[] = [
  { value: "", label: "Any risk" },
  { value: "read", label: "Read" },
  { value: "write", label: "Write" },
  { value: "high", label: "High risk" },
  { value: "unconfirmed", label: "Not confirmed" },
];

const matchesRisk = (tool: RegistryTool, filter: RiskFilter) =>
  filter === "" ||
  (filter === "unconfirmed"
    ? tool.suggestedRisk !== null && tool.confirmedRisk === null
    : effectiveRisk(tool) === filter);

const isUnconfirmed = (tool: RegistryTool) => matchesRisk(tool, "unconfirmed");

/** One request, and the tools it was about. */
interface ToolChange {
  tools: RegistryTool[];
  save: (tools: RegistryTool[]) => Promise<ToolConsentOutcome>;
}

/** Rates each tool as `risk`, or as suggested when left out. */
const rate = (tools: RegistryTool[], risk?: ToolRisk): ToolChange => ({
  tools,
  save: (wanted) =>
    setToolsRisk(
      wanted.flatMap((t) => {
        const rating = risk ?? t.suggestedRisk;
        return rating ? [{ ...t, risk: rating }] : [];
      }),
    ),
});

/**
 * The unified Tool Manager: lists every tool the agent can use — built-in and
 * MCP-sourced — grouped by source, and lets the user set each tool's policy
 * (always mounted, available via search, or disabled) and, for MCP tools,
 * whether chat and heads-down mode ask before calling it, one tool at a time or
 * for the ticked ones together. An MCP tool also has a risk rating and its server
 * a trust switch, which decide when it may run without either. Changes take effect on the next chat turn; no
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
  const [riskFilter, setRiskFilter] = useState<RiskFilter>("");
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

  /** Saves changes and reloads the list. Returns whether all were saved. */
  const save = useCallback(
    async (changes: ToolChange[]) => {
      setBusy(true);
      setSkipped([]);
      const names = new Set<string>();
      let failure: DisplayError | null = null;
      try {
        for (const { tools: wanted, save: send } of changes) {
          const { changed, missing } = await send(wanted);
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

  const saveConsent = (changes: { tools: RegistryTool[]; consent: ToolConsent }[]) =>
    save(
      changes.map(({ tools: wanted, consent }) => ({
        tools: wanted,
        save: (which) => setToolsConsent(which, consent),
      })),
    );

  const trustServer = async (server: McpServer, trusted: boolean) => {
    setBusy(true);
    let failure: DisplayError | null = null;
    try {
      await setServerTrust(server, trusted);
    } catch (e) {
      failure = formatError(e);
    }
    await refresh();
    if (failure) setError(failure);
    setBusy(false);
  };

  const groups = useMemo(() => {
    const serverById = new Map(servers.map((s) => [s.id, s]));
    const wanted = search.trim().toLowerCase();
    const shown = tools.filter(
      (t) =>
        (!serverFilter || t.serverId === serverFilter) &&
        matchesRisk(t, riskFilter) &&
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
      title: serverById.get(id)?.name ?? "Unknown server",
      server: serverById.get(id),
      tools: list,
    }));
    return { builtins, mcpGroups };
  }, [tools, servers, search, serverFilter, riskFilter]);

  const filtering = search.trim() !== "" || serverFilter !== "" || riskFilter !== "";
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
  const applyToPicked = async (saved: Promise<boolean>) => {
    if (await saved) tick(picked, false);
  };
  const unconfirmed = picked.filter(isUnconfirmed);

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Tool manager
      </h2>
      <p className="mb-4 text-xs text-zinc-500">
        Control how each tool is exposed to the agent. <strong>Always</strong> keeps it in context;{" "}
        <strong>Search</strong> makes it discoverable on demand; <strong>Disabled</strong> hides it.
        An MCP tool asks before every call unless you allow it, in chat and in heads-down mode
        separately. A tool you confirmed as <strong>Read</strong> on a server you trust runs without
        asking in both. A <strong>High risk</strong> tool always asks in heads-down mode. Tick tools
        to change several at once.
      </p>

      {error && <ErrorNotice error={error} onDismiss={() => setError(null)} className="mb-3" />}

      {skipped.length > 0 && (
        <p role="status" className="mb-3 break-words text-xs text-amber-300">
          Not changed, because they or their suggested risk changed, or the server removed them,
          since this list was read:{" "}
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
          <select
            value={riskFilter}
            onChange={(e) => setRiskFilter(e.target.value as RiskFilter)}
            aria-label="Risk"
            className={FIELD}
          >
            {RISK_FILTERS.map(({ value, label }) => (
              <option key={value} value={value}>
                {label}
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
              onClick={() => void applyToPicked(saveConsent([{ tools: picked, consent }]))}
              className={BUTTON}
            >
              {label}
            </button>
          ))}
          <button
            type="button"
            disabled={busy || unconfirmed.length === 0}
            onClick={() => void applyToPicked(save([rate(unconfirmed)]))}
            title="Confirms the suggested rating of each ticked tool you haven't rated yet."
            className={BUTTON}
          >
            Confirm suggested ratings
          </button>
          <select
            value=""
            disabled={busy}
            aria-label="Rate the ticked tools as"
            onChange={(e) => void applyToPicked(save([rate(picked, e.target.value as ToolRisk)]))}
            className={FIELD}
          >
            <option value="" disabled>
              Rate as…
            </option>
            <option value="read">Read</option>
            <option value="write">Write</option>
            <option value="high">High risk</option>
          </select>
          <p className="w-full text-xs text-zinc-500">
            Heads-down calls already waiting for you still need their own answer. Heads-down mode
            always asks before a high-risk tool, even when you allow it there.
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
                onRate: (t, risk) => void save([rate([t], risk)]),
                server: g.server,
                onTrust: (server, trusted) => void trustServer(server, trusted),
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
    onRate: (tool: RegistryTool, risk: ToolRisk) => void;
    server: McpServer | undefined;
    onTrust: (server: McpServer, trusted: boolean) => void;
  };
}) {
  const [expanded, setExpanded] = useState(open);
  useEffect(() => setExpanded(open), [open]);
  if (tools.length === 0) return null;
  // Shown in the header so a collapsed group still says which tools skip the prompt.
  const inChat = consentControls ? tools.filter((t) => t.approval === "auto").length : 0;
  const inHeadsDown = consentControls ? tools.filter((t) => t.headsDown).length : 0;
  const server = consentControls?.server;
  const byRating = tools.filter((t) => runsByRating(t, server)).length;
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
        {byRating > 0 && (
          <span className="font-normal normal-case text-amber-500">
            · {byRating} run as confirmed read
          </span>
        )}
      </summary>
      {expanded && consentControls && server && (
        <div className="mb-2 px-3">
          <ServerTrust
            server={server}
            disabled={consentControls.busy}
            onSet={(trusted) => consentControls.onTrust(server, trusted)}
          />
        </div>
      )}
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
                {consentControls && (
                  <div className="mt-1 flex flex-wrap items-center gap-2">
                    <RiskControl
                      tool={t}
                      disabled={consentControls.busy}
                      onSet={(risk) => consentControls.onRate(t, risk)}
                    />
                    {runsByRating(t, server) && (
                      <span className="text-xs text-amber-500">Runs without asking</span>
                    )}
                  </div>
                )}
              </div>
              <div className="flex shrink-0 flex-wrap items-center justify-end gap-2">
                {consentControls && (
                  <>
                    <select
                      value={t.approval}
                      disabled={consentControls.busy}
                      aria-label={`Chat approval for ${t.name}`}
                      title={chatHint(t.approval, runsByRating(t, server))}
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
                      title={headsDownHint(t.headsDown, effectiveRisk(t), runsByRating(t, server))}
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
