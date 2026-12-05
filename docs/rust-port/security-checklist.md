# Security checklist for the sidecar port

Every security rule in `AGENTS.md` that the sidecar enforces today, and the
workstream that has to carry it into yarvis-server. `notes/README.md` lists
the workstreams and what each one ports.

How to use it:

- A workstream ticks its rows when its port enforces the rule and a test
  proves it. Put the test's path in the last column.
- A rule split across workstreams has one row per owner.
- The cutover agent checks that every row is ticked before the sidecar is
  deleted. The security reviewer works from this file.
- A rule the port changes on purpose stays unticked, with a note in that
  workstream's file under `docs/rust-port/notes/` and a decision from the
  team lead.

## Secrets and tokens

| Done | Rule | Owner | Test |
|---|---|---|---|
| [x] | Secrets flow one way into the server. Nothing in a ported module writes a secret except through a narrowed path: MCP OAuth writes only the `oauth` subtree of one server's entry. | 0E | `tests/app/mcp.rs` `oauth_secret_writes` (`a_token_save_writes_only_that_servers_oauth_subtree`, `clearing_removes_only_that_servers_oauth_subtree`): a token save from rmcp's credential store, through `CoreOAuthWriter` and `Core::save_mcp_oauth`, changes only that server's `oauth` and leaves the rest of the blob as it was. |
| [x] | The GitHub device flow runs server-side. The token lands in `github_token` and nothing else, and never passes through the webview. | 0B, 1D | Forge half: `yarvis-forge/src/github/device_flow_tests.rs` (the token goes only to `save_token`; a cancelled or replaced sign-in never saves). Server half: `features/github/auth_routes.rs` builds `save_token` on `Core::save_github_token`, which `tests/app/core.rs` (`save_github_token_writes_only_that_key`) pins to that one key. The routes answer only `{ state }` and never the token (`tests/app/github.rs`, the sign-in tests). |
| [ ] | Google Calendar tokens stay in Postgres, not in the secret store. | 1G | |
| [ ] | A GitHub or Google client is built through its factory (`create_github_client(config, token)`, `Google::new`), never a bare constructor. Endpoint overrides come from env vars, are accepted only for loopback URLs, and only in pairs. | 0B (GitHub), 1G (Google tools) | GitHub: `yarvis-forge/src/github/endpoints.rs` tests (`refuses_any_other_host_so_the_token_never_leaves_the_machine`, `refuses_credentials_a_query_or_a_fragment`) and `transport.rs` (`refuses_a_host_it_was_not_built_for`). The env-var pair check stays in `yarvis-server/src/endpoints.rs`, which builds `GithubEndpoints::loopback` once the lead applies the 0B diff. 1D: every server-side GitHub client comes from `create_github_client(state.forge.github_config(), token)` (`features/github/mod.rs`, `auth_routes.rs`), and sign-in is off when the endpoints are overridden (`tests/app/github.rs`, `turns_sign_in_off_when_the_github_api_is_overridden`). `AppState::with_stores` builds `forge` from `endpoints.github`. GitHub half done; unticked until 1G covers Google. |
| [ ] | Scheduled job runs and agent runs get a built environment, never the server's own: no provider keys, no session tokens. | 1F, 3E | 1F half: `yarvis-agent-cli` `process.rs` `keeps_the_servers_secrets_out_of_the_childs_environment` and `claude_cli.rs` `passes_on_only_the_allowlisted_variables`; every agent run launches through `launch_streaming`, which clears the environment and sets `claude_child_env()` plus the harness's own variables. 3E's job runs still to tick. |
| [x] | Logs are redacted before they reach the in-memory tail and the log file. | 0A | `features::logs::state` tests (`redacts_credentials_before_they_are_held_in_memory`, `redacts_before_truncating_so_a_token_straddling_the_cut_cant_survive`, `the_layer_records_events_with_their_fields`, `the_console_copy_is_redacted_too`). `main` installs `LogTail::global().layer()` and `RedactingWriter` on the `serve` subscriber. |
| [ ] | Job and agent-run output goes through `redact_secrets` and is truncated before it is stored. | 1F, 3E | 1F half: `tests/app/agent_runs.rs` `redacts_credentials_in_the_structured_output_before_validating_and_storing_it` and `fails_with_redacted_stderr_when_the_process_exits_without_a_result`; errors are capped at 2000 chars (`failure` in `features/agent_runs/service.rs`). 3E's job output still to tick. |
| [x] | The JIRA API token goes only to an `*.atlassian.net` base URL and the Azure DevOps PAT only to an Azure host. A setting naming another host fails before any request is sent. | 1C | `tests/app/issues.rs` (`closing::never_sends_tracker_credentials_to_a_host_outside_the_allowlist`) |

## Scoped endpoints outside `/api`

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | `/ingest/*` takes only the attention token, never a device token. | 0G | |
| [ ] | Agent registration, `/ingest/permission`, `/ingest/permission/settled` and the MCP `ask_user` session key also need the PTY's `YARVIS_SESSION_TOKEN`, checked with `session_tokens.signing_key`, never the ingest token or the bearer. | 0G (permissions), 1B (agent sessions), 2G (MCP) | |
| [ ] | `/mcp` takes only `YARVIS_MCP_TOKEN`. Every tool on it is one that token is meant to grant: memory tools, and for a session whose `.mcp.json` names its workspace, review comments and `link_pull_request`. | 2G | |
| [ ] | `add_worktree` also needs one of that workspace's session tokens, checks out only a branch not yet in the clone, inside the workspace folder, and widens the sandbox to that branch only. | 2G, 1A (`extra_worktree`) | |
| [ ] | `link_pull_request` adds only an existing, non-fork PR of one of the workspace's own repos, up to `MAX_AGENT_LINKED_PRS` per repo, and cannot remove, relink or reroute. | 2G, 1A | |
| [ ] | The todo tools are not on the MCP endpoint. | 2G | |
| [ ] | `/browser/*` takes only the browser token from `session_tokens.browser`. `/browser/chat/approvals/:id` decides only calls a panel turn asked about. | 1H | |
| [ ] | Session routes are served on a loopback-only listener. | cutover | |
| [ ] | No stub or ported router is mounted under a prefix whose `SCOPE_RULES` entry is weaker than the sidecar's. | every workstream that mounts routes | |

## Untrusted text in prompts

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | Anything an outside party can influence enters a prompt fenced in per-request nonce tags, with the system prompt calling it data. | 0D (chat runtime), 1E (pr ask), every tool family that returns third-party text | 0D: `features/chat/tool_replay.rs` tests, `features/chat/agent.rs` `fences_the_screen_context_and_skips_an_empty_one`, `features/scheduled_tasks/message.rs` test, `features/chat/tool_review.rs` tests |
| [x] | A path or query a model chooses is untrusted: `pr::code_tools` refuses `..` segments and search qualifiers before they reach a provider client. | 1D | `tests/app/pr_source.rs` (`refuses_traversal_as_a_file_path`, `refuses_traversal_as_a_directory`, `refuses_search_qualifiers`; the first two also check the source was never called). |
| [x] | Tracker ids a model or client chooses (JIRA issue and project keys, work item ids, Azure project names, GitHub owner, repo and issue number) are validated before they reach a forge client, in every route, tool and the issue closer. An encoded `/` or `\` or a dot segment is stopped earlier by `native_guard` with 404 rather than the sidecar's 400 (`notes/1c.md`). | 1C | `tests/app/jira.rs` (`refuses_a_key_that_would_reach_another_endpoint`, `never_routes_a_key_that_climbs_out_of_the_path`, `tools_without_jira::refuse_a_key_that_could_reach_another_endpoint`), `tests/app/azure_boards.rs` (`never_routes_an_id_that_climbs_out_of_the_path`, `tools::refuse_ids_and_projects_that_could_reach_another_endpoint`), `tests/app/issues.rs` (`input_validation::never_routes_an_encoded_separator_or_dot_segment`, `closing::refuses_a_github_link_that_doesnt_name_one_issue_in_one_repo`) |
| [x] | `PrCodeSource` is the only way agent tools read PR code. A capability a provider lacks resolves to `None`, not an error. | 1D | `pr::code_tools` takes only an `Arc<dyn PrCodeSource>`. `tests/app/pr_source.rs` (`passes_an_unavailable_search_straight_through_as_none`, `says_so_when_the_provider_cannot_search_at_all`). Azure's check runs, annotations, scanning alerts and stacks are `None` or empty in `pr/source.rs`. |
| [ ] | Browser tool results are nonce-fenced. The side-panel tab context is fenced like any screen context. | 1H | |
| [ ] | `read_web_page`: no cookies, SSRF guard on every redirect hop, deadline covers the body read, invisible Unicode stripped, `detect_injection` flags, output nonce-fenced, extraction regexes linear. | 1H | |
| [ ] | Outbound calls to a URL the server doesn't fully trust go through the guarded fetch: SSRF check on every redirect hop, the checked address is the connected address, `same_origin_only` for private bodies, `static_check_only` for user-configured providers. | 0A (guarded fetch), 1H (web), 0D (decision calls) | Guarded fetch (0A) holds. `yarvis_llm::untrusted::get_untrusted` checks every hop and connects only to addresses `SafeResolver` checked; a cross-origin hop keeps only `accept`, `accept-language` and `user-agent`; one deadline covers the chain and the body (`yarvis-llm/tests/untrusted.rs`: `refuses_a_redirect_to_a_private_address`, `drops_all_but_portable_headers_on_a_cross_origin_redirect`, `stops_after_five_redirects`; `untrusted.rs` resolver tests). `yarvis_llm::guarded` is the `same_origin_only` + `static_check_only` mode for user-configured providers: a cross-origin redirect is refused and every hop gets the static check (`guarded.rs` tests, `tests/decision.rs` Ollama redirect tests). Neither takes a cancellation signal for the body read; the deadline bounds it. Callers (1H, 0D) still to tick. |
| [ ] | Channel replies reach the chat agent fenced, and reading one makes the destructive tools ask for the rest of the turn. | 1B | |
| [ ] | A scheduled task's prompt reaches the model fenced as the assistant's own note. The bell item's title is ours, the model's text goes in the body. | 2H | |
| [ ] | Heads-down wake prompts and routine `config:` reach the pass fenced. | 3B, 3C | |
| [x] | Chat compaction summaries are replayed fenced. | 0D | `features/chat/compaction.rs` `fences_the_summary_as_data`; `features/chat/agent.rs` `replay_messages` sends only the summary row, never a stored `system` row |

## Approvals and destructive tools

| Done | Rule | Owner | Test |
|---|---|---|---|
| [x] | One builder for built-in tools (`chat::builtin_tool_families`), read by both the turn and the registry sync. | 0D, 0E | 0E side done: the registry sync reads only `builtin_tool_families` through `ToolDeps::for_metadata` (`tests/app/mcp.rs` `seeds_the_ported_built_ins_with_their_familys_policy`; `tests/app/agent_tools.rs` `seeds_each_built_in_with_its_familys_policy`, `puts_every_tool_in_exactly_one_family`). Open until `runAgentTurn` is ported: nothing on the turn side calls the builder yet.; 0D: `features/chat/agent.rs` `turn` builds its families with `builtin_tool_families(&deps)` |
| [x] | A `voice`, `browser` or `scheduled-task` turn puts the destructive tools behind the approval prompt. A surface that can't prompt gets them dropped. | 0D | `features/chat/agent.rs` `puts_the_destructive_tools_behind_approval_on_every_turn_nobody_proof_read`, `leaves_a_scheduled_task_only_its_read_only_tools`; `features/mcp/chat_tools/tests.rs` `confirmed_builtins::*` (incl. `drops_a_tool_needing_confirmation_when_there_is_no_way_to_ask`) |
| [x] | `agent_tools.approval` is standing consent for MCP tools only. A spoken turn ignores it. A resync that finds a changed description or schema resets it to "ask". | 0D, 0E | 0E side done: `tests/app/agent_tools.rs` `a_changed_mcp_tool_goes_back_to_asking`; `tests/app/mcp.rs` `refuses_standing_consent_on_a_built_in`. The toolset honours `StandingConsent::Ignore` (0D, `chat_tools/tests.rs` `asks_anyway_on_a_turn_the_user_didnt_proof_read`). Open until `runAgentTurn` is ported, since it picks `Ignore` for a spoken turn.; 0D: `features/mcp/chat_tools/tests.rs` `auto_approved_mcp_tools::*`; the resync reset is 0E's, `features/chat/agent.rs` `puts_the_destructive_tools_behind_approval_on_every_turn_nobody_proof_read` (a spoken turn gets `StandingConsent::Ignore`) |
| [x] | Auto mode can only approve. Anything short of a clear approval raises the prompt. It never reviews a built-in and is off on a spoken turn. | 0D | `features/mcp/chat_tools/tests.rs` `auto_modes_decision_model::*`; `tests/app/chat.rs` `tool_review::*`; `features/chat/agent.rs` `puts_the_destructive_tools_behind_approval_on_every_turn_nobody_proof_read` |
| [x] | Every approved call carries a required `callReason`, stripped before the tool runs, and treated as the model's claim. | 0D | `features/mcp/call_reason.rs` tests; `features/mcp/chat_tools/tests.rs` `the_reason_reaches_the_reviewer_and_the_prompt_and_never_the_tool` |
| [ ] | `conditionalConfirmations`: a URL the user didn't type asks before fetch, and reading a page makes the destructive set and auto-approved MCP tools ask for the rest of the turn. | 0D, 1H | 0D: `features/mcp/chat_tools/tests.rs` `conditional_approval::*`, `features/web/provenance.rs` tests |
| [ ] | Heads-down auto-approve reviews an MCP call only when the user's own answers already say yes, judges against the user's words, records its approvals as the decision model's, and reads precedent from approval rows, not decision memory. | 3C | |
| [ ] | A scheduled task turn gets only `SCHEDULED_TASK_TOOLS`. Its attempt counter comes from the row. A row is marked fired before its turn runs. | 2H | |
| [ ] | A delegated run gets no MCP tools and no delegation tools. A tool that writes where others can see it needs an `unattended:` grant. `post_merge_review` re-reads the PR and report itself. | 1G, 1H (verify) | 1G: `features::agents::run` tests (`refuses_mcp_tools_which_have_no_approval_channel_in_a_delegated_run`, `refuses_delegation_even_when_it_has_been_granted`, `withholds_a_tool_that_writes_where_others_can_see_it_until_it_is_granted`, `never_gives_a_specialist_the_scheduled_task_tools_which_need_a_chat_to_return_to`). `select_tools` treats `Confirm::Always`, `Destructive`, `DestructiveOr` and `read_web_page` as needing a grant. Unticked until 1H ports `post_merge_review`. |
| [ ] | `save_heads_down_routine` and `set_heads_down_routine_enabled` are in `ALWAYS_CONFIRM_BUILTIN_TOOLS`, `PASS_REFUSED_TOOLS` and `NEVER_DELEGATABLE`. `create_routine` is a pass approval tool and refuses invisible characters. | 3C | |
| [x] | A failed or unsure decision model means the old behavior, never a guessed answer. | 1G | `tests/app/agents.rs`: `ask_decision::on_a_system_one_model::throws_when_no_single_option_clears_the_bar`, `ask_decision::throws_on_an_answer_outside_the_options`, `consult_decision_specialist::answers_null_when_the_decision_model_fails`, `complexity_routing::falls_back_to_the_default_model_when_the_decision_model_fails` and `…_when_the_answer_isnt_a_tier`, `specialist_picking::answers_null_while_switched_off_or_when_the_decision_model_fails`. |
| [x] | Google Calendar: no update or delete method on the client, no tool for either. | 1G | `CalendarClient` in `features/google.rs` has `list_events`, `get_event` and `create_event` only. The calendar family is `list_calendar_events` and `create_calendar_event`, pinned by `tests/app/tool_families.rs` `calendar::schemas_match_the_sidecars`. |

## Files, worktrees and git

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | A path inside a worktree becomes a filesystem path only through `resolve_in_worktree`: realpath containment, `.git` refused on every segment case-insensitively, writes carry the read hash and go through one file descriptor. | 1B | |
| [ ] | A worktree path from a request is used only after `resolve_worktree` matches it against a fresh `git worktree list`, and git's path is used. | 1B | |
| [x] | Every git and `gh` process runs with `hardened_git_env`. Status and diff pass `--ignore-submodules=all`. | 0A | `yarvis-git` `runner.rs` tests (`a_callers_env_cant_switch_the_hardening_off`, `a_real_git_sees_the_hardened_config`, `gh_gets_the_hardened_env_and_the_token`); `tests/git.rs` pins the status and diff args. Any runner built outside `yarvis-git` (2B's review runners) still owes the env. |
| [x] | Remote-tracking refs are named in full (`remote_ref`). | 0A | `yarvis-git` `tests/git.rs` (`tracks_the_remote_branch_named_in_full_when_there_is_no_local_one`, `merges_the_remote_base_branch_never_a_local_ref`, `prunes_then_adds_a_worktree_branched_from_origin_base`) |
| [x] | No git runs on a clone or worktree whose git data holds a symlink (`symlink_refusal` right before each command). | 0A | `yarvis-git` `tests/symlink_scan.rs` (git and `gh` runners) |
| [ ] | `sandbox_paths` grants only the leaves of the workspace's own refs, never config, hooks, submodule git folders, `commondir`, replace refs, packed refs or tags. | 1B | |
| [ ] | `integrity` check runs right before a merge or push and fails closed. | 1B, 2F | |
| [ ] | The workspace root's `.claude` copy refuses symlinked entries, checks entry shape, validates names from the manifest before removal, and removes only its own entries by name. | 1B | |
| [ ] | Specialist and routine definitions load only from `~/.yarvis`, never a repo. `read_markdown_dir` opens without blocking, reads only regular files, refuses symlinks and files past the size cap. | 1G, 3C | 1G: `features::agents::frontmatter` tests (`reads_regular_markdown_files_and_reports_what_it_refuses`, `treats_a_missing_folder_as_empty_and_refuses_a_symlinked_one`). The catalogue reads only `agents::State::dir`, which defaults to `~/.yarvis/agents` (`YARVIS_AGENTS_DIR` overrides). Unticked until 3C's routines use `read_markdown_dir`. |
| [ ] | `write_routine_file` reads back what it wrote and refuses a mismatch, refuses an existing name, and writes with `O_EXCL \| O_NOFOLLOW`. | 3C | |
| [ ] | A review workspace's checkouts are never trusted: mutant writes assume planted links. | 2E | |

## Text typed into agent sessions

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | Text the PTY guards would refuse is never sent over the channel (`opens_with_command_prefix`). | 1B | |
| [ ] | The channel is off unless the user turns on `channelMessaging`, which only the core can set. | 1B | |
| [ ] | A relay counts only if its parent was launched with the configured agent command, word for word, carrying the channel flag. A send uses the channel only when a polling relay's pid is one the SessionStart hook registered. The first live relay owns the channel. | 1B | |
| [ ] | A send is reported as delivered, never as done. | 1B | |
| [ ] | The `yarvis-server channel-relay` subcommand keeps the same checks as the Bun relay. | 1B, cutover | |

## Unattended runs

| Done | Rule | Owner | Test |
|---|---|---|---|
| [x] | Claude Code runs go through `start_claude_run`, never their own spawn: program lookup, directory check, built environment. | 1F | `features/agent_runs/service.rs` `start_claude_run` and `start_claude_fan_out_run` are the only launchers; `tests/app/agent_runs.rs` `refusing_a_run` (directory checks before any row is written) and `a_run` tests. |
| [x] | Runs pointed at a checkout read no settings files (`--setting-sources ""`) and get `locked_down_settings`: no hooks, no auto-memory, publishing and network denied, Bash in a network-less sandbox, `SECRET_HOME_PATHS` denied in both `Read(…)` and `sandbox.filesystem.denyRead`, built-in plugins off except `cc-plugin-sec-default`. | 1F | Ported and tested: `yarvis-agent-cli` `args.rs` `reads_no_settings_files_and_applies_only_the_locked_down_settings`, `locks_the_settings_down_no_hooks_a_deny_list_a_sandbox_that_must_start`, `keeps_the_home_directorys_credentials_from_bash_and_from_the_read_tool`, `switches_off_the_plugins_compiled_into_claude_code_but_not_its_security_default`; fan-out argv in `tests/app/agent_runs.rs`. The list also turns off `cc-plugin-privacy` and `cc-plugin-verbs`, checked against Claude Code 2.1.337. |
| [ ] | Permission mode is always set and never self-approving. The only `acceptEdits` run is `start_claude_code_task`, which must also be `restricted`, with file tools only. | 1F, 2H | 1F half: `args.rs` `refuses_a_permission_mode_that_approves_on_its_own`, `refuses_accept_edits_unless_the_run_is_restricted_to_its_folder_without_bash`, `always_sets_a_permission_mode_and_the_guardrail_and_the_budget_when_there_is_one`; `tests/app/agent_runs.rs` `refuses_a_permission_mode_that_approves_on_its_own`. 2H's task caller still to tick. |
| [x] | The plugin directory is written fresh for each run. Only files listed in the plugin manifest reach a run. | 1F | `plugins.rs` `gives_each_run_its_own_private_copy_holding_only_the_listed_files` and `refuses_a_listed_path_that_leaves_the_plugin_folder_leaving_nothing_behind`; `tests/app/agent_runs.rs` `hands_the_plugin_a_fresh_copy_gone_once_the_run_ends`. |
| [x] | Cancelling and shutdown kill the process group. The startup sweep kills what a crashed server left, matched by pid and start time. | 1F | `process.rs` `cancels_the_whole_process_group_so_what_the_run_started_stops_with_it`, `kills_a_leftover_group_whose_leader_is_the_process_it_recorded`; an `atexit` hook kills live groups when the server exits; `tests/app/agent_runs.rs` `stops_every_part_on_a_cancel_without_retrying_any`, `fails_this_instances_leftover_runs_kills_what_they_left_and_leaves_the_rest`. |
| [x] | OpenCode and Pi run under the `sandbox-exec` profile with private `HOME` and config folders, only read tools, and keys only from the harness's secret environment. | 1F | `opencode.rs` and `pi.rs` tests (the real `sandbox-exec` profile tests skip where it can't run), 0700 folder mode; `tests/app/agent_runs.rs` `a_fan_out_run_on_opencode` and `a_fan_out_run_on_pi` (profiles, private `HOME`/`XDG_*`/`PI_CODING_AGENT_DIR` over the harness's, read-only tools, Bash refused). |
| [x] | The canary checks all of the above against the real CLI. | 1F | `yarvis-agent-cli/tests/canary.rs` (ignored; run by hand). Passes 22 of 22 against Claude Code 2.1.337. |
| [ ] | Mutation tests run under the test sandbox: no network or DNS, loopback only to ephemeral ports, writes only to the scratch copy, a probe before any test runs, and no run off macOS. | 2E | |
| [ ] | The Ask Claude review session: `--setting-sources user`, `locked_down_settings` plus edit-tool deny and `denyWrite` on checkouts, clones and its own folders, `--no-chrome`, `env -u` of `REVIEW_SESSION_UNSET_ENV`, opens in `.review-sessions/<id>`, and start and teardown share the per-workspace lock. | 2A | |
| [ ] | `start_claude_code_task` runs in a fresh folder under `.claude-tasks/`, leads with `TASK_RUN_GUARDRAIL`, fences what it writes back, and keeps only files that are inside the folder. | 2H | |
| [ ] | Scheduled job runners pass prompt and directory as argv with no shell, check the directory first, and use `--strict-mcp-config` and `--disallowed-tools Task`. | 3E | |
| [ ] | Proposed review comments are drafts. Only the reviewer's click posts, mentions are broken, model text is quoted, and an accepted draft whose text or line changed goes back to undecided. | 2A | |

## Instances and background work

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | Work singular to the machine or the shared database runs only where `instance.background_workers` is set. | 0F, and each module that adds a start hook | `startup::run` gates the scheduler; no test until the other start hooks land (`notes/0f.md`) |
| [x] | Scheduled work is a `JobDefinition` with a database lease, never a bare interval. | 0F | `tests/app/jobs.rs` (`two_instances_*`, `refuses_to_start_a_second_copy_*`) |
| [x] | Memory kinds a turn may write exclude the ones jobs author. | 1G | `remember` takes a `WritableKind` (`features/memory/tools.rs`), whose schema lists only the turn-writable kinds; the input validator refuses any other value before the tool runs. Pinned by `tests/app/tool_families.rs` `memory::schemas_match_the_sidecars`. |

## Telegram

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | The chat-id allowlist is read from the secret store only, never from `settings.json`. With OTP off it is the bot's only access check, so an update from a chat not on it is refused. | 2G | |
| [ ] | The OTP gate behaves as the sidecar's does when it is turned on. | 2G | |
