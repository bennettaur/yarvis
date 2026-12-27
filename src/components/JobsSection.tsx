import { useCallback, useEffect, useState } from "react";
import { getJobConfig, type JobConfig, type JobConfigResult, saveJobConfig } from "../lib/agents";
import { requestOpenPlace } from "../lib/nav";

/**
 * The transcript digest's consent panel. Separate from the job list on the
 * Automations page because the decision it asks for is not "is this running"
 * but "may this read my sessions and send them to a provider" — the one place
 * in the app where local files leave the machine, so the switch and the
 * directory list are both explicit.
 */
function DigestConsent({
  state,
  onSave,
  error,
}: {
  state: JobConfigResult | null;
  onSave: (config: JobConfig) => void;
  error: string | null;
}) {
  if (!state) return null;
  const { config, availableProjectDirs } = state;
  const allowed = new Set(config.ccDigestProjectDirs);

  const toggleDir = (dir: string) => {
    const next = new Set(allowed);
    if (next.has(dir)) next.delete(dir);
    else next.add(dir);
    onSave({ ...config, ccDigestProjectDirs: [...next] });
  };

  return (
    <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-4">
      <label className="flex items-start gap-2">
        <input
          type="checkbox"
          checked={config.ccDigestEnabled}
          onChange={() => onSave({ ...config, ccDigestEnabled: !config.ccDigestEnabled })}
          className="mt-1"
        />
        <span className="text-sm text-zinc-300">
          Summarize my Claude Code sessions each night
          <span className="mt-0.5 block text-xs text-zinc-500">
            Transcripts are read from <code>~/.claude</code> and sent to your configured LLM
            provider. They often contain pasted secrets and other people's data, so this is off
            until you turn it on and choose what it may read.
          </span>
        </span>
      </label>

      {config.ccDigestEnabled && (
        <div className="mt-3">
          <label className="mb-3 flex items-start gap-2">
            <input
              type="checkbox"
              checked={config.ccDigestAllWorkspaces}
              onChange={() =>
                onSave({ ...config, ccDigestAllWorkspaces: !config.ccDigestAllWorkspaces })
              }
              className="mt-1"
            />
            <span className="text-sm text-zinc-300">
              All Yarvis workspaces, including new ones
              <span className="mt-0.5 block text-xs text-zinc-500">
                Also reads every workspace you create from now on, without asking again, including
                ones started from an issue or on someone else's branch. Left out: reviews,
                workspaces opened from a pull request, factory plans and builds, revert
                investigations, offloaded tasks and the assistant's Claude Code tasks.
              </span>
            </span>
          </label>
          <p className="mb-1 text-xs uppercase tracking-wide text-zinc-500">
            {config.ccDigestAllWorkspaces ? "Other projects it may read" : "Projects it may read"}{" "}
            {allowed.size === 0 &&
              !config.ccDigestAllWorkspaces &&
              "— none chosen, so nothing is digested"}
          </p>
          {availableProjectDirs.length === 0 ? (
            <p className="text-sm text-zinc-600">No Claude Code projects found on this machine.</p>
          ) : (
            <ul className="max-h-56 space-y-1 overflow-y-auto">
              {availableProjectDirs.map((project) => (
                <li key={project.dir}>
                  <label className="flex items-center gap-2 text-sm text-zinc-300">
                    <input
                      type="checkbox"
                      checked={allowed.has(project.dir)}
                      onChange={() => toggleDir(project.dir)}
                    />
                    <span className="truncate font-mono text-xs">
                      {project.path ?? project.dir}
                    </span>
                  </label>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {error && <p className="mt-2 text-sm text-red-400">{error}</p>}
    </div>
  );
}

export default function JobsSection() {
  const [configState, setConfigState] = useState<JobConfigResult | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setConfigState(await getJobConfig());
      setConfigError(null);
    } catch (e) {
      setConfigError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const saveConfig = async (config: JobConfig) => {
    try {
      const saved = await saveJobConfig(config);
      setConfigState((prev) => (prev ? { ...prev, config: saved } : prev));
      setConfigError(null);
    } catch (e) {
      setConfigError(e instanceof Error ? e.message : String(e));
    }
  };

  useEffect(() => {
    void load();
  }, [load]);

  return (
    <section>
      <h2 className="mb-2 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Background jobs
      </h2>
      <p className="mb-3 text-sm text-zinc-500">
        Each one's schedule and last result are at the bottom of{" "}
        <button
          type="button"
          className="underline hover:text-zinc-300"
          onClick={() => requestOpenPlace({ kind: "tab", tab: "jobs" })}
        >
          Automations
        </button>
        .
      </p>

      <DigestConsent
        state={configState}
        onSave={(config) => void saveConfig(config)}
        error={configError}
      />
    </section>
  );
}
