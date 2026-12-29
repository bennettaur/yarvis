import { useCallback, useEffect, useRef, useState } from "react";
import { GITHUB_ISSUES_PREFIX } from "../lib/issues/cacheKeys";
import {
  type BuiltInDecisionCheck,
  type CreateRepoInput,
  checkEnvTemplate,
  createRepo,
  deleteRepo,
  type EnvTemplateWarning,
  type GithubIdentity,
  listBuiltInDecisionChecks,
  listRepos,
  PLAYBOOK_FIELDS,
  PLAYBOOK_MAX_CHARS,
  type PlaybookKey,
  type Repo,
  type RepoPlaybooks,
  type RepoTracker,
  updateRepo,
} from "../lib/repos";
import { invalidatePrefix } from "../lib/resourceCache";
import {
  DEFAULT_SECTIONS,
  REPORT_SECTIONS,
  type ReportSection,
  SECTION_LABEL,
} from "../lib/reviewWorkspaces/verification";
import {
  AVAILABLE_BUILDER_ISOLATION,
  BUILDER_ISOLATION_LABEL,
  type BuilderIsolation,
} from "../lib/settings";

interface DecisionCheckDraft {
  name: string;
  question: string;
  /** One glob per line. */
  paths: string;
  builtin?: string;
  definition?: string;
  ownPaths?: boolean;
  /** A built-in switched off in this form, kept so switching it back on loses nothing. */
  off?: boolean;
}

interface Draft {
  id?: string;
  name: string;
  cloneUrl: string;
  setupScript: string;
  runScript: string;
  pullIssues: boolean;
  // "" means no tracker set. The text fields are kept apart so switching the
  // provider back and forth in the editor doesn't lose what was typed.
  trackerProvider: "" | RepoTracker["provider"];
  azureProject: string;
  azureAreaPath: string;
  jiraProjectKey: string;
  playbooks: Record<PlaybookKey, string>;
  /** Null keeps Yarvis's default checks, which change with the app. */
  verificationChecks: ReportSection[] | null;
  decisionChecks: DecisionCheckDraft[];
  githubIdentity: GithubIdentity;
  /** "" means no floor. */
  minBuilderIsolation: "" | BuilderIsolation;
  containerBuilds: boolean;
  /** One path per line. */
  protectedPaths: string;
  envTemplate: string;
  envPath: string;
  /** As typed; "" keeps the file until archive. */
  envTtlMinutes: string;
  requireSignedApproval: boolean;
  /** The setting when this form opened. A save sends only a change from it, so
   *  an old form can't undo a change made elsewhere. Null when a change was
   *  sent and its answer was lost, so the next save sends the setting again. */
  signedApprovalBefore: boolean | null;
  /** The clone URL when this form opened, or null, as for `signedApprovalBefore`. */
  cloneUrlBefore: string | null;
  /** Whether the repo built as the app when this form opened. */
  openedOnApp: boolean;
}

function playbookDraft(saved: RepoPlaybooks | undefined): Record<PlaybookKey, string> {
  return Object.fromEntries(PLAYBOOK_FIELDS.map((f) => [f.key, saved?.[f.key] ?? ""])) as Record<
    PlaybookKey,
    string
  >;
}

function blankDraft(): Draft {
  return {
    name: "",
    cloneUrl: "",
    cloneUrlBefore: "",
    setupScript: "",
    runScript: "",
    pullIssues: false,
    trackerProvider: "",
    azureProject: "",
    azureAreaPath: "",
    jiraProjectKey: "",
    playbooks: playbookDraft({}),
    verificationChecks: null,
    decisionChecks: [],
    githubIdentity: "user",
    minBuilderIsolation: "",
    containerBuilds: false,
    protectedPaths: "",
    envTemplate: "",
    envPath: "",
    envTtlMinutes: "",
    requireSignedApproval: false,
    signedApprovalBefore: false,
    openedOnApp: false,
  };
}

function draftFromRepo(r: Repo): Draft {
  const t = r.tracker;
  return {
    id: r.id,
    name: r.name,
    cloneUrl: r.cloneUrl,
    cloneUrlBefore: r.cloneUrl,
    setupScript: r.setupScript ?? "",
    runScript: r.runScript ?? "",
    pullIssues: r.pullIssues,
    trackerProvider: t?.provider ?? "",
    azureProject: t?.provider === "azure-boards" ? t.project : "",
    azureAreaPath: t?.provider === "azure-boards" ? (t.areaPath ?? "") : "",
    jiraProjectKey: t?.provider === "jira" ? t.projectKey : "",
    playbooks: playbookDraft(r.playbooks),
    verificationChecks: r.verificationChecks,
    decisionChecks: (r.decisionChecks ?? []).map((c) => ({ ...c, paths: c.paths.join("\n") })),
    githubIdentity: r.githubIdentity ?? "user",
    minBuilderIsolation: r.minBuilderIsolation ?? "",
    containerBuilds: r.containerBuilds ?? false,
    protectedPaths: (r.protectedPaths ?? []).join("\n"),
    envTemplate: r.envTemplate ?? "",
    envPath: r.envPath ?? "",
    envTtlMinutes: r.envTtlMinutes?.toString() ?? "",
    requireSignedApproval: r.requireSignedApproval ?? false,
    signedApprovalBefore: r.requireSignedApproval ?? false,
    openedOnApp: r.githubIdentity === "app",
  };
}

/** The tracker a draft describes, or an error naming the missing field. */
function trackerFromDraft(d: Draft): { tracker: RepoTracker | null } | { error: string } {
  switch (d.trackerProvider) {
    case "":
      return { tracker: null };
    case "github":
      return { tracker: { provider: "github" } };
    case "azure-boards": {
      const project = d.azureProject.trim();
      if (!project) return { error: "An Azure Boards project is required." };
      const areaPath = d.azureAreaPath.trim();
      return {
        tracker: { provider: "azure-boards", project, ...(areaPath ? { areaPath } : {}) },
      };
    }
    case "jira": {
      const projectKey = d.jiraProjectKey.trim();
      if (!projectKey) return { error: "A JIRA project key is required." };
      return { tracker: { provider: "jira", projectKey } };
    }
  }
}

function trackerLabel(t: RepoTracker): string {
  switch (t.provider) {
    case "github":
      return "GitHub issues";
    case "azure-boards":
      return `Azure Boards · ${t.project}${t.areaPath ? ` · ${t.areaPath}` : ""}`;
    case "jira":
      return `JIRA · ${t.projectKey}`;
  }
}

/**
 * Manages the repo registry behind Workspaces: the clone URL yarvis pulls from,
 * plus the per-repo setup script (run in each new worktree) and run script
 * (the command that spins up the service). Stored in Postgres via the server.
 */
export default function ReposSection() {
  const [repos, setRepos] = useState<Repo[]>([]);
  const [editingId, setEditingId] = useState<string | "new" | null>(null);
  const [draft, setDraft] = useState<Draft>(blankDraft);
  const [error, setError] = useState<string | null>(null);
  // One save at a time, with the form held still, so an edit made during a
  // save isn't lost when the form closes.
  const [saving, setSaving] = useState(false);
  const savingNow = useRef(false);

  const refresh = useCallback(async () => {
    try {
      setRepos(await listRepos());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const beginNew = useCallback(() => {
    setEditingId("new");
    setDraft(blankDraft());
  }, []);

  const beginEdit = useCallback((r: Repo) => {
    setEditingId(r.id);
    setDraft(draftFromRepo(r));
  }, []);

  const cancelEdit = useCallback(() => {
    setEditingId(null);
    setDraft(blankDraft());
  }, []);

  const saveDraft = useCallback(async () => {
    if (savingNow.current) return;
    savingNow.current = true;
    setSaving(true);
    try {
      if (!draft.cloneUrl.trim()) {
        setError("A clone URL is required.");
        return;
      }
      const tracker = trackerFromDraft(draft);
      if ("error" in tracker) {
        setError(tracker.error);
        return;
      }
      if (draft.verificationChecks?.length === 0) {
        setError("Pick at least one verification check, or use Yarvis's defaults");
        return;
      }
      const envTtl = draft.envTtlMinutes.trim();
      if (envTtl && !/^[1-9]\d*$/.test(envTtl)) {
        setError("The env file's time limit must be a whole number of minutes, or blank.");
        return;
      }
      const payload: CreateRepoInput = {
        cloneUrl: draft.cloneUrl.trim(),
        name: draft.name.trim() || undefined,
        setupScript: draft.setupScript.trim() || null,
        runScript: draft.runScript.trim() || null,
        pullIssues: draft.pullIssues,
        tracker: tracker.tracker,
        playbooks: draft.playbooks,
        verificationChecks: draft.verificationChecks,
        decisionChecks: draft.decisionChecks
          .filter((c) => !c.off)
          .map(({ off: _, ...c }) => ({ ...c, paths: c.paths.split("\n") })),
        envTemplate: draft.envTemplate.trim() || null,
        envPath: draft.envPath.trim() || null,
        envTtlMinutes: envTtl ? Number(envTtl) : null,
      };
      if (draft.id) {
        const id = draft.id;
        const urlChanged = draft.cloneUrlBefore !== payload.cloneUrl;
        // Only a repo on the app identity can require signatures.
        const onApp = draft.githubIdentity === "app";
        const requireSignedApproval = onApp && draft.requireSignedApproval;
        // The box shows only for a repo on the app, so on one that never was,
        // the setting isn't this form's to change.
        const settingShown = onApp || draft.openedOnApp || draft.signedApprovalBefore === null;
        const signingChanged = settingShown && draft.signedApprovalBefore !== requireSignedApproval;
        await updateRepo(
          id,
          {
            ...payload,
            cloneUrl: urlChanged ? payload.cloneUrl : undefined,
            githubIdentity: draft.githubIdentity,
            minBuilderIsolation: draft.minBuilderIsolation || null,
            containerBuilds: draft.containerBuilds,
            protectedPaths: draft.protectedPaths.split("\n"),
            ...(signingChanged ? { requireSignedApproval } : {}),
          },
          () => {
            setDraft((d) => {
              if (d.id !== id) return d;
              return {
                ...d,
                cloneUrlBefore: urlChanged ? null : d.cloneUrlBefore,
                signedApprovalBefore: signingChanged ? null : d.signedApprovalBefore,
              };
            });
          },
        );
      } else {
        await createRepo(payload);
      }
      // Which repos pull issues decides what the Issues tab may ask for, and
      // that tab is cached across navigation — so its view of this list has to
      // be dropped here rather than waiting for the cache to go stale. Only
      // GitHub's: repo config says nothing about JIRA, or about the stars and
      // links that are keyed by issue rather than by repo.
      invalidatePrefix(GITHUB_ISSUES_PREFIX);
      await refresh();
      setEditingId(null);
      setDraft(blankDraft());
    } catch (e) {
      // The save may have gone through with its answer lost.
      await refresh();
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      savingNow.current = false;
      setSaving(false);
    }
  }, [draft, refresh]);

  const remove = useCallback(
    async (id: string) => {
      if (!confirm("Remove this repo from the registry? Existing clones on disk are left alone.")) {
        return;
      }
      try {
        await deleteRepo(id);
        invalidatePrefix(GITHUB_ISSUES_PREFIX);
        await refresh();
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    },
    [refresh],
  );

  const isEditing = editingId !== null;

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <div className="mb-1 flex items-center justify-between">
        <h2 className="text-sm font-medium uppercase tracking-wide text-zinc-500">Repositories</h2>
        {!isEditing && (
          <button
            onClick={beginNew}
            className="rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
          >
            Add repo
          </button>
        )}
      </div>
      <p className="mb-4 text-xs text-zinc-500">
        Repos that Workspaces can cut worktrees from. The setup script runs in each new worktree;
        the run script is the command that starts the service for testing.
      </p>

      {error && <p className="mb-3 text-sm text-red-400">{error}</p>}

      <fieldset disabled={saving} className="min-w-0">
        {isEditing && (
          <DraftEditor
            draft={draft}
            setDraft={setDraft}
            onSave={() => void saveDraft()}
            onCancel={cancelEdit}
          />
        )}

        <div className="space-y-3">
          {repos.length === 0 && !isEditing && (
            <p className="text-xs text-zinc-500">No repositories registered.</p>
          )}
          {repos.map((r) =>
            editingId === r.id ? null : (
              <RepoCard
                key={r.id}
                repo={r}
                onEdit={() => beginEdit(r)}
                onDelete={() => void remove(r.id)}
              />
            ),
          )}
        </div>
      </fieldset>
    </section>
  );
}

function DraftEditor({
  draft,
  setDraft,
  onSave,
  onCancel,
}: {
  draft: Draft;
  setDraft: (updater: (prev: Draft) => Draft) => void;
  onSave: () => void;
  onCancel: () => void;
}) {
  return (
    <div className="mb-5 rounded-lg border border-zinc-700 bg-zinc-900 p-4">
      <div className="grid gap-3 sm:grid-cols-2">
        <Labeled label="Clone URL" full>
          <input
            value={draft.cloneUrl}
            placeholder="git@github.com:owner/repo.git"
            onChange={(e) => setDraft((d) => ({ ...d, cloneUrl: e.target.value }))}
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
          />
        </Labeled>
        <Labeled label="Display name (optional)" full>
          <input
            value={draft.name}
            placeholder="defaults to the repo name"
            onChange={(e) => setDraft((d) => ({ ...d, name: e.target.value }))}
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
          />
        </Labeled>
      </div>

      <ScriptEditor
        label="Setup script"
        helper="Runs in each new worktree (e.g. install deps)."
        placeholder="bun install"
        value={draft.setupScript}
        setValue={(v) => setDraft((d) => ({ ...d, setupScript: v }))}
      />
      <ScriptEditor
        label="Run script"
        helper="Command to start the service for testing."
        placeholder="bun run dev"
        value={draft.runScript}
        setValue={(v) => setDraft((d) => ({ ...d, runScript: v }))}
      />
      <ScriptEditor
        label="Env template"
        helper="One variable per line: KEY=op://vault/item/field is read from 1Password when you press Fill in a workspace, and KEY=value is written as it is. Plain values are saved and shown like any other setting, so use a reference for anything secret."
        placeholder={"PORT=3000\nAPI_KEY=op://Dev/my-service/api-key"}
        value={draft.envTemplate}
        setValue={(v) => setDraft((d) => ({ ...d, envTemplate: v }))}
      />
      <EnvTemplateWarnings template={draft.envTemplate} />
      <div className="mt-3 grid gap-3 sm:grid-cols-2">
        <Labeled label="Env file path">
          <input
            value={draft.envPath}
            placeholder=".env"
            onChange={(e) => setDraft((d) => ({ ...d, envPath: e.target.value }))}
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
          />
        </Labeled>
        <Labeled label="Remove env file after (minutes)">
          <input
            value={draft.envTtlMinutes}
            inputMode="numeric"
            placeholder="blank keeps it until archive"
            onChange={(e) => setDraft((d) => ({ ...d, envTtlMinutes: e.target.value }))}
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
          />
        </Labeled>
      </div>

      <label className="mt-4 flex items-start gap-2 text-sm text-zinc-300">
        <input
          type="checkbox"
          checked={draft.pullIssues}
          onChange={(e) => setDraft((d) => ({ ...d, pullIssues: e.target.checked }))}
          className="mt-0.5 h-4 w-4 rounded border-zinc-600 bg-zinc-800 accent-indigo-600"
        />
        <span>
          Pull issues
          <span className="mt-0.5 block text-xs text-zinc-500">
            Show this repo's issues in the Issues dashboard.
          </span>
        </span>
      </label>

      <div className="mt-4 grid gap-3 sm:grid-cols-2">
        <Labeled label="Tickets go to" full>
          <select
            value={draft.trackerProvider}
            onChange={(e) =>
              setDraft((d) => ({
                ...d,
                trackerProvider: e.target.value as Draft["trackerProvider"],
              }))
            }
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
          >
            <option value="">Not set</option>
            <option value="github">GitHub issues</option>
            <option value="azure-boards">Azure Boards</option>
            <option value="jira">JIRA</option>
          </select>
          <span className="mt-1 block normal-case tracking-normal text-zinc-500">
            Where the assistant files and updates this repo's tickets.
          </span>
        </Labeled>
        {draft.id && (
          <Labeled label="Factory builds as" full>
            <select
              value={draft.githubIdentity}
              onChange={(e) =>
                setDraft((d) => ({
                  ...d,
                  githubIdentity: e.target.value as GithubIdentity,
                }))
              }
              className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
            >
              <option value="user">Your GitHub login</option>
              <option value="app">The yarvis GitHub App</option>
            </select>
            <span className="mt-1 block normal-case tracking-normal text-zinc-500">
              With the app, Yarvis commits and opens the PR as the bot, and merges only once you
              approve it in Yarvis (Factory page or the bell) and CI passes. That protects the
              merge, not the build: the builder still runs as you, and can reach your credentials,
              above all the GitHub login in your login Keychain, or an SSH agent your setup lets it
              reach. Each publish also runs its code in CI, with the repo&apos;s secrets, before you
              approve. Needs the app&apos;s client ID and private key in Settings → Credentials, and
              the app installed on this repo.
            </span>
          </Labeled>
        )}
        {draft.id && draft.githubIdentity === "app" && (
          <label className="flex items-start gap-2 text-sm text-zinc-300 sm:col-span-2">
            <input
              type="checkbox"
              checked={draft.requireSignedApproval}
              onChange={(e) => setDraft((d) => ({ ...d, requireSignedApproval: e.target.checked }))}
              className="mt-0.5 h-4 w-4 rounded border-zinc-600 bg-zinc-800 accent-indigo-600"
            />
            <span>
              Require a signed approval
              <span className="mt-0.5 block text-xs text-zinc-500">
                Yarvis approves factory PRs on this repo only with a security key. It doesn't stop a
                merge on GitHub itself. Add your keys in Settings → Devices first. Changing this may
                ask for a code from your authenticator app.
              </span>
            </span>
          </label>
        )}
        {draft.id && (
          <Labeled label="Least builder isolation" full>
            <select
              value={draft.minBuilderIsolation}
              onChange={(e) =>
                setDraft((d) => ({
                  ...d,
                  minBuilderIsolation: e.target.value as Draft["minBuilderIsolation"],
                }))
              }
              className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
            >
              <option value="">No floor: the line decides</option>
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
            <span className="mt-1 block normal-case tracking-normal text-zinc-500">
              A factory build on this repo never runs less isolated than this, whatever its line
              says. Container builders can't be picked yet.
            </span>
          </Labeled>
        )}
        {draft.id && (
          <label className="mt-4 flex items-start gap-2 text-sm text-zinc-300">
            <input
              type="checkbox"
              checked={draft.containerBuilds}
              onChange={(e) => setDraft((d) => ({ ...d, containerBuilds: e.target.checked }))}
              className="mt-0.5 h-4 w-4 rounded border-zinc-600 bg-zinc-800 accent-indigo-600"
            />
            <span>
              Builds on Linux
              <span className="mt-0.5 block text-xs text-zinc-500">
                The repo builds and tests in a Linux container. The factory refuses container builds
                on a repo without this.
              </span>
            </span>
          </label>
        )}
        {draft.id && (
          <Labeled label="Protected paths">
            <textarea
              aria-label="Protected paths"
              value={draft.protectedPaths}
              rows={3}
              placeholder={"src/billing\ndb/schema.sql"}
              onChange={(e) => setDraft((d) => ({ ...d, protectedPaths: e.target.value }))}
              className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 font-mono text-sm outline-none focus:border-zinc-500"
            />
            <span className="mt-1 block normal-case tracking-normal text-zinc-500">
              One file or folder per line, from the repo's root. A factory PR that changes one
              always waits for you, whatever its reviewer says.
            </span>
          </Labeled>
        )}
        {draft.trackerProvider === "azure-boards" && (
          <>
            <Labeled label="Azure project">
              <input
                value={draft.azureProject}
                placeholder="Web"
                onChange={(e) => setDraft((d) => ({ ...d, azureProject: e.target.value }))}
                className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
              />
            </Labeled>
            <Labeled label="Area path (optional)">
              <input
                value={draft.azureAreaPath}
                placeholder="Web\Payments"
                onChange={(e) => setDraft((d) => ({ ...d, azureAreaPath: e.target.value }))}
                className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
              />
            </Labeled>
          </>
        )}
        {draft.trackerProvider === "jira" && (
          <Labeled label="JIRA project key">
            <input
              value={draft.jiraProjectKey}
              placeholder="PROJ"
              onChange={(e) => setDraft((d) => ({ ...d, jiraProjectKey: e.target.value }))}
              className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
            />
          </Labeled>
        )}
      </div>

      <div className="mt-4">
        <div className="mb-1 text-xs font-medium uppercase tracking-wide text-zinc-500">
          Playbooks
        </div>
        <p className="mb-2 text-xs text-zinc-500">
          Your own instructions for working in this repo and shipping a PR from it. Agents read them
          as written here and never from the repo itself.
        </p>
        {PLAYBOOK_FIELDS.filter((f) => draft.containerBuilds || !("containerOnly" in f)).map(
          (f) => (
            <label key={f.key} className="mb-3 block text-xs text-zinc-400">
              <span className="block uppercase tracking-wide">{f.label}</span>
              <span className="mb-1 block text-zinc-500">{f.hint}</span>
              <textarea
                value={draft.playbooks[f.key]}
                maxLength={PLAYBOOK_MAX_CHARS}
                rows={3}
                onChange={(e) =>
                  setDraft((d) => ({
                    ...d,
                    playbooks: { ...d.playbooks, [f.key]: e.target.value },
                  }))
                }
                className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
              />
            </label>
          ),
        )}
      </div>

      <VerificationChecks
        picked={draft.verificationChecks}
        onChange={(verificationChecks) => setDraft((d) => ({ ...d, verificationChecks }))}
      />

      <DecisionChecksEditor
        checks={draft.decisionChecks}
        onChange={(decisionChecks) => setDraft((d) => ({ ...d, decisionChecks }))}
      />

      <div className="mt-4 flex justify-end gap-2">
        <button
          onClick={onCancel}
          className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800"
        >
          Cancel
        </button>
        <button
          onClick={onSave}
          className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium hover:bg-indigo-500"
        >
          Save
        </button>
      </div>
    </div>
  );
}

function ScriptEditor({
  label,
  helper,
  placeholder,
  value,
  setValue,
}: {
  label: string;
  helper: string;
  placeholder: string;
  value: string;
  setValue: (v: string) => void;
}) {
  return (
    <div className="mt-4">
      <div className="mb-1 text-xs font-medium uppercase tracking-wide text-zinc-500">{label}</div>
      <p className="mb-2 text-xs text-zinc-500">{helper}</p>
      <textarea
        value={value}
        placeholder={placeholder}
        rows={3}
        onChange={(e) => setValue(e.target.value)}
        className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 font-mono text-xs outline-none focus:border-zinc-500"
      />
    </div>
  );
}

/** The second opinion judges the other checks once they finish, so it can't run with them by default. */
const REPO_DEFAULT_CHOICES = REPORT_SECTIONS.filter((s) => s !== "secondOpinion");

/**
 * The server's warnings about a template, checked again once typing pauses. A
 * failed check shows nothing, since saving doesn't depend on it.
 */
function EnvTemplateWarnings({ template }: { template: string }) {
  const [warnings, setWarnings] = useState<EnvTemplateWarning[]>([]);
  useEffect(() => {
    // Line numbers go stale with any edit, so old warnings don't stay up.
    setWarnings([]);
    if (!template.trim()) return;
    let stale = false;
    const timer = setTimeout(() => {
      checkEnvTemplate(template)
        .then((found) => {
          if (!stale) setWarnings(found);
        })
        .catch(() => {});
    }, 400);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [template]);
  if (warnings.length === 0) return null;
  return (
    <ul role="status" className="mt-1 space-y-0.5 text-xs text-amber-400">
      {warnings.map((w) => (
        <li key={w.line}>
          Line {w.line}: {w.message}
        </li>
      ))}
    </ul>
  );
}

/**
 * The checks a PR in this repo runs when a run names none, review prep's
 * included. Repo verification follows the repo's own instructions, so it runs
 * only once ticked here.
 */
function VerificationChecks({
  picked,
  onChange,
}: {
  picked: ReportSection[] | null;
  onChange: (picked: ReportSection[] | null) => void;
}) {
  const shown = picked ?? DEFAULT_SECTIONS;
  const toggle = (section: ReportSection) =>
    onChange(
      REPO_DEFAULT_CHOICES.filter((s) => (s === section ? !shown.includes(s) : shown.includes(s))),
    );
  return (
    <div className="mt-4">
      <div className="mb-1 text-xs font-medium uppercase tracking-wide text-zinc-500">
        Verification checks
      </div>
      <p className="mb-2 text-xs text-zinc-500">
        The checks a PR here runs by default.{" "}
        {picked === null ? (
          "Using Yarvis's defaults."
        ) : (
          <button
            type="button"
            onClick={() => onChange(null)}
            className="text-indigo-400 hover:text-indigo-300"
          >
            Use Yarvis's defaults
          </button>
        )}{" "}
        Repo verification follows this repo's own AGENTS.md and skills from its default branch, and
        runs only when ticked. It runs the tests, linters and builds they name in a sandbox, without
        asking first if the repo has no setup script. Playbook verification needs a Verify a PR
        playbook above.
      </p>
      <div className="grid grid-cols-2 gap-x-4 gap-y-1">
        {REPO_DEFAULT_CHOICES.map((section) => (
          <label key={section} className="flex items-center gap-2 text-sm text-zinc-300">
            <input
              type="checkbox"
              checked={shown.includes(section)}
              onChange={() => toggle(section)}
            />
            {SECTION_LABEL[section]}
          </label>
        ))}
      </div>
    </div>
  );
}

const CHECK_INPUT_CLASS =
  "w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500";
const PATHS_PLACEHOLDER =
  "One pattern per line, e.g. src/**/*.ts. Blank covers every file except lockfiles.";

/** The repo's yes/no checks, which the decision model answers from the Verification tab. */
function DecisionChecksEditor({
  checks,
  onChange,
}: {
  checks: DecisionCheckDraft[];
  onChange: (checks: DecisionCheckDraft[]) => void;
}) {
  const edit = (index: number, change: Partial<DecisionCheckDraft>) =>
    onChange(checks.map((c, i) => (i === index ? { ...c, ...change } : c)));
  return (
    <div className="mt-4">
      <div className="mb-1 text-xs font-medium uppercase tracking-wide text-zinc-500">
        Decision checks (experimental)
      </div>
      <p className="mb-2 text-xs text-zinc-500">
        Yes/no questions the decision model answers about a PR, one changed file at a time, when you
        run them from its Verification tab. "Yes" means the change breaks the rule. They don't
        affect the verification report. A cloud decision model is sent the changed code.
      </p>
      <BuiltInChecks checks={checks} onChange={onChange} />
      <div className="space-y-3">
        {checks.map((check, i) =>
          check.builtin ? null : (
            <div
              // biome-ignore lint/suspicious/noArrayIndexKey: a check has no id, and its name changes as it is typed
              key={i}
              className="space-y-2 rounded-md border border-zinc-800 p-2"
            >
              <div className="flex gap-2">
                <input
                  aria-label="Check name"
                  value={check.name}
                  placeholder="No tokens in logs"
                  onChange={(e) => edit(i, { name: e.target.value })}
                  className={CHECK_INPUT_CLASS}
                />
                <button
                  type="button"
                  onClick={() => onChange(checks.filter((_, other) => other !== i))}
                  className="shrink-0 rounded-md border border-zinc-700 px-2 text-xs text-zinc-300 hover:bg-zinc-800"
                >
                  Remove
                </button>
              </div>
              <textarea
                aria-label="Question"
                value={check.question}
                rows={2}
                placeholder="Does this change write an access token or password to a log?"
                onChange={(e) => edit(i, { question: e.target.value })}
                className={CHECK_INPUT_CLASS}
              />
              <textarea
                aria-label="Paths"
                value={check.paths}
                rows={2}
                placeholder={PATHS_PLACEHOLDER}
                onChange={(e) => edit(i, { paths: e.target.value })}
                className={`${CHECK_INPUT_CLASS} font-mono`}
              />
            </div>
          ),
        )}
      </div>
      <button
        type="button"
        onClick={() => onChange([...checks, { name: "", question: "", paths: "" }])}
        className="mt-2 rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
      >
        Add check
      </button>
    </div>
  );
}

/** The checks Yarvis ships, each with a switch, and with what can be changed once it is on. */
function BuiltInChecks({
  checks,
  onChange,
}: {
  checks: DecisionCheckDraft[];
  onChange: (checks: DecisionCheckDraft[]) => void;
}) {
  const [shipped, setShipped] = useState<BuiltInDecisionCheck[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let gone = false;
    listBuiltInDecisionChecks()
      .then((list) => !gone && setShipped(list))
      .catch((e) => !gone && setError(e instanceof Error ? e.message : String(e)));
    return () => {
      gone = true;
    };
  }, []);

  const edit = (id: string, change: Partial<DecisionCheckDraft>) =>
    onChange(checks.map((c) => (c.builtin === id ? { ...c, ...change } : c)));
  const toggle = (id: string, name: string, draft: DecisionCheckDraft | undefined) =>
    draft
      ? edit(id, { off: !draft.off })
      : onChange([...checks, { builtin: id, name, question: "", paths: "" }]);
  // Turned on by a newer Yarvis. A save has to keep it, so it is shown too.
  const unknown = shipped
    ? checks.filter((c) => c.builtin && !shipped.some((s) => s.id === c.builtin))
    : [];

  return (
    <div className="mb-3 space-y-2">
      {error && <p className="text-xs text-red-400">Couldn't load the built-in checks: {error}</p>}
      {(shipped ?? []).map(({ id, name, description, definition, paths }) => {
        const draft = checks.find((c) => c.builtin === id);
        const on = draft !== undefined && !draft.off;
        const hasEdits = draft?.definition !== undefined || draft?.ownPaths;
        return (
          <div key={id} className="space-y-2 rounded-md border border-zinc-800 p-2">
            <BuiltInSwitch
              name={name}
              description={description}
              on={on}
              onToggle={() => toggle(id, name, draft)}
            />
            {draft?.off && hasEdits && (
              <OffNote>Saving with this off removes your edits to it.</OffNote>
            )}
            {on && definition !== null && (
              <div>
                <Labeled label={definition.label}>
                  <textarea
                    aria-label={`${name}: ${definition.label}`}
                    value={draft.definition ?? definition.text}
                    rows={6}
                    placeholder="Blank uses Yarvis's definition."
                    onChange={(e) => edit(id, { definition: e.target.value })}
                    className={CHECK_INPUT_CLASS}
                  />
                </Labeled>
                {draft.definition !== undefined && (
                  <ResetButton
                    label="Use Yarvis's definition"
                    onClick={() => edit(id, { definition: undefined })}
                  />
                )}
              </div>
            )}
            {on && (
              <div>
                <Labeled label="Paths, one pattern per line">
                  <textarea
                    aria-label={`${name}: Paths, one pattern per line`}
                    value={draft.ownPaths ? draft.paths : paths.join("\n")}
                    rows={3}
                    placeholder={PATHS_PLACEHOLDER}
                    onChange={(e) => edit(id, { paths: e.target.value, ownPaths: true })}
                    className={`${CHECK_INPUT_CLASS} font-mono`}
                  />
                </Labeled>
                {draft.ownPaths && (
                  <ResetButton
                    label="Use Yarvis's paths"
                    onClick={() => edit(id, { paths: "", ownPaths: undefined })}
                  />
                )}
              </div>
            )}
          </div>
        );
      })}
      {unknown.map((check) => (
        <div key={check.builtin} className="rounded-md border border-zinc-800 p-2">
          <BuiltInSwitch
            name={check.name}
            description="Added by a newer version of Yarvis. This version uses the wording saved with it."
            on={!check.off}
            onToggle={() => edit(check.builtin!, { off: !check.off })}
          />
          {check.off && (
            <OffNote>
              Once you save with this off, this version of Yarvis can't turn it back on.
            </OffNote>
          )}
        </div>
      ))}
    </div>
  );
}

function BuiltInSwitch({
  name,
  description,
  on,
  onToggle,
}: {
  name: string;
  description: string;
  on: boolean;
  onToggle: () => void;
}) {
  return (
    <label className="flex items-start gap-2 text-sm text-zinc-300">
      <input
        type="checkbox"
        role="switch"
        aria-label={name}
        aria-checked={on}
        checked={on}
        onChange={onToggle}
        className="mt-0.5 h-4 w-4 rounded border-zinc-600 bg-zinc-800 accent-indigo-600"
      />
      <span>
        {name}
        <span className="mt-0.5 block text-xs text-zinc-500">{description}</span>
      </span>
    </label>
  );
}

function OffNote({ children }: { children: React.ReactNode }) {
  return (
    <p role="status" className="mt-1 pl-6 text-xs text-amber-400">
      {children}
    </p>
  );
}

function ResetButton({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="text-xs text-indigo-400 hover:text-indigo-300"
    >
      {label}
    </button>
  );
}

function Labeled({
  label,
  full,
  children,
}: {
  label: string;
  full?: boolean;
  children: React.ReactNode;
}) {
  return (
    <label className={`block text-xs text-zinc-400 ${full ? "sm:col-span-2" : ""}`}>
      <span className="mb-1 block uppercase tracking-wide">{label}</span>
      {children}
    </label>
  );
}

function RepoCard({
  repo,
  onEdit,
  onDelete,
}: {
  repo: Repo;
  onEdit: () => void;
  onDelete: () => void;
}) {
  const playbookCount = Object.keys(repo.playbooks).length;
  return (
    <div className="rounded-lg border border-zinc-800 p-4">
      <div className="flex items-center justify-between">
        <div>
          <div className="text-sm font-medium text-zinc-100">{repo.name}</div>
          <div className="text-xs text-zinc-500">
            {repo.owner}/{repo.repo}
            {repo.defaultBranch ? ` · ${repo.defaultBranch}` : ""}
          </div>
        </div>
        <div className="flex gap-1.5">
          <button
            onClick={onEdit}
            className="rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
          >
            Edit
          </button>
          <button
            onClick={onDelete}
            className="rounded-md border border-red-900/60 px-2.5 py-1 text-xs text-red-300 hover:bg-red-950/50"
          >
            Delete
          </button>
        </div>
      </div>
      <div className="mt-2 flex gap-3 text-xs text-zinc-500">
        <span>{repo.setupScript ? "setup ✓" : "no setup"}</span>
        <span>{repo.runScript ? "run ✓" : "no run"}</span>
        {repo.envTemplate && <span>env ✓</span>}
        {repo.pullIssues && <span className="text-indigo-400">issues ✓</span>}
        {repo.tracker && <span>tickets: {trackerLabel(repo.tracker)}</span>}
        {playbookCount > 0 && <span>playbooks: {playbookCount}</span>}
      </div>
    </div>
  );
}
