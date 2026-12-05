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
| [ ] | Scheduled job runs and agent runs get a built environment, never the server's own: no provider keys, no session tokens. | 1F, 3E | |
| [x] | Logs are redacted before they reach the in-memory tail and the log file. | 0A | `features::logs::state` tests (`redacts_credentials_before_they_are_held_in_memory`, `redacts_before_truncating_so_a_token_straddling_the_cut_cant_survive`, `the_layer_records_events_with_their_fields`, `the_console_copy_is_redacted_too`). `main` installs `LogTail::global().layer()` and `RedactingWriter` on the `serve` subscriber. |
| [ ] | Job and agent-run output goes through `redact_secrets` and is truncated before it is stored. | 1F, 3E | |

## Scoped endpoints outside `/api`

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | `/ingest/*` takes only the attention token, never a device token. | 0G | |
| [ ] | Agent registration, `/ingest/permission`, `/ingest/permission/settled` and the MCP `ask_user` session key also need the PTY's `YARVIS_SESSION_TOKEN`, checked with `session_tokens.signing_key`, never the ingest token or the bearer. | 0G (permissions), 1B (agent sessions), 2G (MCP) | |
| [ ] | `/mcp` takes only `YARVIS_MCP_TOKEN`. Every tool on it is one that token is meant to grant: memory tools, and for a session whose `.mcp.json` names its workspace, review comments and `link_pull_request`. | 2G | |
| [ ] | `add_worktree` also needs one of that workspace's session tokens, checks out only a branch not yet in the clone, inside the workspace folder, and widens the sandbox to that branch only. | 2G, 1A (`extra_worktree`) | |
| [ ] | `link_pull_request` adds only an existing, non-fork PR of one of the workspace's own repos, up to `MAX_AGENT_LINKED_PRS` per repo, and cannot remove, relink or reroute. | 2G, 1A | |
| [ ] | The todo tools are not on the MCP endpoint. | 2G | |
| [x] | `/browser/*` takes only the browser token from `session_tokens.browser`. `/browser/chat/approvals/:id` decides only calls a panel turn asked about. | 1H | `browser::routes::BrowserToken` on every handler, chat routes included: a loopback Host pin, then a constant-time compare with `state.session_tokens.browser`. The asked set lives on `BrowserBridge` (`panel_asked`, `take_panel_approval`) and is cleared when the turn's stream ends. Tests in `tests/app/browser.rs`: `rejects_every_route_without_the_scoped_token` (a device token is refused), `refuses_a_request_addressed_to_another_host_name`, `sit_behind_the_bridges_scoped_token_and_host_pin`, `wont_answer_an_approval_no_panel_turn_asked_for`, `answers_an_approval_a_panel_turn_asked_for_once`. The Host pin accepts any port, since the routes don't know the listener's (notes/1h.md). |
| [ ] | Session routes are served on a loopback-only listener. | cutover | |
| [ ] | No stub or ported router is mounted under a prefix whose `SCOPE_RULES` entry is weaker than the sidecar's. | every workstream that mounts routes | |

## Untrusted text in prompts

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | Anything an outside party can influence enters a prompt fenced in per-request nonce tags, with the system prompt calling it data. | 0D (chat runtime), 1E (pr ask), every tool family that returns third-party text | |
| [x] | A path or query a model chooses is untrusted: `pr::code_tools` refuses `..` segments and search qualifiers before they reach a provider client. | 1D | `tests/app/pr_source.rs` (`refuses_traversal_as_a_file_path`, `refuses_traversal_as_a_directory`, `refuses_search_qualifiers`; the first two also check the source was never called). |
| [x] | `PrCodeSource` is the only way agent tools read PR code. A capability a provider lacks resolves to `None`, not an error. | 1D | `pr::code_tools` takes only an `Arc<dyn PrCodeSource>`. `tests/app/pr_source.rs` (`passes_an_unavailable_search_straight_through_as_none`, `says_so_when_the_provider_cannot_search_at_all`). Azure's check runs, annotations, scanning alerts and stacks are `None` or empty in `pr/source.rs`. |
| [ ] | Browser tool results are nonce-fenced. The side-panel tab context is fenced like any screen context. | 1H | Tool half holds: `browser::tools` fences everything the extension returns with `fencing::fence` and a fresh nonce (`fences_the_tab_list…`, `fences_the_element_list…`, `fences_what_inspect_finds…`, `fences_page_text…`). Tab-context half open: `chat::describe_tab` builds it and passes it as the turn's `context` for 0D's screen-context fence, which needs `chat_runtime::start_turn` wired to 0D's agent turn. |
| [x] | `read_web_page`: no cookies, SSRF guard on every redirect hop, deadline covers the body read, invisible Unicode stripped, `detect_injection` flags, output nonce-fenced, extraction regexes linear. | 1H | `web::fetch` goes through `get_untrusted` with only `user-agent` and `accept` headers and one 15s deadline for chain and body (`tests/app/web.rs`: `refuses_a_redirect_into_private_address_space_without_fetching_it`, `refuses_a_private_address_up_front`, `gives_up_on_a_page_that_takes_too_long_including_while_reading_the_body`, `cuts_off_a_body_that_grows_past_the_cap…`). `extract.rs` strips invisible characters and hidden elements, `detect_injection` flags visible and hidden text, and title and content are fenced under one nonce (`removes_hidden_and_invisible_text_and_flags_injection_it_hid`, `returns_the_visible_text_fenced_in_nonce_tags_the_warning_names`). Linear: `regex` has no backtracking, `detect_injection` runs on bytes so it stays on the DFA, and element nesting uses per-name counters (`stays_fast_on_input_built_to_make_regexes_and_stack_scans_backtrack`, `stays_fast_on_whitespace…`). |
| [ ] | Outbound calls to a URL the server doesn't fully trust go through the guarded fetch: SSRF check on every redirect hop, the checked address is the connected address, `same_origin_only` for private bodies, `static_check_only` for user-configured providers. | 0A (guarded fetch), 1H (web), 0D (decision calls) | Guarded fetch (0A) holds. `yarvis_llm::untrusted::get_untrusted` checks every hop and connects only to addresses `SafeResolver` checked; a cross-origin hop keeps only `accept`, `accept-language` and `user-agent`; one deadline covers the chain and the body (`yarvis-llm/tests/untrusted.rs`: `refuses_a_redirect_to_a_private_address`, `drops_all_but_portable_headers_on_a_cross_origin_redirect`, `stops_after_five_redirects`; `untrusted.rs` resolver tests). `yarvis_llm::guarded` is the `same_origin_only` + `static_check_only` mode for user-configured providers: a cross-origin redirect is refused and every hop gets the static check (`guarded.rs` tests, `tests/decision.rs` Ollama redirect tests). Neither takes a cancellation signal for the body read; the deadline bounds it. 1H holds: `read_web_page` is the only 1H caller of an untrusted URL and goes through `get_untrusted` (`web::fetch::fetch_web_page`). 0D still to tick. |
| [ ] | Channel replies reach the chat agent fenced, and reading one makes the destructive tools ask for the rest of the turn. | 1B | |
| [ ] | A scheduled task's prompt reaches the model fenced as the assistant's own note. The bell item's title is ours, the model's text goes in the body. | 2H | |
| [ ] | Heads-down wake prompts and routine `config:` reach the pass fenced. | 3B, 3C | |
| [ ] | Chat compaction summaries are replayed fenced. | 0D | |

## Approvals and destructive tools

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | One builder for built-in tools (`chat::builtin_tool_families`), read by both the turn and the registry sync. | 0D, 0E | 0E side done: the registry sync reads only `builtin_tool_families` through `ToolDeps::for_metadata` (`tests/app/mcp.rs` `seeds_the_ported_built_ins_with_their_familys_policy`; `tests/app/agent_tools.rs` `seeds_each_built_in_with_its_familys_policy`, `puts_every_tool_in_exactly_one_family`). Open until `runAgentTurn` is ported: nothing on the turn side calls the builder yet. |
| [ ] | A `voice`, `browser` or `scheduled-task` turn puts the destructive tools behind the approval prompt. A surface that can't prompt gets them dropped. | 0D | |
| [ ] | `agent_tools.approval` is standing consent for MCP tools only. A spoken turn ignores it. A resync that finds a changed description or schema resets it to "ask". | 0D, 0E | 0E side done: `tests/app/agent_tools.rs` `a_changed_mcp_tool_goes_back_to_asking`; `tests/app/mcp.rs` `refuses_standing_consent_on_a_built_in`. The toolset honours `StandingConsent::Ignore` (0D, `chat_tools/tests.rs` `asks_anyway_on_a_turn_the_user_didnt_proof_read`). Open until `runAgentTurn` is ported, since it picks `Ignore` for a spoken turn. |
| [ ] | Auto mode can only approve. Anything short of a clear approval raises the prompt. It never reviews a built-in and is off on a spoken turn. | 0D | |
| [ ] | Every approved call carries a required `callReason`, stripped before the tool runs, and treated as the model's claim. | 0D | |
| [ ] | `conditionalConfirmations`: a URL the user didn't type asks before fetch, and reading a page makes the destructive set and auto-approved MCP tools ask for the rest of the turn. | 0D, 1H | 1H half: `read_web_page` is `Confirm::When`, asking unless `is_user_given_url` holds for its `url` (`tests/app/web.rs` `asks_before_fetching_a_url_the_user_didnt_type`), and a successful read sets `UntrustedReads::has_read_web_page` (`records_that_the_turn_read_a_web_page_but_not_when_the_read_failed`). `update_artifact` and `update_diagram` are `Confirm::When` on a rewrite and a spoken turn or untrusted read. Making the rest of the turn ask is 0D's wrapper. |
| [ ] | Heads-down auto-approve reviews an MCP call only when the user's own answers already say yes, judges against the user's words, records its approvals as the decision model's, and reads precedent from approval rows, not decision memory. | 3C | |
| [ ] | A scheduled task turn gets only `SCHEDULED_TASK_TOOLS`. Its attempt counter comes from the row. A row is marked fired before its turn runs. | 2H | |
| [ ] | A delegated run gets no MCP tools and no delegation tools. A tool that writes where others can see it needs an `unattended:` grant. `post_merge_review` re-reads the PR and report itself. | 1G, 1H (verify) | Verify half holds: `post_merge_review` is `Confirm::Always` and not offered to scheduled tasks; it re-reads the PR head and the user's own latest report and posts only for a current report whose verdict is `agent`, never one marked `needsVisual`; one toolset reads and posts on one PR, at most once; PR text is fenced under one nonce; `..` paths are refused (`tests/app/verify.rs`: `family::*`, `post_merge_review::*`, `one_review_one_pr::*`, `read_pr_file_for_merge_review::refuses_a_path_that_climbs_out_of_the_repo`). The `unattended:` grant is 1G's. |
| [ ] | `save_heads_down_routine` and `set_heads_down_routine_enabled` are in `ALWAYS_CONFIRM_BUILTIN_TOOLS`, `PASS_REFUSED_TOOLS` and `NEVER_DELEGATABLE`. `create_routine` is a pass approval tool and refuses invisible characters. | 3C | |
| [ ] | A failed or unsure decision model means the old behavior, never a guessed answer. | 1G | |
| [ ] | Google Calendar: no update or delete method on the client, no tool for either. | 1G | |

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
| [ ] | Specialist and routine definitions load only from `~/.yarvis`, never a repo. `read_markdown_dir` opens without blocking, reads only regular files, refuses symlinks and files past the size cap. | 1G, 3C | |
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
| [ ] | Claude Code runs go through `start_claude_run`, never their own spawn: program lookup, directory check, built environment. | 1F | |
| [ ] | Runs pointed at a checkout read no settings files (`--setting-sources ""`) and get `locked_down_settings`: no hooks, no auto-memory, publishing and network denied, Bash in a network-less sandbox, `SECRET_HOME_PATHS` denied in both `Read(…)` and `sandbox.filesystem.denyRead`, built-in plugins off except `cc-plugin-sec-default`. | 1F | |
| [ ] | Permission mode is always set and never self-approving. The only `acceptEdits` run is `start_claude_code_task`, which must also be `restricted`, with file tools only. | 1F, 2H | |
| [ ] | The plugin directory is written fresh for each run. Only files listed in the plugin manifest reach a run. | 1F | |
| [ ] | Cancelling and shutdown kill the process group. The startup sweep kills what a crashed server left, matched by pid and start time. | 1F | |
| [ ] | OpenCode and Pi run under the `sandbox-exec` profile with private `HOME` and config folders, only read tools, and keys only from the harness's secret environment. | 1F | |
| [ ] | The canary checks all of the above against the real CLI. | 1F | |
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
| [ ] | Memory kinds a turn may write exclude the ones jobs author. | 1G | |

## Telegram

| Done | Rule | Owner | Test |
|---|---|---|---|
| [ ] | The chat-id allowlist is read from the secret store only, never from `settings.json`. With OTP off it is the bot's only access check, so an update from a chat not on it is refused. | 2G | |
| [ ] | The OTP gate behaves as the sidecar's does when it is turned on. | 2G | |
