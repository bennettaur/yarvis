import { SidecarError, sidecarFetch } from "./api";
import { withFreshCode } from "./auth";
import type { PrRef } from "./pr/types";
import type { ReportSection } from "./reviewWorkspaces/verification";
import type { BuilderIsolation } from "./settings";

// Mirrors the server's MAX_PLAYBOOK_CHARS, PLAYBOOK_KEYS and RepoPlaybooks.
export const PLAYBOOK_MAX_CHARS = 4000;

/** The prompts a repo can carry for working in it and shipping a PR, in the order Settings shows them. */
export const PLAYBOOK_FIELDS = [
  {
    key: "buildAndTest",
    label: "Build and test",
    hint: "How to build, lint and run tests locally beyond the setup script, and which commands are slow or flaky.",
  },
  {
    key: "tooling",
    label: "Tooling",
    hint: "Tools to use here and what each is for: CLIs, internal dashboards, MCP servers by name.",
  },
  {
    key: "testEnvironment",
    label: "Test environment",
    hint: "What to test a change against and how: a URL, how to get a test user, how to seed data. Factory builders try each acceptance criterion there before they report done.",
  },
  {
    key: "containerSetup",
    label: "Container setup",
    hint: "A shell script run as root, with the network on, when this repo's container image is built: system packages, toolchain versions, services its tests need. Package install scripts run only if this script runs them. Don't put secrets here: what it installs stays in an image every builder for this repo runs.",
    containerOnly: true,
  },
  {
    key: "ci",
    label: "CI",
    hint: "How to handle failing or flaky checks.",
  },
  {
    key: "pickReviewer",
    label: "Pick a reviewer",
    hint: "Who should review a PR here, and how to choose.",
  },
  {
    key: "feedback",
    label: "Review feedback",
    hint: "How to handle review comments and change requests.",
  },
  {
    key: "reviewBeforeMerge",
    label: "Review before merge",
    hint: "What must be true of the review before merging: approvals, checks, sign-offs.",
  },
  {
    key: "testStaging",
    label: "Test in staging",
    hint: "How to check a change once it is on staging.",
  },
  {
    key: "merge",
    label: "Merge",
    hint: "How to merge, e.g. squash or a merge queue. The merge rules still apply.",
  },
  { key: "deploy", label: "Deploy", hint: "The manual steps to deploy, if it isn't automatic." },
  {
    key: "monitorDeploy",
    label: "Monitor the deploy",
    hint: "What to watch while a deploy rolls out.",
  },
  {
    key: "monitorProduction",
    label: "Monitor production",
    hint: "What to watch in production after a deploy.",
  },
  {
    key: "testProduction",
    label: "Test in production",
    hint: "How to check a change is working in production.",
  },
  { key: "revert", label: "Revert", hint: "How to back a change out when it goes wrong." },
  {
    key: "verify",
    label: "Verify a PR",
    hint: "What to check on a PR here. Runs as the Playbook verification check.",
  },
] as const;

export type PlaybookKey = (typeof PLAYBOOK_FIELDS)[number]["key"];

/** Only prompts with text are present. */
export type RepoPlaybooks = Partial<Record<PlaybookKey, string>>;

/** A yes/no question the decision model answers about a PR. "Yes" means it breaks the rule. */
export interface DecisionCheck {
  name: string;
  question: string;
  /** Globs from the repo's root; empty covers every changed file except lockfiles. */
  paths: string[];
  /** The built-in check this is. The server fills in its name and question. */
  builtin?: string;
  /** The user's own definition; without one the built-in uses Yarvis's. */
  definition?: string;
  /** Whether a built-in's `paths` are the user's rather than Yarvis's. */
  ownPaths?: boolean;
}

/** A decision check Yarvis ships, off until turned on for a repo. */
export interface BuiltInDecisionCheck {
  id: string;
  name: string;
  description: string;
  /** The part of its question a repo can replace; null when there is none. */
  definition: { label: string; text: string } | null;
  paths: string[];
}

/** A repo yarvis manages a primary clone + worktrees for. */
export interface Repo {
  id: string;
  name: string;
  owner: string;
  repo: string;
  cloneUrl: string;
  defaultBranch: string | null;
  primaryClonePath: string;
  setupScript: string | null;
  runScript: string | null;
  pullIssues: boolean;
  /** Where the repo's tickets are filed; mirrors the server's `RepoTracker`. */
  tracker: RepoTracker | null;
  playbooks: RepoPlaybooks;
  /** The verification sections its PRs run when none are picked; null for Yarvis's defaults. */
  verificationChecks: ReportSection[] | null;
  decisionChecks: DecisionCheck[];
  /** How factory builds reach GitHub: the user's own login, or the GitHub App. */
  githubIdentity: GithubIdentity;
  /** The least isolation a factory build on this repo gets; null for none. */
  minBuilderIsolation: BuilderIsolation | null;
  /** Whether the repo builds and tests on Linux, which container builds need. */
  containerBuilds: boolean;
  /** Files and folders whose changes a person always looks at before a factory PR ships. */
  protectedPaths: string[];
  /** `KEY=op://vault/item/field` and `KEY=value` lines, made into an env file on request; null for none. */
  envTemplate: string | null;
  /** Where the filled file goes in a worktree; null for `.env`. */
  envPath: string | null;
  /** Minutes until a filled file is removed; null keeps it until archive. */
  envTtlMinutes: number | null;
  /** Factory PRs are approved only with a security key's signature. */
  requireSignedApproval: boolean;
  createdAt: string;
  updatedAt: string;
}

export type GithubIdentity = "user" | "app";

export type RepoTracker =
  | { provider: "github" }
  | { provider: "azure-boards"; project: string; areaPath?: string }
  | { provider: "jira"; projectKey: string };

export interface CreateRepoInput {
  cloneUrl: string;
  name?: string;
  setupScript?: string | null;
  runScript?: string | null;
  pullIssues?: boolean;
  tracker?: RepoTracker | null;
  playbooks?: RepoPlaybooks;
  verificationChecks?: ReportSection[] | null;
  decisionChecks?: DecisionCheck[];
  envTemplate?: string | null;
  envPath?: string | null;
  envTtlMinutes?: number | null;
}

export interface UpdateRepoInput {
  name?: string;
  cloneUrl?: string;
  setupScript?: string | null;
  runScript?: string | null;
  pullIssues?: boolean;
  tracker?: RepoTracker | null;
  playbooks?: RepoPlaybooks;
  verificationChecks?: ReportSection[] | null;
  decisionChecks?: DecisionCheck[];
  githubIdentity?: GithubIdentity;
  minBuilderIsolation?: BuilderIsolation | null;
  containerBuilds?: boolean;
  protectedPaths?: string[];
  envTemplate?: string | null;
  envPath?: string | null;
  envTtlMinutes?: number | null;
  /** Leave it out to keep the setting: changing it needs a recent code. */
  requireSignedApproval?: boolean;
}

/**
 * A clone URL classified by provider — mirrors the server's `parse_repo_remote`.
 * The workspace PR cache stores only a PR number, so the UI parses the repo's
 * clone URL to know whether to build a GitHub or Azure DevOps `PrRef`.
 */
export type RepoRemote =
  | { provider: "github"; owner: string; repo: string }
  | { provider: "azure"; org: string; project: string; repo: string };

// Legacy org lives in the subdomain (`{org}.visualstudio.com`), so bare
// `visualstudio.com` is not a real remote host and is intentionally excluded.
function isAzureHost(host: string): boolean {
  return (
    host === "dev.azure.com" ||
    host === "ssh.dev.azure.com" ||
    host === "vs-ssh.visualstudio.com" ||
    host.endsWith(".visualstudio.com")
  );
}

function decodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

// A decoded `.`, `..`, or slash would escape its place in the API paths built from it.
function isUnsafeSegment(segment: string): boolean {
  return segment === "." || segment === ".." || /[/\\]/.test(segment);
}

function splitRemote(url: string): { host: string; segments: string[] } | null {
  const trimmed = url.trim().replace(/\.git$/, "");
  const scp = trimmed.match(/^[^/]+@([^/:]+):(.+)$/);
  let host = "";
  let path = "";
  if (scp) {
    host = scp[1]!;
    path = scp[2]!;
  } else {
    try {
      const u = new URL(trimmed);
      host = u.hostname;
      path = u.pathname;
    } catch {
      return null;
    }
  }
  if (!host) return null;
  const segments = path.split("/").filter(Boolean).map(decodeSegment);
  if (segments.some(isUnsafeSegment)) return null;
  return { host, segments };
}

/**
 * Classifies a clone URL as GitHub {owner, repo} or Azure DevOps
 * {org, project, repo}. Handles Azure's modern HTTPS (`dev.azure.com/{org}/
 * {project}/_git/{repo}`), SSH (`v3/{org}/{project}/{repo}`), and legacy
 * `{org}.visualstudio.com` forms; any other host falls back to GitHub.
 */
export function parseRepoRemote(url: string): RepoRemote | null {
  const parts = splitRemote(url);
  if (!parts) return null;
  const { host, segments } = parts;

  if (isAzureHost(host)) {
    if (segments[0] === "v3" && segments.length >= 4) {
      return { provider: "azure", org: segments[1]!, project: segments[2]!, repo: segments[3]! };
    }
    const gitIdx = segments.indexOf("_git");
    if (gitIdx >= 1 && segments.length > gitIdx + 1) {
      const org = host.endsWith(".visualstudio.com") ? host.split(".")[0]! : segments[0]!;
      return {
        provider: "azure",
        org,
        project: segments[gitIdx - 1]!,
        repo: segments[gitIdx + 1]!,
      };
    }
    return null;
  }

  const match = url
    .trim()
    .replace(/\.git$/, "")
    .match(/[:/]([^/:]+)\/([^/]+)$/);
  return match ? { provider: "github", owner: match[1]!, repo: match[2]! } : null;
}

/**
 * Builds the {@link PrRef} for a workspace repo's cached PR. The provider comes
 * from the clone URL; an Azure clone yields an Azure ref, everything else a
 * GitHub ref keyed by the repo's stored owner/repo. `prNumber` is the PR number
 * for GitHub and the pull-request id for Azure.
 */
export function repoPrRef(repo: Repo, prNumber: number): PrRef {
  const remote = parseRepoRemote(repo.cloneUrl);
  if (remote?.provider === "azure") {
    return {
      provider: "azure",
      org: remote.org,
      project: remote.project,
      repo: remote.repo,
      prId: prNumber,
    };
  }
  return { provider: "github", owner: repo.owner, repo: repo.repo, number: prNumber };
}

async function readError(res: Response, action: string): Promise<never> {
  const body = await res.json().catch(() => null);
  const detail = body && typeof body === "object" && "error" in body ? body.error : res.status;
  throw new SidecarError(
    `${action} failed: ${typeof detail === "string" ? detail : JSON.stringify(detail)}`,
    res.status,
  );
}

export async function listRepos(): Promise<Repo[]> {
  const res = await sidecarFetch("/api/repos");
  if (!res.ok) return readError(res, "list repos");
  return res.json();
}

export async function listBuiltInDecisionChecks(): Promise<BuiltInDecisionCheck[]> {
  const res = await sidecarFetch("/api/repos/builtin-decision-checks");
  if (!res.ok) return readError(res, "list built-in decision checks");
  return res.json();
}

export async function createRepo(input: CreateRepoInput): Promise<Repo> {
  const res = await sidecarFetch("/api/repos", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  if (!res.ok) return readError(res, "create repo");
  return res.json();
}

/**
 * Saves all of `patch` or none of it. Changing `requireSignedApproval` may ask
 * for a code. `maybeStored` is called when the save fails in a way that leaves
 * it unknown whether the server saved.
 */
export const updateRepo = (
  id: string,
  patch: UpdateRepoInput,
  maybeStored?: () => void,
): Promise<Repo> =>
  // Only the save itself counts: a code check that fails stored nothing.
  withFreshCode(async () => {
    try {
      const res = await sidecarFetch(`/api/repos/${id}`, {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(patch),
      });
      if (!res.ok) return await readError(res, "update repo");
      return await res.json();
    } catch (e) {
      const refused = e instanceof SidecarError && e.status < 500;
      if (!refused) maybeStored?.();
      throw e;
    }
  });

export interface EnvTemplateWarning {
  /** Counted from 1. */
  line: number;
  message: string;
}

/** What to point out about an env template, such as a plain value that looks like a secret. */
export async function checkEnvTemplate(template: string): Promise<EnvTemplateWarning[]> {
  const res = await sidecarFetch("/api/repos/env-template/check", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ template }),
  });
  if (!res.ok) return readError(res, "check env template");
  return (await res.json()).warnings;
}

export async function deleteRepo(id: string): Promise<void> {
  const res = await sidecarFetch(`/api/repos/${id}`, { method: "DELETE" });
  if (!res.ok) return readError(res, "delete repo");
}

/** The repo's remote branch names, for creating a workspace on an existing branch. */
export async function listRepoBranches(id: string): Promise<string[]> {
  const res = await sidecarFetch(`/api/repos/${id}/branches`);
  if (!res.ok) return readError(res, "list branches");
  return res.json();
}
