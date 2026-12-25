import { useCallback, useEffect, useState } from "react";
import {
  getAgentTool,
  setServerTrust,
  setToolsRisk,
  type ToolRisk,
  type ToolWithServer,
  toolChangedMessage,
} from "./mcp";

export interface PromptTool {
  /** Undefined while loading, null when the tool is no longer listed. */
  tool: ToolWithServer | null | undefined;
  /** The listed tool is the one the prompt was raised for. */
  current: boolean;
  busy: boolean;
  error: string | null;
  setRisk: (risk: ToolRisk) => void;
  setTrusted: (trusted: boolean) => void;
  /** Reads the tool again, after something else refused it as changed. */
  reload: () => void;
}

/** Rereads the tool of every prompt on screen, since several can be about one tool or server. */
const reloads = new Set<() => void>();

function reloadPrompts(): void {
  for (const reload of reloads) reload();
}

const messageOf = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * The rating and server trust of the MCP tool an approval prompt is about, and
 * changing them from there. Changing one never answers the call.
 *
 * @param toolId Null for a call that has no rating, such as a built-in's.
 * @param contentHash The definition the prompt was raised for.
 */
export function usePromptTool(
  toolId: string | null,
  contentHash: string | null | undefined,
): PromptTool {
  const [loaded, setLoaded] = useState<{ id: string; tool: ToolWithServer | null } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // The hash too: a prompt raised again for a changed tool needs the new definition.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reload per definition
  useEffect(() => {
    setLoaded(null);
    setError(null);
    if (!toolId) return;
    let stale = false;
    const load = () =>
      getAgentTool(toolId).then(
        (tool) => !stale && setLoaded({ id: toolId, tool }),
        (e) => !stale && setError(`Couldn't read this tool's risk: ${messageOf(e)}`),
      );
    const reload = () => void load();
    reload();
    reloads.add(reload);
    return () => {
      stale = true;
      reloads.delete(reload);
    };
  }, [toolId, contentHash]);

  // Never the last prompt's tool while this one's loads.
  const tool = loaded && loaded.id === toolId ? loaded.tool : undefined;
  const server = tool?.server;

  /** Runs one change, then has every prompt show what the server now has. */
  const save = useCallback(async (change: () => Promise<string | null>) => {
    setBusy(true);
    setError(null);
    let failure: string | null;
    try {
      failure = await change();
    } catch (e) {
      failure = messageOf(e);
    }
    reloadPrompts();
    setError(failure);
    setBusy(false);
  }, []);

  return {
    tool,
    current: Boolean(tool && contentHash && tool.contentHash === contentHash),
    busy,
    error,
    reload: reloadPrompts,
    setRisk: (risk) => {
      if (!tool || !contentHash) return;
      const { id, name, suggestedRisk } = tool;
      void save(async () => {
        const { updated } = await setToolsRisk([{ id, contentHash, suggestedRisk, risk }]);
        return updated.length > 0 ? null : toolChangedMessage(name);
      });
    },
    setTrusted: (trusted) => {
      if (!tool || !server) return;
      void save(async () => {
        await setServerTrust(server, trusted);
        return null;
      });
    },
  };
}
