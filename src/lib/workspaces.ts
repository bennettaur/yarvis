import { sidecarFetch, streamSSE } from "./api";
import type { IssueLink, IssueProvider, IssueSummary } from "./issues/types";
import type { MergeMethod, PrRef, PrStack } from "./pr/types";
import type { Repo } from "./repos";
import type { Task } from "./tasks";
import { userIsLooking } from "./userIsLooking";

export type WorkspaceStatus = "creating" | "active" | "archiving" | "archived" | "error";
export type WorkspaceRepoStatus = "pending" | "provisioning" | "ready" | "removed" | "error";
export type CheckRollup = "success" | "failure" | "pending" | "none";
/** Mirrors the server's provider-neutral reviewers' verdict on a PR. */
export type ReviewDecision = "approved" | "changes_requested" | "review_required";

export interface Workspace {
  id: string;
  name: string;
  slug: string;
  status: WorkspaceStatus;
  rootPath: string;
  summary: string | null;
  mergedPrUrl: string | null;
  error: string | null;
  createdAt: string;
  updatedAt: string;
  archivedAt: string | null;
  /** The build's code lives in a container: the repos have rows but no checkout on this host. */
  codeInContainer: boolean;
}

/** One PR linked to a workspace repo, with its status as the poller last read it. */
export interface WorkspaceRepoPr {
  prNumber: number | null;
  prUrl: string | null;
  prState: string | null;
  /** The branch the PR merges from; null until it is first read. */
  headBranch?: string | null;
  isDraft: boolean | null;
  mergeable: string | null;
  checkRollup: CheckRollup;
  checks: { total: number; success: number; failure: number; pending: number } | null;
  /** Null when unknown: no PR, not polled, or a provider that can't answer. */
  reviewDecision: ReviewDecision | null;
  lastPolledAt: string | null;
  lastError: string | null;
}

/** The slice of a workspace repo's PR cache carried on a list row. */
export interface WorkspaceSummaryPr {
  repoName: string;
  prNumber: number;
  prState: string | null;
  isDraft: boolean | null;
  mergeable: string | null;
  checkRollup: CheckRollup;
  reviewDecision: ReviewDecision | null;
}

export interface WorkspaceRepoDetail {
  id: string;
  workspaceId: string;
  repoId: string;
  status: WorkspaceRepoStatus;
  branch: string;
  /** Whether `branch` is a pre-existing branch rather than a fresh one. */
  existingBranch: boolean;
  baseBranch: string;
  worktreePath: string;
  setupLog: string | null;
  setupExitCode: number | null;
  error: string | null;
  createdAt: string;
  repo: Repo;
  /** The repo's main PR: the newest open one on its own branch, else the most relevant. */
  pr: WorkspaceRepoPr | null;
  /** Every PR linked to the repo, the main one first. */
  prs: WorkspaceRepoPr[];
  /** When the poller last searched the repo's branches for PRs; null if never. */
  prsPolledAt?: string | null;
  prsPollError?: string | null;
  /** The env file Yarvis filled in from 1Password; null when there is none. */
  envFile?: WorkspaceEnvFile | null;
}

/** An env file filled in from 1Password. Its values never reach the UI. */
export interface WorkspaceEnvFile {
  /** Relative to the worktree. */
  path: string;
  writtenAt: string;
  /** When Yarvis removes it; null keeps it until archive. */
  expiresAt: string | null;
}

export interface WorkspaceDetail extends Workspace {
  repos: WorkspaceRepoDetail[];
  /** The PR number the title shows. */
  mainPrNumber?: number | null;
  tasks: Task[];
  /** GitHub/JIRA issues linked to this workspace. */
  issues: IssueLink[];
}

/** The factory run a workspace was made for, to plan in or to build a ticket. */
export interface WorkspaceFactoryRun {
  id: string;
  /** The ticket's title. An issue's is text from outside Yarvis. */
  title: string;
  /** The issue's number; null for a ticket written in Yarvis. */
  sourceNumber: number | null;
}

/** A workspace list row, with its repo names for sidebar grouping. */
export interface WorkspaceSummary extends Workspace {
  repoNames: string[];
  /** One entry per repo that has a PR; empty until the poller finds one. */
  prs: WorkspaceSummaryPr[];
  /** The PR number the title shows; kept once archived. */
  mainPrNumber?: number | null;
  /** Last time it was opened or its agent wrote to its transcript, else its creation; null when archived. */
  lastActiveAt: string | null;
  /** Null for a workspace no factory run made. */
  factoryRun?: WorkspaceFactoryRun | null;
}

/** How long an active workspace can sit untouched before the list marks it idle. */
export const IDLE_AFTER_DAYS = 7;

const DAY_MS = 24 * 60 * 60 * 1000;

/** Whole days an active workspace has gone untouched, or null when it isn't active or was used within `IDLE_AFTER_DAYS`. */
export function idleDays(ws: WorkspaceSummary, now: number = Date.now()): number | null {
  if (ws.status !== "active" || !ws.lastActiveAt) return null;
  const days = Math.floor((now - Date.parse(ws.lastActiveAt)) / DAY_MS);
  return days >= IDLE_AFTER_DAYS ? days : null;
}

export interface ChangedFile {
  path: string;
  status: string;
  additions: number;
  deletions: number;
}

/** Push/pull divergence of a workspace repo's branch (from `/sync`). */
export interface WorkspaceRepoSync {
  /** Local commits not yet on the remote branch — changes to push. */
  ahead: number;
  /** Remote-branch commits missing locally — changes to pull. 0 until pushed. */
  behind: number;
  /** Commits the base branch has moved on by since this branch — pull/rebase. */
  baseBehind: number;
  /** Whether the branch has been pushed (a remote-tracking branch exists). */
  hasRemote: boolean;
  /** Set when the pre-count fetch failed; counts are then last-known. */
  fetchError: string | null;
  /**
   * The branch the worktree has checked out; null on a detached HEAD or when
   * git couldn't say. It differs from the repo's `branch` when work moved onto
   * a new branch, which `trackCurrentBranch` makes the tracked one.
   */
  checkedOutBranch: string | null;
}

/** An active workspace a PR was raised from, for the PR-view backlink. */
export interface WorkspaceForPr {
  id: string;
  name: string;
  slug: string;
  status: WorkspaceStatus;
  /** The workspace's repo the PR is on. */
  workspaceRepoId: string;
}

export interface CreateWorkspaceInput {
  name: string;
  /** Empty for a scratch workspace: just a folder to run Claude in. */
  repoIds: string[];
  /**
   * Per-repo (keyed by repo id) existing branch to check out instead of cutting
   * a fresh branch. Omit a repo, or map it to "", for the default new-branch flow.
   */
  existingBranches?: Record<string, string>;
  taskId?: string | null;
  /**
   * Whether a linked task starts the session working on it. The server
   * composes the brief from the task, seeds `.yarvis/brief.md` and launches the
   * session on it as the last steps of provisioning, so the kick-off completes
   * whether or not this view is still around.
   */
  startWork?: boolean;
  /**
   * Id of the agent harness the workspace's session runs; omitted is the
   * user's default. The server keeps it only for a kick-off it launches
   * itself; for a workspace the user opens, the choice is carried to the
   * session start the client makes.
   */
  harness?: string;
}

export interface ArchiveWorkspaceInput {
  summary?: string | null;
  mergedPrUrl?: string | null;
  force?: boolean;
  /** Linked issues to close on their tracker once the archive finishes. */
  closeIssueIds?: string[];
}

export interface ArchiveResult {
  status: WorkspaceStatus;
  errors: { repo: string; message: string }[];
  completedTasks: number;
}

/** A progress event emitted while a workspace's worktrees are provisioned. */
export type ProvisionEvent =
  | { type: "repo-start"; workspaceRepoId: string; repo: string }
  | { type: "log"; workspaceRepoId: string; text: string }
  | { type: "repo-done"; workspaceRepoId: string; status: string; exitCode?: number }
  | { type: "repo-error"; workspaceRepoId: string; message: string }
  | { type: "done"; status: string }
  | { type: "error"; message: string };

async function readError(res: Response, action: string): Promise<never> {
  const body = await res.json().catch(() => null);
  const detail = body && typeof body === "object" && "error" in body ? body.error : res.status;
  throw new Error(
    `${action} failed: ${typeof detail === "string" ? detail : JSON.stringify(detail)}`,
  );
}

/** The cache key the workspace list is read under, shared by every view that shows it. */
export const WORKSPACES_KEY = "workspaces:list";

/**
 * `showingBadges` is for the Workspaces list, whose rows show each PR's status.
 * The server polls faster for what a read says is in front of the user, so a
 * read made while the window is in the background doesn't say so.
 */
export async function listWorkspaces({ showingBadges = false } = {}): Promise<WorkspaceSummary[]> {
  const badges = showingBadges && userIsLooking() ? "?badges=1" : "";
  const res = await sidecarFetch(`/api/workspaces${badges}`);
  if (!res.ok) return readError(res, "list workspaces");
  return res.json();
}

/** What a workspace's agent is doing; `blocked` is waiting on the user, at a permission prompt or a question. */
export type AgentActivity = "working" | "blocked";

/**
 * The workspaces whose running agent is working or blocked, keyed by id. An
 * agent that is idle or not running has no entry, and one that has reported
 * nothing since the server started isn't listed as working.
 */
export async function getAgentActivity(): Promise<Record<string, AgentActivity>> {
  const res = await sidecarFetch("/api/workspaces/agent-activity");
  if (!res.ok) return readError(res, "read agent activity");
  return res.json();
}

/** `viewing` is for the open workspace, whose header shows its PR's status. */
export async function getWorkspace(id: string, { viewing = false } = {}): Promise<WorkspaceDetail> {
  const query = viewing && userIsLooking() ? "?viewing=1" : "";
  const res = await sidecarFetch(`/api/workspaces/${id}${query}`);
  if (!res.ok) return readError(res, "get workspace");
  return res.json();
}

export async function createWorkspace(input: CreateWorkspaceInput): Promise<Workspace> {
  const res = await sidecarFetch("/api/workspaces", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  if (!res.ok) return readError(res, "create workspace");
  return res.json();
}

/** Changes the display name only; the folder and branch keep theirs. */
export async function renameWorkspace(id: string, name: string): Promise<Workspace> {
  const res = await sidecarFetch(`/api/workspaces/${id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name }),
  });
  if (!res.ok) return readError(res, "rename workspace");
  return res.json();
}

/**
 * Drives provisioning of a workspace's worktrees, yielding progress events as
 * they stream in (setup-script output arrives as `log` events). A workspace
 * already being provisioned streams the run in flight rather than failing, so
 * reopening a workspace mid-provision picks its log back up.
 */
export async function* provisionWorkspace(id: string): AsyncGenerator<ProvisionEvent> {
  for await (const data of streamSSE(`/api/workspaces/${id}/provision`, { method: "POST" })) {
    yield JSON.parse(data) as ProvisionEvent;
  }
}

/**
 * Accepts a failed provision: the workspace reads `active` again so it can be
 * worked in, while the repos that failed keep their status and setup logs. What
 * this buys is a workspace that stops opening on its error page.
 */
export async function ignoreWorkspaceError(id: string): Promise<WorkspaceDetail> {
  const res = await sidecarFetch(`/api/workspaces/${id}/ignore-error`, { method: "POST" });
  if (!res.ok) return readError(res, "ignore provisioning error");
  return res.json();
}

/**
 * One of a workspace repo's worktrees. `primary` is the one provisioning cut;
 * the rest are worktrees an agent added inside the workspace folder, typically
 * one per layer of a stack of pull requests.
 */
export interface WorkspaceWorktree {
  path: string;
  /** Null on a detached HEAD. */
  branch: string | null;
  primary: boolean;
}

export interface WorkspaceRepoWorktrees {
  workspaceRepoId: string;
  worktrees: WorkspaceWorktree[];
  /** Why only the primary worktree is listed, when git couldn't be asked. */
  error: string | null;
}

/** Every ready repo's worktrees inside the workspace folder, primary first. */
export async function listWorkspaceWorktrees(
  workspaceId: string,
): Promise<WorkspaceRepoWorktrees[]> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/worktrees`);
  if (!res.ok) return readError(res, "list worktrees");
  return res.json();
}

/**
 * The query string that points a per-repo read at one of its other worktrees.
 * Empty for the primary worktree, which the server reads by default.
 */
function worktreeQuery(worktree: string | undefined, prefix: "?" | "&"): string {
  return worktree ? `${prefix}worktree=${encodeURIComponent(worktree)}` : "";
}

export async function workspaceRepoFiles(
  workspaceId: string,
  workspaceRepoId: string,
  worktree?: string,
): Promise<string[]> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/files${worktreeQuery(worktree, "?")}`,
  );
  if (!res.ok) return readError(res, "list files");
  return res.json();
}

/**
 * Files changed on a worktree's branch. For a worktree stacked on another one
 * in the workspace, that is measured from the branch below it, so each layer
 * shows only its own changes.
 */
export async function workspaceRepoChanges(
  workspaceId: string,
  workspaceRepoId: string,
  worktree?: string,
): Promise<ChangedFile[]> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/changes${worktreeQuery(worktree, "?")}`,
  );
  if (!res.ok) return readError(res, "list changes");
  return res.json();
}

export interface FileDiff {
  path: string;
  /** Unified-diff patch; empty when the file has no textual diff (binary/unchanged). */
  patch: string;
}

/** Unified diff for a single changed file in a workspace repo's worktree. */
export async function workspaceRepoFileDiff(
  workspaceId: string,
  workspaceRepoId: string,
  path: string,
  worktree?: string,
): Promise<FileDiff> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/diff?path=${encodeURIComponent(path)}${worktreeQuery(worktree, "&")}`,
  );
  if (!res.ok) return readError(res, "load file diff");
  return res.json();
}

/** Why a file came back without its contents. Null when it is editable text. */
export type FileUnreadable = "binary" | "too-large" | "encoding";

/** One file in a workspace repo's worktree, as the editor opens it. */
export interface WorkspaceFile {
  path: string;
  /** UTF-8 text, or null when `unreadable` says why there is none. */
  content: string | null;
  unreadable: FileUnreadable | null;
  /** Hash of the bytes on disk, handed back on save to prove the edit was
   *  written against what is still there. Null for a file too large to have been
   *  read, and so one nothing can be saved over. */
  hash: string | null;
  size: number;
}

export interface SaveFileResult {
  hash: string;
  size: number;
}

/** A save refused because the file changed on disk after it was opened — the
 *  agent session shares the worktree, so this is an ordinary outcome the editor
 *  offers to resolve, not a failure to report as one. */
export class FileConflictError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "FileConflictError";
  }
}

/** One file's current contents in a workspace repo's worktree. */
export async function workspaceRepoFile(
  workspaceId: string,
  workspaceRepoId: string,
  path: string,
  worktree?: string,
): Promise<WorkspaceFile> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/file?path=${encodeURIComponent(path)}${worktreeQuery(worktree, "&")}`,
  );
  if (!res.ok) return readError(res, "load file");
  return res.json();
}

/** Writes an edited file back. `expectedHash` is the hash the file was opened
 *  with; a stale one comes back as a `FileConflictError`. */
export async function saveWorkspaceRepoFile(
  workspaceId: string,
  workspaceRepoId: string,
  path: string,
  content: string,
  expectedHash: string,
  worktree?: string,
): Promise<SaveFileResult> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/file`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ path, content, expectedHash, worktree }),
  });
  if (res.status === 409) {
    throw new FileConflictError("This file changed on disk since you opened it.");
  }
  if (!res.ok) return readError(res, "save file");
  return res.json();
}

/** Push/pull divergence for a workspace repo's branch (fetches remote first). */
export async function workspaceRepoSync(
  workspaceId: string,
  workspaceRepoId: string,
): Promise<WorkspaceRepoSync> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/sync`);
  if (!res.ok) return readError(res, "load sync status");
  return res.json();
}

/**
 * Fills the repo's env template from 1Password into its worktree. Waits while
 * the user answers 1Password's prompt.
 */
export async function fillWorkspaceEnv(
  workspaceId: string,
  workspaceRepoId: string,
): Promise<WorkspaceEnvFile> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/env`, {
    method: "POST",
  });
  if (!res.ok) return readError(res, "fill env file");
  return res.json();
}

/** Removes the env file Yarvis filled in. */
export async function removeWorkspaceEnv(
  workspaceId: string,
  workspaceRepoId: string,
): Promise<void> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/env`, {
    method: "DELETE",
  });
  if (!res.ok) return readError(res, "remove env file");
}

/** A button beside a workspace repo's push/pull counts. */
export type WorkspaceRepoAction = "pull" | "merge-base" | "push";

/** What a pull, base merge or push did, and how the branch stands after it. */
export interface WorkspaceRepoActionResult {
  /** One line on what happened. */
  message: string;
  /** Paths a base merge left with conflict markers (capped; see `conflictCount`). */
  conflicts: string[];
  conflictCount: number;
  sync: WorkspaceRepoSync;
}

const REPO_ACTION_NAMES: Record<WorkspaceRepoAction, string> = {
  pull: "pull",
  "merge-base": "merge",
  push: "push",
};

/**
 * Pulls (fast-forward only), merges the base into, or pushes a workspace
 * repo's branch. A refusal (a diverged branch, uncommitted changes, a rejected
 * push) throws with the server's reason; a conflicted merge resolves, with
 * the conflicts listed.
 */
export async function runWorkspaceRepoAction(
  workspaceId: string,
  workspaceRepoId: string,
  action: WorkspaceRepoAction,
): Promise<WorkspaceRepoActionResult> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/${action}`,
    { method: "POST" },
  );
  if (!res.ok) return readError(res, REPO_ACTION_NAMES[action]);
  return res.json();
}

/** What a detection search found on one repo's branches. */
export interface DetectedPrs {
  workspaceRepoId: string;
  prs: { number: number; url: string | null; branch: string | null }[];
}

/** Searches every branch of the workspace's repos for PRs now, adding what it finds. */
export async function detectWorkspacePrs(workspaceId: string): Promise<DetectedPrs[]> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/prs/detect`, { method: "POST" });
  if (!res.ok) return readError(res, "detect pull requests");
  return (await res.json()).repos;
}

/** What `trackCurrentBranch` did. */
export interface TrackedBranch {
  repo: string;
  previousBranch: string;
  branch: string;
  /** False when the repo already tracked the checked-out branch. */
  changed: boolean;
  /** PRs from the previous branch that were unlinked. */
  unlinkedPrs: number[];
  /** Why the PR search that follows didn't run; the poller searches later. */
  detectError: string | null;
}

/**
 * Makes a workspace repo track the branch its worktree has checked out, for
 * work that moved onto a new branch. Unlinks the previous branch's PRs and
 * searches for PRs again.
 */
export async function trackCurrentBranch(
  workspaceId: string,
  workspaceRepoId: string,
): Promise<TrackedBranch> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/track-branch`,
    { method: "POST" },
  );
  if (!res.ok) return readError(res, "track the checked-out branch");
  return res.json();
}

/** Links one of a workspace repo's PRs by number, beside the ones it has. */
export async function linkWorkspacePr(
  workspaceId: string,
  workspaceRepoId: string,
  number: number,
): Promise<void> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/prs`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ number }),
  });
  if (!res.ok) return readError(res, "link pull request");
}

/** Unlinks one of a workspace repo's PRs; detection won't add it back. */
export async function unlinkWorkspacePr(
  workspaceId: string,
  workspaceRepoId: string,
  number: number,
): Promise<void> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/prs/${number}`,
    { method: "DELETE" },
  );
  if (!res.ok) return readError(res, "unlink pull request");
}

export interface WorkspaceStack {
  stack: PrStack | null;
  /** Why `gh stack` didn't contribute, when it didn't. Null when it did. */
  ghStackError: string | null;
  /** Why GitHub didn't, when it didn't — the reason each layer's status is blank. */
  prStackError: string | null;
}

/** The cache key for a workspace repo's stack as read in its primary worktree. */
export const workspaceStackKey = (workspaceId: string, workspaceRepoId: string): string =>
  `workspaces:stack:${workspaceId}:${workspaceRepoId}`;

/**
 * The stacked pull requests this repo's branch belongs to. The server reads
 * GitHub for each layer's status and `gh stack` in the worktree for the real
 * grouping; `ghStackError` names what stopped the second half, so the tab can
 * say the stack is derived rather than silently showing a lesser one.
 */
export async function workspaceRepoStack(
  workspaceId: string,
  workspaceRepoId: string,
  worktree?: string,
): Promise<WorkspaceStack> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/stack${worktreeQuery(worktree, "?")}`,
  );
  if (!res.ok) return readError(res, "load stack");
  return res.json();
}

/** The PR on a worktree's branch, as the poller would cache it. */
export type BranchPr = Pick<
  WorkspaceRepoPr,
  | "prNumber"
  | "prUrl"
  | "prState"
  | "isDraft"
  | "mergeable"
  | "checkRollup"
  | "checks"
  | "reviewDecision"
>;

/**
 * The PR on one of a repo's other worktrees, read live from the provider. The
 * poller only watches the primary branch, so this is what the Checks tab asks
 * for any other one. `pr` is null when the worktree is on a detached HEAD or no
 * configured provider covers the repo.
 */
export async function worktreePr(
  workspaceId: string,
  workspaceRepoId: string,
  worktree: string,
): Promise<{ branch: string | null; pr: BranchPr | null }> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/pr${worktreeQuery(worktree, "?")}`,
  );
  if (!res.ok) return readError(res, "load pull request");
  return res.json();
}

export interface StackMergeResult {
  merged: boolean;
  /** What `gh` said, so a refusal reaches the user with its reason intact. */
  output: string;
}

/**
 * Merges the stack up to and including one of its pull requests — every layer
 * below it goes too. All-or-nothing on GitHub's side: if any layer in range
 * can't merge, none do.
 *
 * `expect` is the plan the user confirmed (see `mergePlan`). The server
 * re-reads the stack and refuses if it no longer matches, so a restack landing
 * between the confirmation and this call can't quietly widen what merges.
 * `expectHeads` is each layer's head commit as the user saw it, by PR number;
 * a layer that gained commits since is refused too.
 */
export async function mergeWorkspaceRepoStack(
  workspaceId: string,
  workspaceRepoId: string,
  upTo: number,
  expect: number[],
  expectHeads: Record<number, string>,
  method?: MergeMethod,
  worktree?: string,
): Promise<StackMergeResult> {
  const res = await sidecarFetch(
    `/api/workspaces/${workspaceId}/repos/${workspaceRepoId}/stack/merge`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ upTo, expect, expectHeads, method, worktree }),
    },
  );
  if (!res.ok) return readError(res, "merge stack");
  return res.json();
}

/**
 * The active workspace a PR was raised from, or null. The provider-tagged ref
 * selects which identity the poller cache is matched on (GitHub owner/repo vs
 * Azure org/project/repo).
 */
export async function findWorkspaceForPr(ref: PrRef): Promise<WorkspaceForPr | null> {
  const query =
    ref.provider === "azure"
      ? new URLSearchParams({
          provider: "azure",
          org: ref.org,
          project: ref.project,
          repo: ref.repo,
          number: String(ref.prId),
        })
      : new URLSearchParams({
          provider: "github",
          owner: ref.owner,
          repo: ref.repo,
          number: String(ref.number),
        });
  const res = await sidecarFetch(`/api/workspaces/for-pr?${query}`);
  if (!res.ok) return readError(res, "find workspace for PR");
  return res.json();
}

export async function linkWorkspaceTask(workspaceId: string, taskId: string): Promise<void> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/tasks`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ taskId }),
  });
  if (!res.ok) return readError(res, "link task");
}

export async function unlinkWorkspaceTask(workspaceId: string, taskId: string): Promise<void> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/tasks/${taskId}`, {
    method: "DELETE",
  });
  if (!res.ok) return readError(res, "unlink task");
}

/** An issue to attach to a workspace, keyed by the source-agnostic
 *  triple (provider, sourceKey, externalId). */
export interface LinkIssueInput {
  provider: IssueProvider;
  sourceKey: string;
  externalId: string;
  title?: string | null;
  url?: string | null;
}

export async function linkWorkspaceIssue(
  workspaceId: string,
  input: LinkIssueInput,
): Promise<IssueLink> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/issues`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  if (!res.ok) return readError(res, "link issue");
  return res.json();
}

/** Where one of a workspace's repos files its tickets, from its "Tickets go to" setting. */
export interface TicketTarget {
  workspaceRepoId: string;
  repoName: string;
  /** Null when the repo has nowhere to file; `problem` says why. */
  provider: IssueProvider | null;
  destination: string | null;
  /** Null when GitHub didn't say, or the ticket goes to another tracker. */
  private: boolean | null;
  /** Ticket types to pick from; empty on GitHub, or when they couldn't be listed. */
  types: string[];
  defaultType: string | null;
  problem: string | null;
  /** The draft leaves out the brief and session, which cover other repos too. */
  branchOnly: boolean;
}

export interface TicketDraft {
  title: string;
  body: string;
}

export interface FileTicketInput extends TicketDraft {
  /** One per ticket, sent again on a retry so the server doesn't file it twice. */
  requestId: string;
  workspaceRepoId: string;
  provider: IssueProvider;
  destination: string;
  issueType?: string | null;
}

export interface FiledTicket {
  issue: IssueSummary;
  /** Set when the ticket was filed but couldn't be linked to the workspace. */
  linkError: string | null;
  /** An earlier try had already filed it, so later edits aren't in it. */
  changesNotFiled: boolean;
}

export async function workspaceTicketTargets(workspaceId: string): Promise<TicketTarget[]> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/ticket-targets`);
  if (!res.ok) return readError(res, "load ticket settings");
  return res.json();
}

/** Has a model draft a ticket for a repo's work. Files nothing. */
export async function draftWorkspaceTicket(
  workspaceId: string,
  workspaceRepoId: string,
): Promise<TicketDraft> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/ticket-draft`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ workspaceRepoId }),
  });
  if (!res.ok) return readError(res, "draft ticket");
  return res.json();
}

/** Files a ticket and links it to the workspace. */
export async function fileWorkspaceTicket(
  workspaceId: string,
  input: FileTicketInput,
): Promise<FiledTicket> {
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/ticket`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  if (!res.ok) return readError(res, "file ticket");
  return res.json();
}

export async function unlinkWorkspaceIssue(
  workspaceId: string,
  issue: { provider: string; sourceKey: string; externalId: string },
): Promise<void> {
  const query = new URLSearchParams({
    provider: issue.provider,
    sourceKey: issue.sourceKey,
    externalId: issue.externalId,
  });
  const res = await sidecarFetch(`/api/workspaces/${workspaceId}/issues?${query}`, {
    method: "DELETE",
  });
  if (!res.ok) return readError(res, "unlink issue");
}

/**
 * Tells the server the user closed the workspace's agent tab, so its session
 * is marked ended and not resumed on the next start.
 */
export async function stopWorkspaceAgent(id: string): Promise<void> {
  const res = await sidecarFetch(`/api/workspaces/${id}/agent/stop`, { method: "POST" });
  if (!res.ok) return readError(res, "stop agent session");
}

export async function archiveWorkspace(
  id: string,
  input: ArchiveWorkspaceInput = {},
): Promise<ArchiveResult> {
  const res = await sidecarFetch(`/api/workspaces/${id}/archive`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  if (!res.ok) return readError(res, "archive workspace");
  return res.json();
}
