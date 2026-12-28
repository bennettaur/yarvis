import { withFreshCode } from "./auth";
import { core } from "./core";

/**
 * Client for the settings the server's core owns
 * (`server/crates/yarvis-server/src/settings.rs`), persisted as
 * `~/.yarvis/settings.json`, shared across `dev:instance` copies the same way
 * the Keychain is. Preferences a feature owns (repos, embeddings) go through
 * `lib/api` instead.
 */

export interface Settings {
  /** Cap on live terminal sessions; null means the built-in default applies. */
  maxPtySessions: number | null;
  /** The cap that applies while `maxPtySessions` is null. */
  defaultMaxPtySessions: number;
  /** The highest cap the core will honour; anything above is clamped to it. */
  maxConfigurablePtySessions: number;
  /** Title for a workspace's agent tab; null means the default applies. */
  agentName: string | null;
  /** Command a workspace's agent session is launched from; null means the
   *  default applies. */
  agentCommand: string | null;
  /** The name that applies while `agentName` is null. */
  defaultAgentName: string;
  /** The command that applies while `agentCommand` is null. */
  defaultAgentCommand: string;
  /** True while `YARVIS_CLAUDE_COMMAND` is set, which outranks `agentCommand`. */
  agentCommandOverriddenByEnv: boolean;
  /** Agent harnesses beyond the built-in one; null means none added. */
  agentHarnesses: AgentHarness[] | null;
  /** Id of the harness a launch gets when it names none; null means the
   *  built-in one (`BUILTIN_HARNESS_ID`). */
  defaultAgentHarness: string | null;
  /** Azure DevOps organization base URL for the PR dashboard. */
  azureDevopsOrgUrl: string | null;
  /** Atlassian Cloud site base URL for the Issues dashboard. */
  jiraBaseUrl: string | null;
  /** Atlassian account email paired with the JIRA API token (Keychain). */
  jiraEmail: string | null;
  /** Google Cloud OAuth client id for the calendar integration. */
  googleClientId: string | null;
  /** Client ID of the GitHub App factory builds use on repos set to it. Only
   *  the admin core command writes it. */
  factoryGithubAppClientId: string | null;
  /** Re-auth window, in minutes, for the Telegram bot's OTP gate; null means
   *  the default applies. The chat-id allowlist itself stays in the Keychain
   *  (`lib/keychain`'s `telegram_allowed_chat_ids`) — it's the bot's only
   *  access-control check while OTP is off, not inert configuration. */
  telegramOtpWindowMinutes: number | null;
  /** The window that applies while `telegramOtpWindowMinutes` is null. */
  defaultTelegramOtpWindowMinutes: number;
  /** Which store holds the secrets blob; null means the macOS Keychain.
   *  `configuredSecretBackend` outranks it when set. */
  secretBackend: SecretBackend | null;
  /** The store server.toml's `[secrets] backend` pins, or null when
   *  `secretBackend` decides. While set, the server refuses a switch to any
   *  other store. */
  configuredSecretBackend: ActiveSecretBackend | null;
  /** 1Password vault holding the secrets item. Kept even while the Keychain is
   *  selected, so switching back doesn't mean retyping it. */
  onePasswordVault: string | null;
  /** Title of the 1Password item holding the secrets blob. */
  onePasswordItem: string | null;
  /** The colour theme's key (`lib/theme`); null means the default theme. */
  colorTheme: string | null;
  /** Font size every terminal renders at (`lib/terminalFont`); null means the
   *  default size. */
  terminalFontSize: number | null;
  /** Whether the top bar's sweep and the bell's shake run while the bell has
   *  something pending (`lib/attentionAnimation`); null means on. */
  attentionAnimation: boolean | null;
  /** Slash commands, beyond the defaults, that Yarvis may send to a workspace's
   *  agent session. Names without the `/`; null means none added. */
  allowedSlashCommands: string[] | null;
  /** Slash commands always allowed, whatever `allowedSlashCommands` holds. */
  defaultAllowedSlashCommands: string[];
  /** Experimental: whether the assistant may message workspace sessions over a
   *  Claude Code channel and read their replies; null means off. */
  channelMessaging: boolean | null;
  /** Experimental: whether the assistant may run programs it writes; null means off. */
  codeMode: boolean | null;
  /** Free space, in GB, below which the attention bell warns; null means the
   *  default, 0 turns the warning off. */
  diskWarningFreeGb: number | null;
  /** Free space, in GB, below which no new agent session starts; null means
   *  the default, 0 turns the check off. */
  diskCriticalFreeGb: number | null;
  defaultDiskWarningFreeGb: number;
  defaultDiskCriticalFreeGb: number;
  /** Folder workspace terminals and agent sessions get as `CARGO_TARGET_DIR`;
   *  null leaves each worktree its own `target/`. */
  sharedCargoTargetDir: string | null;
  /** The factory's lines; null means none yet. Only `setFactoryLines` writes
   *  them, never a feature route, so the assistant can't change what the
   *  factory runs unattended. */
  factoryLines: FactoryLine[] | null;
  /** Runs building across every line past which the Factory page warns; null
   *  means no warning. */
  factoryInFlightWarning: number | null;
}

export type FactoryLinePriority = "low" | "normal" | "high" | "urgent";
export type FactoryLineInFlightMode = "hold" | "warn";

/** A line's feeder; mirrors `Feeder` in the server's `factory_lines.rs`. */
export interface FactoryLineFeeder {
  kind: "github-issues";
  /** One of the line's repo ids. */
  repo: string;
  /** Numeric GitHub user ids whose issues it may feed. Ids, not logins: a freed
   *  login can be taken by someone else. */
  authorIds: number[];
  /** How many fed tickets the line keeps queued. */
  keepQueued: number;
  /** Only issues carrying every one of these labels. Empty means any. */
  labels: string[];
}

/** Where a line's tickets are also filed: as issues in each ticket's own repo,
 *  or as work items in an Azure Boards project. */
export type FactoryTracker =
  | { kind: "github" }
  | { kind: "azureBoards"; project: string; itemType: string; areaPath?: string };

/** One factory line; mirrors `FactoryLine` in the server's `factory_lines.rs`. */
export interface FactoryLine {
  /** Lower-case letters, digits and dashes. Runs record it. */
  id: string;
  name: string;
  priority: FactoryLinePriority;
  /** Registered repo ids the line builds in. */
  repos: string[];
  /** The harness its builder sessions start with. */
  harness: string;
  /** `auto`: the factory merges a PR once its review and CI pass. */
  merge: "ask" | "auto";
  /** `hold` waits at `limit` builds; `warn` starts anyway and shows a warning. */
  inFlight: { limit: number; mode: FactoryLineInFlightMode };
  /** How many questions refine may ask the user, across the run. */
  maxQuestionRounds: number;
  /** A ticket refine finds too vague: `stop` fails the run, `ask` waits for
   *  the user to fill it in. */
  onVague: "stop" | "ask";
  /** Run gate A: `ask` waits for the user to approve the criteria, `auto`
   *  starts the build once they are written. */
  gateA: "auto" | "ask";
  /** When the planner splits the work into tickets, one PR each. The server
   *  treats a missing value as `whenTooBig`. */
  breakdown?: "whenTooBig" | "always";
  /** Run gate B: whether the user approves the tickets before the build. A
   *  missing value follows `gateA`. */
  gateB?: "auto" | "ask";
  /** Whether the criteria checker reviews the criteria and the tickets. */
  criteriaReview: "on" | "skip";
  /** Whether a checker reads the merged code once every ticket of a run with
   *  several has merged. The server treats a missing value as `on`. */
  finalCheck?: "on" | "skip";
  /** Run gate C: whether the user signs such a run off. The server treats a
   *  missing value as `auto`. */
  gateC?: "auto" | "ask";
  /** Where the line's tickets are also filed. The server treats a missing
   *  value as nowhere. */
  tracker?: FactoryTracker | null;
  /** How many times the checker may send the criteria back before the
   *  user decides at gate A. */
  criteriaReviewRounds: number;
  /** How many times the PR reviewer may send the PR back to the builder
   *  before the user decides. 0 sends its first fix to the user. */
  fixRounds: number;
  /** Keeps the line's queue topped up from GitHub issues. Absent or null for none. */
  feeder?: FactoryLineFeeder | null;
  /** Whether a fed ticket waits for the user to start it. The server treats a
   *  missing value as true. */
  confirmFed?: boolean;
  /** How the line's builders are kept from the user's credentials. The
   *  server treats a missing value as `host`. */
  builderIsolation?: BuilderIsolation;
  /** What a container builder's model calls are sent with. The server
   *  treats a missing value as `apiKey`. */
  containerCredential?: ContainerCredential;
  /** The model server a `local` credential sends to, on loopback. */
  localModelUrl?: string | null;
}

/** Mirrors the server's `ContainerCredential`. */
export type ContainerCredential = "apiKey" | "oauthToken" | "local";

export const CONTAINER_CREDENTIALS: readonly ContainerCredential[] = [
  "apiKey",
  "oauthToken",
  "local",
];

export const CONTAINER_CREDENTIAL_LABEL: Record<ContainerCredential, string> = {
  apiKey: "API key (factory_anthropic_api_key)",
  oauthToken: "Claude subscription (factory_claude_oauth_token, not yet verified)",
  local: "A model server on this Mac",
};

/** Mirrors the server's `BuilderIsolation`, least isolated first. */
export type BuilderIsolation = "host" | "locked" | "container";

/** The modes the server accepts yet; the others are refused on save. */
export const AVAILABLE_BUILDER_ISOLATION: readonly BuilderIsolation[] = ["host", "locked"];

export const BUILDER_ISOLATION_LABEL: Record<BuilderIsolation, string> = {
  host: "Host: runs as you",
  locked: "Locked: Claude Code's sandbox, locked down",
  container: "Container: a Linux VM (not yet)",
};

/** The server's `MAX_LINE_IN_FLIGHT`: the highest in-flight limit a line takes. */
export const MAX_LINE_IN_FLIGHT = 8;

/** The server's `MAX_QUESTION_ROUNDS`: the most questions a line lets refine ask. */
export const MAX_QUESTION_ROUNDS = 10;

/** The server's `MAX_CRITERIA_REVIEW_ROUNDS`. */
export const MAX_CRITERIA_REVIEW_ROUNDS = 5;

/** The server's `MAX_FIX_ROUNDS`. */
export const MAX_FIX_ROUNDS = 5;

/** The server's `MAX_KEEP_QUEUED`: the most fed tickets a line keeps queued. */
export const MAX_KEEP_QUEUED = 10;

/** The agent programs a harness can run; mirrors `HarnessKind` in `harness.rs`.
 *  `claude-code` is the only kind that takes `--resume` and Remote Control. */
export type HarnessKind = "claude-code" | "pi" | "opencode" | "custom";

/** Id of the harness built from `agentName`/`agentCommand`. */
export const BUILTIN_HARNESS_ID = "claude";

/** One configured harness, as the core stores it (`src-tauri/src/harness.rs`). */
export interface AgentHarness {
  /** Lower-case letters, digits and dashes. */
  id: string;
  name: string;
  kind: HarnessKind;
  /** Typed into a shell at the workspace root, like `agentCommand`. */
  command: string;
  /** How an instruction is passed, with `{prompt}` where it goes, e.g.
   *  `--prompt {prompt}`. Null or blank means the kind's default. */
  promptArgs: string | null;
  /** Plain environment variables, stored in `settings.json`. */
  env: Record<string, string>;
  /** Names of variables whose values are kept in the secret store. */
  secretEnv: string[];
  /** Whether the assistant may start this harness by name. The core refuses
   *  one it names otherwise, unless it is the default. */
  assistantMayUse: boolean;
}

/** Whether one declared secret variable has a value stored. */
export interface HarnessSecretStatus {
  harnessId: string;
  key: string;
  present: boolean;
}

/** Replaces the configured harnesses and the default. Rejected as a whole when
 * any entry is invalid. Takes effect on the next session started. */
export const setAgentHarnesses = (harnesses: AgentHarness[], defaultHarness: string | null) =>
  core<Settings>("set_agent_harnesses", { harnesses, defaultHarness });

/** Which declared harness secrets have a stored value. Never returns values. */
export const listAgentHarnessSecretStatus = () =>
  core<HarnessSecretStatus[]>("list_agent_harness_secret_status");

/** Stores one harness secret, or removes it with `null`. Only a variable the
 * saved harness declares in `secretEnv` can be written. */
export const setAgentHarnessSecret = (harnessId: string, key: string, value: string | null) =>
  core<void>("set_agent_harness_secret", { harnessId, key, value });

/** Stores the secrets blob can live in; mirrors `secret_store.rs`. */
export type SecretBackend = "keychain" | "onepassword";

/** Every store the server can read the secrets blob from. Only server.toml
 *  can choose the server's own vault. */
export type ActiveSecretBackend = SecretBackend | "vault";

/** The store the server is really using: server.toml's choice, else the saved
 *  one, else the Keychain. */
export function activeSecretBackend(settings: Settings): ActiveSecretBackend {
  return settings.configuredSecretBackend ?? settings.secretBackend ?? "keychain";
}

export function secretStoreName(backend: ActiveSecretBackend): string {
  switch (backend) {
    case "onepassword":
      return "1Password";
    case "vault":
      return "Server vault";
    case "keychain":
      return "macOS Keychain";
  }
}

export const getSettings = () => core<Settings>("get_settings");

/** Sets the live-terminal cap, or clears it back to the default with `null`.
 * Takes effect on the next terminal opened — no restart. Rejects zero. */
export const setMaxPtySessions = (value: number | null) =>
  core<Settings>("set_max_pty_sessions", { value });

/** Sets the agent's tab title and launch command, clearing either back to its
 * default with `null` or a blank string. Takes effect on the next agent session
 * started — no restart. Rejects a value spanning more than one line. */
export const setAgent = (name: string | null, command: string | null) =>
  core<Settings>("set_agent", { name, command });

/** Replaces the extra slash commands Yarvis may send to workspace sessions; an
 * empty list clears them. Takes effect on the next send. Rejects a name with
 * spaces or punctuation, since arguments are never part of the allowlist. */
export const setAllowedSlashCommands = (commands: string[]) =>
  core<Settings>("set_allowed_slash_commands", { commands });

/** Turns channel messaging to workspace sessions on or off. The server reads it
 * on each send, each relay start and each workspace provision, so no restart is
 * needed. */
export const setChannelMessaging = (enabled: boolean) =>
  core<Settings>("set_channel_messaging", { enabled });

/** Turns code mode on or off, from the next chat turn. Turning it on is refused, with the reason,
 * where the server can't run Monty. */
export const setCodeMode = (enabled: boolean) => core<Settings>("set_code_mode", { enabled });

/** Sets the free-space thresholds in GB; `null` clears one back to its default.
 * Rejects a critical threshold above the warning one. Read on each launch and
 * each watchdog run, so no restart is needed. */
export const setDiskThresholds = (warningGb: number | null, criticalGb: number | null) =>
  core<Settings>("set_disk_thresholds", { warningGb, criticalGb });

/** Sets the shared Cargo build folder, or clears it with `null`. Applies to
 * terminals and agent sessions started after the save. */
export const setSharedCargoTargetDir = (value: string | null) =>
  core<Settings>("set_shared_cargo_target_dir", { value });

/** Replaces the factory's lines; an empty list clears them. Rejected as a
 * whole when any line is invalid, including one naming a repo that isn't
 * registered or a harness the assistant may not start. */
export const setFactoryLines = (lines: FactoryLine[]) =>
  core<Settings>("set_factory_lines", { lines });

/** Stores the factory-wide in-flight warning, or clears it with `null`. */
export const setFactoryInFlightWarning = (value: number | null) =>
  core<Settings>("set_factory_in_flight_warning", { value });

/** Stores the colour theme; `null` clears it back to the default. The webview
 * applies a theme as it is chosen, so this only makes it survive a restart. */
export const saveColorTheme = (value: string | null) =>
  core<Settings>("set_color_theme", { value });

/** Stores the terminal font size; `null` clears it back to the default. Like
 * the theme, it is already applied by the time this is called. */
export const saveTerminalFontSize = (value: number | null) =>
  core<Settings>("set_terminal_font_size", { value });

/** Stores whether the top bar's attention animation runs; `null` clears it back to
 * the default (on). Like the theme, it is already applied when this is called. */
export const saveAttentionAnimation = (value: boolean | null) =>
  core<Settings>("set_attention_animation", { value });

/** The server reads the settings below on each call, so a save applies at once. */

export const setAzureDevopsOrgUrl = (value: string | null) =>
  core<Settings>("set_azure_devops_org_url", { value });

export const setJiraBaseUrl = (value: string | null) =>
  core<Settings>("set_jira_base_url", { value });

export const setJiraEmail = (value: string | null) => core<Settings>("set_jira_email", { value });

export const setGoogleClientId = (value: string | null) =>
  core<Settings>("set_google_client_id", { value });

export const setFactoryGithubAppClientId = (value: string | null) =>
  core<Settings>("set_factory_github_app_client_id", { value });

/** Rejects zero; `null` clears back to `defaultTelegramOtpWindowMinutes`. */
export const setTelegramOtpWindowMinutes = (value: number | null) =>
  core<Settings>("set_telegram_otp_window_minutes", { value });

/** What became of the secrets during a backend switch. */
export type Copied =
  /** The selection was already what was asked for, so nothing moved. */
  | "unchanged"
  /** They were carried into the new store. */
  | "secrets"
  /** The old store held nothing to carry. */
  | "nothingToCopy"
  /** The new store already held secrets and was left exactly as it was — so
   *  the app is now running on a different set of credentials. */
  | "targetAlreadyHadSecrets";

export interface BackendSwitch {
  settings: Settings;
  copied: Copied;
}

/**
 * Points the app at a different secret store, copying the stored secrets into
 * it first. Rejects when the new store can't be reached, leaving the current
 * one selected — so a failure here is safe to show and retry. The old store's
 * copy is left behind untouched.
 *
 * `vault` and `item` are required for `"onepassword"` and ignored otherwise.
 * The server asks for a recent code first, which this asks the user for.
 */
export const setSecretBackend = (
  backend: SecretBackend,
  vault: string | null,
  item: string | null,
) => withFreshCode(() => core<BackendSwitch>("set_secret_backend", { backend, vault, item }));

/** The harnesses a line may name: the built-in one and those the assistant may start. */
export function lineHarnessChoices(settings: Settings): { id: string; name: string }[] {
  const builtin = {
    id: BUILTIN_HARNESS_ID,
    name: settings.agentName ?? settings.defaultAgentName,
  };
  const stored = (settings.agentHarnesses ?? [])
    .filter((h) => h.assistantMayUse || h.id === settings.defaultAgentHarness)
    .map((h) => ({ id: h.id, name: h.name || h.id }));
  return [builtin, ...stored];
}

/** A line as **Add line** starts it, with an id none of `taken` has. */
export function newFactoryLine(taken: FactoryLine[]): FactoryLine {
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
