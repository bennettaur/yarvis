import { useCallback, useEffect, useState } from "react";
import { acceptShapingPlan, getShapingPlan } from "../../lib/factoryShaping";
import { showInvisible } from "../../lib/hiddenText";
import {
  clearPlanEdit,
  editPlan,
  type PlanDraft,
  planEdit,
  type RepoDraft,
} from "../../lib/shapingEdits";
import { errorText } from "./board";
import HiddenWarning from "./HiddenWarning";

const BUTTON =
  "rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600 disabled:opacity-50";
const FIELD =
  "w-full rounded-md border border-zinc-800 bg-zinc-950 p-2 text-xs text-zinc-100 outline-none focus:border-zinc-600";

function TextField({
  label,
  value,
  rows,
  onChange,
}: {
  label: string;
  value: string;
  rows: number;
  onChange: (value: string) => void;
}) {
  return (
    <label className="block space-y-1 text-xs text-zinc-400">
      <span>{label}</span>
      <textarea
        className={`${FIELD} font-mono`}
        // As tall as the text, so blank lines can't push part of it out of sight.
        rows={Math.max(rows, value.split(/\r\n|\r|\n/).length)}
        value={value}
        onChange={(e) => onChange(e.target.value)}
      />
      <HiddenWarning text={value} />
    </label>
  );
}

function RepoFields({
  repo,
  onChange,
  onDrop,
}: {
  repo: RepoDraft;
  onChange: (next: RepoDraft) => void;
  onDrop: () => void;
}) {
  const name = repo.registered ?? repo.cloneUrl;
  return (
    <fieldset aria-label={name} className="space-y-2 rounded-lg border border-zinc-800 p-3">
      <div className="flex items-center gap-2">
        <h3 className="mr-auto min-w-0 break-all text-sm text-zinc-100">{showInvisible(name)}</h3>
        <button type="button" className={BUTTON} onClick={onDrop}>
          Drop
        </button>
      </div>
      <TextField
        label="Acceptance criteria, one per line"
        rows={5}
        value={repo.criteria}
        onChange={(criteria) => onChange({ ...repo, criteria })}
      />
      {repo.registered ? (
        <p className="text-xs text-zinc-500">
          Already in Yarvis. It keeps the settings you gave it.
        </p>
      ) : (
        <>
          <p className="text-xs text-amber-400">
            New to Yarvis. Accepting registers it. Its CLAUDE.md, skills and agents load in the
            sessions that build it, and builders follow the text below as your own instructions.
          </p>
          <label className="block space-y-1 text-xs text-zinc-400">
            <span>Clone URL</span>
            <input
              className={FIELD}
              value={repo.cloneUrl}
              onChange={(e) => onChange({ ...repo, cloneUrl: e.target.value })}
            />
            <HiddenWarning text={repo.cloneUrl} />
          </label>
          <TextField
            label="How to build and test it"
            rows={3}
            value={repo.buildAndTest}
            onChange={(buildAndTest) => onChange({ ...repo, buildAndTest })}
          />
          <TextField
            label="Tools for it"
            rows={3}
            value={repo.tooling}
            onChange={(tooling) => onChange({ ...repo, tooling })}
          />
        </>
      )}
    </fieldset>
  );
}

/**
 * The one review between a shaping session and builds that run on their own.
 * It shows the plan as it was when it opened, as raw text, and accepting is
 * refused if the session has changed it since.
 */
export default function PlanReviewPanel({
  runId,
  edited,
  onClose,
  onAccepted,
}: {
  runId: string;
  /** The plan as the user has changed it, which shows in place of the one loaded. */
  edited: PlanDraft | undefined;
  onClose: () => void;
  onAccepted: () => Promise<unknown>;
}) {
  const [loaded, setLoaded] = useState<PlanDraft | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setBusy(true);
    setError(null);
    const replaced = planEdit(runId);
    try {
      const next = await getShapingPlan(runId);
      setLoaded({
        plan: next,
        title: next.title,
        lineId: next.lines[0]?.id ?? "",
        repos: next.repos.map((repo, key) => ({
          ...repo,
          key,
          criteria: repo.criteria.filter((c) => c.trim() !== "").join("\n"),
        })),
      });
      // Edits made while it loaded stay.
      if (planEdit(runId) === replaced) clearPlanEdit(runId);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  }, [runId]);
  const draft = edited ?? loaded;
  // The edits can also go while the panel is open, when a request sent before
  // the user left the page finishes.
  const missing = draft === null && !busy && error === null;
  useEffect(() => {
    if (missing) void load();
  }, [missing, load]);

  const { plan = null, title = "", lineId = "", repos = [] } = draft ?? {};
  const change = (next: (draft: PlanDraft) => Partial<PlanDraft>) => {
    if (draft) editPlan(runId, draft, next);
  };

  // A line builds only in its own repos.
  const lines = (plan?.lines ?? []).filter(
    (line) =>
      line.repos === null ||
      repos.every((r) => r.registered !== null && line.repos?.includes(r.registered)),
  );
  const line = lines.some((l) => l.id === lineId) ? lineId : (lines[0]?.id ?? "");

  const accept = async (hash: string) => {
    setBusy(true);
    setError(null);
    try {
      await acceptShapingPlan(runId, {
        hash,
        title,
        lineId: line,
        repos: repos.map(({ cloneUrl, criteria, buildAndTest, tooling, registered }) => ({
          cloneUrl,
          criteria: criteria.split("\n").filter((c) => c.trim() !== ""),
          // The page doesn't show a registered repo's drafts, so they aren't sent.
          buildAndTest: registered ? "" : buildAndTest,
          tooling: registered ? "" : tooling,
        })),
      });
      // The accepted plan stays on screen until the page has read the new build.
      setLoaded(draft);
      clearPlanEdit(runId);
      await onAccepted();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const hash = plan?.hash ?? null;

  return (
    <section
      aria-label="Review the plan"
      className="min-h-0 flex-1 space-y-4 overflow-y-auto rounded-xl border border-zinc-800 p-4"
    >
      <div className="flex items-center gap-2">
        <h2 className="mr-auto text-sm font-medium text-zinc-100">Review the plan</h2>
        <button type="button" className={BUTTON} disabled={busy} onClick={() => void load()}>
          Load the latest
        </button>
        <button type="button" className={BUTTON} disabled={busy} onClick={onClose}>
          Back to the session
        </button>
      </div>
      <p className="text-xs text-zinc-500">
        Accepting starts one run with a build for each repo below, and approves the criteria. Each
        build opens its own draft PR, which you merge unless the line does. On a public repo the
        title and criteria are public once the PR opens.
      </p>
      {error ? (
        <p role="alert" className="text-xs text-red-400">
          {error}
        </p>
      ) : null}
      {plan?.problem ? <p className="text-xs text-amber-400">{plan.problem}</p> : null}
      {plan ? (
        <>
          <label className="block space-y-1 text-xs text-zinc-400">
            <span>Title</span>
            <input
              className={FIELD}
              value={title}
              onChange={(e) => change(() => ({ title: e.target.value }))}
            />
            <HiddenWarning text={title} />
          </label>
          <label className="block space-y-1 text-xs text-zinc-400">
            <span>Line</span>
            <select
              className={FIELD}
              value={line}
              onChange={(e) => change(() => ({ lineId: e.target.value }))}
            >
              {lines.map((l) => (
                <option key={l.id} value={l.id}>
                  {l.name}
                </option>
              ))}
            </select>
          </label>
          {repos.length === 0 ? (
            <p className="text-xs text-amber-400">
              The plan names no repos. Ask the session to write the plan, then load the latest.
            </p>
          ) : null}
          {repos.map((repo) => (
            <RepoFields
              key={repo.key}
              repo={repo}
              onChange={(next) =>
                change((d) => ({ repos: d.repos.map((r) => (r.key === repo.key ? next : r)) }))
              }
              onDrop={() => change((d) => ({ repos: d.repos.filter((r) => r.key !== repo.key) }))}
            />
          ))}
          <div className="space-y-1">
            <h3 className="text-xs text-zinc-400">
              The requirements, which every build gets as text to read
            </h3>
            <HiddenWarning text={plan.doc ?? ""} />
            <pre className="whitespace-pre-wrap break-words rounded-md border border-zinc-800 p-3 font-mono text-xs text-zinc-300">
              {showInvisible(plan.doc ?? "")}
            </pre>
          </div>
          <button
            type="button"
            className={BUTTON}
            disabled={busy || hash === null || repos.length === 0}
            onClick={() => hash !== null && void accept(hash)}
          >
            {busy ? "Working…" : "Accept and build"}
          </button>
        </>
      ) : null}
    </section>
  );
}
