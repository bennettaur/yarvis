import { type ReactNode, useEffect, useRef, useState } from "react";
import { FACTORY_CACHE_KEYS, lookupGithubUserId } from "../lib/factory";
import { listRepos, type Repo } from "../lib/repos";
import { invalidate } from "../lib/resourceCache";
import {
  AVAILABLE_BUILDER_ISOLATION,
  BUILDER_ISOLATION_LABEL,
  BUILTIN_HARNESS_ID,
  type BuilderIsolation,
  CONTAINER_CREDENTIAL_LABEL,
  CONTAINER_CREDENTIALS,
  type ContainerCredential,
  type FactoryLine,
  type FactoryLineFeeder,
  type FactoryLineInFlightMode,
  type FactoryLinePriority,
  type FactoryTracker,
  getSettings,
  MAX_CRITERIA_REVIEW_ROUNDS,
  MAX_FIX_ROUNDS,
  MAX_KEEP_QUEUED,
  MAX_LINE_IN_FLIGHT,
  MAX_QUESTION_ROUNDS,
  type Settings,
  setFactoryInFlightWarning,
  setFactoryLines,
} from "../lib/settings";

const PRIORITIES: FactoryLinePriority[] = ["low", "normal", "high", "urgent"];

const inputClass =
  "w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm outline-none focus:border-zinc-500";

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** The harnesses a line may name: the built-in one and those the assistant may start. */
function harnessChoices(settings: Settings): { id: string; name: string }[] {
  const builtin = {
    id: BUILTIN_HARNESS_ID,
    name: settings.agentName ?? settings.defaultAgentName,
  };
  const stored = (settings.agentHarnesses ?? [])
    .filter((h) => h.assistantMayUse || h.id === settings.defaultAgentHarness)
    .map((h) => ({ id: h.id, name: h.name || h.id }));
  return [builtin, ...stored];
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="text-xs text-zinc-400">
      <span className="mb-1 block">{label}</span>
      {children}
    </label>
  );
}

/** Where the line's tickets are also filed, with what Azure Boards needs. */
function TrackerFields({
  tracker,
  onChange,
}: {
  tracker: FactoryTracker | null;
  onChange: (next: FactoryTracker | null) => void;
}) {
  const pick = (kind: string) => {
    if (kind === "github") onChange({ kind });
    else if (kind === "azureBoards") onChange({ kind, project: "", itemType: "Task" });
    else onChange(null);
  };
  return (
    <>
      <Field label="File tickets in">
        <select
          aria-label="File tickets in"
          value={tracker?.kind ?? ""}
          onChange={(e) => pick(e.target.value)}
          className={inputClass}
        >
          <option value="">Nowhere: only in Yarvis</option>
          <option value="github">GitHub issues</option>
          <option value="azureBoards">Azure Boards</option>
        </select>
      </Field>
      {tracker?.kind === "azureBoards" ? (
        <>
          <Field label="Boards project">
            <input
              aria-label="Boards project"
              value={tracker.project}
              onChange={(e) => onChange({ ...tracker, project: e.target.value })}
              className={inputClass}
            />
          </Field>
          <Field label="Work item type">
            <input
              aria-label="Work item type"
              value={tracker.itemType}
              onChange={(e) => onChange({ ...tracker, itemType: e.target.value })}
              className={inputClass}
            />
          </Field>
          <Field label="Area path (optional)">
            <input
              aria-label="Area path (optional)"
              value={tracker.areaPath ?? ""}
              onChange={(e) => onChange({ ...tracker, areaPath: e.target.value || undefined })}
              className={inputClass}
            />
          </Field>
        </>
      ) : null}
    </>
  );
}

function newLine(taken: FactoryLine[]): FactoryLine {
  let n = taken.length + 1;
  while (taken.some((l) => l.id === `line-${n}`)) n += 1;
  return {
    id: `line-${n}`,
    name: "",
    priority: "normal",
    repos: [],
    harness: BUILTIN_HARNESS_ID,
    merge: "ask",
    inFlight: { limit: 1, mode: "hold" },
    maxQuestionRounds: 3,
    onVague: "stop",
    gateA: "auto",
    criteriaReview: "on",
    criteriaReviewRounds: 2,
    fixRounds: 2,
    feeder: null,
    confirmFed: true,
    builderIsolation: "host",
    containerCredential: "apiKey",
  };
}

function LineEditor({
  line,
  repos,
  harnesses,
  onChange,
  onRemove,
}: {
  line: FactoryLine;
  repos: Repo[];
  harnesses: { id: string; name: string }[];
  onChange: (next: FactoryLine) => void;
  onRemove: () => void;
}) {
  // Repos deleted since the line was saved. Listed so they can be unticked:
  // the server refuses a line naming a repo that isn't registered.
  const missing = line.repos.filter((id) => !repos.some((r) => r.id === id));
  const toggleRepo = (id: string) =>
    onChange({
      ...line,
      repos: line.repos.includes(id) ? line.repos.filter((r) => r !== id) : [...line.repos, id],
    });
  return (
    <div className="rounded-lg border border-zinc-800 p-3" data-line={line.id}>
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <Field label="Name">
          <input
            aria-label="Line name"
            value={line.name}
            onChange={(e) => onChange({ ...line, name: e.target.value })}
            className={inputClass}
          />
        </Field>
        <Field label="Id">
          <input
            aria-label="Line id"
            value={line.id}
            onChange={(e) => onChange({ ...line, id: e.target.value })}
            className={`${inputClass} font-mono`}
          />
        </Field>
        <Field label="Priority">
          <select
            aria-label="Priority"
            value={line.priority}
            onChange={(e) => onChange({ ...line, priority: e.target.value as FactoryLinePriority })}
            className={inputClass}
          >
            {PRIORITIES.map((p) => (
              <option key={p} value={p}>
                {p}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Harness">
          <select
            aria-label="Harness"
            value={line.harness}
            onChange={(e) => onChange({ ...line, harness: e.target.value })}
            className={inputClass}
          >
            {!harnesses.some((h) => h.id === line.harness) && (
              <option value={line.harness}>{line.harness} (unavailable)</option>
            )}
            {harnesses.map((h) => (
              <option key={h.id} value={h.id}>
                {h.name}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Builder isolation">
          <select
            aria-label="Builder isolation"
            value={line.builderIsolation ?? "host"}
            onChange={(e) =>
              onChange({ ...line, builderIsolation: e.target.value as BuilderIsolation })
            }
            className={inputClass}
          >
            {(["host", "locked", "container"] as const).map((mode) => (
              <option
                key={mode}
                value={mode}
                disabled={!AVAILABLE_BUILDER_ISOLATION.includes(mode)}
              >
                {BUILDER_ISOLATION_LABEL[mode]}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Container model credential">
          <select
            aria-label="Container model credential"
            value={line.containerCredential ?? "apiKey"}
            onChange={(e) => {
              const containerCredential = e.target.value as ContainerCredential;
              onChange({
                ...line,
                containerCredential,
                localModelUrl: containerCredential === "local" ? (line.localModelUrl ?? "") : null,
              });
            }}
            className={inputClass}
          >
            {CONTAINER_CREDENTIALS.map((credential) => (
              <option key={credential} value={credential}>
                {CONTAINER_CREDENTIAL_LABEL[credential]}
              </option>
            ))}
          </select>
        </Field>
        {line.containerCredential === "local" && (
          <Field label="Local model URL">
            <input
              aria-label="Local model URL"
              placeholder="http://127.0.0.1:11434"
              value={line.localModelUrl ?? ""}
              onChange={(e) => onChange({ ...line, localModelUrl: e.target.value })}
              className={inputClass}
            />
          </Field>
        )}
        <Field label="Builds at once">
          <input
            aria-label="In-flight limit"
            type="number"
            min={1}
            max={MAX_LINE_IN_FLIGHT}
            value={line.inFlight.limit}
            onChange={(e) =>
              onChange({ ...line, inFlight: { ...line.inFlight, limit: Number(e.target.value) } })
            }
            className={inputClass}
          />
        </Field>
        <Field label="At the limit">
          <select
            aria-label="At the limit"
            value={line.inFlight.mode}
            onChange={(e) =>
              onChange({
                ...line,
                inFlight: { ...line.inFlight, mode: e.target.value as FactoryLineInFlightMode },
              })
            }
            className={inputClass}
          >
            <option value="hold">Hold: wait for a slot</option>
            <option value="warn">Warn: start anyway</option>
          </select>
        </Field>
        <Field label="Questions the planner may ask">
          <input
            aria-label="Question rounds"
            type="number"
            min={0}
            max={MAX_QUESTION_ROUNDS}
            value={line.maxQuestionRounds}
            onChange={(e) => onChange({ ...line, maxQuestionRounds: Number(e.target.value) })}
            className={inputClass}
          />
        </Field>
        <Field label="Too vague to build">
          <select
            aria-label="Too vague to build"
            value={line.onVague}
            onChange={(e) =>
              onChange({ ...line, onVague: e.target.value as FactoryLine["onVague"] })
            }
            className={inputClass}
          >
            <option value="stop">Stop: fail the run</option>
            <option value="ask">Ask: wait for me</option>
          </select>
        </Field>
        <Field label="Criteria approval">
          <select
            aria-label="Criteria approval"
            value={line.gateA}
            onChange={(e) => onChange({ ...line, gateA: e.target.value as FactoryLine["gateA"] })}
            className={inputClass}
          >
            <option value="auto">Auto: build once written</option>
            <option value="ask">Ask: I approve first</option>
          </select>
        </Field>
        <Field label="Split into tickets">
          <select
            aria-label="Split into tickets"
            value={line.breakdown ?? "whenTooBig"}
            onChange={(e) =>
              onChange({ ...line, breakdown: e.target.value as FactoryLine["breakdown"] })
            }
            className={inputClass}
          >
            <option value="whenTooBig">When too big for one PR</option>
            <option value="always">Always</option>
          </select>
        </Field>
        <Field label="Ticket approval">
          <select
            aria-label="Ticket approval"
            value={line.gateB ?? line.gateA}
            onChange={(e) => onChange({ ...line, gateB: e.target.value as FactoryLine["gateB"] })}
            className={inputClass}
          >
            <option value="auto">Auto: build once split</option>
            <option value="ask">Ask: I approve first</option>
          </select>
        </Field>
        <Field label="Criteria checker">
          <select
            aria-label="Criteria checker"
            value={line.criteriaReview}
            onChange={(e) =>
              onChange({ ...line, criteriaReview: e.target.value as FactoryLine["criteriaReview"] })
            }
            className={inputClass}
          >
            <option value="on">On: review criteria and tickets</option>
            <option value="skip">Skip</option>
          </select>
        </Field>
        <Field label="Final check">
          <select
            aria-label="Final check"
            value={line.finalCheck ?? "on"}
            onChange={(e) =>
              onChange({ ...line, finalCheck: e.target.value as FactoryLine["finalCheck"] })
            }
            className={inputClass}
          >
            <option value="on">On: read the merged code</option>
            <option value="skip">Skip</option>
          </select>
        </Field>
        <Field label="Sign-off">
          <select
            aria-label="Sign-off"
            value={line.gateC ?? "auto"}
            onChange={(e) => onChange({ ...line, gateC: e.target.value as FactoryLine["gateC"] })}
            className={inputClass}
          >
            <option value="auto">Auto: finish once checked</option>
            <option value="ask">Ask: I sign off</option>
          </select>
        </Field>
        <TrackerFields
          tracker={line.tracker ?? null}
          onChange={(tracker) => onChange({ ...line, tracker })}
        />
        <Field label="Checker rounds">
          <input
            aria-label="Checker rounds"
            type="number"
            min={1}
            max={MAX_CRITERIA_REVIEW_ROUNDS}
            value={line.criteriaReviewRounds}
            disabled={line.criteriaReview === "skip"}
            onChange={(e) => onChange({ ...line, criteriaReviewRounds: Number(e.target.value) })}
            className={inputClass}
          />
        </Field>
        <Field label="PR fix rounds">
          <input
            aria-label="PR fix rounds"
            type="number"
            min={0}
            max={MAX_FIX_ROUNDS}
            value={line.fixRounds}
            onChange={(e) => onChange({ ...line, fixRounds: Number(e.target.value) })}
            className={inputClass}
          />
        </Field>
        {line.criteriaReview === "skip" && line.gateA === "auto" ? (
          <p role="alert" className="col-span-full text-xs text-amber-400">
            With the checker off and gate A automatic, the build follows whatever criteria the
            planner writes from the ticket, so whoever writes the ticket defines the spec.
          </p>
        ) : null}
        <Field label="Merge">
          <select
            aria-label="Merge"
            value={line.merge}
            onChange={(e) => onChange({ ...line, merge: e.target.value as FactoryLine["merge"] })}
            className={inputClass}
          >
            <option value="ask">You merge every PR</option>
            <option value="auto">When its review and CI pass</option>
          </select>
        </Field>
        {line.merge === "auto" ? (
          <p className="col-span-full text-xs text-zinc-500">
            Yarvis marks the PR ready and merges it as you. A PR its review sent to you, or one in a
            repo that builds as the GitHub App or is in Azure DevOps, still waits for you.
          </p>
        ) : null}
        <div className="flex items-end justify-end">
          <button
            type="button"
            onClick={onRemove}
            className="rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-400 hover:border-red-800 hover:text-red-300"
          >
            Delete line
          </button>
        </div>
      </div>
      <fieldset className="mt-2 text-xs text-zinc-400">
        <legend className="mb-1">Repos</legend>
        <div className="flex flex-wrap gap-3">
          {repos.map((repo) => (
            <label key={repo.id} className="flex items-center gap-1">
              <input
                type="checkbox"
                checked={line.repos.includes(repo.id)}
                onChange={() => toggleRepo(repo.id)}
              />
              {repo.owner}/{repo.repo}
            </label>
          ))}
          {missing.map((id) => (
            <label key={id} className="flex items-center gap-1 text-amber-400">
              <input type="checkbox" checked onChange={() => toggleRepo(id)} />
              missing repo <span className="font-mono">{id.slice(0, 8)}</span>
            </label>
          ))}
        </div>
      </fieldset>
      <FeederEditor key={line.id} line={line} repos={repos} onChange={onChange} />
    </div>
  );
}

/** Numbers from a comma- or space-separated list; anything else is dropped. */
function parseIds(text: string): number[] {
  return text
    .split(/[\s,]+/)
    .filter((part) => /^\d+$/.test(part))
    .map(Number);
}

function parseLabels(text: string): string[] {
  return text
    .split(",")
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
}

/**
 * Whether the line feeds itself from a repo's open issues, and whose. The
 * author list holds numeric GitHub ids; a login is looked up to its id.
 */
function FeederEditor({
  line,
  repos,
  onChange,
}: {
  line: FactoryLine;
  repos: Repo[];
  onChange: (next: FactoryLine) => void;
}) {
  const feeder = line.feeder ?? null;
  // Kept as typed, so a half-written list isn't rewritten under the cursor.
  const [authorsText, setAuthorsText] = useState(feeder?.authorIds.join(", ") ?? "");
  const [labelsText, setLabelsText] = useState(feeder?.labels.join(", ") ?? "");
  const [keepText, setKeepText] = useState(String(feeder?.keepQueued ?? 1));
  const [login, setLogin] = useState("");
  const [lookupError, setLookupError] = useState<string | null>(null);
  // A lookup answers later: it adds to what is there then, not to what was
  // there when it was asked.
  const latest = useRef({ line, authorsText });
  latest.current = { line, authorsText };
  const lineRepos = repos.filter((r) => line.repos.includes(r.id));
  const setFeeder = (next: FactoryLineFeeder | null) => onChange({ ...line, feeder: next });

  const turnOn = () => {
    setAuthorsText("");
    setLabelsText("");
    setKeepText("1");
    setFeeder({
      kind: "github-issues",
      repo: line.repos[0] ?? "",
      authorIds: [],
      keepQueued: 1,
      labels: [],
    });
  };

  const lookUp = async () => {
    setLookupError(null);
    try {
      const id = await lookupGithubUserId(login.trim());
      const { line: now, authorsText: typed } = latest.current;
      if (!now.feeder) return;
      setLogin("");
      if (parseIds(typed).includes(id)) return;
      const kept = typed.replace(/[\s,]+$/, "");
      const text = kept === "" ? String(id) : `${kept}, ${id}`;
      setAuthorsText(text);
      onChange({ ...now, feeder: { ...now.feeder, authorIds: parseIds(text) } });
    } catch (e) {
      setLookupError(errorText(e));
    }
  };

  return (
    <fieldset className="mt-3 text-xs text-zinc-400">
      <legend className="mb-1">Feeder</legend>
      <label className="flex items-center gap-1">
        <input
          type="checkbox"
          aria-label="Feed from GitHub issues"
          checked={feeder !== null}
          disabled={feeder === null && line.repos.length === 0}
          onChange={() => (feeder ? setFeeder(null) : turnOn())}
        />
        Keep this line queued from a repo's open issues, oldest first
      </label>
      {feeder === null && line.repos.length === 0 && (
        <p className="mt-1 text-amber-400">
          Add a repo to this line first: the feeder reads one of the line's repos.
        </p>
      )}
      {feeder ? (
        <div className="mt-2 grid grid-cols-2 gap-2 sm:grid-cols-4">
          <Field label="Issues from">
            <select
              aria-label="Feeder repo"
              value={feeder.repo}
              onChange={(e) => setFeeder({ ...feeder, repo: e.target.value })}
              className={inputClass}
            >
              {!lineRepos.some((r) => r.id === feeder.repo) && (
                <option value={feeder.repo}>Pick one of the line's repos</option>
              )}
              {lineRepos.map((r) => (
                <option key={r.id} value={r.id}>
                  {r.owner}/{r.repo}
                </option>
              ))}
            </select>
          </Field>
          <Field label="Keep queued">
            <input
              aria-label="Keep queued"
              type="number"
              min={1}
              max={MAX_KEEP_QUEUED}
              value={keepText}
              onChange={(e) => {
                setKeepText(e.target.value);
                // A cleared field keeps the last number until a new one is typed.
                const n = Number(e.target.value);
                if (e.target.value.trim() !== "" && Number.isInteger(n)) {
                  setFeeder({ ...feeder, keepQueued: n });
                }
              }}
              className={inputClass}
            />
          </Field>
          <Field label="Opened by (GitHub user ids)">
            <input
              aria-label="Author ids"
              value={authorsText}
              onChange={(e) => {
                setAuthorsText(e.target.value);
                setFeeder({ ...feeder, authorIds: parseIds(e.target.value) });
              }}
              className={`${inputClass} font-mono`}
            />
          </Field>
          <Field label="Only with labels">
            <input
              aria-label="Feeder labels"
              placeholder="Any"
              value={labelsText}
              onChange={(e) => {
                setLabelsText(e.target.value);
                setFeeder({ ...feeder, labels: parseLabels(e.target.value) });
              }}
              className={inputClass}
            />
          </Field>
          <div className="col-span-full flex flex-wrap items-end gap-2">
            <Field label="Add a login's id">
              <input
                aria-label="GitHub login"
                value={login}
                onChange={(e) => setLogin(e.target.value)}
                className={`${inputClass} w-40`}
              />
            </Field>
            <button
              type="button"
              disabled={login.trim() === ""}
              onClick={() => void lookUp()}
              className="rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            >
              Look up
            </button>
            {lookupError && <span className="text-red-400">{lookupError}</span>}
          </div>
          <label className="col-span-full flex items-center gap-1">
            <input
              type="checkbox"
              aria-label="Ask before building a fed ticket"
              checked={line.confirmFed ?? true}
              onChange={(e) => onChange({ ...line, confirmFed: e.target.checked })}
            />
            Ask me before building each fed ticket
          </label>
          {line.confirmFed === false && (
            <p
              role="alert"
              className="col-span-full rounded-md border border-red-800 bg-red-950/40 p-2 text-red-300"
            >
              Fed tickets will be built without you reading them. A builder or any session using
              your GitHub login can open an issue the feeder can't tell from yours, and it would be
              built unattended. The labels above are the only thing choosing what gets built.
              Tickets already waiting for Start keep waiting.
            </p>
          )}
          <p className="col-span-full text-zinc-500">
            The feeder skips an issue anyone else opened, edited, renamed or labelled, one moved
            here from another repo, and one a heads-down pass, specialist, scheduled task or
            unconfirmed chat turn opened or edited through Yarvis. It can't tell an issue you filed
            from one a builder session filed with your GitHub login, which is why it asks first
            unless you turn that off. It never feeds an issue that already had a run on this line.
          </p>
        </div>
      ) : null}
    </fieldset>
  );
}

/**
 * The factory's lines: which repos each builds in, with which harness, at what
 * priority and how many at once. Saved through the core, like the allowed slash
 * commands, because a line decides what runs unattended.
 */
export default function FactoryLinesSection() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [repos, setRepos] = useState<Repo[]>([]);
  const [draft, setDraft] = useState<FactoryLine[]>([]);
  const [warningDraft, setWarningDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    Promise.all([getSettings(), listRepos()])
      .then(([s, r]) => {
        setSettings(s);
        setDraft(s.factoryLines ?? []);
        setWarningDraft(s.factoryInFlightWarning?.toString() ?? "");
        setRepos(r);
      })
      .catch((e) => setError(errorText(e)));
  }, []);

  const latest = useRef({ draft, warningDraft });
  latest.current = { draft, warningDraft };

  /**
   * `adopt` takes on only what was saved, so unsaved edits to the rest stay.
   * It answers false when what was saved has been edited since.
   */
  const save = async (
    action: () => Promise<Settings>,
    adopt: (next: Settings) => boolean,
    message: string,
  ) => {
    setError(null);
    setNotice(null);
    setBusy(true);
    try {
      const next = await action();
      setSettings(next);
      const adopted = adopt(next);
      // The Factory page shows the lines and the threshold from its cache.
      invalidate(FACTORY_CACHE_KEYS.settings);
      setNotice(adopted ? message : `${message} Your later edits aren't saved yet.`);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const saveLines = () =>
    save(
      () => setFactoryLines(draft),
      // Lines edited while the save ran stay as edited.
      (next) => {
        if (latest.current.draft !== draft) return false;
        setDraft(next.factoryLines ?? []);
        return true;
      },
      "Lines saved.",
    );

  const saveWarning = () => {
    const typed = warningDraft.trim();
    return save(
      () => setFactoryInFlightWarning(typed ? Number(typed) : null),
      (next) => {
        if (latest.current.warningDraft !== warningDraft) return false;
        setWarningDraft(next.factoryInFlightWarning?.toString() ?? "");
        return true;
      },
      "Warning saved.",
    );
  };

  const edit = (index: number, next: FactoryLine) => {
    setNotice(null);
    setDraft((lines) => lines.map((l, i) => (i === index ? next : l)));
  };

  const remove = (index: number) => {
    setNotice(null);
    setDraft((lines) => lines.filter((_, i) => i !== index));
  };

  if (!settings) {
    return error ? <p className="text-sm text-red-400">{error}</p> : null;
  }
  const harnesses = harnessChoices(settings);

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Factory lines
      </h2>
      <p className="mb-4 text-xs text-zinc-500">
        Every ticket the factory builds is queued on a line. A line names the repos it builds in,
        the harness its builder starts with, its priority in the queue, and how many of its tickets
        build at once: <b>hold</b> waits for a slot, <b>warn</b> starts anyway and shows the line
        over its limit. A line can only use a harness you let the assistant start. Only you can
        change lines; the assistant and the factory's own sessions can't.
      </p>
      {error && <p className="mb-3 text-sm text-red-400">{error}</p>}
      {notice && <p className="mb-3 text-sm text-emerald-400">{notice}</p>}
      <div className="space-y-3">
        {draft.map((line, index) => (
          <LineEditor
            // biome-ignore lint/suspicious/noArrayIndexKey: the id is editable.
            key={index}
            line={line}
            repos={repos}
            harnesses={harnesses}
            onChange={(next) => edit(index, next)}
            onRemove={() => remove(index)}
          />
        ))}
      </div>
      <div className="mt-3 flex gap-2">
        <button
          type="button"
          onClick={() => {
            setNotice(null);
            setDraft((lines) => [...lines, newLine(lines)]);
          }}
          className="rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
        >
          Add line
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void saveLines()}
          className="rounded-md bg-indigo-600 px-2.5 py-1 text-xs font-medium text-white hover:bg-indigo-500 disabled:opacity-50"
        >
          {busy ? "Saving…" : "Save lines"}
        </button>
      </div>
      <h3 className="mt-5 mb-2 text-xs font-medium uppercase tracking-wide text-zinc-500">
        Factory-wide warning
      </h3>
      <div className="flex flex-wrap items-end gap-2">
        <label className="text-xs text-zinc-400">
          <span className="mb-1 block uppercase tracking-wide">Warn past this many building</span>
          <input
            aria-label="In-flight warning"
            inputMode="numeric"
            placeholder="No warning"
            value={warningDraft}
            onChange={(e) => {
              setNotice(null);
              setWarningDraft(e.target.value.replace(/\D/g, ""));
            }}
            className={`${inputClass} w-32`}
          />
        </label>
        <button
          type="button"
          disabled={busy}
          onClick={() => void saveWarning()}
          className="rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
        >
          Save warning
        </button>
      </div>
      <p className="mt-2 text-xs text-zinc-500">
        Across every line. The Factory page shows the count in amber past it. Leave it empty for no
        warning.
      </p>
    </section>
  );
}
