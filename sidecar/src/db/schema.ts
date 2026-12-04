import { sql } from "drizzle-orm";
import {
  bigint,
  bigserial,
  boolean,
  check,
  date,
  doublePrecision,
  index,
  integer,
  jsonb,
  pgEnum,
  pgTable,
  text,
  timestamp,
  uniqueIndex,
  uuid,
  vector,
} from "drizzle-orm/pg-core";
import type { GraphEdge, GraphNode } from "../pr/graph.ts";
import type { PrRef, ReviewDecision } from "../pr/types.ts";
import type { RepoPlaybooks } from "../workspaces/playbooks.ts";
import type { RepoTracker } from "../workspaces/tracker.ts";

/**
 * Embedding dimension of the `memories.embedding` column. This is a fixed
 * column dimension: every stored vector must have exactly this many components,
 * and the active embedder's output dimension must match it. 1536 is the
 * truncation target for our primary embedders — gemini-embedding-* (Matryoshka
 * output_dimensionality) and Qwen3 via an OpenAI-compatible endpoint. Changing
 * it requires a migration that clears existing vectors and a re-embed pass,
 * since vectors of different dimensions (or from different models) can't be
 * compared.
 */
export const EMBED_DIM: number = 1536;

/**
 * Application schema for Yarvis: chat sessions and messages, work tracking,
 * and the semantic memory store (`memories`, searched through pgvector).
 */

export const messageRole = pgEnum("message_role", ["user", "assistant", "system", "tool"]);

/**
 * Optional provenance for a chat message. The in-app chat leaves it null; the
 * Telegram bot sets it on the user messages it persists so the chat history can
 * show that a message came from Telegram and which Telegram user sent it, and
 * the Voice tab sets it so a turn the user *spoke* is distinguishable from one
 * they typed and read back. The Chrome extension's side panel marks its turns
 * `browser`. Those were typed, but they carry the open tab's page-written title
 * and selection, so the destructive tools ask first there as well.
 *
 * That distinction is load-bearing, not cosmetic: a spoken turn was never
 * proof-read, so `runAgentTurn` puts the destructive tools behind an explicit
 * confirmation for it.
 */
export interface ChatMessageMetadata {
  /**
   * `heads-down` marks a pass of the heads-down loop, which runs with nobody
   * watching. `scheduled-task` marks a scheduled task's turn, which the
   * assistant wrote for itself.
   */
  source?: "telegram" | "voice" | "browser" | "heads-down" | "scheduled-task";
  telegramUserId?: number;
  telegramUsername?: string;
  telegramFirstName?: string;
  /**
   * Set on the `system` row that stands in for the start of a long chat. The
   * row's content is the summary; replay resumes after `throughMessageId`.
   */
  compaction?: { throughMessageId: string };
  /** Set on a scheduled task's turn: the assistant wrote this message, not the user. */
  scheduledTask?: { id: string; attempt: number; origin: "chat" | "heads-down" };
}

/**
 * One tool call the assistant made during a turn, kept so a reloaded thread
 * shows what it actually did rather than only what it said afterwards. Stored
 * on the assistant message that concluded the turn.
 */
export interface ToolActivity {
  /** The AI SDK tool call id, unique within the turn. */
  id: string;
  name: string;
  /** The MCP server that owns the tool, when it came from one. */
  server?: string;
  args?: unknown;
  /** "pending" until the call comes back; a turn that ended first leaves it. */
  status: "pending" | "ok" | "error" | "denied";
  /** A short rendering of the result or the error, capped before storage. */
  result?: string;
  durationMs?: number;
}

/**
 * The result recorded for a call still running when its turn ended. Whether
 * it took effect is unknown: the tool may have finished after the stream died.
 */
export const CUT_SHORT_RESULT = "The turn ended before this finished.";

export const taskStatus = pgEnum("task_status", ["open", "done"]);
export const taskScope = pgEnum("task_scope", ["daily", "weekly"]);

export const chatSessions = pgTable("chat_sessions", {
  id: uuid("id").primaryKey().defaultRandom(),
  title: text("title"),
  /**
   * Kept out of the chat list. A heads-down pass runs as a chat turn so its
   * tool calls are stored the way any turn's are, but it isn't a conversation
   * the user had, and it is read from the Heads down page instead.
   */
  hidden: boolean("hidden").notNull().default(false),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export const chatMessages = pgTable("chat_messages", {
  id: uuid("id").primaryKey().defaultRandom(),
  sessionId: uuid("session_id")
    .notNull()
    .references(() => chatSessions.id, { onDelete: "cascade" }),
  role: messageRole("role").notNull(),
  content: text("content").notNull(),
  // What the assistant ran during the turn this message concluded.
  toolCalls: jsonb("tool_calls").$type<ToolActivity[]>(),
  // Provenance for the message (e.g. that it arrived via Telegram). Null for
  // messages composed in the app.
  metadata: jsonb("metadata").$type<ChatMessageMetadata>(),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
});

/**
 * Maps a Telegram conversation to its active Yarvis chat session. The Telegram
 * bot drives the same chat engine as the in-app UI, so each Telegram chat needs
 * a stable pointer to "the session I'm currently talking to". Keyed by the
 * Telegram chat id (a 64-bit integer) so the mapping survives sidecar restarts,
 * which back the `/new-chat` and `/switch` commands. `activeSessionId` is null
 * until the first message mints a session, and is set null if its session is
 * deleted.
 */
export const telegramChats = pgTable("telegram_chats", {
  // Telegram chat ids are 64-bit (user ids already exceed int4 range, and
  // supergroup/channel ids are large negatives), so this must be bigint.
  chatId: bigint("chat_id", { mode: "number" }).primaryKey(),
  activeSessionId: uuid("active_session_id").references(() => chatSessions.id, {
    onDelete: "set null",
  }),
  // Provider/model the chat replies with, chosen via /setmodel. Null means
  // "use the configured default" (the first available provider).
  provider: text("provider"),
  model: text("model"),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export const tasks = pgTable("tasks", {
  id: uuid("id").primaryKey().defaultRandom(),
  title: text("title").notNull(),
  status: taskStatus("status").notNull().default("open"),
  scope: taskScope("scope").notNull(),
  targetDate: date("target_date"),
  notes: text("notes"),
  sourceSessionId: uuid("source_session_id").references(() => chatSessions.id, {
    onDelete: "set null",
  }),
  // Links a task to the workspace opened to complete it. Archiving that
  // workspace completes the task. One-directional: the workspace carries no
  // reverse column.
  workspaceId: uuid("workspace_id").references(() => workspaces.id, {
    onDelete: "set null",
  }),
  // Which project this task serves, when the user has named one. Deleting the
  // project leaves the task, since the work may still be worth doing.
  projectId: uuid("project_id").references(() => projects.id, { onDelete: "set null" }),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  completedAt: timestamp("completed_at", { withTimezone: true }),
});

/**
 * What a memory *is*, as a first-class column rather than a metadata tag: the
 * consolidation jobs, the recap, and the memory UI all filter by it, and a
 * jsonb probe can't be indexed for those reads. Kept as text with a TS union
 * (like `EVENT_TYPES`) so adding a kind is a code change, not a migration.
 *
 * `fact`/`preference` come from the user directly, `note` from take_note, `doc`
 * from an ingested document chunk, `activity-summary` and `day-summary` from the
 * event-consolidation jobs, `session-summary` from a Claude Code transcript
 * digest, `agent-feedback` from guidance about how an agent should behave,
 * `project` from a project's narrative state, and `decision` from a choice worth
 * keeping. A declined suggestion is not among them — those live in
 * `suggestion_dismissals`, because the suggester filters on an exact key.
 */
export const MEMORY_KINDS = [
  "fact",
  "preference",
  "note",
  "doc",
  "activity-summary",
  "day-summary",
  "session-summary",
  "agent-feedback",
  "project",
  "decision",
] as const;

export type MemoryKind = (typeof MEMORY_KINDS)[number];

/**
 * Where a memory came from, so a summary can be traced back to the material it
 * was built from (and a re-run can tell an already-summarized session from a new
 * one). A discriminated union stored as jsonb, like `AttentionNavTarget`.
 */
export type MemorySourceRef =
  | { type: "events"; from: string; to: string; eventIds: string[] }
  | { type: "cc-session"; projectDir: string; sessionId: string }
  | { type: "chat"; sessionId: string }
  | { type: "project"; projectId: string }
  | { type: "pr"; provider: string; key: string }
  | { type: "issue"; provider: string; key: string }
  | { type: "heads-down-question"; questionId: string };

export const memories = pgTable(
  "memories",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    content: text("content").notNull(),
    kind: text("kind").$type<MemoryKind>().notNull().default("fact"),
    metadata: jsonb("metadata"),
    sourceRef: jsonb("source_ref").$type<MemorySourceRef>(),
    embedding: vector("embedding", { dimensions: EMBED_DIM }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
    /**
     * A memory the user has since corrected keeps its row (the correction is
     * itself worth having a trail of) and points at whatever replaced it. It
     * drops out of recall, except a recall `asOf` a time when it still held.
     */
    supersededAt: timestamp("superseded_at", { withTimezone: true }),
    supersededById: uuid("superseded_by_id"),
    /**
     * When the claim holds in the world, as opposed to when it was recorded
     * (`created_at`). `valid_from` can be backdated (a day summary holds from the
     * start of the day it describes) or future-dated (a vacation next week).
     * `valid_until` is when the claim stops being trustworthy without a re-check
     * — an outage reported now holds for an hour, not forever. Null means it
     * holds until something supersedes it. On a superseded memory it is where
     * the replacement took over.
     */
    validFrom: timestamp("valid_from", { withTimezone: true }).notNull().defaultNow(),
    validUntil: timestamp("valid_until", { withTimezone: true }),
    /**
     * When the memory was last confirmed still true, and how many times. Recall
     * ranks a memory down as it goes unconfirmed (`memory/ranking.ts`); each
     * confirmation restarts that clock and slows it.
     */
    confirmedAt: timestamp("confirmed_at", { withTimezone: true }).notNull().defaultNow(),
    confirmCount: integer("confirm_count").notNull().default(0),
  },
  (t) => [
    // Equal bounds are allowed: a correction can close a claim at the instant
    // it started, which records that it was never true.
    check(
      "memories_valid_range",
      sql`${t.validUntil} is null or ${t.validUntil} >= ${t.validFrom}`,
    ),
    // The memory UI and the recap read one kind, newest-first, and both exclude
    // superseded rows — so this is partial on that condition rather than carrying
    // a separate index on `superseded_at`, which would never be chosen (the
    // column is null for almost every row).
    index("memories_live_kind_created_idx")
      .on(t.kind, t.createdAt)
      .where(sql`${t.supersededAt} is null`),
    /**
     * Approximate-nearest-neighbour index for recall. Without it every search is
     * a sequential scan that detoasts a 6KB vector per row, and the
     * consolidation jobs add a summary per window per day — so the table grows
     * without a natural ceiling while the system prompt asks the agent to recall
     * before answering.
     *
     * Partial on the same condition as the read above, so it covers what an
     * ordinary recall returns. A recall `asOf` a past time includes superseded
     * rows, so it can't use this index and scans the table instead. Note the consequence of any ANN
     * index: a `kind` filter is applied *after* the candidate set is chosen, so a
     * narrow filter can return fewer rows than the limit asks for.
     */
    index("memories_embedding_hnsw_idx")
      .using("hnsw", t.embedding.op("vector_cosine_ops"))
      .where(sql`${t.supersededAt} is null`),
  ],
);

export const githubFilters = pgTable("github_filters", {
  id: uuid("id").primaryKey().defaultRandom(),
  name: text("name").notNull(),
  query: text("query").notNull(),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
});

export const githubStars = pgTable(
  "github_stars",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    owner: text("owner").notNull(),
    repo: text("repo").notNull(),
    number: integer("number").notNull(),
    title: text("title"),
    url: text("url"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("github_stars_pr_idx").on(t.owner, t.repo, t.number)],
);

/**
 * Saved Azure DevOps PR searches. Unlike GitHub's free-text query, an Azure
 * search is structured: a scope ("mine" | "review") and an optional project to
 * narrow to.
 */
export const azureDevopsFilters = pgTable("azure_devops_filters", {
  id: uuid("id").primaryKey().defaultRandom(),
  name: text("name").notNull(),
  scope: text("scope").notNull(),
  project: text("project"),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
});

/** Starred Azure DevOps PRs, identified by org/project/repo/pull-request id. */
export const azureDevopsStars = pgTable(
  "azure_devops_stars",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    org: text("org").notNull(),
    project: text("project").notNull(),
    repo: text("repo").notNull(),
    prId: integer("pr_id").notNull(),
    title: text("title"),
    url: text("url"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("azure_devops_stars_pr_idx").on(t.org, t.project, t.repo, t.prId)],
);

/**
 * The clipboard book: snippets the user copies often enough to want a permanent
 * home (an identity id, a CLI command, a link). Rows are reachable from the
 * clipboard palette, which searches label, content, and tags.
 *
 * Not a secret store — `clipboard/screening.ts` screens writes and secrets
 * belong in the Keychain — so content is plain text like any other note.
 *
 * `useCount`/`lastUsedAt` back the palette's ordering, so what the user reaches
 * for most is what an empty search offers first. Clipboard *history* is
 * deliberately absent: it lives in memory in the Rust core and is never
 * persisted.
 */
export const clipboardEntries = pgTable(
  "clipboard_entries",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    label: text("label").notNull(),
    content: text("content").notNull(),
    tags: jsonb("tags").$type<string[]>().notNull().default([]),
    /** Pinned entries sort above everything else regardless of use. */
    pinned: boolean("pinned").notNull().default(false),
    useCount: integer("use_count").notNull().default(0),
    lastUsedAt: timestamp("last_used_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  // The palette's default list is "pinned first, then most recently used".
  (t) => [index("clipboard_entries_ranking_idx").on(t.pinned, t.lastUsedAt)],
);

/** Saved Omni layouts: a named json-render spec the user can reload later. */
export const omniLayouts = pgTable("omni_layouts", {
  id: uuid("id").primaryKey().defaultRandom(),
  name: text("name").notNull(),
  spec: jsonb("spec").notNull(),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

/**
 * What a step is for. A `walkthrough` step is code the reviewer is expected to
 * read; `data` and `tests` are files the agent checked over on their behalf and
 * reports on, so a schema or a test file does not cost a close read it rarely
 * repays.
 */
export type PrGuideStepKind = "walkthrough" | "data" | "tests";

/** What a flagged problem is about, so the reader can weigh it before opening it. */
export type PrGuideFindingKind =
  | "error-handling"
  | "stale-comment"
  | "test-gap"
  | "brittle-test"
  | "naming"
  | "convention"
  | "other";

/** Something the agent thinks is wrong with the code a step covers. */
export interface PrGuideFinding {
  kind: PrGuideFindingKind;
  path: string;
  /** Where the problem is; null when it is about the file as a whole. */
  startLine: number | null;
  note: string;
}

/**
 * How the code a guide walks through fits together, as the agent recorded it
 * while exploring. It reaches past the pull request's own changes into the code
 * they call and are called from, so the diagram drawn from it shows the flow
 * the change sits in, not only the files it touches.
 */
export interface PrGuideGraph {
  nodes: GraphNode[];
  edges: GraphEdge[];
}

/** One stop on a guided review: what to look at, and why it comes here. */
export interface PrGuideStep {
  path: string;
  /** Right-side line range the step is about; null for a whole-file step. */
  startLine: number | null;
  endLine: number | null;
  /** A sentence or two on what this code does and why it is read at this point. */
  explanation: string;
  /** Longer background, shown only when the reader asks to expand the step. */
  context?: string;
  /** Absent on guides generated before steps carried a kind; read as a walkthrough. */
  kind?: PrGuideStepKind;
  /**
   * Further files this step accounts for, beyond `path` — a sanity check over
   * every test file in the change reports as one step, not as one per file.
   */
  covers?: string[];
  /** Problems worth the reviewer's attention in the files this step covers. */
  findings?: PrGuideFinding[];
}

/**
 * A generated reading order for a pull request, taking the reviewer from the
 * outside of the change inward — the request that arrives, then what handles
 * it, down to what it finally writes.
 *
 * Rows are stamped with the commit they were generated against. A guide
 * describes code at a point in time, so once the PR moves the guide is stale
 * rather than wrong, and the reviewer is shown that rather than being quietly
 * walked through line numbers that have shifted.
 *
 * At most one guide per pull request: regenerating replaces what is there, so
 * the unique index is on `refKey` alone and not on the commit as well.
 */
export const prGuides = pgTable(
  "pr_guides",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    /** Provider-neutral PR identity; matches the frontend's `refKey`. */
    refKey: text("ref_key").notNull(),
    provider: text("provider").notNull(),
    /** Where the guide points, for opening the PR from the attention stream. */
    title: text("title"),
    url: text("url"),
    headSha: text("head_sha").notNull(),
    steps: jsonb("steps").$type<PrGuideStep[]>().notNull(),
    /** Null on guides generated before the graph was kept, or when the agent recorded none. */
    graph: jsonb("graph").$type<PrGuideGraph>(),
    /** How far the reviewer has read; an index into `steps`. */
    currentStep: integer("current_step").notNull().default(0),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    /** Bumped on every progress update, so an abandoned guide can be swept. */
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("pr_guides_ref_idx").on(t.refKey)],
);

/**
 * An answer to a question the reviewer asked about specific lines, kept beside
 * the code it is about.
 *
 * These are the reviewer's own working notes rather than review feedback: most
 * questions during a review are the reader orienting themselves, not something
 * the author needs to see. So an insight stays local until explicitly posted to
 * the provider as a comment, and `postedAt` records when that happened.
 *
 * Like guides they carry the commit they were written against, so an insight
 * about code that has since moved is marked rather than silently re-pinned to
 * whatever now occupies those line numbers.
 */
export const prInsights = pgTable(
  "pr_insights",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    /** Provider-neutral PR identity; matches the frontend's `refKey`. */
    refKey: text("ref_key").notNull(),
    provider: text("provider").notNull(),
    path: text("path").notNull(),
    /** Right-side line range the question was asked about, inclusive. */
    startLine: integer("start_line").notNull(),
    endLine: integer("end_line").notNull(),
    headSha: text("head_sha").notNull(),
    question: text("question").notNull(),
    answer: text("answer").notNull(),
    /** Set once the insight has been posted to the provider as a comment. */
    postedAt: timestamp("posted_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  // The review view loads every insight for a PR at once and buckets them by
  // file, so the index leads with the PR and narrows by path.
  (t) => [index("pr_insights_ref_idx").on(t.refKey, t.path)],
);

/**
 * Google OAuth tokens for the calendar integration. Single-account model: the
 * service keeps at most one row (the most recent). The refresh token is only
 * returned by Google on first consent, so it is preserved across refreshes.
 */
export const googleTokens = pgTable("google_tokens", {
  id: uuid("id").primaryKey().defaultRandom(),
  accessToken: text("access_token").notNull(),
  refreshToken: text("refresh_token"),
  scope: text("scope"),
  expiresAt: timestamp("expires_at", { withTimezone: true }),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

/**
 * User-configured LLM proxy providers (e.g. a litellm endpoint).
 *
 * Legacy — superseded by the `customProviders` section of
 * `~/.yarvis/settings.json` (`sidecar/src/customProviders/service.ts`). Kept
 * only as the source `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 */
export const customProviders = pgTable("custom_providers", {
  id: uuid("id").primaryKey().defaultRandom(),
  name: text("name").notNull(),
  baseUrl: text("base_url").notNull(),
  apiKind: text("api_kind").notNull(), // "openai" | "anthropic"
  models: jsonb("models").$type<string[]>().notNull().default([]),
  headerNames: jsonb("header_names").$type<string[]>().notNull().default([]),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

/**
 * The model catalogue for a provider, editable by the user.
 *
 * Every provider's models used to be a hardcoded list, which meant a model
 * released after the last build was unreachable and a model the account has no
 * access to still showed up. Rows here take over a provider's catalogue: while
 * a provider has none, the bundled defaults in `llm/catalog.ts` stand in, and
 * the first row saved for it replaces them wholesale.
 *
 * `capabilities` is what each surface filters on — chat pickers offer `chat`
 * models, the voice settings offer `stt`/`tts` — so a speech model can be
 * listed without becoming a choice for chat inference.
 *
 * `provider_id` matches `ProviderInfo.id`, so a `custom:<uuid>` provider can be
 * tagged here too; those rows are keyed by the same string the picker uses.
 *
 * Legacy — superseded by the `providerModels` section of
 * `~/.yarvis/settings.json` (`sidecar/src/llm/catalog.ts`). Kept only as the
 * source `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 */
export const providerModels = pgTable(
  "provider_models",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    providerId: text("provider_id").notNull(),
    modelId: text("model_id").notNull(),
    capabilities: jsonb("capabilities").$type<string[]>().notNull().default([]),
    /** Cleared to hide a model from every picker without losing its tags. */
    enabled: boolean("enabled").notNull().default(true),
    /** Ascending; ties broken by model id so ordering is stable. */
    sortOrder: integer("sort_order").notNull().default(0),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("provider_models_provider_model_idx").on(t.providerId, t.modelId)],
);

/**
 * Workspaces — one or many repo worktrees pulled together in a folder to
 * complete a contextual task (e.g. changing an API in service A that service B
 * calls). The sidecar owns the git/filesystem work; these tables are the
 * source of truth for what exists on disk.
 */

export const workspaceStatus = pgEnum("workspace_status", [
  "creating", // worktrees being provisioned / setup scripts running
  "active", // ready for use
  "archiving", // worktree teardown in progress
  "archived",
  "error", // provisioning or archival failed partway
]);

/** Per-repo provisioning state within a workspace. */
export const workspaceRepoStatus = pgEnum("workspace_repo_status", [
  "pending", // row created, nothing done yet
  "provisioning", // fetch / worktree add / setup running
  "ready",
  "removed", // worktree torn down (archive)
  "error",
]);

/** Rolled-up CI state for a workspace repo's PR, for cheap list filtering. */
export const checkRollup = pgEnum("check_rollup", ["success", "failure", "pending", "none"]);

/** Registry of repos yarvis manages clones + worktrees for. */
export const repos = pgTable(
  "repos",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    name: text("name").notNull(), // display name, e.g. "service-a"
    owner: text("owner").notNull(), // github owner, for PR lookups
    repo: text("repo").notNull(), // github repo name
    cloneUrl: text("clone_url").notNull(), // git remote (ssh or https)
    defaultBranch: text("default_branch"), // detected lazily; null until first provision
    primaryClonePath: text("primary_clone_path").notNull(), // absolute path to the primary clone
    setupScript: text("setup_script"), // shell, run in each worktree after creation
    runScript: text("run_script"), // long-lived service command, run in a terminal
    pullIssues: boolean("pull_issues").notNull().default(false), // include this repo in the Issues dashboard
    // Which tracker the repo's tickets are filed in; null until the user sets it.
    tracker: jsonb("tracker").$type<RepoTracker>(),
    // The user's prompts for shipping a PR in this repo; only keys with text are stored.
    playbooks: jsonb("playbooks").$type<RepoPlaybooks>().notNull().default({}),
    // The verification report sections its PRs run when none are picked; null for the app's defaults.
    verificationChecks: jsonb("verification_checks").$type<string[]>(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("repos_owner_repo_idx").on(t.owner, t.repo)],
);

export const workspaces = pgTable(
  "workspaces",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    name: text("name").notNull(),
    slug: text("slug").notNull(), // filesystem-safe; used in paths + branch names
    status: workspaceStatus("status").notNull().default("creating"),
    rootPath: text("root_path").notNull(), // absolute parent folder (terminal cwd)
    summary: text("summary"), // archival summary of what was done
    mergedPrUrl: text("merged_pr_url"), // archival: the landed PR
    error: text("error"), // last provisioning/archive error
    // What the first agent session should work on, for a workspace whose
    // session hasn't been handed it yet. Kicking off work is a multi-step
    // sequence (create → provision → write the brief file → launch the agent);
    // holding the brief here rather than in the UI is what lets the sequence
    // survive the user navigating away mid-provision and resume when they come
    // back. Cleared once the agent session is live. The column name is narrower
    // than what it holds; widening it would be a migration for no behaviour.
    pendingBrief: text("pending_issue_prompt"),
    // The agent harness that kick-off should run, kept beside the brief so a
    // launch retried after a failure or a restart runs the harness that was
    // asked for rather than the default. Null means the default.
    pendingHarness: text("pending_harness"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
    archivedAt: timestamp("archived_at", { withTimezone: true }),
  },
  // Active slugs are unique; archived ones free the name for reuse.
  (t) => [
    uniqueIndex("workspaces_slug_active_idx").on(t.slug).where(sql`${t.status} <> 'archived'`),
  ],
);

/** One row per repo worktree inside a workspace. */
export const workspaceRepos = pgTable(
  "workspace_repos",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    workspaceId: uuid("workspace_id")
      .notNull()
      .references(() => workspaces.id, { onDelete: "cascade" }),
    repoId: uuid("repo_id")
      .notNull()
      .references(() => repos.id, { onDelete: "restrict" }), // don't orphan worktrees
    status: workspaceRepoStatus("status").notNull().default("pending"),
    branch: text("branch").notNull(), // resolved worktree branch name
    // When true, `branch` is a pre-existing branch checked out into the worktree
    // rather than a fresh branch cut from `baseBranch`.
    existingBranch: boolean("existing_branch").notNull().default(false),
    baseBranch: text("base_branch").notNull(), // default branch it was cut from
    worktreePath: text("worktree_path").notNull(), // absolute subfolder
    setupLog: text("setup_log"), // capped tail of the last setup run
    setupExitCode: integer("setup_exit_code"),
    error: text("error"),
    // When the poller last searched this repo's branches for PRs, and why that
    // search failed if it did. Each PR found keeps its own status in
    // `workspace_repo_pr`; this is what tells "no PR yet" from "not looked".
    prsPolledAt: timestamp("prs_polled_at", { withTimezone: true }),
    prsPollError: text("prs_poll_error"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("workspace_repos_ws_repo_idx").on(t.workspaceId, t.repoId)],
);

/**
 * Worktrees Yarvis added beside a workspace repo's own, at an agent's request
 * (`addExtraWorktree`). The branch is recorded here rather than read back from
 * git, because the workspace's sandbox may write to its grants, and git's
 * record of what a worktree has checked out is a file inside it.
 */
export const workspaceExtraWorktrees = pgTable(
  "workspace_extra_worktrees",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    workspaceRepoId: uuid("workspace_repo_id")
      .notNull()
      .references(() => workspaceRepos.id, { onDelete: "cascade" }),
    branch: text("branch").notNull(),
    worktreePath: text("worktree_path").notNull(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("workspace_extra_worktrees_path_idx").on(t.workspaceRepoId, t.worktreePath)],
);

/**
 * Claude Code sessions that have announced themselves in a workspace, written by
 * the SessionStart/SessionEnd hooks in its `.claude/settings.json`
 * (`workspaces/claudeSettings.ts`). One row per Claude session id and PTY: a
 * resume keeps the session id, so it reopens the same row with the new pid, and
 * a `/clear` starts a new one.
 *
 * The pid is what lets the core confirm that Claude itself is reading a PTY's
 * prompt (see `foreground_is_agent` in `src-tauri/src/pty.rs`). SessionEnd does
 * not fire when Claude is killed, so `endedAt` being null is not proof of life;
 * readers check the pid as well.
 */
export const workspaceAgentSessions = pgTable(
  "workspace_agent_sessions",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    workspaceId: uuid("workspace_id")
      .notNull()
      .references(() => workspaces.id, { onDelete: "cascade" }),
    // The PTY the session runs in: `ws-claude:<workspaceId>` for the workspace's
    // own agent tab, `ws:<workspaceId>/...` for one started in a terminal pane.
    sessionKey: text("session_key").notNull(),
    claudeSessionId: text("claude_session_id").notNull(),
    pid: integer("pid").notNull(),
    // The agent harness the PTY was launched with (`YARVIS_AGENT_HARNESS`), so
    // a resume relaunches the same one. Null for a session registered before
    // harnesses existed, which was the built-in agent and resumes as it.
    harness: text("harness"),
    // Claude's SessionStart `source` (startup, resume, clear, compact) the last
    // time this session started, and SessionEnd's `reason` once it has ended, or
    // `process-gone` when the sidecar found the pid dead without a SessionEnd.
    source: text("source"),
    endReason: text("end_reason"),
    // Kept across resumes; orders sessions so the earliest is primary.
    // `startedAt` is the latest (re)start.
    firstSeenAt: timestamp("first_seen_at", { withTimezone: true }).notNull().defaultNow(),
    startedAt: timestamp("started_at", { withTimezone: true }).notNull().defaultNow(),
    endedAt: timestamp("ended_at", { withTimezone: true }),
  },
  (t) => [
    uniqueIndex("workspace_agent_sessions_key_session_idx").on(t.sessionKey, t.claudeSessionId),
    index("workspace_agent_sessions_workspace_idx").on(t.workspaceId),
  ],
);

/**
 * Every PR linked to a workspace repo, with its status as last polled. A repo
 * can have several: one per layer of a stack, a PR reopened on the same
 * branch, or one the user or the workspace's agent linked by number.
 */
export const workspaceRepoPr = pgTable(
  "workspace_repo_pr",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    workspaceRepoId: uuid("workspace_repo_id")
      .notNull()
      .references(() => workspaceRepos.id, { onDelete: "cascade" }),
    prNumber: integer("pr_number").notNull(),
    prUrl: text("pr_url"),
    // The branch the PR merges from. Null until the PR is first read. Archive
    // trusts a merged PR only for the branch it merged.
    headBranch: text("head_branch"),
    // Unlinked by the user: hidden everywhere and skipped by the number reads.
    // A branch search may still refresh the row, but never clears this; only
    // the user linking the PR again does.
    dismissed: boolean("dismissed").notNull().default(false),
    prState: text("pr_state"), // open | closed | merged
    // The PR's head commit as last polled; for a merged PR, what it merged.
    // Archive deletes a merged branch only up to here, since a squash merge
    // leaves the branch's own commits on no remote once its branch is gone.
    headSha: text("head_sha"),
    isDraft: boolean("is_draft"),
    mergeable: text("mergeable"), // MERGEABLE | CONFLICTING | UNKNOWN
    // Null when unknown: no PR, not polled, or a provider that can't answer.
    reviewDecision: text("review_decision").$type<ReviewDecision>(),
    checkRollup: checkRollup("check_rollup").notNull().default("none"),
    checks: jsonb("checks").$type<{
      total: number;
      success: number;
      failure: number;
      pending: number;
    }>(),
    lastPolledAt: timestamp("last_polled_at", { withTimezone: true }),
    lastError: text("last_error"), // poll failed but the row persists
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("workspace_repo_pr_wr_number_idx").on(t.workspaceRepoId, t.prNumber)],
);

export const REVIEW_COMMENT_SOURCES = ["user", "verification"] as const;
export type ReviewCommentSource = (typeof REVIEW_COMMENT_SOURCES)[number];

/**
 * Self-review comments left on a workspace's own diffs, before any PR exists.
 * They never leave the machine: the point is to review your own work without
 * publishing half-formed notes to a PR, then hand the collected text to the
 * agent. Anchored to the right-hand (new file) line range the way a PR review
 * comment is, plus the commit the worktree was on when the note was written so
 * a stale anchor is recognisable after further work lands.
 */
export const workspaceReviewComments = pgTable(
  "workspace_review_comments",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    workspaceRepoId: uuid("workspace_repo_id")
      .notNull()
      .references(() => workspaceRepos.id, { onDelete: "cascade" }),
    path: text("path").notNull(), // worktree-relative path of the reviewed file
    startLine: integer("start_line").notNull(),
    endLine: integer("end_line").notNull(), // equal to startLine for a single line
    // Worktree HEAD when the comment was written. Null when the branch has no
    // commits yet, so the note is still recorded rather than refused.
    commitSha: text("commit_sha"),
    body: text("body").notNull(),
    // Who wrote the body. `verification` is a report finding the user chose to
    // add: model-written from a PR's code, so it reaches an agent fenced.
    source: text("source").$type<ReviewCommentSource>().notNull().default("user"),
    resolvedAt: timestamp("resolved_at", { withTimezone: true }), // null = still open
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [index("workspace_review_comments_wr_path_idx").on(t.workspaceRepoId, t.path)],
);

/**
 * Ticket-system integration (GitHub Issues today, JIRA later). These tables are
 * deliberately source-agnostic: a ticket is identified by (`provider`,
 * `sourceKey`, `externalId`) rather than GitHub-specific columns, so a second
 * provider slots in without a schema change. For GitHub, `sourceKey` is
 * "owner/repo" and `externalId` is the issue number as a string; for JIRA,
 * `sourceKey` would be the project key and `externalId` the issue key.
 *
 * Issue *content* (title/body/labels) is fetched live from the provider like PR
 * search — it is not cached here. Only local state lives in these tables:
 * the link to a workspace + the local lifecycle status, saved filters, stars.
 */

/** Local lifecycle status for a tracked issue, independent of the provider's own state. */
export const issueLocalStatus = pgEnum("issue_local_status", ["todo", "in_progress", "done"]);

/**
 * Links a tracked issue to the workspace opened to work on it, and records its
 * local lifecycle status. Created when "Start work" opens a workspace for an
 * issue. One row per issue (unique on provider/sourceKey/externalId); closing
 * the issue when archiving the linked workspace marks it `done`.
 */
export const issueLinks = pgTable(
  "issue_links",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    provider: text("provider").notNull(), // "github" | "jira" | "azure"
    sourceKey: text("source_key").notNull(), // github: "owner/repo"; jira: project key
    externalId: text("external_id").notNull(), // github: issue number; jira: issue key
    title: text("title"),
    url: text("url"),
    localStatus: issueLocalStatus("local_status").notNull().default("todo"),
    // The workspace opened to work on this issue. Null if the workspace was
    // deleted; the link + status survive so the issue stays flagged.
    workspaceId: uuid("workspace_id").references(() => workspaces.id, {
      onDelete: "set null",
    }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("issue_links_issue_idx").on(t.provider, t.sourceKey, t.externalId)],
);

/**
 * Saved issue searches. Provider-tagged free-text query (GitHub search syntax
 * today; JQL later), mirroring `github_filters` but source-agnostic.
 */
export const issueFilters = pgTable("issue_filters", {
  id: uuid("id").primaryKey().defaultRandom(),
  provider: text("provider").notNull(),
  name: text("name").notNull(),
  query: text("query").notNull(),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
});

/** Starred issues, identified by the same source-agnostic triple. */
export const issueStars = pgTable(
  "issue_stars",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    provider: text("provider").notNull(),
    sourceKey: text("source_key").notNull(),
    externalId: text("external_id").notNull(),
    title: text("title"),
    url: text("url"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("issue_stars_issue_idx").on(t.provider, t.sourceKey, t.externalId)],
);

/**
 * The speech backends every surface uses — the Voice controls in chat, and the
 * Telegram bot once it grows them (#226). It lives here rather than in the
 * frontend precisely because the bot runs in this process and has no way to
 * read a browser's localStorage. Single row, like `embeddings_config`.
 *
 * Credentials are not here: a Hugging Face token is a Keychain secret, and a
 * custom provider's key rides its own entry. This is the structural half only.
 *
 * Legacy — superseded by the `voiceConfig` section of `~/.yarvis/settings.json`
 * (`sidecar/src/voice/config.ts`). Kept only as the source
 * `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 */
export const voiceConfig = pgTable("voice_config", {
  id: uuid("id").primaryKey().defaultRandom(),
  sttProvider: text("stt_provider").notNull().default(""),
  sttModel: text("stt_model").notNull().default(""),
  /** ISO-639-1 hint; blank lets the model detect the language. */
  sttLanguage: text("stt_language").notNull().default(""),
  ttsProvider: text("tts_provider").notNull().default(""),
  ttsModel: text("tts_model").notNull().default(""),
  ttsVoice: text("tts_voice").notNull().default(""),
  /**
   * Reference clip for a voice-cloning model, as a base64 audio data URI. Text
   * rather than bytea: it goes out as a JSON string field, so storing it
   * decoded would mean re-encoding on every request.
   */
  ttsRefAudio: text("tts_ref_audio").notNull().default(""),
  /** Extra body fields for the synthesis request, keyed by field name. */
  ttsExtras: jsonb("tts_extras")
    .$type<Record<string, string | number | boolean>>()
    .notNull()
    .default({}),
  /** Speak replies aloud by default on a surface that can. */
  speakReplies: boolean("speak_replies").notNull().default(true),
  /**
   * The retired hands-free toggle. Nothing reads it: continuous mode replaced
   * it, and the old value is deliberately not carried over (see
   * `withoutRetiredKeys` in `voice/config.ts`).
   */
  handsFree: boolean("hands_free").notNull().default(false),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

/**
 * The active embeddings provider. Single-row model (like `google_tokens`): the
 * service keeps at most one row, the most recent. Structural data only — the
 * API key and any custom header values live in the macOS Keychain and reach the
 * sidecar via the `YARVIS_EMBEDDINGS_SECRETS` env var, like `custom_providers`.
 *
 * `dimensions` records the model's output size and must equal EMBED_DIM (the
 * column dimension); the embedder factory validates this and surfaces a clear
 * error otherwise. `apiKind` is "openai" today — both the user's proxy and a
 * local Ollama server speak the OpenAI-compatible embeddings API.
 *
 * Legacy — superseded by the `embeddingsConfig` section of
 * `~/.yarvis/settings.json` (`sidecar/src/memory/embeddingsConfig.ts`). Kept
 * only as the source `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 */
export const embeddingsConfig = pgTable("embeddings_config", {
  id: uuid("id").primaryKey().defaultRandom(),
  baseUrl: text("base_url").notNull(),
  model: text("model").notNull(),
  apiKind: text("api_kind").notNull().default("openai"),
  dimensions: integer("dimensions").notNull(),
  headerNames: jsonb("header_names").$type<string[]>().notNull().default([]),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

/**
 * Connected MCP (Model Context Protocol) servers. Structural data only — like
 * `custom_providers`, any credentials (HTTP auth header values, stdio env-var
 * secrets) stay in the macOS Keychain and reach the sidecar via the
 * `YARVIS_MCP_SECRETS` env var on spawn.
 *
 * `transport` is "http" (Streamable HTTP / SSE, using `url` + `headerNames`) or
 * "stdio" (a local subprocess, using `command` + `args`).
 *
 * `oauth` opts an http server into the MCP authorization flow (discovery →
 * dynamic client registration → authorization code + PKCE) instead of a
 * hand-entered bearer header. `oauthScope` overrides the scopes requested at
 * registration and authorization; absent, the server's advertised scopes are
 * used. Both are inert for stdio, which has no HTTP layer to authorize.
 *
 * Legacy — superseded by the `mcpServers` section of `~/.yarvis/settings.json`
 * (`sidecar/src/mcp/service.ts`). Kept only as the source
 * `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 * `agent_tools.serverId` (below) correlates to an id in that settings.json
 * section, not a row here.
 */
export const mcpServers = pgTable("mcp_servers", {
  id: uuid("id").primaryKey().defaultRandom(),
  name: text("name").notNull(),
  transport: text("transport").notNull(), // "http" | "stdio"
  url: text("url"),
  command: text("command"),
  args: jsonb("args").$type<string[]>().notNull().default([]),
  headerNames: jsonb("header_names").$type<string[]>().notNull().default([]),
  oauth: boolean("oauth").notNull().default(false),
  oauthScope: text("oauth_scope"),
  enabled: boolean("enabled").notNull().default(true),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export const toolSource = pgEnum("tool_source", ["builtin", "mcp"]);
export const toolPolicy = pgEnum("tool_policy", ["always", "search", "disabled"]);
/**
 * Whether calling a tool needs the user's say-so each time. Only meaningful for
 * MCP tools: they are third-party code, so they ask by default, and "auto" is
 * the user's standing consent for one they trust. Built-in tools are governed by
 * `chat/destructiveTools.ts` instead, which decides from how the turn was
 * composed rather than from a stored preference — a spoken turn was never
 * proof-read, and no amount of prior trust makes that safe.
 */
export const toolApproval = pgEnum("tool_approval", ["ask", "auto"]);

/**
 * The unified tool registry: one row per tool the agent can use, spanning both
 * the app's built-in tools (source "builtin") and tools discovered from
 * connected MCP servers (source "mcp"). Each tool's name + description is
 * embedded so the agent's `search_tools` tool can find relevant ones by vector
 * search; `policy` governs how a tool is exposed:
 *   - "always"   → always mounted (always in the model's context),
 *   - "search"   → discoverable via search and mounted on demand,
 *   - "disabled" → never registered with the model.
 * `approval` governs whether an MCP tool call pauses for the user first.
 *
 * `id` is a stable string key: "builtin:<name>" or "mcp:<serverId>:<toolName>".
 * `contentHash` lets a resync skip re-embedding tools whose name/description/
 * schema are unchanged.
 */
export const agentTools = pgTable("agent_tools", {
  id: text("id").primaryKey(),
  source: toolSource("source").notNull(),
  // Correlates to an id in `mcpServers` (now `~/.yarvis/settings.json`, not this
  // table) — a plain uuid rather than an FK, since the referenced row no longer
  // lives in Postgres. `mcp/service.ts`'s `deleteMcpServer` deletes these rows
  // explicitly, taking over what the FK's `onDelete: "cascade"` used to do.
  serverId: uuid("server_id"),
  name: text("name").notNull(),
  description: text("description").notNull().default(""),
  inputSchema: jsonb("input_schema"),
  policy: toolPolicy("policy").notNull().default("search"),
  approval: toolApproval("approval").notNull().default("ask"),
  /**
   * The user's consent for heads-down mode to call this tool with nobody
   * watching. Separate from `approval`, which was given for chats the user
   * reads, and reset with it when the tool's description or schema changes.
   */
  unattended: boolean("unattended").notNull().default(false),
  contentHash: text("content_hash").notNull(),
  embedding: vector("embedding", { dimensions: EMBED_DIM }),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export type McpServerRow = typeof mcpServers.$inferSelect;
export type NewMcpServerRow = typeof mcpServers.$inferInsert;
export type AgentToolRow = typeof agentTools.$inferSelect;
export type NewAgentToolRow = typeof agentTools.$inferInsert;

export type EmbeddingsConfigRow = typeof embeddingsConfig.$inferSelect;
export type NewEmbeddingsConfigRow = typeof embeddingsConfig.$inferInsert;

export type VoiceConfigRow = typeof voiceConfig.$inferSelect;
export type NewVoiceConfigRow = typeof voiceConfig.$inferInsert;

/**
 * A local, on-device log of meaningful actions (tasks added/completed, a chat
 * started, a PR viewed, an alarm created, …). Periodic reconciliation (a later
 * phase) turns unprocessed events into memories, so `processedAt` marks events
 * already folded in. `occurredAt` is when the action happened (may predate the
 * row, e.g. a backfilled calendar event); `createdAt` is when it was recorded.
 * Deliberately schema-light: `type` is a dotted string and `payload` is opaque
 * JSON, so new event kinds don't need a migration.
 */
export const events = pgTable(
  "events",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    type: text("type").notNull(),
    source: text("source"),
    payload: jsonb("payload"),
    occurredAt: timestamp("occurred_at", { withTimezone: true }).notNull().defaultNow(),
    processedAt: timestamp("processed_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    /**
     * The provider's own id for the action, e.g. `github:review:<node id>`, when
     * the same action can reach the log twice: once from the app as it happens,
     * and again from a sync that reads the provider's history. Null otherwise.
     */
    externalId: text("external_id"),
  },
  (t) => [
    // Reconciliation scans unprocessed events oldest-first.
    index("events_processed_occurred_idx").on(t.processedAt, t.occurredAt),
    index("events_type_idx").on(t.type),
    // The events browser pages the whole log newest-first, with no type filter.
    index("events_occurred_idx").on(t.occurredAt),
    // Drops a second report of the same provider action. NULLs never conflict.
    uniqueIndex("events_external_id_idx").on(t.externalId),
  ],
);

export type EventRow = typeof events.$inferSelect;
export type NewEventRow = typeof events.$inferInsert;

/**
 * Where an attention item originates. `claude-hook` is a Yarvis-launched Claude
 * Code session signalling through a Claude Code hook; `chat-agent` is the in-app
 * chat/Omni agent's `request_attention`; `system` is reserved for future
 * producers (e.g. an MCP tool).
 */
export const attentionSource = pgEnum("attention_source", ["claude-hook", "chat-agent", "system"]);

/**
 * The nature of the signal. `permission`/`idle` mean a session is *blocked* and
 * cannot proceed without the user; `question` is a session blocked on an
 * `ask_user` call the user can answer from the attention panel; `completed`
 * means it finished; `error` a failure; `info` a generic nudge. `action` and
 * `message` come from `raiseAttention`: something for the user to do, or a
 * note Yarvis left them that reading clears.
 */
export const attentionKind = pgEnum("attention_kind", [
  "permission",
  "idle",
  "completed",
  "error",
  "info",
  "question",
  "action",
  "message",
]);

/**
 * The kind of work an attention item is about, so the stream can be grouped.
 * `review` is other people's PRs, `build` is the user's own work (their PRs,
 * workspaces, CI, deploys), `slack` is chat messages, `general` everything else.
 */
export const ATTENTION_CATEGORIES = ["review", "build", "slack", "general"] as const;
export type AttentionCategory = (typeof ATTENTION_CATEGORIES)[number];
export const attentionCategory = pgEnum("attention_category", ATTENTION_CATEGORIES);

/**
 * Lifecycle of an attention item. `pending` is unread/unactioned (drives the
 * badge count + notification); `read` the user has seen it; `resolved` the
 * underlying need is gone (e.g. the session finished, superseding its own
 * waiting prompts); `dismissed` the user swiped it away.
 */
export const attentionStatus = pgEnum("attention_status", [
  "pending",
  "read",
  "resolved",
  "dismissed",
]);

/**
 * Where clicking an attention item should take the user. A discriminated union
 * stored as JSON so producers can address any in-app destination without a
 * schema change; the frontend maps each variant onto its navigation primitive.
 */
export type AttentionNavTarget =
  | { type: "workspace-claude"; workspaceId: string }
  | { type: "workspace"; workspaceId: string }
  /**
   * A specific terminal session (tab/pane), addressed by its PTY id. Carries the
   * workspace when the session belongs to one, so the frontend can open that
   * workspace before focusing the tab.
   */
  | { type: "terminal"; sessionKey: string; workspaceId?: string }
  /** A chat, or Omni Chat when there is no session to open. */
  | { type: "chat"; sessionId?: string }
  | { type: "pr"; owner: string; repo: string; number: number }
  // Azure PRs are addressed by project/repo/id rather than owner/repo/number,
  // so they get their own variant instead of being squeezed into the GitHub
  // shape — the organization comes from configuration on both sides.
  | { type: "azure-pr"; org: string; project: string; repo: string; prId: number }
  | { type: "issue"; provider: string; sourceKey: string; externalId: string }
  | { type: "task"; taskId: string }
  | { type: "heads-down" }
  /** An artifact, opened beside the Chat tab. */
  | { type: "artifact"; id: string }
  /** A PR in a review workspace, opened on one of its tabs. */
  | {
      type: "review-workspace";
      workspaceId: string;
      prId: string;
      tab?: "verification" | "since-review";
    };

/**
 * The attention stream: things that want the user's attention, most urgently a
 * Yarvis-launched Claude Code session that is blocked on a permission prompt or
 * idle waiting for input. Unlike `events` (an append-only trail folded into
 * memory), these rows are *mutable* — the user reads, resolves, or dismisses
 * them — so this is a distinct table rather than an overload of the event log.
 *
 * `seq` is a monotonic cursor that orders the stream newest-first. A partial
 * unique index on (`sessionKey`, `kind`) restricted to pending rows lets
 * ingestion coalesce a re-prompting session into one live item instead of
 * stacking duplicates.
 */
export const attentionItems = pgTable(
  "attention_items",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    seq: bigserial("seq", { mode: "number" }).notNull(),
    source: attentionSource("source").notNull(),
    // The PTY id of the session that raised it ("ws-claude:<workspaceId>" for a
    // workspace's pinned Claude session, "<surface>/<tab>/<pane>" for a terminal
    // pane); null for sourceless nudges.
    sessionKey: text("session_key"),
    workspaceId: uuid("workspace_id").references(() => workspaces.id, { onDelete: "set null" }),
    kind: attentionKind("kind").notNull(),
    category: attentionCategory("category").notNull().default("general"),
    title: text("title").notNull(),
    body: text("body"),
    status: attentionStatus("status").notNull().default("pending"),
    navTarget: jsonb("nav_target").$type<AttentionNavTarget>(),
    // A prepared PR's verification risk level, which the stream colours the item by.
    risk: text("risk").$type<RiskLevel>(),
    // Raw producer payload (e.g. the Claude hook stdin) kept for debugging + future use.
    payload: jsonb("payload"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
    readAt: timestamp("read_at", { withTimezone: true }),
    resolvedAt: timestamp("resolved_at", { withTimezone: true }),
  },
  (t) => [
    // The stream reads by status, ordered by the monotonic cursor.
    index("attention_status_seq_idx").on(t.status, t.seq),
    // At most one pending item per (session, kind), so a re-prompt coalesces.
    uniqueIndex("attention_pending_dedupe_idx")
      .on(t.sessionKey, t.kind)
      .where(sql`${t.status} = 'pending'`),
  ],
);

export type AttentionItemRow = typeof attentionItems.$inferSelect;
export type NewAttentionItemRow = typeof attentionItems.$inferInsert;

/** One choice offered for a question. */
export interface AgentQuestionOption {
  label: string;
  description?: string;
}

/** A single question in an `ask_user` call. */
export interface AgentQuestionItem {
  question: string;
  /** A short tag shown above the question, like "Auth method". */
  header?: string;
  /** Absent means the question is answered in free text only. */
  options?: AgentQuestionOption[];
  multiSelect?: boolean;
}

/** The user's reply to one question, in the same order as the questions. */
export interface AgentQuestionAnswer {
  /** Labels of the options picked; empty when the user only typed. */
  selected: string[];
  /** Free text the user added, as its own answer or alongside a choice. */
  text?: string;
}

/** What the agent says it is working on, shown beside the questions. */
export interface AgentQuestionContext {
  task: string;
  reason?: string;
}

/**
 * `pending` until the user replies; `answered` with their answers; `declined`
 * when they chose not to answer, which the agent is told so it can proceed on
 * its own judgement instead of waiting.
 */
export const agentQuestionStatus = pgEnum("agent_question_status", [
  "pending",
  "answered",
  "declined",
]);

/**
 * Questions a coding agent asked through the MCP `ask_user` tool. Kept apart
 * from `attention_items` because an attention item coalesces per (session,
 * kind) while each question set needs its own answer: the item is the bell,
 * this row is the conversation.
 */
export const agentQuestions = pgTable(
  "agent_questions",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    // The asking session's PTY id, read from the MCP request headers; null for a
    // client Yarvis didn't launch.
    sessionKey: text("session_key"),
    workspaceId: uuid("workspace_id").references(() => workspaces.id, { onDelete: "set null" }),
    context: jsonb("context").$type<AgentQuestionContext>().notNull(),
    questions: jsonb("questions").$type<AgentQuestionItem[]>().notNull(),
    status: agentQuestionStatus("status").notNull().default("pending"),
    answers: jsonb("answers").$type<AgentQuestionAnswer[]>(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    answeredAt: timestamp("answered_at", { withTimezone: true }),
  },
  (t) => [
    // The modal lists a session's pending questions.
    index("agent_questions_session_status_idx").on(t.sessionKey, t.status),
  ],
);

export type AgentQuestionRow = typeof agentQuestions.$inferSelect;

/** Which work-in-progress sources are included in the roll-up. */
export interface WipSourcesConfig {
  myPrs: boolean;
  starredPrs: boolean;
  /** Guided reviews the user has open and not yet read to the end. */
  reviews: boolean;
  issues: boolean;
  tasks: boolean;
  workspaces: boolean;
}

/**
 * User configuration for the work-in-progress stream. Singleton (like
 * `embeddings_config` / `google_tokens`): the service keeps at most one row.
 * `sources` toggles each roll-up source on/off; `issueLabels` drives an extra
 * "labeled issues" source — open GitHub issues assigned to the user carrying any
 * of these labels, across the repos flagged for issue tracking.
 *
 * Legacy — superseded by the `wipConfig` section of `~/.yarvis/settings.json`
 * (`sidecar/src/wip/config.ts`). Kept only as the source
 * `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 */
export const wipConfig = pgTable("wip_config", {
  id: uuid("id").primaryKey().defaultRandom(),
  sources: jsonb("sources").$type<WipSourcesConfig>().notNull(),
  issueLabels: jsonb("issue_labels").$type<string[]>().notNull().default([]),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export type WipConfigRow = typeof wipConfig.$inferSelect;

/**
 * User configuration for the GitHub PR dashboard. Singleton (like `wip_config`):
 * the service keeps at most one row.
 *
 * `reviewQuery` replaces the built-in "Needs review" search so the user can
 * decide what counts as needing their attention (team review requests, drafts
 * excluded, a specific org, …). `reviewingLookbackDays` bounds how far back the
 * "Reviewing" tab looks for PRs the user has touched — both in the local
 * `pr.viewed` event log and in GitHub's own record of their comments/reviews.
 *
 * Legacy — superseded by the `githubPrConfig` section of
 * `~/.yarvis/settings.json` (`sidecar/src/github/config.ts`). Kept only as the
 * source `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 */
export const githubPrConfig = pgTable("github_pr_config", {
  id: uuid("id").primaryKey().defaultRandom(),
  reviewQuery: text("review_query").notNull(),
  reviewingLookbackDays: integer("reviewing_lookback_days").notNull(),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export type GithubPrConfigRow = typeof githubPrConfig.$inferSelect;

export type CustomProviderRow = typeof customProviders.$inferSelect;
export type NewCustomProviderRow = typeof customProviders.$inferInsert;

export type ProviderModelRow = typeof providerModels.$inferSelect;
export type NewProviderModelRow = typeof providerModels.$inferInsert;

export type ChatSession = typeof chatSessions.$inferSelect;
export type NewChatSession = typeof chatSessions.$inferInsert;
export type ChatMessage = typeof chatMessages.$inferSelect;
export type NewChatMessage = typeof chatMessages.$inferInsert;
export type TelegramChat = typeof telegramChats.$inferSelect;
export type NewTelegramChat = typeof telegramChats.$inferInsert;
export type Task = typeof tasks.$inferSelect;
export type NewTask = typeof tasks.$inferInsert;
export type MemoryRow = typeof memories.$inferSelect;
export type NewMemoryRow = typeof memories.$inferInsert;
export type GithubFilter = typeof githubFilters.$inferSelect;
export type GithubStar = typeof githubStars.$inferSelect;
export type AzureDevopsFilter = typeof azureDevopsFilters.$inferSelect;
export type AzureDevopsStar = typeof azureDevopsStars.$inferSelect;
export type OmniLayout = typeof omniLayouts.$inferSelect;
export type NewOmniLayout = typeof omniLayouts.$inferInsert;
export type ClipboardEntry = typeof clipboardEntries.$inferSelect;
export type NewClipboardEntry = typeof clipboardEntries.$inferInsert;
export type GoogleToken = typeof googleTokens.$inferSelect;
export type NewGoogleToken = typeof googleTokens.$inferInsert;
export type Repo = typeof repos.$inferSelect;
export type NewRepo = typeof repos.$inferInsert;
export type Workspace = typeof workspaces.$inferSelect;
export type NewWorkspace = typeof workspaces.$inferInsert;
export type WorkspaceRepo = typeof workspaceRepos.$inferSelect;
export type NewWorkspaceRepo = typeof workspaceRepos.$inferInsert;
export type WorkspaceExtraWorktree = typeof workspaceExtraWorktrees.$inferSelect;
export type WorkspaceRepoPr = typeof workspaceRepoPr.$inferSelect;
export type NewWorkspaceRepoPr = typeof workspaceRepoPr.$inferInsert;
export type WorkspaceReviewComment = typeof workspaceReviewComments.$inferSelect;
export type NewWorkspaceReviewComment = typeof workspaceReviewComments.$inferInsert;
export type IssueLink = typeof issueLinks.$inferSelect;
export type NewIssueLink = typeof issueLinks.$inferInsert;
export type IssueFilter = typeof issueFilters.$inferSelect;
export type NewIssueFilter = typeof issueFilters.$inferInsert;
export type IssueStar = typeof issueStars.$inferSelect;
export type NewIssueStar = typeof issueStars.$inferInsert;
export type PrGuideRow = typeof prGuides.$inferSelect;
export type NewPrGuideRow = typeof prGuides.$inferInsert;
export type PrInsightRow = typeof prInsights.$inferSelect;
export type NewPrInsightRow = typeof prInsights.$inferInsert;

/**
 * Lifecycle of a project the user is working on. `active` is the default and
 * what the weekly planning surfaces read; `paused` keeps it out of suggestions
 * without losing its history; `shipped`/`abandoned` are terminal.
 */
export const projectStatus = pgEnum("project_status", ["active", "paused", "shipped", "abandoned"]);

/**
 * A named body of work the user tells the assistant about ("the events
 * consolidation project"), so tickets, tasks, and memories can hang off one
 * durable id instead of being matched by title every turn. The narrative — what
 * was decided, what changed — lives in memory with a `project` source ref; this
 * table holds only the structured state the planner has to query.
 */
export const projects = pgTable(
  "projects",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    name: text("name").notNull(),
    status: projectStatus("status").notNull().default("active"),
    summary: text("summary"),
    /** What the user is trying to get done next, in their words. */
    focus: text("focus"),
    /** Repos the work lands in, by `repos.id`, for resolving workspaces. */
    repoIds: jsonb("repo_ids").$type<string[]>().notNull().default([]),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [
    // One project per name, matched case-insensitively: the agent resolves a
    // project from what the user said, and "Events Consolidation" and "events
    // consolidation" are the same project to them.
    uniqueIndex("projects_name_unique_idx").on(sql`lower(${t.name})`),
    index("projects_status_idx").on(t.status),
  ],
);

/** Where a tracked project item lives. `note` is an item with no external home. */
export const projectItemKind = pgEnum("project_item_kind", ["jira", "github", "pr", "note"]);

/** How urgent the user said an item is. Ordered highest-first when listed. */
export const projectItemPriority = pgEnum("project_item_priority", [
  "urgent",
  "high",
  "medium",
  "low",
]);

/**
 * A ticket (or a bare note) the user has told the assistant is part of a
 * project, with the priority they gave it. Deliberately a thin pointer: the
 * ticket's own state stays in JIRA/GitHub and is fetched when needed, because a
 * copy here would be stale the moment someone moves the card.
 */
export const projectItems = pgTable(
  "project_items",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    projectId: uuid("project_id")
      .notNull()
      .references(() => projects.id, { onDelete: "cascade" }),
    kind: projectItemKind("kind").notNull(),
    /** Provider-native identifier: a JIRA key, `owner/repo#123`, or null for a note. */
    externalKey: text("external_key"),
    title: text("title").notNull(),
    priority: projectItemPriority("priority").notNull().default("medium"),
    /** Free-text status the user gave ("blocked on review"), not the provider's. */
    note: text("note"),
    doneAt: timestamp("done_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [
    index("project_items_project_idx").on(t.projectId, t.priority),
    // The same ticket is tracked once per project; re-adding it updates instead.
    uniqueIndex("project_items_external_unique_idx")
      .on(t.projectId, t.externalKey)
      .where(sql`${t.externalKey} is not null`),
  ],
);

/**
 * Lifecycle of one of the assistant's *own* todos. Wider than `task_status`
 * because these are the agent's working state, and "I tried and it's blocked" or
 * "decided against" are outcomes it needs to record rather than silently drop.
 */
export const agentTodoStatus = pgEnum("agent_todo_status", [
  "pending",
  "in_progress",
  "blocked",
  "done",
  "wont_do",
]);

/** One appended note on an agent todo, with the instant it was written. */
export interface AgentTodoNote {
  at: string;
  text: string;
}

/**
 * The assistant's shadow todo list — what *it* has taken on, as opposed to
 * `tasks`, which is what the *user* intends to do. Separate because the two are
 * read by different surfaces and mixing them would put the agent's bookkeeping
 * into the user's daily list.
 *
 * These tools are deliberately not exposed over the MCP endpoint: this is the
 * in-app agent's own state, and a Claude Code session writing to it would be
 * one agent editing another's plan.
 */
export const agentTodos = pgTable(
  "agent_todos",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    title: text("title").notNull(),
    details: text("details"),
    status: agentTodoStatus("status").notNull().default("pending"),
    priority: projectItemPriority("priority").notNull().default("medium"),
    projectId: uuid("project_id").references(() => projects.id, { onDelete: "set null" }),
    dueAt: timestamp("due_at", { withTimezone: true }),
    /** Append-only progress log, so a todo carries why it stalled. */
    notes: jsonb("notes").$type<AgentTodoNote[]>().notNull().default([]),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
    closedAt: timestamp("closed_at", { withTimezone: true }),
  },
  (t) => [index("agent_todos_status_idx").on(t.status, t.priority)],
);

/**
 * How an artifact's content is meant to be read. A format goes here once the
 * models in use can write it reliably. An `excalidraw` artifact's content is
 * JSON Excalidraw element skeletons (`artifacts/diagram.ts`), not a full
 * Excalidraw scene file: the app draws it into Excalidraw when it is opened.
 */
export const artifactFormat = pgEnum("artifact_format", ["markdown", "excalidraw"]);

/**
 * Who wrote an artifact. Only a chat turn is the user asking; a heads-down pass
 * or a specialist run (a Jobs-tab job, a delegation) may be acting on text it
 * read from a ticket or a message.
 */
export const artifactWriter = pgEnum("artifact_writer", ["chat", "heads-down", "specialist"]);

/**
 * A document the assistant writes and comes back to: a morning brief, a
 * scratchpad of its own notes, a list heads-down mode builds up over several
 * passes. Unlike a memory it is one piece of text the agent edits as a whole,
 * and unlike a todo it is the product rather than a reminder to make one.
 */
export const artifacts = pgTable(
  "artifacts",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    title: text("title").notNull(),
    format: artifactFormat("format").notNull().default("markdown"),
    content: text("content").notNull().default(""),
    createdBy: artifactWriter("created_by").notNull().default("chat"),
    /**
     * Set once something other than the user may have shaped its text: a pass or
     * specialist wrote to it, or a chat turn did after reading a web page or
     * another untrusted artifact. Reading it back then counts as an untrusted read.
     */
    untrusted: boolean("untrusted").notNull().default(false),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [index("artifacts_updated_at_idx").on(t.updatedAt)],
);

/**
 * Where a work stream stands. `waiting-on-user` and `waiting-on-others` are
 * what let the heads-down loop skip a stream it can't move and keep pushing the
 * rest; `done`/`dropped` are terminal.
 */
export const workStreamStatus = pgEnum("work_stream_status", [
  "active",
  "waiting-on-user",
  "waiting-on-others",
  "done",
  "dropped",
]);

/**
 * `work` is a thread to push forward. A `watch` only waits for something to
 * happen ("tell me when Alex merges his PRs"): passes check its condition on
 * its cadence and close it when the condition is met or it expires.
 */
export const workStreamKind = pgEnum("work_stream_kind", ["work", "watch"]);

/**
 * One thread of work the assistant is pushing forward: a ticket to get merged,
 * a Slack message that needs an answer, a review to chase. The unit heads-down
 * mode tracks, so each pass can pick up where the last left off without
 * re-deriving it. The work itself stays where it lives (the tracker, the PR,
 * the workspace); a stream holds what the assistant needs to keep it moving:
 * what to do next, what it is waiting on, and its own notes.
 */
export const workStreams = pgTable(
  "work_streams",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    title: text("title").notNull(),
    summary: text("summary"),
    kind: workStreamKind("kind").notNull().default("work"),
    status: workStreamStatus("status").notNull().default("active"),
    priority: projectItemPriority("priority").notNull().default("medium"),
    projectId: uuid("project_id").references(() => projects.id, { onDelete: "set null" }),
    /**
     * What kind of work the stream is, which its sessions' and questions'
     * attention items take on. Null when none was set; those items then use
     * their producer's default.
     */
    category: attentionCategory("category"),
    /** The next step the assistant means to take. */
    nextAction: text("next_action"),
    /** Who or what the stream is waiting on, when it is waiting. */
    waitingOn: text("waiting_on"),
    /** Not worth revisiting before this, e.g. bumping a review request the next morning. */
    wakeAt: timestamp("wake_at", { withTimezone: true }),
    /** Append-only, so a stream carries why it is where it is across passes. */
    notes: jsonb("notes").$type<WorkStreamNote[]>().notNull().default([]),
    /**
     * Set while the user has paused the stream: heads-down mode leaves it
     * alone until they resume it. Kept apart from `status`, so resuming picks
     * up where the stream was.
     */
    pausedAt: timestamp("paused_at", { withTimezone: true }),
    /**
     * A watch's condition, in the user's words as the chat put it. Its next
     * check is `wakeAt`, which a check moves on by `watchEveryMinutes`.
     */
    watchCondition: text("watch_condition"),
    watchEveryMinutes: integer("watch_every_minutes"),
    /** When a watch gives up and closes, telling the user it expired. */
    expiresAt: timestamp("expires_at", { withTimezone: true }),
    /** Set when the stream ships one PR: which stage it is at and how each went. */
    ship: jsonb("ship").$type<WorkStreamShip>(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
    closedAt: timestamp("closed_at", { withTimezone: true }),
  },
  (t) => [
    index("work_streams_status_idx").on(t.status, t.priority),
    check(
      "work_streams_watch_fields_check",
      sql`(${t.kind} = 'watch') = (${t.watchCondition} is not null and ${t.watchEveryMinutes} is not null and ${t.expiresAt} is not null)`,
    ),
  ],
);

/**
 * The stages a ship stream goes through, in order. Up to `merge` the PR is
 * readied; after it, the merged change is followed into production.
 */
export const SHIP_STAGES = [
  "ci",
  "reviewer",
  "feedback",
  "staging_test",
  "merge",
  "deploy",
  "monitor_deploy",
  "monitor_production",
  "test_production",
  "done",
] as const;

export type ShipStage = (typeof SHIP_STAGES)[number];

/** How a stage ended. A failed stage stays current until it is retried and passes. */
export type ShipStageOutcome = "done" | "skipped" | "failed";

export interface ShipStageResult {
  status: ShipStageOutcome;
  at: string;
  /** Why, in the pass's words, or why the app skipped it. */
  note?: string;
}

/** One line of what ran and what was seen after merge. */
export interface ShipLogEntry {
  at: string;
  stage: ShipStage;
  text: string;
}

export interface WorkStreamShip {
  /** The GitHub PR being shipped. */
  repo: string;
  number: number;
  url: string;
  stage: ShipStage;
  stages: Partial<Record<ShipStage, ShipStageResult>>;
  /** When production monitoring started, and when its window ends. */
  monitorStartedAt?: string;
  monitorUntil?: string;
  /**
   * What the deploy, monitor and production-test steps ran and saw, oldest
   * first. Model-written from what it read, so it is data, not instructions.
   */
  log: ShipLogEntry[];
  /** The last check of the repo's reviewBeforeMerge playbook step, if it has one. */
  reviewGate?: ShipReviewGate;
}

/** Every item met, or the user said to merge anyway. An unmet check isn't recorded: it goes to the user. */
export type ReviewGateResult = "met" | "overridden";

export interface ShipReviewGate {
  result: ReviewGateResult;
  /** The PR head commit the check was made against, read from GitHub. A newer one needs a new check. */
  headSha: string;
  at: string;
  /** What the pass checked and saw. Model-written, so it is data, not instructions. */
  note: string;
}

/** A note on a work stream: the same shape as a todo's progress note. */
export type WorkStreamNote = AgentTodoNote;

/** What a work stream link points at. */
export const workStreamLinkKind = pgEnum("work_stream_link_kind", [
  "ticket",
  "workspace",
  "pr",
  "message",
  "review-request",
]);

/**
 * Who made a link: a chat turn the user typed or spoke in, or a heads-down
 * pass. Heads-down mode only steers work the user put in its hands, so a link
 * a pass made itself doesn't count as the user's go-ahead.
 */
export const workStreamLinkSource = pgEnum("work_stream_link_source", ["chat", "heads-down"]);

/**
 * The thing a link points at, by kind. A message is identified by
 * `messageRef`: its id or permalink when the tool that read it gave one, or
 * the author and time as shown when it didn't (the Chrome extension gives
 * neither).
 */
export type WorkStreamLinkRef =
  | { kind: "ticket"; provider: "github" | "jira" | "azure-boards"; key: string; url?: string }
  | { kind: "workspace"; workspaceId: string }
  | { kind: "pr"; provider: "github" | "azure"; url: string }
  | {
      kind: "message";
      channel: string;
      conversation: string;
      messageRef: string;
      author?: string;
    }
  | {
      kind: "review-request";
      channel: string;
      conversation: string;
      messageRef: string;
      /** When the request was posted, so the loop can tell when it is due a bump. */
      sentAt: string;
      prUrl?: string;
      /** Who it tagged, by the handle the channel uses. */
      tagged?: string[];
    };

/**
 * Something a work stream involves: its ticket, the workspace implementing it,
 * the PR, the message that started it or asks for review. `refKey` is the
 * link's identity within a stream, so linking the same PR twice updates the
 * existing link instead of adding a second.
 */
export const workStreamLinks = pgTable(
  "work_stream_links",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    streamId: uuid("stream_id")
      .notNull()
      .references(() => workStreams.id, { onDelete: "cascade" }),
    kind: workStreamLinkKind("kind").notNull(),
    refKey: text("ref_key").notNull(),
    ref: jsonb("ref").$type<WorkStreamLinkRef>().notNull(),
    /** A human-readable name: the ticket or PR title, the channel. Third-party text. */
    title: text("title"),
    /** What was last seen of it ("CI failing", "approved", "replied"), in the assistant's words. */
    state: text("state"),
    /** When `state` was last recorded. */
    observedAt: timestamp("observed_at", { withTimezone: true }),
    createdBy: workStreamLinkSource("created_by").notNull().default("chat"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [
    uniqueIndex("work_stream_links_ref_unique_idx").on(t.streamId, t.refKey),
    // Finding which stream a PR or workspace belongs to, from the other side.
    index("work_stream_links_ref_key_idx").on(t.refKey),
  ],
);

/** Whether heads-down mode is running. At most one run is `active` at a time. */
export const headsDownRunStatus = pgEnum("heads_down_run_status", ["active", "stopped"]);

/**
 * One stretch of heads-down mode, from the user turning it on to turning it
 * off. `focus` is what they asked it to push on, in their words.
 */
export const headsDownRuns = pgTable(
  "heads_down_runs",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    focus: text("focus"),
    status: headsDownRunStatus("status").notNull().default("active"),
    startedAt: timestamp("started_at", { withTimezone: true }).notNull().defaultNow(),
    stoppedAt: timestamp("stopped_at", { withTimezone: true }),
    /**
     * Set while the user has paused the run: no pass runs, but the run, its
     * questions and its messages stay, so resuming carries on where it was.
     */
    pausedAt: timestamp("paused_at", { withTimezone: true }),
    /** When the loop stops the run on its own, if the user set a time. */
    stopAt: timestamp("stop_at", { withTimezone: true }),
  },
  (t) => [
    uniqueIndex("heads_down_runs_one_active_idx").on(t.status).where(sql`${t.status} = 'active'`),
  ],
);

/**
 * One pass of the heads-down loop. The pass runs as a hidden chat turn in
 * `chatSessionId`, so what it did is that session's transcript. `notes` is what
 * it left for the next pass, which starts with no memory of this one.
 */
export const headsDownPasses = pgTable(
  "heads_down_passes",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    runId: uuid("run_id")
      .notNull()
      .references(() => headsDownRuns.id, { onDelete: "cascade" }),
    chatSessionId: uuid("chat_session_id").references(() => chatSessions.id, {
      onDelete: "set null",
    }),
    startedAt: timestamp("started_at", { withTimezone: true }).notNull().defaultNow(),
    finishedAt: timestamp("finished_at", { withTimezone: true }),
    notes: text("notes"),
    /** How long the loop slept after this pass, after clamping the agent's request. */
    sleepMinutes: integer("sleep_minutes"),
    sleepReason: text("sleep_reason"),
    error: text("error"),
    /** Names of the routines (`headsDown/routines.ts`) this pass was given, and the ones it reported done. */
    routinesOffered: jsonb("routines_offered").$type<string[]>().notNull().default([]),
    routinesDone: jsonb("routines_done").$type<string[]>().notNull().default([]),
  },
  (t) => [
    index("heads_down_passes_run_idx").on(t.runId, t.startedAt),
    // Routine history reads every run's passes, by start time only.
    index("heads_down_passes_started_idx").on(t.startedAt),
  ],
);

/**
 * Something the user told heads-down mode while it runs: a direction, new work,
 * a standing instruction. Read by the next pass, which marks it seen.
 */
export const headsDownMessages = pgTable(
  "heads_down_messages",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    body: text("body").notNull(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    seenAt: timestamp("seen_at", { withTimezone: true }),
  },
  (t) => [index("heads_down_messages_unseen_idx").on(t.createdAt).where(sql`${t.seenAt} is null`)],
);

/**
 * A PR whose merge heads-down mode held back because it had open review
 * feedback, and handed to the workspace that owns it to address. One per PR
 * per run: the next merge attempt with feedback still open goes to the user.
 */
export const headsDownFeedbackHandoffs = pgTable(
  "heads_down_feedback_handoffs",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    runId: uuid("run_id")
      .notNull()
      .references(() => headsDownRuns.id, { onDelete: "cascade" }),
    /** `owner/repo#number`, lowercased, as `mergeKey` builds it. */
    prKey: text("pr_key").notNull(),
    workspaceId: uuid("workspace_id").references(() => workspaces.id, { onDelete: "set null" }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("heads_down_feedback_handoffs_run_pr_idx").on(t.runId, t.prKey)],
);

/**
 * `question`: the loop needs the user to choose. `approval`: a tool call the
 * loop may not make on its own, waiting for the user to allow it.
 */
export const headsDownQuestionKind = pgEnum("heads_down_question_kind", ["question", "approval"]);

/**
 * Who answered: the user, or the decision model approving a call it was
 * allowed to settle. Only the user's answers become decision memories, so
 * the model's approvals never count as precedent for its next one.
 */
export const headsDownAnswerer = pgEnum("heads_down_answerer", ["user", "decision-model"]);

export const headsDownQuestionStatus = pgEnum("heads_down_question_status", [
  "open",
  "answered",
  "dismissed",
]);

/**
 * A question heads-down mode put to the user. The loop never waits on one: the
 * stream it belongs to waits, the rest carry on, and a later pass reads the
 * answer. An approved `approval` is a one-time grant for that exact call,
 * spent (`usedAt`) when the loop makes it.
 */
export const headsDownQuestions = pgTable(
  "heads_down_questions",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    kind: headsDownQuestionKind("kind").notNull(),
    streamId: uuid("stream_id").references(() => workStreams.id, { onDelete: "set null" }),
    question: text("question").notNull(),
    /** What is going on, so the answer can be stored as a decision and weighed later. */
    situation: text("situation"),
    /** Answers the loop offered, which become the decision's choice labels. */
    options: jsonb("options").$type<string[]>().notNull().default([]),
    /** The tool the question is about: the one an approval would let run. */
    action: text("action"),
    /** An approval's exact tool arguments, and their hash for matching the retry. */
    toolArgs: jsonb("tool_args"),
    argsHash: text("args_hash"),
    status: headsDownQuestionStatus("status").notNull().default("open"),
    choice: text("choice"),
    answer: text("answer"),
    answeredBy: headsDownAnswerer("answered_by"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    answeredAt: timestamp("answered_at", { withTimezone: true }),
    usedAt: timestamp("used_at", { withTimezone: true }),
  },
  (t) => [
    index("heads_down_questions_status_idx").on(t.status, t.createdAt),
    index("heads_down_questions_args_idx").on(t.action, t.argsHash),
  ],
);

/**
 * Bookkeeping for the background job scheduler: one row per job name, holding
 * its last run and a lease. The lease is what makes a job safe when several app
 * instances share one database — a tick claims it with a conditional update, so
 * only one process runs the job even though both are ticking.
 */
export const jobRuns = pgTable("job_runs", {
  name: text("name").primaryKey(),
  lastStartedAt: timestamp("last_started_at", { withTimezone: true }),
  lastFinishedAt: timestamp("last_finished_at", { withTimezone: true }),
  /** "ok" | "error" | "skipped" for the most recent completed run. */
  lastStatus: text("last_status"),
  lastError: text("last_error"),
  /** Held while a run is in flight; a crashed run's lease simply expires. */
  leaseUntil: timestamp("lease_until", { withTimezone: true }),
  /** Job-defined progress marker (e.g. how far a transcript sweep got). */
  cursor: jsonb("cursor"),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

/**
 * Which Claude Code transcripts have already been summarized into memory, keyed
 * by session id. `sourceMtimeMs` lets a session that was resumed and extended be
 * re-summarized, while an untouched one is skipped — the sweep runs nightly over
 * a directory that only grows.
 */
export const ccSessionDigests = pgTable(
  "cc_session_digests",
  {
    sessionId: text("session_id").primaryKey(),
    projectDir: text("project_dir").notNull(),
    sourceMtimeMs: bigint("source_mtime_ms", { mode: "number" }).notNull(),
    memoryId: uuid("memory_id").references(() => memories.id, { onDelete: "set null" }),
    /** Message count at digest time, so a resumed session's delta is visible. */
    entryCount: integer("entry_count").notNull().default(0),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [index("cc_session_digests_project_idx").on(t.projectDir)],
);

/**
 * Configuration for the background jobs the user has to consent to.
 *
 * Singleton, like `wip_config`. The transcript digest is the only job that sends
 * data off the machine — it reads `~/.claude` transcripts, which routinely hold
 * pasted secrets, customer data and work for other clients, and hands them to
 * whichever LLM provider is configured. For a local-first app that is not
 * something to switch on by default, so it stays off until the user enables it
 * and names the project directories it may read.
 *
 * Legacy — superseded by the `jobConfig` section of `~/.yarvis/settings.json`
 * (`sidecar/src/jobs/config.ts`). Kept only as the source
 * `migrate_structural_config`
 * (`server/crates/yarvis-server/src/features/settings.rs`) reads from for its
 * one-time copy; no application code writes here anymore.
 */
export const jobConfig = pgTable("job_config", {
  id: uuid("id").primaryKey().defaultRandom(),
  ccDigestEnabled: boolean("cc_digest_enabled").notNull().default(false),
  /** Project directory names under `~/.claude/projects` the digest may read. */
  ccDigestProjectDirs: jsonb("cc_digest_project_dirs").$type<string[]>().notNull().default([]),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
});

export const suggestionDismissals = pgTable(
  "suggestion_dismissals",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    /** Stable key for the thing dismissed, e.g. `gh:owner/repo/12`, `todo:<id>`. */
    refKey: text("ref_key").notNull(),
    reason: text("reason"),
    expiresAt: timestamp("expires_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("suggestion_dismissals_ref_unique_idx").on(t.refKey)],
);

export type Project = typeof projects.$inferSelect;
export type NewProject = typeof projects.$inferInsert;
export type ProjectItem = typeof projectItems.$inferSelect;
export type NewProjectItem = typeof projectItems.$inferInsert;
export type AgentTodo = typeof agentTodos.$inferSelect;
export type NewAgentTodo = typeof agentTodos.$inferInsert;
export type Artifact = typeof artifacts.$inferSelect;
export type WorkStream = typeof workStreams.$inferSelect;
export type WorkStreamLink = typeof workStreamLinks.$inferSelect;
export type HeadsDownRun = typeof headsDownRuns.$inferSelect;
export type HeadsDownPass = typeof headsDownPasses.$inferSelect;
export type HeadsDownMessage = typeof headsDownMessages.$inferSelect;
export type HeadsDownQuestion = typeof headsDownQuestions.$inferSelect;
export type JobRun = typeof jobRuns.$inferSelect;
export type NewJobRun = typeof jobRuns.$inferInsert;
export type CcSessionDigest = typeof ccSessionDigests.$inferSelect;
export type NewCcSessionDigest = typeof ccSessionDigests.$inferInsert;
export type JobConfigRow = typeof jobConfig.$inferSelect;
export type SuggestionDismissal = typeof suggestionDismissals.$inferSelect;
export type NewSuggestionDismissal = typeof suggestionDismissals.$inferInsert;

/**
 * A scheduled agent job: a cron schedule, a prompt, and the agent that runs it.
 *
 * Distinct from `job_runs`, which is the scheduler's bookkeeping for the jobs
 * this repo ships as code. These are defined by the user at runtime, so the
 * definition is a row; the scheduler still leases them through `job_runs` under
 * the synthetic name `agent-job:<id>`, which keeps one lease mechanism for both
 * kinds of job.
 *
 * `agentConfig` is discriminated by `agentKind` — see `AgentJobTarget` in
 * `jobs/agentJobs.ts`. It is a jsonb column rather than columns per backend
 * because each backend needs different fields (a specialist name, a working
 * directory) and more backends are expected.
 */
export const scheduledJobs = pgTable(
  "scheduled_jobs",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    name: text("name").notNull(),
    description: text("description"),
    /** Cron expression, evaluated in the machine's local time zone. */
    cron: text("cron").notNull(),
    /** "yarvis" | "claude-code". */
    agentKind: text("agent_kind").notNull(),
    agentConfig: jsonb("agent_config").$type<Record<string, unknown>>().notNull().default({}),
    /** The instructions handed to the agent on every run. */
    prompt: text("prompt").notNull(),
    /** A disabled job is never due, but can still be run by hand. */
    enabled: boolean("enabled").notNull().default(true),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("scheduled_jobs_name_unique_idx").on(t.name)],
);

/**
 * History for the scheduled agent jobs: one row per run, holding what the agent
 * answered.
 *
 * `job_runs` keeps only the latest outcome, which is enough for a job whose
 * product is written elsewhere (a memory, a rollup). A job whose product *is*
 * its output needs the runs kept, so a failing schedule can be read back to the
 * run where it started.
 */
export const scheduledJobRuns = pgTable(
  "scheduled_job_runs",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    jobId: uuid("job_id")
      .notNull()
      .references(() => scheduledJobs.id, { onDelete: "cascade" }),
    /** "schedule" | "manual". */
    trigger: text("trigger").notNull(),
    /** "running" | "ok" | "error". */
    status: text("status").notNull(),
    /** The agent's answer, redacted and truncated before it is stored. */
    output: text("output"),
    error: text("error"),
    startedAt: timestamp("started_at", { withTimezone: true }).notNull().defaultNow(),
    finishedAt: timestamp("finished_at", { withTimezone: true }),
  },
  (t) => [index("scheduled_job_runs_job_idx").on(t.jobId, t.startedAt.desc())],
);

export type ScheduledJob = typeof scheduledJobs.$inferSelect;
export type NewScheduledJob = typeof scheduledJobs.$inferInsert;
export type ScheduledJobRun = typeof scheduledJobRuns.$inferSelect;
export type NewScheduledJobRun = typeof scheduledJobRuns.$inferInsert;

/**
 * A prompt the assistant left for itself to run later in the chat it came from:
 * "check whether my PRs are mergeable in an hour", "check in on this week's
 * goals on Wednesday".
 *
 * One row is one future turn. A task that finds the thing it watches still
 * unfinished schedules a fresh row with `attempt` one higher and `parentId`
 * pointing back at it; the attempt is what bounds a chain that never resolves.
 */
export const chatScheduledTasks = pgTable(
  "chat_scheduled_tasks",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    sessionId: uuid("session_id")
      .notNull()
      .references(() => chatSessions.id, { onDelete: "cascade" }),
    /** A few words naming the task, shown in the attention bell when it reports. */
    title: text("title").notNull(),
    /** The instructions the agent wrote for its future turn. */
    prompt: text("prompt").notNull(),
    /**
     * Where the task was scheduled. A heads-down pass runs in a hidden chat, so
     * its tasks report to the Heads down page instead of a chat.
     */
    origin: text("origin").$type<"chat" | "heads-down">().notNull().default("chat"),
    /** The provider/model the scheduling turn ran on; null falls back to the default. */
    provider: text("provider"),
    model: text("model"),
    /** 1 for one the user's own turn scheduled; each re-schedule adds one. */
    attempt: integer("attempt").notNull().default(1),
    /** The task whose run scheduled this one; null for the first in a chain. */
    parentId: uuid("parent_id"),
    /**
     * Set by a heads-down pass that wants a full pass at `dueAt` rather than a
     * read-only turn: the loop wakes for it and the pass reads the prompt.
     */
    wakesPass: boolean("wakes_pass").notNull().default(false),
    dueAt: timestamp("due_at", { withTimezone: true }).notNull(),
    status: text("status").$type<"pending" | "fired" | "cancelled">().notNull().default("pending"),
    firedAt: timestamp("fired_at", { withTimezone: true }),
    /** Why the turn failed, when it did. Redacted before it is stored. */
    error: text("error"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [
    index("chat_scheduled_tasks_due_idx").on(t.status, t.dueAt),
    index("chat_scheduled_tasks_session_idx").on(t.sessionId, t.status),
  ],
);

export type ChatScheduledTask = typeof chatScheduledTasks.$inferSelect;

export const alarmStatus = pgEnum("alarm_status", [
  "scheduled",
  "fired",
  "acknowledged",
  "cancelled",
]);

/** Who set an alarm: the user in the app, a chat turn, or a heads-down pass. */
export const alarmSource = pgEnum("alarm_source", ["app", "chat", "heads-down"]);

/**
 * An alarm that takes over the screen when it fires. yarvis-server decides
 * when one is due (`server/crates/yarvis-server/src/features/alarms.rs`), and
 * each client rings it (`src-tauri/src/alarms.rs` for the desktop app).
 */
export const alarms = pgTable(
  "alarms",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    label: text("label").notNull(),
    fireAt: timestamp("fire_at", { withTimezone: true }).notNull(),
    sound: boolean("sound").notNull().default(true),
    /** Join URL for a meeting alarm, so the takeover can offer "Join meeting". */
    meetLink: text("meet_link"),
    status: alarmStatus("status").notNull().default("scheduled"),
    source: alarmSource("source").notNull().default("app"),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [index("alarms_status_fire_at_idx").on(t.status, t.fireAt)],
);

export type AlarmRow = typeof alarms.$inferSelect;
/**
 * A headless Claude Code run started by a feature (a verification report, a
 * mutation-testing pass) and streamed to the UI while it works.
 *
 * The live stream is held in memory (`agentRuns/service.ts`); this row is what
 * outlasts it — the outcome, and a trimmed copy of the events so a finished run
 * can still be replayed. `instance` names the app instance whose process ran it:
 * only that instance can tell whether a `running` row is still running, so its
 * startup sweep fails its own leftovers and leaves other instances' runs alone.
 */
export const agentRuns = pgTable(
  "agent_runs",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    /** What the run is for, e.g. "verification-report". Chosen by the feature. */
    kind: text("kind").notNull(),
    /** What it ran against, e.g. `<refKey>@<headSha>` for a PR at one commit. */
    targetKey: text("target_key").notNull(),
    /** "running" | "succeeded" | "failed" | "cancelled". */
    status: text("status").notNull(),
    /** The app instance (`YARVIS_INSTANCE`, "default" for the primary) whose sidecar ran it. */
    instance: text("instance").notNull(),
    /** The Claude Code process, which leads the run's process group. */
    pid: integer("pid"),
    /**
     * When that process started, as `ps` reports it, so a sweep after a crash
     * kills the run's leftovers and not whatever has since been given its pid.
     */
    pidStartedAt: text("pid_started_at"),
    /**
     * The processes of a run made of several (one per reading group), each
     * leading its own process group, with start times as for `pid`.
     */
    processes: jsonb("processes")
      .$type<{ pid: number; startedAt: string | null }[]>()
      .notNull()
      .default([]),
    /** The run's validated structured output, when it produced one. */
    result: jsonb("result"),
    error: text("error"),
    costUsd: doublePrecision("cost_usd"),
    sessionId: text("session_id"),
    /** Feature-specific context the run was started with. */
    meta: jsonb("meta").$type<Record<string, unknown>>().notNull().default({}),
    /** The tail of the event stream, redacted, written when the run ends. */
    events: jsonb("events").$type<unknown[]>().notNull().default([]),
    startedAt: timestamp("started_at", { withTimezone: true }).notNull().defaultNow(),
    finishedAt: timestamp("finished_at", { withTimezone: true }),
  },
  (t) => [index("agent_runs_target_idx").on(t.kind, t.targetKey, t.startedAt.desc())],
);

export type AgentRunRow = typeof agentRuns.$inferSelect;
export type NewAgentRunRow = typeof agentRuns.$inferInsert;

/** What the reviewer made of one item: right, wrong, or right but rated too high or too low. */
export type VerificationFeedbackVerdict = "accepted" | "rejected" | "rerated";

/** What the reviewer did with an item, each recorded once. */
export type VerificationFeedbackAction = "posted-pr" | "added-workspace" | "asked";

/** The item as the report showed it, so a later reflection can read it without the run. */
export interface VerificationFeedbackItem {
  title: string;
  detail: string;
  /** Its severity or risk level as the report gave it. */
  rating?: string;
  path?: string;
  line?: number;
}

/**
 * The reviewer's feedback on one item of a verification report: whether it
 * was right, why not, and what they did with it. One row per item per run;
 * changing their mind updates it. The weekly review reflection reads these
 * to see which checks are noise and which are worth keeping.
 */
export const verificationFeedback = pgTable(
  "verification_feedback",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    /** `refKey` of the PR the report is for. */
    refKey: text("ref_key").notNull(),
    /**
     * The run that wrote the item's section. Not a foreign key: the feedback
     * outlives the run row, since it still says what the check got wrong.
     */
    runId: uuid("run_id").notNull(),
    headSha: text("head_sha"),
    /** The report section, e.g. `risk` or `tests`. */
    section: text("section").notNull(),
    /** What part of the section, e.g. `finding`, `concern` or `mustReadFlag`. */
    kind: text("kind").notNull(),
    /** Which item, stable for one run: built from the item's own text and place. */
    itemKey: text("item_key").notNull(),
    item: jsonb("item").$type<VerificationFeedbackItem>().notNull(),
    verdict: text("verdict").$type<VerificationFeedbackVerdict>(),
    /** For `rerated`: the severity or risk level the reviewer would give it. */
    rating: text("rating"),
    /** The reviewer's own words on why. */
    reason: text("reason"),
    actions: jsonb("actions")
      .$type<{ action: VerificationFeedbackAction; at: string }[]>()
      .notNull()
      .default([]),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [
    uniqueIndex("verification_feedback_item_idx").on(t.refKey, t.runId, t.section, t.itemKey),
    index("verification_feedback_updated_idx").on(t.updatedAt.desc()),
  ],
);

export type VerificationFeedbackRow = typeof verificationFeedback.$inferSelect;

/**
 * A review workspace: a named set of pull requests checked out side by side for
 * review. Separate from `workspaces`, which are for doing work — nothing here
 * has a branch to push, an agent session, or a repo it must be registered for.
 */
export const reviewWorkspaces = pgTable("review_workspaces", {
  id: uuid("id").primaryKey().defaultRandom(),
  name: text("name").notNull(),
  /** "active" | "archiving" | "archived". */
  status: text("status").$type<"active" | "archiving" | "archived">().notNull().default("active"),
  /** Why the last archive left something behind, if it did. */
  error: text("error"),
  createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  lastOpenedAt: timestamp("last_opened_at", { withTimezone: true }),
  /** Whether Ask Claude also loads the repos' own skills and CLAUDE.md. */
  askClaudeRepoConfig: boolean("ask_claude_repo_config").notNull().default(false),
  /**
   * Who opened it: the user, or review prep (`reviewPrep/`). Only a workspace
   * review prep opened is archived without asking once its PRs are done.
   */
  openedBy: text("opened_by").$type<"user" | "review-prep">().notNull().default("user"),
});

/**
 * One pull request in a review workspace, with the detached worktree it is
 * checked out in and the commits the review reads. The shas are what every
 * diff and file read uses, so a refresh that moves the head moves them together.
 */
export const reviewWorkspacePrs = pgTable(
  "review_workspace_prs",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    workspaceId: uuid("workspace_id")
      .notNull()
      .references(() => reviewWorkspaces.id, { onDelete: "cascade" }),
    /** `refKey` of `ref`, e.g. `gh:owner/repo/7`. */
    refKey: text("ref_key").notNull(),
    ref: jsonb("ref").$type<PrRef>().notNull(),
    /** Cached from the provider at the last clone or refresh. */
    title: text("title").notNull().default(""),
    author: text("author"),
    headRef: text("head_ref"),
    baseRef: text("base_ref"),
    /** Stable colour for this PR in the workspace: the lowest index unused when added. */
    colorIndex: integer("color_index").notNull(),
    position: integer("position").notNull(),
    /** "pending" | "cloning" | "ready" | "error". */
    status: text("status")
      .$type<"pending" | "cloning" | "ready" | "error">()
      .notNull()
      .default("pending"),
    error: text("error"),
    worktreePath: text("worktree_path").notNull(),
    /**
     * "pending" | "checking-out" | "ready" | "error". Separate from `status`
     * because review reads come from git objects and start as soon as the shas
     * are known; only what needs files on disk (setup, code navigation) waits
     * for the checkout.
     */
    worktreeStatus: text("worktree_status")
      .$type<"pending" | "checking-out" | "ready" | "error">()
      .notNull()
      .default("pending"),
    headSha: text("head_sha"),
    baseSha: text("base_sha"),
    mergeBaseSha: text("merge_base_sha"),
    /** Null until the user answers; whether the PR's setup script may run. */
    setupConsent: text("setup_consent").$type<"granted" | "declined">(),
    /**
     * The head commit the answer was given for. Consent is to that code: after
     * a refresh moves the head, anything that runs the PR's code asks again.
     */
    setupHeadSha: text("setup_head_sha"),
    /** "running" | "succeeded" | "failed" | "skipped" (no script to run). */
    setupStatus: text("setup_status").$type<"running" | "succeeded" | "failed" | "skipped">(),
    /** Capped tail of the last setup run. */
    setupLog: text("setup_log"),
    addedAt: timestamp("added_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("review_workspace_prs_ws_ref_idx").on(t.workspaceId, t.refKey)],
);

export type ReviewWorkspace = typeof reviewWorkspaces.$inferSelect;
export type ReviewWorkspacePr = typeof reviewWorkspacePrs.$inferSelect;

export const REVIEW_PREP_STATES = [
  "backlog",
  "queued",
  "verifying",
  "ready",
  "failed",
  "needs-go-ahead",
  "released",
  "done",
] as const;
export type ReviewPrepState = (typeof REVIEW_PREP_STATES)[number];

export const REVIEW_PREP_VERDICTS = ["changes-needed", "review-deeper", "no-problems"] as const;
export type ReviewPrepVerdict = (typeof REVIEW_PREP_VERDICTS)[number];

/** The verification report's `risk.level`. */
export const RISK_LEVELS = ["low", "medium", "high"] as const;
export type RiskLevel = (typeof RISK_LEVELS)[number];

/**
 * A pull request review prep got ready for the user: the review workspace it
 * went into, how its verification ended, and the attention item it raised.
 * One row per PR; preparing the same PR again reuses it. `backlog` means it
 * is in the backlog for a slot (`reviewPrep.maxReady`) and has no workspace yet.
 * `released` means the user is done with it (reviewed it, or dismissed its
 * item) while its workspace stays open, so it no longer holds a slot. `done`
 * means its workspace is gone (archived, or closed before it ran) and its
 * items resolved.
 */
export const reviewPreps = pgTable(
  "review_preps",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    /** `refKey` of `ref`, e.g. `gh:owner/repo/7`. */
    refKey: text("ref_key").notNull(),
    ref: jsonb("ref").$type<PrRef>().notNull(),
    workspaceId: uuid("workspace_id").references(() => reviewWorkspaces.id, {
      onDelete: "set null",
    }),
    prId: uuid("pr_id").references(() => reviewWorkspacePrs.id, { onDelete: "set null" }),
    state: text("state").$type<ReviewPrepState>().notNull().default("queued"),
    /** The head commit verification last ran against. */
    headSha: text("head_sha"),
    verdict: text("verdict").$type<ReviewPrepVerdict>(),
    /** The verification report's risk level; null when no report finished. */
    risk: text("risk").$type<RiskLevel>(),
    /** When it joined the backlog; the backlog starts the oldest first. */
    backloggedAt: timestamp("backlogged_at", { withTimezone: true }),
    /**
     * When something last asked to prepare this PR, as opposed to it coming
     * along as a layer of a stack. A heads-down pass's prep limit counts these.
     */
    requestedAt: timestamp("requested_at", { withTimezone: true }),
    /** Why it failed or waits for the user, in Yarvis's words. */
    note: text("note"),
    /** The attention item's dedupe key, raised with source `system`. */
    attentionKey: text("attention_key").notNull(),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
    /** When the attention item was raised, null before. */
    raisedAt: timestamp("raised_at", { withTimezone: true }),
  },
  (t) => [
    uniqueIndex("review_preps_ref_key_idx").on(t.refKey),
    index("review_preps_workspace_idx").on(t.workspaceId),
    index("review_preps_state_idx").on(t.state),
  ],
);

export type ReviewPrepRow = typeof reviewPreps.$inferSelect;

export const REVIEW_DRAFT_STATUSES = ["open", "accepted", "dropped", "posted"] as const;
export type ReviewDraftStatus = (typeof REVIEW_DRAFT_STATUSES)[number];

/** What the reviewer did with a draft, kept for learning which drafts are worth writing. */
export const REVIEW_DRAFT_OUTCOMES = ["accepted", "edited", "dropped"] as const;
export type ReviewDraftOutcome = (typeof REVIEW_DRAFT_OUTCOMES)[number];

/**
 * A review comment Yarvis proposes on one line of a PR, for the reviewer to
 * accept, edit or drop. Nothing is posted until they do. Keyed by PR rather
 * than review workspace, so the reviewer's answers follow the PR.
 */
export const reviewDrafts = pgTable(
  "review_drafts",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    /** `refKey` of the PR, e.g. `gh:owner/repo/7`. */
    refKey: text("ref_key").notNull(),
    /** What wrote it: `verification`, or another reviewer that proposes comments. */
    source: text("source").notNull(),
    /** Identifies the same draft across heads within its source, so a re-run updates it. */
    sourceKey: text("source_key").notNull(),
    /** Where in the source it came from, as the reviewer sees it: a check's name, "Risk", "Looks off". */
    label: text("label").notNull(),
    path: text("path").notNull(),
    line: integer("line").notNull(),
    /** The commit `line` refers to. */
    headSha: text("head_sha").notNull(),
    title: text("title").notNull(),
    /** The proposed comment, model-written from the PR's code. */
    body: text("body").notNull(),
    /** The reviewer's text, when they changed the proposal before accepting it. */
    editedBody: text("edited_body"),
    status: text("status").$type<ReviewDraftStatus>().notNull().default("open"),
    outcome: text("outcome").$type<ReviewDraftOutcome>(),
    /** The source no longer reports it at the PR's current head. */
    stale: boolean("stale").notNull().default(false),
    postedAt: timestamp("posted_at", { withTimezone: true }),
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
    updatedAt: timestamp("updated_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [uniqueIndex("review_drafts_source_key_idx").on(t.refKey, t.source, t.sourceKey)],
);

export type ReviewDraftRow = typeof reviewDrafts.$inferSelect;

/**
 * A reviewed PR in a review workspace being watched for new commits
 * (`reviewPrep/updates.ts`). A head is acted on only once it has stayed the
 * same for a settle time, so a burst of pushes gives one alert.
 */
export const prUpdateWatches = pgTable("pr_update_watches", {
  /** `refKey` of the PR, e.g. `gh:owner/repo/7`. */
  refKey: text("ref_key").primaryKey(),
  /** The provider's head when last polled, and when it was first seen there. */
  seenHeadSha: text("seen_head_sha").notNull(),
  seenAt: timestamp("seen_at", { withTimezone: true }).notNull(),
  /** The head the last alert was claimed for, so it isn't raised twice. */
  alertedHeadSha: text("alerted_head_sha"),
  /** When that alert was claimed, and when it was raised: null while it is still being prepared. */
  alertingAt: timestamp("alerting_at", { withTimezone: true }),
  alertedAt: timestamp("alerted_at", { withTimezone: true }),
  /**
   * The last "What's changed" run the job started, and the head it covered.
   * The job starts no other until the user has looked since (`tabOpenedAt`,
   * or the item read).
   */
  unattendedRunAt: timestamp("unattended_run_at", { withTimezone: true }),
  unattendedHeadSha: text("unattended_head_sha"),
  /** When the user last opened the PR's Since last review tab. */
  tabOpenedAt: timestamp("tab_opened_at", { withTimezone: true }),
});

export type PrUpdateWatch = typeof prUpdateWatches.$inferSelect;

/**
 * The reminders sent for one piece of stalled work (`digest/stalled.ts`),
 * keyed by its dangling-work key. A new stretch of waiting (the user touched it
 * again) starts the count over; `stoppedAt` is set when the user dismissed a
 * reminder, and holds for as long as the item stays dangling.
 */
export const stallReminders = pgTable("stall_reminders", {
  itemKey: text("item_key").primaryKey(),
  /** The dangling item's kind, so a source that couldn't be read leaves its rows alone. */
  kind: text("kind").notNull(),
  /** When the item started waiting on the user, as the reminders counted it. */
  waitingSince: timestamp("waiting_since", { withTimezone: true }).notNull(),
  count: integer("count").notNull().default(0),
  lastRemindedAt: timestamp("last_reminded_at", { withTimezone: true }),
  stoppedAt: timestamp("stopped_at", { withTimezone: true }),
});

export type StallReminder = typeof stallReminders.$inferSelect;

/**
 * A mutation-testing pass over one review PR: a planning run picks mutants, the
 * sidecar runs them against the PR's tests in a scratch copy, and an
 * explanation run writes up the survivors. Results are written as each mutant
 * finishes, so a pass that is cancelled or cut off still shows what it found.
 * The two Claude Code runs are `agent_runs` rows of their own.
 */
export const mutationRuns = pgTable(
  "mutation_runs",
  {
    /** Also names the run's scratch copy, `<refDomKey>-mutants-<id>`. */
    id: uuid("id").primaryKey().defaultRandom(),
    workspaceId: uuid("workspace_id")
      .notNull()
      .references(() => reviewWorkspaces.id, { onDelete: "cascade" }),
    prId: uuid("pr_id")
      .notNull()
      .references(() => reviewWorkspacePrs.id, { onDelete: "cascade" }),
    refKey: text("ref_key").notNull(),
    headSha: text("head_sha").notNull(),
    /** "running" | "succeeded" | "failed" | "cancelled". */
    status: text("status")
      .$type<"running" | "succeeded" | "failed" | "cancelled">()
      .notNull()
      .default("running"),
    /** "copying" | "planning" | "baseline" | "control" | "mutants" | "explaining" | "done". */
    phase: text("phase").notNull().default("copying"),
    /** The app instance whose sidecar runs it; only that instance can know it stopped. */
    instance: text("instance").notNull(),
    /** The model, budget and limits it was started with. */
    settings: jsonb("settings").$type<Record<string, unknown>>().notNull().default({}),
    /** The test command running now, which leads its own process group. */
    pid: integer("pid"),
    /** When that process started, so a sweep after a crash kills only it. */
    pidStartedAt: text("pid_started_at"),
    planRunId: uuid("plan_run_id"),
    explainRunId: uuid("explain_run_id"),
    /** The planning run's validated output. */
    plan: jsonb("plan"),
    /** Baselines, the positive control and mutant results so far. */
    execution: jsonb("execution"),
    /** Computed from `execution`, never by a model. */
    summary: jsonb("summary"),
    findings: jsonb("findings"),
    error: text("error"),
    costUsd: doublePrecision("cost_usd"),
    startedAt: timestamp("started_at", { withTimezone: true }).notNull().defaultNow(),
    finishedAt: timestamp("finished_at", { withTimezone: true }),
  },
  (t) => [index("mutation_runs_pr_idx").on(t.prId, t.startedAt.desc())],
);

export type MutationRunRow = typeof mutationRuns.$inferSelect;

/**
 * Where the user last reviewed a pull request: the head commit they were
 * looking at, so "what changed since I last reviewed" has a starting point.
 *
 * Keyed by `refKey` rather than by review workspace, because a review is of
 * the pull request — one submitted from the classic page, from a review
 * workspace or on the provider's own site all count. `source` says which:
 *  - `review`   a review submitted (or a vote cast) through Yarvis;
 *  - `comment`  a line comment posted through Yarvis;
 *  - `manual`   the user's own "Mark reviewed here";
 *  - `provider` read back from the provider (the viewer's reviews and the
 *               commit each was made on), so a review done elsewhere counts.
 * Provider rows are deduplicated per commit; the others are an append-only log,
 * of which only the latest is normally read.
 */
export const prReviewMarks = pgTable(
  "pr_review_marks",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    refKey: text("ref_key").notNull(),
    headSha: text("head_sha").notNull(),
    baseSha: text("base_sha"),
    /** Known when the mark was recorded against a checkout that had resolved it. */
    mergeBaseSha: text("merge_base_sha"),
    source: text("source", { enum: ["review", "comment", "manual", "provider"] }).notNull(),
    /** For a `provider` mark, when the review was submitted there. */
    createdAt: timestamp("created_at", { withTimezone: true }).notNull().defaultNow(),
  },
  (t) => [
    index("pr_review_marks_ref_idx").on(t.refKey, t.createdAt.desc()),
    uniqueIndex("pr_review_marks_provider_idx")
      .on(t.refKey, t.headSha)
      .where(sql`${t.source} = 'provider'`),
  ],
);

export type PrReviewMark = typeof prReviewMarks.$inferSelect;

/**
 * A revert of a PR the user shipped, found by the revert-investigation job.
 * One row per original PR, so each revert is looked into once. `detected` waits
 * for the user's go-ahead, `started` has a workspace and session writing the
 * root-cause doc, `ready` has the doc, `dismissed` was turned down.
 */
export const revertInvestigations = pgTable(
  "revert_investigations",
  {
    id: uuid("id").primaryKey().defaultRandom(),
    repoId: uuid("repo_id")
      .notNull()
      .references(() => repos.id, { onDelete: "cascade" }),
    originalNumber: integer("original_number").notNull(),
    originalTitle: text("original_title").notNull(),
    originalUrl: text("original_url").notNull(),
    revertKind: text("revert_kind", { enum: ["pr", "commit"] }).notNull(),
    // A PR number for `pr`, a commit sha for `commit`.
    revertRef: text("revert_ref").notNull(),
    revertTitle: text("revert_title").notNull(),
    revertUrl: text("revert_url").notNull(),
    status: text("status", { enum: ["detected", "started", "ready", "dismissed"] })
      .notNull()
      .default("detected"),
    workspaceId: uuid("workspace_id").references(() => workspaces.id, { onDelete: "set null" }),
    detectedAt: timestamp("detected_at", { withTimezone: true }).notNull().defaultNow(),
    startedAt: timestamp("started_at", { withTimezone: true }),
    readyAt: timestamp("ready_at", { withTimezone: true }),
  },
  (t) => [uniqueIndex("revert_investigations_original_idx").on(t.repoId, t.originalNumber)],
);

export type RevertInvestigation = typeof revertInvestigations.$inferSelect;
