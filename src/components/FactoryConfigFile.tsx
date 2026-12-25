import { useState } from "react";
import { FACTORY_CACHE_KEYS, getFactoryConfig, scanFactoryConfigFile } from "../lib/factory";
import {
  applyImport,
  buildConfigFile,
  type ConfigImport,
  type CurrentConfig,
  parseConfigFile,
  planImport,
  repoKey,
  textsToScan,
} from "../lib/factoryConfigFile";
import { listRepos } from "../lib/repos";
import { invalidate } from "../lib/resourceCache";
import { getSettings, lineHarnessChoices, type Settings } from "../lib/settings";

const buttonClass =
  "rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";
const areaClass =
  "h-56 w-full rounded-md border border-zinc-700 bg-zinc-950 p-2 font-mono text-xs text-zinc-300 outline-none focus:border-zinc-500";

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** Read fresh each time: repos are also edited elsewhere on this page. */
async function loadCurrent(): Promise<CurrentConfig> {
  const [settings, repos, factory] = await Promise.all([
    getSettings(),
    listRepos(),
    getFactoryConfig(),
  ]);
  return { settings, repos, factory, harnessIds: lineHarnessChoices(settings).map((h) => h.id) };
}

function ExportPanel({ current }: { current: CurrentConfig }) {
  const [picked, setPicked] = useState<ReadonlySet<string>>(
    () => new Set((current.settings.factoryLines ?? []).flatMap((l) => l.repos)),
  );
  const [file, setFile] = useState<{ text: string; found: string | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const toggle = (id: string) => {
    setFile(null);
    setPicked((was) => {
      const next = new Set(was);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  };
  const make = async () => {
    setError(null);
    setCopied(false);
    try {
      // The lines above may have been saved since this opened.
      const built = buildConfigFile(await loadCurrent(), picked);
      const text = JSON.stringify(built, null, 2);
      setFile({ text, found: await scanFactoryConfigFile(textsToScan(built, text)) });
    } catch (e) {
      setError(errorText(e));
    }
  };
  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
    } catch (e) {
      setError(errorText(e));
    }
  };

  return (
    <div className="mt-3 space-y-2">
      <p className="text-xs text-zinc-400">
        Your saved lines, the warning and the time limit, with the playbooks and protected paths of:
      </p>
      <div className="flex flex-wrap gap-x-4 gap-y-1">
        {current.repos.map((r) => (
          <label key={r.id} className="flex items-center gap-1.5 text-xs text-zinc-300">
            <input type="checkbox" checked={picked.has(r.id)} onChange={() => toggle(r.id)} />
            {repoKey(r)}
          </label>
        ))}
      </div>
      <button type="button" className={buttonClass} onClick={() => void make()}>
        Make the file
      </button>
      {error && (
        <p role="alert" className="text-sm text-red-400">
          {error}
        </p>
      )}
      {file && (
        <>
          {file.found && (
            <p role="alert" className="text-sm text-amber-400">
              This holds what looks like {file.found}. Take it out of where you wrote it, then make
              the file again.
            </p>
          )}
          <textarea
            aria-label="Factory config file"
            readOnly
            value={file.text}
            className={areaClass}
          />
          <p className="text-xs text-zinc-500">
            Read it before you share it: playbooks are in it word for word. No key or token you
            saved in Settings is added.
          </p>
          <button type="button" className={buttonClass} onClick={() => void copy(file.text)}>
            {copied ? "Copied" : "Copy"}
          </button>
        </>
      )}
    </div>
  );
}

function PlanView({
  plan,
  current,
  confirmed,
  onToggle,
}: {
  plan: ConfigImport;
  current: CurrentConfig;
  confirmed: ReadonlySet<string>;
  onToggle: (key: string) => void;
}) {
  return (
    <div className="space-y-3 text-xs text-zinc-300">
      {plan.notes.map((note) => (
        <p key={note} className="text-amber-400">
          {note}
        </p>
      ))}
      {plan.lines.map(({ line, isNew, changes, loosens }) => (
        <div key={line.id} className="rounded-md border border-zinc-800 p-3">
          <p className="font-medium">
            {isNew ? "New line" : "Changed line"}: {line.name}
          </p>
          <ul className="mt-1 text-zinc-400">
            {changes.map((c) => (
              <li key={c} className="break-words">
                {c}
              </li>
            ))}
          </ul>
          {loosens.map((what) => {
            const key = `${line.id}: ${what}`;
            return (
              <label key={key} className="mt-1 flex items-center gap-1.5 text-amber-400">
                <input
                  type="checkbox"
                  checked={confirmed.has(key)}
                  onChange={() => onToggle(key)}
                />
                {what}
              </label>
            );
          })}
        </div>
      ))}
      {plan.repos.map(({ repo, playbooks, addedPaths }) => (
        <div key={repo.id} className="rounded-md border border-zinc-800 p-3">
          <p className="font-medium">{repoKey(repo)}</p>
          {addedPaths.length > 0 && (
            <p className="mt-1 text-zinc-400">Adds protected paths: {addedPaths.join(", ")}</p>
          )}
          {playbooks.map((p) => (
            <div key={p.key} className="mt-2">
              <p className="text-zinc-400">
                {p.label} playbook{p.replaces ? ", replacing yours" : ""}:
              </p>
              <pre className="mt-1 whitespace-pre-wrap break-words rounded bg-zinc-950 p-2">
                {p.text}
              </pre>
            </div>
          ))}
        </div>
      ))}
      {plan.inFlightWarning !== null && (
        <p>
          Warn past this many building: {current.settings.factoryInFlightWarning ?? "no warning"} →{" "}
          {plan.inFlightWarning}
        </p>
      )}
      {plan.buildTimeoutMinutes !== null && (
        <p>
          Time limit (min): {current.factory.buildTimeoutMinutes} → {plan.buildTimeoutMinutes}
        </p>
      )}
    </div>
  );
}

function ImportPanel({
  onSaved,
  onDone,
}: {
  onSaved: (next: Settings, reposChanged: boolean) => void;
  onDone: () => void;
}) {
  const [text, setText] = useState("");
  const [checked, setChecked] = useState<{ plan: ConfigImport; current: CurrentConfig } | null>(
    null,
  );
  const [confirmed, setConfirmed] = useState<ReadonlySet<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const write = (next: string) => {
    setText(next);
    setChecked(null);
    setError(null);
  };
  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const compare = async () => {
    const file = parseConfigFile(text);
    const current = await loadCurrent();
    return { plan: planImport(file, current), current };
  };
  const check = () =>
    run(async () => {
      const next = await compare();
      setConfirmed(new Set());
      setChecked(next);
    });
  const save = (shown: ConfigImport) =>
    run(async () => {
      const now = await compare();
      // Saving replaces whole lines and playbooks, so it only goes ahead on
      // what the user was shown.
      if (JSON.stringify(now.plan) !== JSON.stringify(shown)) {
        setConfirmed(new Set());
        setChecked(now);
        throw new Error(
          "Something here changed since you looked, so nothing was saved. Look again.",
        );
      }
      setChecked(null);
      try {
        await applyImport(now.plan, now.current);
        onDone();
      } catch (e) {
        throw new Error(`It stopped partway, so some of it may be saved: ${errorText(e)}`);
      } finally {
        invalidate(FACTORY_CACHE_KEYS.settings);
        invalidate(FACTORY_CACHE_KEYS.config);
        invalidate(FACTORY_CACHE_KEYS.repos);
        onSaved(await getSettings(), now.plan.repos.length > 0);
      }
    });

  const plan = checked?.plan;
  const waiting =
    plan?.lines.flatMap((l) => l.loosens.map((what) => `${l.line.id}: ${what}`)) ?? [];
  const nothing =
    plan &&
    !plan.lines.length &&
    !plan.repos.length &&
    plan.inFlightWarning === null &&
    plan.buildTimeoutMinutes === null;

  return (
    <div className="mt-3 space-y-2">
      <p className="text-xs text-zinc-400">
        Paste an exported file, or pick one. Nothing is saved until you have seen what it changes.
        Lines and playbooks it doesn't name stay as they are.
      </p>
      <input
        type="file"
        aria-label="Pick a factory config file"
        accept=".json,application/json"
        disabled={busy}
        className="text-xs text-zinc-400"
        onChange={(e) => {
          const picked = e.target.files?.[0];
          if (picked) picked.text().then(write, (err) => setError(errorText(err)));
        }}
      />
      <textarea
        aria-label="Factory config to import"
        value={text}
        disabled={busy}
        onChange={(e) => write(e.target.value)}
        className={areaClass}
      />
      <button
        type="button"
        className={buttonClass}
        disabled={busy || !text.trim()}
        onClick={() => void check()}
      >
        See what it changes
      </button>
      {error && (
        <p role="alert" className="text-sm text-red-400">
          {error}
        </p>
      )}
      {checked && plan && (
        <>
          <PlanView
            plan={plan}
            current={checked.current}
            confirmed={confirmed}
            onToggle={(key) =>
              setConfirmed((was) => {
                const next = new Set(was);
                if (!next.delete(key)) next.add(key);
                return next;
              })
            }
          />
          {nothing ? (
            <p className="text-xs text-zinc-400">There is nothing to change.</p>
          ) : (
            <>
              {waiting.length > 0 && (
                <p className="text-xs text-zinc-400">Tick every box above to allow the import.</p>
              )}
              <button
                type="button"
                disabled={busy || waiting.some((key) => !confirmed.has(key))}
                onClick={() => void save(plan)}
                className="rounded-md bg-indigo-600 px-2.5 py-1 text-xs font-medium text-white hover:bg-indigo-500 disabled:opacity-50"
              >
                Import
              </button>
            </>
          )}
        </>
      )}
    </div>
  );
}

/** Moves the factory's setup between machines, as one file the user reads. */
export default function FactoryConfigFile({
  hasUnsavedLines,
  onSaved,
}: {
  /** Whether the lines above have edits an import would throw away. */
  hasUnsavedLines: boolean;
  /** An import saved something, also when it then failed. */
  onSaved: (next: Settings, reposChanged: boolean) => void;
}) {
  const [open, setOpen] = useState<"import" | CurrentConfig | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);

  const show = (next: "import" | null) => {
    setError(null);
    setDone(false);
    setOpen(next);
  };
  const openExport = async () => {
    show(null);
    try {
      setOpen(await loadCurrent());
    } catch (e) {
      setError(errorText(e));
    }
  };

  return (
    <div className="mt-5">
      <h3 className="mb-2 text-xs font-medium uppercase tracking-wide text-zinc-500">
        Move this setup
      </h3>
      <div className="flex gap-2">
        <button type="button" className={buttonClass} onClick={() => void openExport()}>
          Export factory config
        </button>
        <button
          type="button"
          className={buttonClass}
          disabled={hasUnsavedLines}
          onClick={() => show("import")}
        >
          Import factory config
        </button>
      </div>
      {hasUnsavedLines && (
        <p className="mt-2 text-xs text-zinc-500">
          Save your edits to the lines first. An export holds only what is saved, and an import
          would replace them.
        </p>
      )}
      {error && (
        <p role="alert" className="mt-2 text-sm text-red-400">
          {error}
        </p>
      )}
      {done && (
        <p role="status" className="mt-2 text-sm text-emerald-400">
          Imported.
        </p>
      )}
      {open === "import"
        ? !hasUnsavedLines && (
            <ImportPanel
              onSaved={onSaved}
              onDone={() => {
                setOpen(null);
                setDone(true);
              }}
            />
          )
        : open && <ExportPanel current={open} />}
    </div>
  );
}
