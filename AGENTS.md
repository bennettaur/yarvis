# AGENTS.md

Guidance for AI agents building features in this repo.

## What this is

Yarvis is a personal-assistant desktop app for macOS, built with Tauri v2: an
LLM chat interface with memory, a spoken (STT/TTS) front end to the same agent,
work tracking, PR review, calendar, and workspace/git-worktree management. See
`docs/getting-started.md` for setup and `docs/features/` for the user-facing
feature docs — this file is about working in the codebase.

## Architecture

Three pieces, each with a clean ownership boundary (`docs/client-server.md` has
the design):

- **Thin Tauri app** (`src-tauri/`) — what has to run on the Mac in front of
  you: the window, tray, notifications, global hotkeys, clipboard history and
  alarm takeovers. It starts a bundled `yarvis-server` on loopback (the
  default) or connects to a remote one (`server_link.rs`), keeps its device
  token in the Keychain, and loads the server's origin in its window. That
  origin gets a runtime capability naming only the bridge commands
  (`server_link::BRIDGE_PERMISSIONS`); every app command is listed in
  `build.rs` so nothing else is callable from it. A command added for the page
  goes in both, and never one that changes which server the app talks to.
- **yarvis-server** (`server/crates/yarvis-server/`) — the account, devices,
  events and approvals (in the `yarvis_server` schema of the shared Postgres;
  the URL comes from `YARVIS_DATABASE_URL` or `server.toml`, never Settings),
  secret storage (macOS Keychain, 1Password or its own vault), settings, the
  app schema (`server/crates/yarvis-db`, the `public` schema, migrated with
  sqlx), the app's features (`src/features/`: LLM calls, memory, chat,
  workspaces, PR review, jobs, the optional Telegram remote-control bot and
  the rest, served at `/api/sidecar/api/<path>`, a prefix kept so every
  client keeps working; `docs/rust-port.md` has the conventions), and every PTY
  session: both the Terminal tab's shells and each workspace's agent session
  live in `src/pty/`, independent of the clients that render them, which attach
  over the `/api/pty/{id}` WebSocket (`docs/client-server.md`). The features
  reach them only through `Core` in `src/features/core/mod.rs`, a fixed list of
  narrow methods (`spawn_agent_session`, `resume_agent_session`,
  `spawn_container_agent_session`, `kill_agent_session`,
  `spawn_review_session`, `kill_review_session`, `kill_review_shell`,
  `review_shell_is_running`,
  `send_instruction`, `send_slash_command`, `save_mcp_oauth`,
  `save_github_token`, `harness_run_env`). New ways to act on a session
  belong there, as another narrow method — not as a route that writes to
  a PTY. `harness_run_env` is the one method that hands a secret back to the
  feature code: one Claude Code, OpenCode or Pi harness's kind, program and
  environment, its secret variables included, for a verification run or an
  offloaded coding task. The harness is the one the user set in Settings or
  picked for a run on the Verification tab; the assistant's tools take none, though the runs it
  starts use the Settings one. The values go only into the run's
  environment, never a log or a row, and a harness setting a variable that
  would move what the run may not read (`HOME`, `CLAUDE_CONFIG_DIR`, the
  `XDG_*_HOME` folders, `NODE_OPTIONS`) or change how the harness runs (any `BUN_*`, on
  OpenCode any `OPENCODE_*` but the Zen key `OPENCODE_API_KEY`, and on Pi
  any `PI_*`) is refused. It is an in-process call, so no other process can
  ask for those secrets.
  `spawn_agent_session` can name a saved agent harness by id, never a command,
  and the core refuses one the user hasn't let the assistant start
  (`harness::check_assistant_may_launch`): the id comes from a model that may
  have read it in an issue. `resume_agent_session` skips that check for a
  Claude Code harness, so the startup sweep can bring back a session the user
  started. That makes a resume something only the sweep may start: it needs a
  `ResumeGrant`, which only `find_resumable`
  (`features/workspaces/agent_sessions.rs`) builds, from a hook-verified
  session row, and only when the process was seen in the tab's foreground as
  it registered. That leaves out an agent team's teammate in a tmux pane.
  Never expose it to an agent tool.
- **React frontend** (`src/`) — Vite + TypeScript + Tailwind. Served by
  yarvis-server and talks only to it, on its own origin, with a device token
  (`lib/server.ts`): `core()` (`lib/core.ts`) for what the Rust core did
  (settings, secrets, PTY control), `sidecarFetch` (`lib/api`) for the
  feature routes under `/api/sidecar/api/`, and WebSockets for events and
  terminals. Inside the
  Tauri window, the machine-local commands (clipboard history, window focus,
  ringing an alarm) go to the Tauri bridge instead. See
  `docs/client-server.md`.

Data lives in local **PostgreSQL + pgvector**; small structural settings live
in `~/.yarvis/settings.json` instead. See `docs/development.md`'s "Project
layout" section for a directory-by-directory map of both `src/` and
`server/`. A user-visible behavior change updates the matching page in
`docs/features/` (or `docs/configuration.md` for settings and secrets). Those
pages are also what the in-app `yarvis-guide` specialist answers from:
`features/help/docs.rs` embeds them with `include_str!`, so a new
user-facing page is added to its `DOCS` list too
(`include_every_user_facing_feature_page` catches a missing `docs/features/`
page, not a new top-level one). The guide's prompt
lists every `yarvis://` address by hand; `src/lib/appPlace.test.ts` fails when
a nav or Settings tab is added, renamed or removed without updating it.

## Commands

Run from the repo root unless noted.

```bash
bun install                      # install deps

bun run tauri dev                # full app: builds server/, starts Vite
                                  #   (hot reload; it proxies /api to the
                                  #   server), then the app starts the server
bun run tauri:build              # release bundle, with the server
bun run dev:instance <name>       # a second app beside the primary one; add
                                  #   YARVIS_DATABASE_URL to give it its own DB
bun run dev:server <name>         # a second server + web app with its own
                                  #   database, settings and vault; see
                                  #   docs/development.md
bun run e2e                       # yarvis-server + the built UI in Chromium,
                                  #   signing in with computed TOTP codes, and
                                  #   the Android terminal page's touch gestures;
                                  #   needs `bun run build` and the server
                                  #   built first, TEST_DATABASE_URL and psql
bun run demo                      # screenshots + video of the real UI in
                                  #   Chromium, Rust core mocked; see
                                  #   demo/README.md

bun run test:affected             # the tests your change can reach, in every
                                  #   suite it touches: frontend, server,
                                  #   src-tauri and the Mac app. Use this while
                                  #   working and before a PR. Name a suite to
                                  #   run one (`server`); `--all` runs every
                                  #   test in them. The server's need
                                  #   TEST_DATABASE_URL and cargo-nextest
bun run test                      # every frontend test (src/, happy-dom) +
                                  #   the dev-script tests (scripts/)
bun run review:replay candidates   # run the PR checks again on past PRs, to
                                    #   compare a change to them; see
                                    #   docs/features/review-workspaces.md.
                                    #   `run` costs money: only the user
                                    #   starts one, at its prompt
bun run headsdown:replay run --label x   # the same for heads-down mode, over
                                    #   invented situations with fake tools; see
                                    #   docs/features/heads-down.md
bun run review:triage-eval         # how well the decision model judges a
                                    #   report's tripwires; costs money, so only
                                    #   the user starts one, at its prompt
bun run verify:collect             # facts for a PR's verification report;
                                    #   the /verify-pr skill runs it and
                                    #   verify:report, which posts the report

bun run typecheck                  # frontend tsc --noEmit
bun run build                      # typecheck + vite build (frontend)

bun run check                      # biome lint + format check, whole repo
bun run check:write                # same, auto-fixing what it can

cargo fmt --manifest-path src-tauri/Cargo.toml            # Rust format
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets --no-deps -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --all-targets   # Rust tests
cargo test --manifest-path server/Cargo.toml --all-targets      # the server
                                #   workspace, yarvis-db included (fmt and
                                #   clippy the same way); needs
                                #   TEST_DATABASE_URL, a Postgres with
                                #   pgvector whose role needs CREATEDB, see
                                #   docs/client-server.md
(cd src-tauri && cargo audit)   # Rust advisories — run from src-tauri/ so the
                                #   accepted-advisory list in
                                #   src-tauri/.cargo/audit.toml applies
```

CI (`.github/workflows/ci.yml`) runs all of the above (frontend tests, the
server tests and the e2e against a `pgvector/pgvector:pg16`
service container, the frontend
and `video/` typechecks, biome, `bun audit --prod`, `cargo fmt --check`,
`cargo clippy`, `cargo test`, `cargo audit`). On a pull request
or a push to main the frontend and server jobs run only the tests a change can
reach (`scripts/affected-tests.ts`; `bun run test:affected` does the same
locally), and the Rust and native
app jobs run only when their own folder (`src-tauri/`, `server/`,
`apps/macos/`, `apps/android/`) changed. A nightly run of the same workflow
runs everything. A file that frontend tests read from
disk rather than import is invisible to that selection. Add the test to
`alwaysRun` in `scripts/affected-tests.ts`, or the file to `fullRunOn` if it
affects every test. A server test module in
`tests/app` is selected by its name, so name a new one after its feature
(`factory_steps`); `scripts/affected-server-tests.test.ts` fails otherwise.
Every job in it runs on a read-only `GITHUB_TOKEN` — ci.yml
sets that default itself, so a job that needs to write back to GitHub has to
say so in its own `permissions:` block, where review can see it — and its
actions are pinned to commit SHAs, with the ref they were resolved from in a
trailing comment. `nightly.yml`
and `codeql.yml` follow neither convention yet. No workflow merges a PR.
`signed-approval.yml` checks approvals signed with a hardware key. It runs on
PR comments, as the default branch's copy, checks out no PR code, and may only
set a commit status. Keep it that way, since it holds a credential on a public
repo; see "Signed approvals" in `docs/development.md`. A pre-commit
hook (lefthook, installed via the `prepare` script) runs biome and `cargo fmt`
on staged files. It doesn't run `cargo clippy`; CI does, on Linux. The server's
macOS-only code is linted on macOS only after a merge and in the nightly run, so
run clippy yourself when you change that code.

`.github/workflows/nightly.yml` builds and publishes the `nightly` prerelease.
On macOS it always hands Tauri a signing identity — the `APPLE_SIGNING_IDENTITY`
secret when set, ad-hoc (`-`) otherwise — because macOS rejects a quarantined
bundle with no signature as "damaged", and Tauri skips signing entirely when
given no identity. Notarization runs only when the Apple ID secrets are also
present. A `codesign --verify` step blocks the macOS artifact upload when the
bundle is unsigned or its seal is broken, and `spctl --assess` additionally
fails the build when a Developer ID was expected but the signature silently fell
back to ad-hoc.

## Finishing a pull request

A feature isn't done when the code is written. It's done when its PR has
green CI and a verification report with no unaddressed major findings. On a
PR you opened from this workspace, carry it that far without waiting to be
asked. On anyone else's PR, run `/verify-pr` only when asked; it posts a
report there and leaves the fixes to the author.

1. Before pushing, run the checks for what you touched: `bun run check`,
   `bun run typecheck` and `bun run test:affected` (its server tests need
   `TEST_DATABASE_URL`; see Commands). Leave the full suites to CI's nightly
   run. It doesn't cover `apps/android`: run the Gradle command in its README.
2. Push and open the PR, then wait for CI with `gh pr checks <N> --watch`.
3. If a check fails, read the failure before changing anything:
   `gh run view <run-id> --log-failed`. Then work out whose failure it is:
   - Caused by the PR: fix it, push, and go back to step 2.
   - A test unrelated to the PR's change: check whether it also fails on
     `main` (`gh run list --workflow ci.yml --branch main --event schedule`,
     since only the nightly runs every test) and run that file
     locally, both on its own and in the file order the CI log shows. A test
     that passes locally but fails on CI is usually a stub leaking from an
     earlier file or a fixed delay (see the testing conventions below). Fix it in
     its own commit, so a reviewer can tell it apart from the feature. The
     fix keeps the test checking what it checked: never skip it, delete or
     loosen an assertion, raise a timeout to cover it, or edit CI config. If
     that seems to be the only way, ask. If you can't find the cause, re-run
     the job once with `gh run rerun <run-id> --failed`, and say in the PR's
     description which test failed and that it passed on a re-run.
   - `bun audit` or `cargo audit` reporting a newly published advisory: these
     fail every open PR at once, not only yours. Tell the user which advisory
     and package, and ask before bumping it. The bump belongs in a PR of its
     own unless the feature already touches that dependency.
4. Once every check is green on your own PR, run `/verify-pr <N>`. The skill's
   step 10 fixes what it found and rechecks, up to two rounds. Those fixes
   are new commits, so CI runs again, and `/verify-pr` only stops on a
   check that has already failed, not one still running. Watch the checks on
   the final head too, and go back to step 3 if one fails.
5. Ask wherever `/verify-pr` says to ask; nothing here overrides it.
   Otherwise report the PR link, the CI state and the report's verdict.

## Native apps stay in step with the web UI

`apps/macos` builds nearly every page natively, Settings and the attention
bell included (its README has the list and what's still missing), and opens
the rest, such as first-run setup, in a web view. A change to one of those
pages, or to the API one of them reads, updates the Mac app in the
same PR, so the two never drift: the same features, the same labels and the
same rules. If the Mac side can't be done in that PR, say so in the PR's
description and file an issue for it. `apps/android` is deliberately
smaller (chat with voice, the attention bell, workspaces, terminals, tasks, artifacts, automations, heads-down mode and the factory); a change to
those follows the same rule there. A response change on a `/api/sidecar/api/` route that removes or
renames a field is a change to every client that decodes it, so check `apps/` before making one.
Each app folder's `AGENTS.md` repeats this for agents working only there.

## Conventions

- Package manager is **Bun** everywhere outside `server/` and the native apps.
  Bun is pinned to an exact version in `mise.toml`, in the `bun-version` of each
  workflow in `.github/workflows/` (`signed-approval.yml` keeps its own pin) and
  in the factory's `base.Containerfile`. Bump them together, in their own PR,
  after running the suite on the new version.
- `video/` is a standalone Remotion package for the showcase video, with its
  own `bun.lock`, so the root `bun install` skips it. Its
  scenes import prop-driven components from `src/`, so changing the props of a
  component it uses can break it. The root typecheck doesn't cover it: run
  `bun run typecheck` in `video/`, which CI's `video-typecheck` job also runs.
  The `Demo site` workflow builds its web player into the Pages site at
  `video/`.
- `bun.lock` records no registry: every entry's resolution field stays `""` so
  CI's `--frozen-lockfile` install resolves from the default registry. A machine
  pointed at a private mirror has bun write that mirror's tarball URL into every
  entry it touches, which no other machine can reach — scrub them back to `""`
  before committing (the integrity hashes are unchanged, since a mirror serves
  the registry's own tarballs). The `lockfile-registry` pre-commit job catches
  it. Pin a transitive dependency through root `overrides`, not by adding it to
  `dependencies` — which is what `bun update <pkg>` does when the package
  isn't already a direct dependency.
- Formatting/linting is **Biome** for TS/JS/JSON/CSS; **rustfmt/clippy** for
  Rust. Run `bun run check:write` before committing frontend changes.
- Frontend tests use `bun test` with a happy-dom environment; the preload in
  `src/test/setup.ts` registers the DOM, pins the timezone, and stubs Tauri
  runtime APIs. Component tests stub the feature API client
  (`src/lib/api`) through `src/test/sidecarApi.ts`'s `stubSidecarApi`, and
  clear it with `resetSidecarApi` in `afterAll`, never with their own
  `mock.module` of it: that replaces the module for the whole run, so a
  partial stub breaks whichever file loads next. Every module more than one
  suite stubs works the same way, registered once in `src/test/` with
  `passThrough.ts`: `lib/pr/api` (`prApi.ts`), `lib/pr/cache` (`prFiles.ts`),
  `lib/workspaces` (`workspacesApi.ts`), `lib/pty` (`ptyApi.ts`), `lib/repos`
  (`reposApi.ts`) and `lib/alarms` (`alarmFixture.ts`). Each has a `stub…`
  function and a `reset…` for the suite's `afterAll`, and
  `src/test/passThrough.test.ts` fails when a suite mocks one of them itself or
  never resets. A module a second suite starts stubbing gets the same
  treatment. A `spyOn` restored in `afterAll` is fine too, since it ends with
  the file. This is the most common cause of a test that fails on
  CI and passes locally: CI lists the test files in a different order than a
  Mac does, so a leaked stub reaches different files there. To reproduce, run
  `bun test` with the files in the order the CI log's groups show. They render with
  `src/test/render.tsx`'s `renderToHtml`.
- Server tests that touch storage hit a real Postgres. `Api::new()` in
  `server/crates/yarvis-server/tests/common/features.rs` is the pattern: each
  test gets a fresh, migrated database, cloned from a template and dropped
  when the test ends (`yarvis_db::testing::cloned_database`), and a device
  holding every scope, and sends requests where clients send them
  (`/api/sidecar/api/...`). The clone isn't the database
  `TEST_DATABASE_URL` names, so a second connection to it takes the pool's own
  `connect_options()`. A test that runs migrations, or opens several stores or
  the binary on one schema, uses `new_schema()`, which is in
  `TEST_DATABASE_URL`. Anything stored in
  `settings.json` is not in Postgres, so a fresh database doesn't reset it:
  `yarvis_server::testing::state` gives each test its own `settings.json` in
  a temp folder, so a test never writes the user's real one.
- Tests wait on the thing they assert, never on a fixed delay. CI runners are
  slower than a dev Mac, so a delay that is long enough locally can be too
  short there. After a click or a fetch, use `waitFor` from
  `src/test/render.tsx` (frontend) or `until` in
  `server/crates/yarvis-server/tests/common/mod.rs` (server), with a condition
  naming what should have happened. Before a test ends, also wait for any
  request it started, such as the refetch after a mutation: one that lands
  after `afterAll` restores a spy reaches the real client and fails a test
  that has nothing to do with it.
- A fake process writes any file a test polls for under a temp name, then
  `mv`s it into place. The shell creates the file before writing to it, so a
  test that waits only for the file to exist can read it empty.
- Secrets (provider API keys, tokens) are entered in the app's
  Settings screen and stored in a single item — never in env files or
  committed anywhere. Which store holds that item (the macOS Keychain, a
  1Password Secure Note reached through the `op` CLI, or the server's own
  vault) is `server/crates/yarvis-server/src/secret_store/`'s only job;
  `secret_blob.rs` owns what the item contains and nothing downstream knows
  the difference. The invariant that buys is stated in `secret_blob.rs`'s
  module doc and is the thing to preserve: because every write is a
  read-modify-write of that one shared blob, a read that *fails* must never
  look like an empty store, so `SecretBlob::read_root` is fallible and no
  caller writes on an error. For the same reason two writes must never
  overlap, or the second drops the first's change: every write holds
  `SecretBlob::lock_for_write` from the read to the write, usually through
  `SecretBlob::update_root` (or `update_subtree`, or `update_root_locked` /
  `update_subtree_locked` for a caller that already holds the guard) — a mutex
  within the process plus `secrets.lock` beside `settings.json`, since
  instances share the item. `write_root_to` takes that lock's guard, so a
  write without it doesn't compile. Historical migrations off the Keychain
  (`settings.rs`'s legacy non-secret values, `embeddings_secrets.rs`'s
  standalone item) are pinned to the Keychain rather than routed through the
  choice: they are about what a past build wrote there. Non-secret
  configuration the user is expected to change from the UI goes in
  `settings.rs`'s `~/.yarvis/settings.json` instead, whether the server
  enforces it directly (the PTY session cap, the workspace agent) or a feature
  just reads it when it runs (Azure DevOps/JIRA/Telegram configuration) — a
  value only belongs in the secrets blob if it's actually a credential *or* an
  authorization boundary: the Telegram chat-id allowlist isn't a credential,
  but with OTP off by default it's the bot's only access-control check, so it
  stays in the blob (`telegram_allowed_chat_ids`) rather than becoming a
  plain, freely-editable setting. `YARVIS_WORKSPACES_ROOT` and similar stay
  env vars, since they're set once per machine rather than edited from the
  UI. Small, rarely-changing structural config — custom LLM providers, the
  model catalogue, MCP servers, voice/embeddings/work-in-progress/GitHub-PR/job
  settings — lives in that same `~/.yarvis/settings.json` too, one top-level
  key per module. The module reads and writes its key through yarvis-server's
  `SettingsStore` section API (`settings.rs`, `docs/rust-port.md`), and
  the frontend reaches it through the module's `/api/sidecar/api/...` routes.
  Everything else the features own — actual data (chat history,
  memories, workspaces, PR/issue caches) — lives in Postgres.
- Several instances of the app can run at once (`bun run dev:instance`), sharing
  one Keychain item, the same `~/.yarvis/settings.json`, and, unless told
  otherwise, one database. Anything singular to the machine or to that shared
  database — a global hotkey, a poll loop, a resume-on-startup sweep — belongs
  behind `instance.rs`, which decides who owns it, rather than being started
  unconditionally. Per-instance state that Tauri already keys by bundle
  identifier (the app data dir, the single-instance socket) needs nothing.
- Work that must finish regardless of what the UI is doing belongs in the
  server, not in a React effect. An issue's "Start work" is the worked example:
  the route answers as soon as the workspace exists and the rest — provisioning,
  seeding `.yarvis/brief.md`, launching the agent session on the ticket —
  runs in the background there. The frontend starts nothing and resumes nothing;
  it opens a workspace and attaches to whatever session is present.
- Agent tools that read a pull request's code go through the `PrCodeSource`
  trait in `features/pr/source.rs`, never a provider client directly —
  the tools in `code_tools.rs` are written once and GitHub/Azure each supply an
  implementation. A capability one provider lacks resolves to `None` so the
  caller can say so, rather than failing.
- A GitHub client is built with `create_github_client(config, token)`
  (`yarvis-forge`), the only way to build one, and the Calendar client takes
  its endpoints from the `Google` state (`features/google.rs`). That is where
  the demo's endpoint overrides apply, so a client pointed anywhere else would
  send the demo's placeholder token, or a dev's real one, to the real
  service. The overrides themselves are read by `src/endpoints.rs` and
  accepted only for loopback URLs.
- Stacked pull requests have two sources and neither is optional: the CLI
  decides membership, the API decides each layer's status, and either being
  absent degrades rather than fails. `features/workspaces/stack.rs` explains
  why and does the reconciling. Merging is CLI-only, so it exists only where a
  worktree does.
- What models a provider offers is data, not code: `yarvis-llm`'s `catalog.rs` holds the
  bundled defaults and the capability tags (`chat`, `stt`, `tts`, `vision`,
  `embed`, `decision`, `reasoning`), and entries in `~/.yarvis/settings.json`'s `providerModels` section
  take a provider's catalogue over the moment the user saves one — no database
  needed, so custom providers and the model catalogue work even without
  Postgres configured. Surfaces ask for the capability they need rather than
  filtering names — `available_providers(ctx, Some(ModelCapability::Chat))`
  (`yarvis-llm`'s `registry.rs`) — so a text-to-speech
  model can be listed without becoming something to think with. A new provider
  adds its defaults there, not a fresh array beside them. A custom provider's
  own tagged model list is its default catalogue in the same way. A model choice
  can carry an effort level: `resolve_model(ctx, provider, model, effort)`
  bakes it into the returned model and drops it unless the catalogue tags that
  model `reasoning`, so a surface with a model picker passes its saved
  `ModelSelection.effort` through rather than deciding per provider.
- A gateway that speaks the OpenAI Responses API loosely, LiteLLM especially,
  is fixed at the provider boundary in `yarvis-llm`'s
  `providers/openai_responses.rs`, never at each caller. Custom
  `openai` providers send `store: false`, because LiteLLM can't resolve an
  `item_reference` for a non-OpenAI model, so a tool loop replays reasoning
  inline instead.
- Speech backends sit behind the `SpeechClient` enum in
  `features/voice/speech.rs`, resolved by `voice/providers.rs` the same way
  `yarvis-llm`'s `registry.rs` resolves chat models — built-ins keep a bare id, user
  providers keep the `custom:<id>` namespace. Gemini is the odd one: it has no
  audio endpoints, so `GeminiSpeech` drives both halves through
  `generateContent` and wraps the headerless PCM it gets back in a WAV header.
- Spoken chat is a capability of the chat surfaces, not a surface of its own:
  `src/lib/useVoice.ts` (`ui/voice/VoiceSession.kt` on Android) wraps speech around a thread the caller already owns,
  taking that surface's `send` and watching the reply text it is already
  accumulating. A spoken turn therefore uses whatever provider/model that chat
  is set to. Which speech backends to use lives in `~/.yarvis/settings.json`
  (`features/voice/config.rs`), not in the frontend, because the Telegram bot
  runs in the server and needs the same settings (#226).
  The Voice page (`src/components/voice/`) is for setting voice up, not for
  talking: it runs the local mlx-audio server, keeps saved voices and their
  cloning clips, and has a studio for hearing text in several voices. The
  server owns the speech server process (`voice/server.rs`). Only one can
  listen on a port, so only the instance that started it may stop it; who
  started it is recorded per instance beside `settings.json`, with the
  process's start time so a reused pid isn't adopted. Starting it unasked and
  restarting it after a crash is `voice/autostart.rs`'s supervisor, on the
  instance with background workers, and it never undoes the user's Stop.
  The turn detector for continuous mode and auto-stop
  (`voice/turn_detector.rs`) is different: Silero VAD plus smart-turn
  in a Python script embedded in the server
  (`server/crates/yarvis-server/assets/voice/turn_server.py`) and run with
  `uv run --script`. Each server starts its own on a port the OS picks, so
  there is nothing to share or adopt. It exits when its stdin closes, which
  covers a server killed without warning. The page streams 16 kHz PCM to it
  over yarvis-server's `/api/voice/turn-detector/socket`, which relays in
  process (`voice/socket.rs`) to the detector's loopback websocket with a
  per-start token that never leaves the server. A
  saved voice's clip is sent as a file path only to a provider on loopback;
  anywhere else gets the audio, since the path names the user's home folder.
- A custom provider's errors leave the client that sent its credentials with the
  saved key and header values replaced (`yarvis-llm`'s `scrub.rs`), since
  `redact_secrets` only knows common shapes. `resolve_model` covers chat models.
  A client that sends those credentials any other way scrubs its own errors.
- Outbound calls to a URL the server doesn't fully trust — speech providers,
  Ollama decision calls, web search, URL ingest, `read_web_page` — go through `yarvis-llm`,
  never a bare HTTP client. Both paths re-run the SSRF guard on every redirect
  hop rather than only the first, since following a redirect unchecked would
  hand a custom provider's own auth headers to whatever host it named.
  A page nobody vetted (URL ingest, `read_web_page`) is fetched with
  `get_untrusted` (`untrusted.rs`). It resolves names through `SafeResolver`,
  which refuses a name with any private address, so the address checked is the
  address connected to; checking first and resolving again leaves a
  DNS-rebinding host room to answer differently. A redirect to another origin
  keeps only headers that say nothing about who is asking. A call that carries
  a provider's credentials or a private body (speech providers, web search,
  Ollama and the decision model's review, which carries the conversation) goes through
  `guarded.rs` instead. It refuses a redirect to another origin, since a
  redirect replays the body and every custom header, and holds each hop to the
  same static check the provider's base URL got when saved rather than a
  stricter one. Both skip an HTTP proxy set in the environment, and both put
  one deadline on the whole redirect chain.
- What a surface can do without asking depends on whether the user proof-read
  the turn. `ChatMessageMetadata.source` records where it came from, and
  `run_agent_turn` uses it: a `voice` turn puts the tools in
  `chat/destructive_tools.rs` behind the same approval prompt MCP tools use,
  because a transcript can be misheard or picked up from the room. A `browser`
  turn (the Chrome side panel) does the same: it was typed, but it carries the
  open tab's page-written title and selection on every turn. A surface
  that can't prompt gets those tools dropped rather than run unattended —
  silently doing the irreversible thing is the one unacceptable outcome. A
  `scheduled-task` turn (below) is unreviewed in the same way.
- Secrets flow one way — the webview writes them to the secret store, and the
  feature code reads the item when it needs a value (`secret_blob.rs`, through
  a short-lived cache that a write updates). MCP OAuth tokens are the main
  exception, because an authorization server refreshes them on its own schedule
  and a refresh must be durable on its own. They travel back the
  other way through `Core::save_mcp_oauth`, which is scoped so it
  can only write the `oauth` subtree of one server's Keychain entry. The GitHub
  sign-in (`yarvis-forge`'s `github/device_flow.rs`, served by
  `features/github/auth_routes.rs`) is the other: the device flow
  runs in the server so the token never passes through the webview, which
  never reads a secret back. The token lands in the same `github_token` key a pasted token
  uses, so the rest of the app can't tell them apart. `Core::save_github_token` can
  write that key and nothing else. Anything else that wants to write a secret
  from the feature code owes the same narrowing — or, better, belongs in Postgres
  like the Google Calendar tokens.
- `features/mcp/` is the MCP *client* (servers Yarvis connects out to);
  `features/mcp_server/` is the MCP endpoint Yarvis *serves*. A tool exposed
  over that endpoint is reached by outside clients holding only the scoped
  `YARVIS_MCP_TOKEN`, so it must be one that token is meant to grant — the
  endpoint deliberately sits outside the device-token wall, on the session
  listener (`src/session_listener.rs`) like attention-ingest.
  It grants the memory tools, the user's own tasks and, for a session whose `.mcp.json` names its
  workspace, listing and resolving that workspace's review comments and
  `link_pull_request`. The header is not a boundary, so `add_worktree` also
  needs one of that workspace's terminals' session tokens (`question_origin`).
  Even then it may only check out a branch not yet in the clone, inside that
  workspace's folder, and widen the sandbox to that one branch
  (`add_extra_worktree`), since the token is no boundary against a same-user
  process. `link_pull_request` asks for no token because what it can do is
  narrow: add an existing, non-fork PR of one of that workspace's own repos,
  up to `MAX_AGENT_LINKED_PRS` per repo. A linked PR shows in the workspace,
  holds its merges for heads-down feedback, is re-read on the user's provider
  rate limit, and can make the workspace the one **Start workspace** opens for
  that PR when no workspace has it on its own branch. One whose branch the
  workspace has checked out also gets a report started (`session_review/attach.rs`),
  which runs none of the PR's code and stops for the user where a report the
  assistant starts would. It can't remove a PR,
  bring back one the user unlinked (`relink` is the user route's alone), or
  make a PR count as on the workspace's branch, which archive's branch
  deletion and routing trust. `track_current_branch` can change that branch,
  so it needs a terminal's token like `add_worktree`: it moves the row to the
  branch git reports checked out in the repo's own worktree, never a name the
  caller gives, refuses the base, default and other workspaces' branches
  (`track_branch.rs`), and unlinks the previous branch's PRs, which is the one
  way an agent removes a linked PR (one the user unlinked stays). From an
  agent it also takes only a branch stacked on the tracked one that no
  workspace row, archived or not, has named (`assert_agent_may_track`), since
  `add_worktree` never hands an agent an existing local branch.
  `review_changes` and `answer_finding` ask for no token either. A review
  spends the user's model budget on a commit already in one of that
  workspace's worktrees, publishes nothing, and one runs per commit and
  description. It fetches the commit from the session's clone into the review
  clone after `refusal`, and its finding text goes back fenced. `holdsPush` is
  advice the session follows, not a gate. For a high finding, Yarvis checks
  only that the question named is the workspace's and answered.
  `get_failed_ci_log` asks for no token either:
  it only reads, and only the failing checks' logs of a PR in one of that
  workspace's own GitHub repos, redacted and fenced. Bodies
  with `source = 'user'` go out unfenced, the one exception to the rule below,
  because the user wrote them. Any other source (a verification finding the
  user chose to add) is fenced there and kept out of the event log; a new
  writer gets a source of its own rather than `user`.
  Any caller also gets the `offload_*` tools (`features/offload/`), which
  queue a task for the `offload-agent` specialist, a read-only delegated run,
  and hand its answer back fenced. A task is scoped to the workspace the
  header names, which is convenience, not a boundary: the agent reads every
  workspace and memory, so the bare MCP token now reaches those reads too.
  Since the token's holder writes the task, a run refuses an `offload-agent`
  file with an `unattended` grant. A `harness` task instead runs the
  Settings harness headless (`offload/harness.rs`), with the user's own
  config and every tool allowed, like the session that sent it. That is
  deliberate: what keeps it from the session's work is the worktree, added
  through `add_extra_worktree` (so only a proven terminal can queue one, and
  never an app or locked builder's) on a branch no other live task holds. The
  one thing it is refused is merging a PR past branch rules
  (`REFUSED_COMMANDS`, added to the user's config as Claude Code deny rules
  and OpenCode policies). That is a guard on what a task does by itself, not
  a boundary, since it has the user's GitHub login. The
  harness's process is recorded on the task's row, and a later task on the
  branch, an archive and the sweep after a crash all see it ended before they
  touch the worktree. The queue is one table for the whole
  database, claimed under an advisory lock so instances share
  `offload.maxConcurrent`, and a heartbeat both keeps a claim alive and
  carries a cancel sent through another instance.
  The agent terminal of a live factory step (`features/factory/`) also gets
  the `factory_*` tools; its step comes from the session token, never the
  model. While its run is in flight, step or no step,
  `HIDDEN_FROM_FACTORY_STEPS` takes away the memory and task writes, the
  blocking asks and the offload tools from the terminals of the run's
  workspaces, and on a repo not known to be private `recall`,
  `list_memories`, `lookup_entity` and `list_tasks` go too, since a ticket can be
  written by anyone. The text those tools show the agent lives in
  `factory/protocol.rs`. Answers to a factory request are routed on the
  purpose the app filed it with, never on an option's label, and a session
  can't offer the app's own labels. A run's planner works in a planning
  workspace whose `denied_tools` put Bash, the edit tools and the web tools
  in its settings' `permissions.deny` (a planner on another harness has only
  its brief), and the factory never reads a PR or commit from it
  (`factory/refine.rs`). The criteria checker that reviews the planner's
  criteria is a `start_claude_run` run in that checkout with `--tools`
  limited to Read, Grep and Glob, `restricted`, and no MCP servers, and has
  no session or factory tools (`factory/criteria_review/`). Its safety flag
  sends the criteria to the user at gate A whatever the line says. The PR
  reviewer (`factory/pr_review/`) is a fan-out run held to the same tools, but
  never in the builder's live checkout. Blind readers (`blind_side.rs`, shared
  with the verification report) first list what the code does, from a copy with
  no comments or docs and no ticket or PR text. `pr_review/ledger.rs` makes a
  finding of what the reviewer can't tie to a criterion or to a quote from the
  ticket or the user. It checks that quote in code and keeps the whole sentence
  it came from, so never add anything the builder can write to `UserWords`.
  The one exception is an option the builder offered, once the user picks it:
  they saw it and chose it. The question itself is only shown as context. A
  pass whose readers left something out goes to the user. The reviewer reads an export (`git archive`, links removed)
  of the PR head GitHub reports, plus the diff and changed-file list beside
  it. All of that git (`pr_review/snapshot.rs`) runs on a bare repo the
  server keeps per repo beside `settings.json` (`factory/snapshots/`),
  fetched from the remote: reviewer snapshots never read the shared object
  store, which every workspace session can write and git doesn't re-hash.
  That repo is in no sandbox grant and no workspace folder, borrows no
  objects, and is read with `--git-dir`, `--bare` and the empty tree as
  attribute source. The review runs only after `check_before_write` finds
  nothing on the build's checkout, and only for a PR whose base is the
  run's branch. A pass is checked against GitHub's head and base again
  before the hand-off, and a head or base that changes while the PR ships
  asks the user. Its findings reach the builder fenced, as the
  reviewer's words. Its safety flag, or the app's own from the files the PR
  touches (`pr_review/floor.rs`), sends the PR to the user whatever the
  verdict. A passed PR goes to a ship stream the factory opens itself
  (`factory/ship.rs`), with `factory`-sourced links. Heads-down never counts
  those as work the user handed over, and `heads_down/policy.rs` makes it
  ask before acting on a PR only the factory linked. The PR stays a draft
  and the user merges it, unless the line merges its own PRs
  (`factory/auto_merge.rs`): then the engine merges as the user, only the
  commit a clean review read (never one the review sent to the user), and
  only once a check passed, none failed and GitHub reports the merge clean.
  A repo in Azure DevOps takes the same path, except that the engine never
  merges there. Whatever differs by provider goes in `factory/forge.rs`.
  On a repo that builds as the yarvis GitHub App
  (`factory/app_identity/`) there is no ship stream: the engine publishes
  the builder's commits as the bot, read from a bare repo it keeps per ticket
  (`factory/quarantine/`, filled from the clone through `upload-pack` so
  every object is hashed again, or for a container run from the snapshot
  repo and the builder's checked bundle, as below), the same reviewer
  reads them, and a
  pass asks the user to approve the commit the review passed, which must be
  the one the engine published. Only that approval, submitted from Yarvis,
  lets the engine merge through the app, and only once a check passed on the
  approved commit, none failed or is pending, GitHub reports the merge
  clean, and the base branch has required status checks.
  How a build workspace's agent session launches (the user's own, an app
  builder, or a locked one) is read from the database on every start and
  resume, whoever starts it (`app_identity::workspace_factory_builder`), and
  an isolation this build can't launch refuses the start. A locked
  builder loads no settings file from the workspace, which it can write:
  `yarvis_workspace_settings` (`workspaces/claude_settings.rs`) puts
  Yarvis's hooks and grants in its own settings file at each start, so a
  hook or grant added there reaches it too. It starts with no login shell, from an
  empty folder of the server's (`pty/locked.rs`), since a shell's startup
  and prompt act on the folder they open in, outside any sandbox. Its
  Claude Code keeps its own temp files in a folder beside its settings
  (`CLAUDE_CODE_TMPDIR`), which is what lets its commands be denied what
  other sessions keep in the shared `/private/tmp/claude-<uid>`
  (`OTHER_SESSIONS_TMP`): without it, its own command output lands there and
  every command fails. A locked
  builder's sandbox blocks loopback, so its `gh` reaches the session
  listener through a Unix socket of its own (`pty/gh_socket.rs`), the one
  socket its sandbox allows. It serves only `/ingest/github-read`, only for
  that session's key, and forwards only the listed headers; a new route or
  header there owes the same narrowing.
  The chat assistant's own `factory_*` tools (`factory/tools.rs`) are a
  built-in family, not MCP tools. Queueing, answering, abandoning, notes and
  pausing are `Confirm::Always`, since a gate is the user's decision, and
  reordering is in the destructive set. Answering, abandoning and
  `factory_tell_run` are in `PASS_REFUSED_TOOLS` and `NEVER_DELEGATABLE`: a
  note is typed into a session that acts with its own permissions. Queueing
  and pausing are pass-refused too. A note goes in through `send_to_session`
  with an app lead-in, only to a refine or build step with no request open,
  under the run lock, and reaches later steps fenced as the user's words
  (`factory/notes.rs`). Notes count as read only once a send got through or
  the step they briefed started. What the tools read back from a run is
  fenced.
  A line's feeder (`factory/feeder.rs`) queues issues with no model
  involved, under static trust rules: authors by numeric id; no edit,
  rename or required label by anyone else; no transferred or converted
  issue (GraphQL's edit history and timeline, failing closed when it can't
  read all of it); and not opened or edited by an unwatched turn through
  `create_repo_issue` or `update_repo_issue`, which record origins by repo
  id in `factory_created_issues` and `factory_issue_edits`
  (`factory/created_issues.rs`), keeping the least trusted. A chat call is
  trusted only when the user confirmed it or the turn read nothing
  untrusted, and both tools ask before a chat call on a feeder repo. An
  untrusted create writes a pending row first; an
  untrusted edit is recorded before it is made, and not made when the
  record fails. The feeder copies the text it checked, never re-reads it
  (Queue again on a fed run re-queues that copy), never feeds an issue that
  had a run on the line, and does nothing while the factory is paused. The
  real control is the `fed_confirm` request: a line that confirms fed
  tickets holds each one (`awaiting_confirm`) behind it, filed in the
  enqueue's transaction and re-filed for any waiting run that lacks one,
  and a line may turn it off only with a label filter. Its Start is
  accepted only from the Factory page (`AnswerVia::FactoryPage`). Records
  match every registered row with the repo's owner and name
  (`SameRepo`) and GitHub's repo id; a chat turn reads its feeder repos once
  (`ToolDeps::feeder_repos`), since a confirm check can't reach the database,
  and a call on a repo fed since counts as unconfirmed. A lost create is
  looked for by title, and otherwise holds issues with that title for a week. Fed briefs leave out
  the issue URL and say the live issue is untrusted (`protocol::ticket_heading`).
  A shaping run (`factory/shaping/`) is a session the user drives, in a
  workspace with no repos, so it keeps their own settings, MCP servers and
  approvals and gets no `factory_*` tools. The one thing added is a pair of
  hooks (`shaping/web_fetch.rs`), written for workspaces with `shaping` set:
  one keeps the URLs the user typed, the other lets WebFetch open those,
  refuses private addresses and asks about the rest. Claude Code runs a tool
  whose hook failed, so that command prints "ask" itself when the server
  doesn't answer. Archiving the workspace copies the requirements to the
  run first (`keep_doc`), and an error there stops the archive. The run ends
  once the folder is gone.
  Accepting its plan (`shaping/plan.rs`) is the only way from there into a
  build: the page sends back a hash of the files it showed, and the plan gets
  one run with `criteria_accepted` set and a ticket per repo. Refine and the checker still run on it,
  but can't change its criteria, and gate A opens only when the checker objects
  or wants a person to look.
  A run (`factory_runs`) holds one ticket (`factory_tickets`) per repo. When
  the work is too big for one PR, breakdown (`factory/breakdown.rs`) replaces
  those at gate B with numbered tickets, which may share a repo, so never find
  a ticket by its repo. The planner names the approved criteria each ticket
  covers by number, so a split can't reword them, and a brief says the user
  approved every criterion only when they passed both gates. A ticket waits in
  `claim_build_start` for one it depends on to merge, and while one that may
  change the same files is under way. Once several tickets have all merged, the
  final check (`factory/integration.rs`) reads an export of each repo's base
  branch, and gate C can add tickets for what it found, so a run whose tickets
  have all merged isn't over until its own status says so. The run owns the
  planning, gates A to C, pausing and cancelling. Everything about one PR belongs to a ticket: criteria, repo privacy, workspace, commits, approval
  and merge, and the steps, requests and events that name it. `FactoryRun` is
  a run seen from one of its tickets, so code past the planning takes a ticket id
  (`get_ticket_run`) and never writes `WHERE run_id = $1` to a ticket's
  columns. A build session is bound to its ticket's repo, and an approval to
  its ticket's published commit. A planner reads every repo of its run, so its
  run counts as private only when they all are. Containers, quarantine repos
  and private refs are named by `FactoryRun::build_key`, which is the run's id
  for its first ticket.
  The container runtime (`factory/containers/`) starts every program,
  `container` included, through `ContainerRunner`, as argv and never a
  shell line. It builds the base image (`base.Containerfile`, embedded,
  with the host's Claude Code version, which must be a plain `x.y.z`) and
  a layer per repo from a link-free export of its default branch in the
  snapshot repo, bind-mounted rather than copied in, each tagged by a hash
  of what went into it. A build claims its `factory_container_images` row
  (a layer only once its base is ready) and refreshes the claim between
  steps, so one runs per image across instances. Its stored output is
  redacted and served only to the admin scope. A container builder reaches
  Yarvis only through the bridge (`server/crates/yarvis-bridge`, built into
  the base image from source, and `containers/bridge.rs`): a pipe over
  `container exec -i` into a VM with no network. The host end treats it as
  hostile, adds the build terminal's tokens and the line's model credential
  itself, so neither is in the container, and allows only a fixed list of
  session routes, the Messages API and `CONNECT` to the package registries
  with the TLS server name held to the host. npm's registry, whose uploads
  share its host, is answered by the bridge itself (`host/read_only.rs`)
  with a certificate from a per-process CA name-constrained to that host,
  and only body-less `GET` and `HEAD` go on. A locked builder's commands
  use the same proxy on loopback (`pty/egress_proxy.rs`) as both its
  `httpProxyPort` and its `socksProxyPort`, since Claude Code's own SOCKS
  proxy would tunnel to npm unread. On a keyed line it parses each
  Messages body as it streams (`host/inspect.rs`) and refuses anything that
  makes Anthropic fetch for the builder (URL or file sources, server tools,
  MCP servers), since that would carry the repo out on the user's key;
  `anthropic-beta` is held to what the pinned Claude Code sends. The
  container end runs as its own user, not the builder. `Cargo.image.lock`
  is the workspace lock cut to the bridge, and a test fails when they
  drift.
  Each ticket built that way gets its own container (`containers/builder.rs`,
  started by `containers/launch.rs`), with `--network none` and an init
  that reaps. Its idle process runs as root, by absolute path with only
  the system folders in `PATH` (the image's `PATH` is the same; the
  builder's toolchain folders, which it can write, go only in its own
  execs and the layer's setup script), and every exec names its own
  numeric user and `PATH`, so ending a session or a bridge kills that
  user's processes in the container with one `kill -1`
  (`builder::kill_user`), done whenever the host ends or replaces one,
  since killing `container exec` on the host leaves the command running
  there. Every other command in it runs under a deadline inside the
  container too.
  The session is `Core::spawn_container_agent_session`: `container exec`
  by absolute path, as the PTY's own child with no shell and only the
  bridge's placeholder environment (`containers/session.rs`). Its
  foreground check is weaker, since the host sees only `container exec`.
  Its workspace has `code_in_container`, set only by the engine at create:
  it keeps the repo row for the branch and PRs but has no checkout, so
  provisioning, the integrity checks, archive's teardown, the worktree
  routes, `add_extra_worktree` (and `add_worktree`, left off its MCP tool
  list), the host settings and `.mcp.json` writers and host sessions all
  skip or refuse it. Its agent tab's stop is recorded
  (`container_session_stopped_at`), so the keep-alive leaves it and a
  recovery already under way starts no session, and its Start hands the
  run back to the keep-alive's recovery (`launch::user_stopped` and
  `user_resumed`). The tick keeps a build going (`launch::keep_alive`):
  only the instance that started it (`factory_tickets.builder_instance`)
  restarts a stopped container, a dead bridge or session, or recreates a
  missing container from the last published commit, at most three times
  an hour.
  Git crosses only as bundles. A container run's
  publish reads nothing from the clone: the base and the published head
  come from the snapshot repo, and the builder's work from a bundle it
  writes. The server checks that bundle before git opens it
  (`containers/bundle.rs`): one ref, the run's branch, and no prerequisite
  outside the quarantine repo's base or published history. Then come
  `git bundle verify`, a fetch with `fsckObjects` on and `.git`, `.` and
  `..` tree entries as errors, and `git fsck --strict` after it.
  Treat everything a container prints, its exit status included, as the
  builder's word. The factory's tick removes a container once its ticket
  ends, its workspace is archived or it belongs to no ticket
  (`containers/reconcile.rs`), after copying its transcripts out of a
  running one into a capped archive that is never unpacked. It touches
  only containers labelled with this database's id (a database restored
  from another's dump shares it), and another instance's in-flight
  containers only once that instance's heartbeat, which every instance
  writes each minute, is a day old (for an instance never seen, once the
  container is a day old).
- Anything an outside party can influence — file contents, diffs, PR titles,
  recalled memories — enters a prompt as data, not instruction: fenced in
  per-request nonce tags (see `features/pr/ask.rs`) with the system prompt
  telling the model to treat it as reference material. A path or query a *model*
  chooses is untrusted input too: `features/pr/code_tools.rs` refuses `..`
  segments and search qualifiers before they reach a provider client.
- A path naming a file *inside a worktree* becomes a filesystem path only through
  `resolve_in_worktree` in `features/workspaces/files.rs`, never through a
  bare `worktree_path.join(path)`. Refusing `..` is not enough there: a symlink
  inside the worktree leaves it just as effectively, so containment is checked
  against the realpath, and any resolved path with a `.git` segment is refused
  — a worktree's `.git` is a regular file whose `gitdir:` line decides which
  hooks and config the next git command runs, and a submodule's is the same.
  That test belongs on the resolved path and on every segment, case-insensitively:
  a symlink to `.git`, a nested one, and `.GIT` on a case-insensitive filesystem
  all reach the same file. A *write* additionally carries the hash the caller
  read, is refused on a mismatch, and goes through a single file descriptor — the
  worktree is shared with a live agent session, so an unconditional write drops
  whatever it did, and re-opening by path invites the leaf to be swapped
  underneath. Anything new that reaches into a worktree owes all of this. Which
  worktree is itself a client choice — the right column can read any worktree an
  agent added inside the workspace folder — so a worktree path from a request
  is used only after `resolve_worktree` in `workspaces/worktrees.rs` matches it
  against a fresh `git worktree list` of that repo's clone, and what is used is
  git's path, not the caller's.
- A workspace session's sandbox can write part of its repo's shared clone, so
  the clone's git data is not trusted either. `workspaces/sandbox_paths.rs` grants only
  what that workspace's own commits need and denies what decides which program
  git runs or what other workspaces see (config, hooks, submodule git folders,
  `commondir`, replace refs, packed refs, tags). Claude Code's sandbox also
  refuses writes to a worktree's existing `.git` file, which is what keeps a
  session from pointing the worktree at a git folder of its own; nothing in
  Yarvis enforces that. Three rules follow:
  - Every git the server starts, `gh` included, runs with `hardened_git_env`
    from `yarvis-git`'s `runner.rs`. It switches off a short, named list of settings (the
    fsmonitor and submodule recursion a staged fake submodule would use, and
    replace refs), and command-scope config reaches the git processes started
    for submodules. It is not a general barrier: a repo whose config an
    attacker could write would still get its other settings honoured. Anything
    new that spawns git outside `default_git_runner` owes the same env, and
    status and diff calls also pass `--ignore-submodules=all`
    (`changed_submodules_between` lists submodules, so it can't).
  - A remote-tracking ref is always named in full (`remote_ref`), because a
    short `origin/main` resolves a tag or a local branch of that name first.
  - Yarvis never runs git on a clone or worktree whose git data holds a
    symlink: `default_git_runner` and `GhRunner` call `symlink_refusal` first,
    because the server's git runs outside the sandbox and would write through
    a link a session planted (moving another workspace's branch, or
    overwriting one of the user's files). Anything new that spawns git owes the
    same call. It is checked right before each command, so a session that is
    still running can still plant one in between; the narrow grants in
    `sandbox_paths.rs` (only the leaves of the refs of the workspace's own and
    added worktrees, never a folder in `refs`) are what keep it from making
    directory links there at all.
  - The object store is the accepted gap. A session has to write it to commit,
    so it can also overwrite an object every workspace on the repo shares, and
    git doesn't re-hash an object when it checks it out. Nothing here detects
    that short of `git fsck`, and `docs/features/workspaces.md` says so.
  - `workspaces/integrity.rs` is best-effort detection of the traces such a session
    leaves, for the user's own terminal, which nothing in Yarvis hardens.
    Yarvis refuses to merge or push for a workspace while any are there, and
    the check run right before (`check_before_write`) fails closed. It is not
    what protects Yarvis's own git: a running session can act between a check
    and the command that follows it.
- Text a *model* composes that will be typed into another agent's prompt is the
  sharpest form of that, since the receiving agent acts on it with its own
  permissions. `Core::send_instruction` and `Core::send_slash_command` are the
  typed paths, and the channel below is the only other.
  `send_instruction` is guarded on both sides: the server's `prepare_instruction`
  (`src/pty/guards.rs`)
  turns the control characters that would submit early into spaces and rejects
  an instruction opening with a character the agent reads as a command (`!` is
  bash mode, `/` a slash command, `#` a memory write, `@` a file mention),
  `foreground_is_agent` refuses to type at all unless the agent the session was
  launched with (its harness, `server/crates/yarvis-server/src/harness.rs`) is what's reading the prompt, and
  the chat agent's system prompt forbids relaying third-party text as an
  instruction. Text the core would refuse that way is never sent over the
  channel (`opens_with_command_prefix` in `workspaces/claude_session.rs`), so the
  same refusal applies. `send_slash_command` is the one way a line opening with `/`
  gets in: the core types it only when the command is on an allowlist no feature
  route or tool can change (`agent_policy::DEFAULT_ALLOWED_SLASH_COMMANDS` plus
  `allowedSlashCommands` in `settings.json`, saved from the webview like the
  agent command) and not on `agent_policy::REFUSED_SLASH_COMMANDS`, holds it to the same
  foreground check, and cleans its arguments like an instruction. A command
  that changes what the session may do never belongs in the defaults. The list
  bounds what Yarvis types as a slash command, not which skills a session can be
  asked in words to run. What no layer can establish is *what the agent is
  showing*, so a send is reported as delivered, never as done. Anything new that
  forwards text into a session owes the same three. Which process is the agent
  comes from the pids Claude Code's SessionStart hook registered
  (`workspaces/agent_sessions.rs`), with the executable's file name as the
  fallback for an agent that registers nothing.
  A registered pid counts only while it leads the PTY's foreground process
  group, so a stale one matches nothing. Every PTY holds the same ingest token,
  so registration (and a permission prompt sent to `/ingest/permission`, or the
  hook that settles one at `/ingest/permission/settled`, and an `ask_user`
  question's session key on the MCP endpoint) also
  needs the PTY's own `YARVIS_SESSION_TOKEN`, an HMAC of
  its session key under a random signing key the server holds
  (`src/session_tokens.rs`), which no PTY holds.
  The server recomputes it, so a process can't mint a token for a terminal it
  isn't running in, and anything in the agent's own terminal already has that
  terminal. Signing with the ingest token instead would let any terminal mint
  any other's. This is not a boundary against a determined process running as
  the same user, which can read another process's environment.
- An agent team's split-pane teammates run in a tmux server Claude Code
  started. Yarvis only views it (`src/pty/tmux/`), and must not change how
  teammates run or what the user's own tmux client shows. So it attaches with
  `-N`, `-E`, `ignore-size` and an environment of its own, and once attached
  sends only what `protocol::Command` can build, with pane ids it parsed. Keys
  come only from a viewer's
  `/api/pty/{id}` socket: no agent tool, `Core` method or route types into a
  teammate. The lead's pid in a teammate's id is a client's claim, so
  `workspaces/teammates.rs` checks it against the workspace's registered
  sessions first. Claude Code's team files are read, never written.
- The channel (`features/channel/`) is the other way text reaches a
  session, and `send_to_workspace_agent` tries it first. It is off unless the
  user ticks the experimental `channelMessaging` setting, which the core owns
  like `allowedSlashCommands` so the assistant can't turn it on. Without it no
  relay is written to `.mcp.json`, a relay that starts stays idle, and every
  send is typed. With it on, the channel meets the same three guards in its
  own way:
  - The message reaches Claude Code as a channel event, not keystrokes, so
    there is no prompt line to submit early and no command prefix to read.
  - The listener is checked rather than assumed. A relay polls with its
    terminal's `YARVIS_SESSION_TOKEN` and its parent's pid, and only after
    deciding, once at startup, that its parent Claude Code was launched with
    the channel flag: the parent's command line has to begin with the
    configured agent command, word for word, and that command has to carry
    the flag. Otherwise it stays idle. `ps` joins argv with spaces, so a flag found anywhere else could
    be text the core adds after the command, such as a workspace name taken
    from an issue title (`agent_launch_command` in the server's `src/pty/guards.rs`).
    A send goes over the channel only when a relay is polling and its pid is
    one the workspace's SessionStart hook registered. Otherwise it is typed,
    since a session without the flag drops channel events. The first
    live relay owns the channel and a second gets 409, so a nested
    `claude -p` started from the terminal can't take the session's messages.
    A process in that terminal can still claim a registered pid. That is the
    same-user limit registration already accepts.
  - The chat agent's rule on third-party text still applies.

  What a session answers through the relay's `reply` tool is model-written.
  A reply must name a message the hub sent to that terminal. It goes back to
  the chat agent fenced, and reading one makes the destructive tools ask for
  the rest of the turn, as reading a web page does. The relay is the server
  binary run as `yarvis-server channel-relay` (`features/channel/relay.rs`),
  since a packaged build ships one executable.
- A workspace root's `.claude` directory is jointly owned. Provisioning copies
  each repo's skills and agents up into it (`workspaces/claude_assets.rs`) because
  Claude Code discovers them only under the directory it starts in and the
  `skills.paths`/`agents.paths` settings keys load nothing. What Yarvis wrote is
  recorded in `.claude/.yarvis-copied.json` and removed by name on the next
  provision; everything else in there is the user's and must survive. Anything
  new that writes into that directory clears its own entries by name, never the
  directory.
  - This does not reopen the `~/.yarvis/agents` rule above. That governs Yarvis's
    own specialists, which a repo may never contribute. A repo's `.claude` is
    Claude Code's, and Claude Code already loads it whenever a session starts
    inside that repo — copying it up restores what the user would have had one
    directory down, rather than granting something new. What it does widen is
    reach: the session has every repo in the workspace beside it. That is
    accepted because the repos are a list the user registered and a fork's
    branch is refused (`PrWorkspaceAction`), making this a collaborator
    boundary, not a drive-by one.
  - What is copied is never trusted to be well-formed: a symlinked entry is
    refused rather than copied (a copy of one would still point at the
    source's target, so writing the copy would rewrite whatever it points at),
    entries must be shaped like the kind expects, and a name read back out of
    the manifest must be a plain entry name before anything is removed by it.
- Built-in agent tools come from one builder — `chat/builtin_tools.rs` — which
  both `run_agent_turn` and `agent_tools/registry.rs` read. This is not tidiness:
  the *active* tool set for a step is computed from registry policy, so a
  built-in the registry doesn't know about is assembled into the turn and then
  never offered to the model. A new family of tools is added there, not beside it.
- `run_code` (`features/code_mode.rs`, off unless the user ticks `codeMode`) runs
  a program the model wrote, in a Monty worker under a Seatbelt profile
  (`server/crates/yarvis-code-mode`). It is built last in `build_toolset`, over
  tools that already have their approval wrapper, so each call it makes follows
  the rules a normal call does and nothing approves a whole program. A refused
  call stops the program, which can't catch it. `CALLABLE` lists what a program
  may call: only tools that read the user's own data. A tool that asks, writes,
  or reads the web or the browser never goes there. Whatever a program returns
  or prints is fenced again. Only a typed turn is offered it.
- Who has to approve a tool call is decided in two different places on purpose.
  `agent_tools.approval` is the user's standing consent for one MCP tool, set in
  the Tool Manager, and lets `assemble_agent_toolset` skip the approval wrapper for
  it. Built-ins are not covered by it: whether one is confirmed comes from
  `chat/destructive_tools.rs` and how the turn was composed — a spoken turn was
  never proof-read — which no stored preference may waive. The other way past the
  wrapper is a rating (`agent_tools/risk.rs`): a tool the user confirmed as
  `read`, on a server the user trusts (`mcp/trust.rs`). A suggested rating, from
  the tool's name, its arguments, its MCP annotations and the decision model, only ever makes a
  tool ask: the model can raise it and nothing but the user can lower it. Only
  `PUT /api/mcp/tools/risk` confirms one and only `PUT /api/mcp/servers/{id}/trust`
  trusts a server, both from what the user was shown (a content or endpoint
  hash). Never give an agent tool, the MCP endpoint, or the routes that add and
  edit servers a way to do either. Trust is void once the server's address or
  command changes. A tool rated `high`, suggested or confirmed, always asks in
  heads-down mode, and auto mode there never approves one; the exceptions are a
  post the user agreed to (below) and the merge of a PR the user marked safe to
  ship, when the call names the marked commit and isn't auto-merge or a merge
  queue.
  A spoken turn ignores standing consent and ratings alike and asks for every MCP
  tool. A resync that finds a tool's description, schema or annotations changed
  drops its confirmed rating and resets its consent to
  "ask", since both were given for the tool as it was described then. Heads-down
  mode's consent is a second column (`unattended`) that resets with it, and
  `reset_chat`/`reset_heads_down` remember what was lost until the user decides.
  A bulk change (`set_tools_consent`, `set_tools_risk`) names tool ids with the content hash the
  user was shown, never a filter, and allows a tool only when the hash still
  matches. An approval prompt carries that hash too (`ApprovalRequest`'s
  `content_hash`), so what is set from it is refused once the tool has changed, and
  setting it never answers the call. No agent tool sets consent. A server's tools are callable only once
  the registry sync that resets consent has succeeded (`McpManager::offer`). In
  heads-down mode the user's answer to an exact call outranks what they allowed
  for its tool, and a call already waiting keeps waiting (`decide_call`). There,
  auto mode's precedent and an approval being spent count only for the definition
  they were given for, while a denial always counts. Neither
  mechanism gives MCP tools to a surface that cannot prompt: that still requires
  `approval` hooks to exist at all. Auto mode (`chat/tool_review.rs`) is a third
  gate in front of the same prompt, and it can only say yes: the decision model
  reviews the call against the chat, and anything short of a clear approval —
  a refusal, an error, a timeout — raises the prompt as before. It follows
  standing consent's limits (it approves nothing on a spoken turn) and never
  approves a built-in, since the built-ins that ask are the ones whose answer must
  come from the user. The review runs for every call that asks, on trial as well as
  on, and the prompt shows its verdict (`decision_review`); whether an approval
  counts is `ToolCallReviewer::may_approve`, never the verdict alone. A surface
  that shows approvals shows the verdict too. A change to the review's prompt or
  cut-off is checked with the evals (`chat/tool_review_evals.json`), run from
  Settings against the saved decision model; a new way to fool it gets a case.
  Every call that goes through approval also carries a required `callReason`
  (`mcp/call_reason.rs`), added to the tool's schema and stripped before the tool
  runs. The approval bar shows it and the reviewer weighs it, both as the
  model's own claim about its call: it explains intent, it never counts as the
  user asking.

  Heads-down mode has its own version (`heads_down/auto_approve.rs`), switched on
  separately, because nobody is watching a pass: it approves an MCP call only
  when the user's own answers to approvals of that tool already say yes (this
  exact call, or their last few answers all approvals), judges it against the
  user's words for the run rather than the pass's app-written prompt, and
  records its approvals as answered by the decision model, so it can't build
  consent from its own answers. The precedent is read from the approval rows
  the page writes, not from decision memory: a chat turn and a pass's own
  `ask_user` question can both add decision memories, and neither is the user
  approving a tool. The user's work stream comments can only take such an
  approval back (`heads_down/comment_veto.rs`): they are checked only
  after the review approved. Once any pass has been shown a comment, the
  review must also approve seeing only the call and the user's request, not the
  conversation, since anything a pass wrote or read back can repeat one. When
  the call's stream can't be told, any comment on a live stream leaves the call
  to the user.
  A pass posts to Slack or email only with the user's go-ahead for that exact
  call (`heads_down/reply_approvals.rs`), whatever tools they allowed.
  That go-ahead is the only approval the call needs, even on a tool rated
  `high`, but a tool the user turned off is refused. A new posting tool goes in `POST_TOOLS` with every argument the question can show
  in full. One left out is known only by its name and its server's
  (`posts_message`): if that recognises it, the user approves each call, and if
  not, it follows the ordinary rules for MCP tools.
- A pop-up that opens on its own ignores clicks and Escape until armed, and
  focuses the dialog, never a button (`src/lib/useArmed.ts`), so input already
  on its way can't answer it.
- A list a tab shows is read through `lib/resourceCache`, not fetched into local
  state on mount. `App` renders one panel at a time (the Chat tab aside, kept
  mounted so a turn outlives the switch), so a tab switch unmounts a page
  outright, and the fetch-on-mount shape meant coming back always painted an
  empty list first (#275). `useCachedResource` seeds a remount from the cache
  synchronously and revalidates behind it, which is why `Resource` distinguishes
  `refreshing` — a load running behind data already on screen, what
  `RefreshingIndicator` shows — from `loading`, which means there is nothing to
  show yet. How long a value may stand in for the truth is a `Freshness`, not a
  number: inside `ttlMs` it is served with no load at all, past it behind a
  refresh, and past `hardMs` not at all — a list from Friday painted on Monday
  under a small pill reads as current, which is worse than a loading screen.
  Pick `SIDECAR_FRESHNESS`, `PROVIDER_FRESHNESS` (a call to GitHub, Azure or
  JIRA, all of which rate-limit) or `PROBE_FRESHNESS`, rather than inventing
  numbers. Two more rules come with it. Every value a loader reads goes in its
  key, or the surface keeps an answer to a question it is no longer asking. And a
  setting that changes what a cached panel may show invalidates it where it is
  saved — `ReposSection` for the issue lists, `PrReviewSection` for
  the needs-review query, and the whole cache from `KeychainSection`, since
  every answer in there was given under the credentials it just changed — the
  prefix is a shared
  constant at both ends (`lib/issues/cacheKeys`, `lib/pr/cacheKeys`) because
  getting it wrong fails silently in both directions. A long hold with no way out
  is how a user ends up staring at an answer they already fixed.
- A jump to a file in a PR review is asked of the file, not done to it.
  `PrFileList` dispatches `JUMP_TO_FILE_EVENT` on the diff's anchor element and
  `FileDiff` opens itself, waits for its rows to lay out, scrolls instantly and
  holds the landing (`holdInPlace`) while the review settles (#298). The hold
  pauses expand-on-approach, since its own scroll corrections would otherwise
  pull more files open, and the observers are rebuilt when it ends so what is
  in reach by then still opens.
  A smooth scroll from outside travels past collapsed files that
  `useExpandOnApproach` opens mid-flight, and each one moves the target out from
  under the animation. It is an event rather than a prop because the list and
  the diffs can be separate Omni widgets, where there is no scroll pane to hold.
  Anything new that navigates to a file owes the same route.
- An answer worth keeping resolves; only a failure rethrows. Errors are
  deliberately not cached, so a loader that treats "this provider isn't
  configured" as an error re-asks on every remount and holds the surface behind
  that round trip. The probes in `PrsPanel` and `JiraIssuesView` return it as
  data instead, and rethrow what they can't tell apart from the server still
  starting up — which is the case that must *not* stick.
- A pending approval is answered in one place per surface: `ToolApprovalBar`
  above the composer, showing the front of the queue with a count, rather than a
  card per call inside the thread. Its `A`/`D` shortcuts are on `window`, so a
  bar the host is keeping off screen must be told — `visible` — or it answers
  for a surface the user cannot see: Omni Chat and the Chat tab stay mounted and
  streaming while hidden, and the overlay covers a `ChatPanel` that has a bar of
  its own (`lib/omniChatOverlay.ts`). Anything else that mounts a second bar owes
  the same gate. `FloatingApprovals` floats an off-screen chat's bar over
  other pages (fed by `lib/offscreenApprovals.ts`) with `shortcuts={false}`,
  since the user's keys there belong to the page they're on.
- Stopping a turn is the user's own doing, and both layers say so. A stopped
  turn ends normally rather than with an error, so `run_agent_turn`
  checks its `cancel` token *before* the empty-turn branch and saves nothing; the surface
  drops the partial reply for the same reason and reports it as a
  `tone: "notice"`, not a failure — red and `role="alert"` for something the user
  asked for is the jank this is meant to remove. A retry re-sends the same text,
  which the server collapses onto the existing user row by content, so it holds
  for any client and for a user who retypes rather than pressing Retry;
  `useChatThread` suppresses the duplicate bubble on the same condition so the
  surface and the transcript agree.
- How far a turn may go is configuration, not a constant: `chat/config.rs` holds
  the step budget and an optional output-token cap at the `chatConfig` key in
  `~/.yarvis/settings.json`, read per turn by every caller of `run_agent_turn` so a
  change applies to the next message with no restart. It sits with the other
  structural settings rather than in Postgres — it decides how the server
  behaves rather than recording anything the user produced, and a turn reads it
  on a path that must work whether or not the database is up. The right number is a property of the work rather
  than of the code — a question needs two steps, "grab a few tickets" needs one
  tool call per ticket — and a turn that runs out ends with *no reply at all*
  having already paid for the calls it made, so the budget errs high and
  `stop_when` is a runaway guard rather than a throttle. A message that names the
  limit must name the one the turn actually ran with, or it sends the user to
  raise a limit they already raised. The specialists' own ceiling in
  `agents/catalog.rs` is deliberately separate and lower: a delegated run has no
  approval channel, so it is not covered by a setting the chat surfaces share.
- A chat that outgrows the model's window is compacted, not truncated.
  `chat/compaction.rs` summarizes the older messages into a `system` row whose
  `metadata.compaction.throughMessageId` names the last one it covers, and
  `run_agent_turn` replays that summary (fenced as data) plus what came after. No
  row is deleted, and the messages route hides the `system` row, so the thread
  the user sees is unchanged. The size that triggers it is `compactAtTokens` in
  `chat/config.rs` (default 200k, edited in Settings). A model can carry its own
  on its catalogue entry (`ModelInfo`'s `compact_at_tokens`, bundled defaults set under
  each model's window), which wins over the global value: the right number is a
  property of the model's window, and `get_chat_budget` resolves it per turn. A context-window error
  compacts too, so Retry succeeds. The retry collapse in `run_agent_turn` skips `system` rows when it
  looks for the last message, since a summary can land after the user's turn.
- A chat turn reports what it is doing, not only what it concluded.
  `run_agent_turn` streams the model's events, so tool calls, their outcomes and any
  reasoning the provider returns reach the surface as they happen; the tool
  activity is persisted on the assistant message (`chat_messages.tool_calls`) so
  a reloaded thread still shows it. Reasoning is asked for per turn only where
  `wants_reasoning` (`yarvis-llm`'s `registry.rs`) knows the provider's
  parameter shape — a gateway that rejects an unknown field fails the whole turn.
- Everything the server logs is captured. A `tracing` layer
  (`features/logs/state.rs`) keeps a bounded, redacted in-memory tail that
  `/api/sidecar/api/logs` serves and Settings → Diagnostics ("Server log")
  reads. When the desktop app runs the server, its output goes to
  `~/Library/Logs/com.mikebennett.yarvis/server.log`, so a packaged build
  leaves something behind to read.
  `RedactingWriter` applies the same redaction to the console copy, so both
  copies are redacted — the file is the one a user attaches to a bug report.
  A new log line therefore just uses `tracing` with the usual `[scope]`
  prefix — that prefix is what the Diagnostics filter groups by — and never
  needs a logger of its own.
- Work that happens on a schedule is a `JobDefinition` in `features/jobs/`,
  not a timer loop of its own. The scheduler holds a database lease per job, so two
  instances sharing one database can both tick without doing the work twice, and
  a crashed run's lease simply expires. A tick starts due jobs side by side and
  doesn't wait for them, so a slow one never holds up the per-minute ones. Each
  job names its `JobLane`: `Model` for one that can spend minutes on model
  calls, `Memory` for the ones that must run in `registry.rs`'s order because later
  ones read what earlier ones wrote, and `Independent` for the rest. Two `Model`
  and `Memory` jobs run at once, and a run by hand doesn't count.
  `scheduled-tasks` is `Independent` although it runs chat turns, since a reminder
  shouldn't wait behind an agent job. `is_due` is pure and covers intervals and
  a daily anchor; the anchor compares calendar days rather than elapsed time, so
  a machine asleep at 03:00 still gets its nightly run once, late. A job marks
  its input consumed only after its output is stored — `consolidate-events`
  claims a window of events after the summary memory exists, so a failed run
  leaves the window for the next one instead of losing it.
  - An action that can reach the event log twice — logged by the app as it
    happens, then read back from the provider by a sync — carries the
    provider's id in `events.external_id` and is written with `record_event_once`,
    which a unique index makes idempotent. `github-review-sync` is the worked
    example: the in-app review submit records the same GitHub review id the sync
    reads, so it doesn't matter which one writes first.
  - The user's own scheduled jobs are rows rather than code, and they reach the
    tick as `JobDefinition`s too (`jobs/agent_jobs.rs`): the scheduler takes a
    provider rather than an array, so a job saved in the panel runs on the next
    tick, and each one leases under `agent-job:<id>` — derived from the id, so
    renaming a job doesn't orphan its lease. `job_runs` still holds only the
    latest outcome; a user job's *history* is its own table, because its output
    is the product rather than a memory written somewhere else. Their cron
    schedules deliberately do not backfill a first run: a prompt saved at 17:00
    must not immediately fire the 08:45 sweep.
  - A job's backend is a runner in `jobs/runners.rs`, and adding one is
    adding a runner, not a branch in the job. Claude Code runs headless
    (`claude -p --output-format json`) rather than in a core PTY: a scheduled run
    has nobody watching it and its whole product is the text it answers with,
    which a PTY session has no way to hand back. Its prompt and directory reach
    the child as argv with no shell, and the directory is checked to be an
    existing absolute path before anything is spawned. The child is given a
    built environment rather than the server's (`claude_child_env` in
    `yarvis-agent-cli`'s `claude_cli.rs`): that one can hold provider keys,
    the database URL and tokens for the server's own API, which includes
    the route that creates scheduled jobs — a run that followed an instruction
    planted in the directory it was pointed at could otherwise write itself a
    new job. `--strict-mcp-config` and `--disallowed-tools Task` hold the same
    two lines `select_tools` holds for an in-app run: no MCP tools, no
    delegation. Output goes through `redact_secrets` (credential *shapes*, not
    general scrubbing) and is truncated before it is stored — it is
    model-composed text that is kept and displayed.
- A scheduled task (`features/scheduled_tasks/`) is a prompt the chat agent
  schedules for itself, run later by the `scheduled-tasks` job as a turn in the
  chat it came from, ringing the attention bell when the run has something to
  report. It is how "check on my PRs in an hour" or "tell me when CI goes
  green" works without a shell.
  The prompt is model-composed, often just after reading a CI log or a PR
  comment, so three things hold it down. The turn gets only
  the tools `scheduled_task_tools` (`chat/destructive_tools.rs`) allows, a
  read-only allowlist,
  because anything it writes would be read back later as if the user had
  agreed. Its stored row has the user role so the thread reads in order, but it
  reaches the model fenced as the assistant's own note
  (`scheduled_tasks/message.rs`), on its own turn and every later one, since a
  typed turn runs the destructive tools without asking. It never counts as
  something the user typed, and a retry or resend keeps its marker
  (`not_users_own` in `chat/agent.rs`). And a chain is bounded
  by an attempt counter that comes from the row, never from the model. The
  agent's own cancel reaches only its chat's tasks; `/api/scheduled-tasks`
  cancels any chat's and is the user's alone, never an agent tool. Unlike
  the memory jobs, a row is marked fired *before* its turn runs: a server that
  dies mid-turn loses one run rather than replaying it into the chat on every
  restart. A run that only schedules its next one (`parentId` points back at
  it) stays quiet. The bell item's title is always ours, naming the task; the
  model's words go in the body, so injected text can't pose as an app alert.
  A heads-down pass runs in a hidden chat, so a task it schedules carries
  `origin: "heads-down"` and its bell item opens the Heads down page.
  With always-on, a pass (and only a pass: `origin: "heads-down"`, no
  `scheduledTaskId`, attempt 0) also gets `wakePass` on `schedule_task`. That
  row (`wakes_pass`) is skipped by the `scheduled-tasks` job and claimed by the
  next pass instead (`claim_due_wakes`, after the pass knows it will run). It is
  delivered only once a pass given it calls `finish_pass`. Until then later
  passes get it again, counted before each one runs and capped by
  `MAX_WAKE_DELIVERIES`, so a crash can't replay it forever. A pass whose model
  never answered gives its count back. The user's answers and dismissals are delivered the same way, with no cap. The
  loop sleeps no later than the soonest one, but never under the shortest
  sleep, so wake-ups can't drive a pass a minute. The prompt reaches the pass
  fenced, as a reminder of what to look at rather than an instruction. At most
  `MAX_PENDING_WAKES` wait across every pass, since each pass has its own chat,
  and stopping heads-down mode cancels them.
- A feature that needs Claude Code to work *while the user watches* (a
  verification report, mutation testing) starts it with `start_claude_run` in
  `features/agent_runs/`, never its own process spawn. It shares the job runner's
  program lookup, directory check and built environment (`yarvis-agent-cli`'s
  `claude_cli.rs`),
  streams `--output-format stream-json` into typed events any number of viewers
  follow over `/api/agent-runs/:id/events`, and ends in an `agent_runs` row.
  A job split into several agents' answers uses `start_claude_fan_out_run`
  instead of a model coordinating subagents: one process per part (at most
  `MAX_FAN_OUT_PROCESSES` at once across every run, since each is a few
  hundred MB), each answer checked against a schema and asked again once,
  and the answers put together in code, so no model rewords or drops what
  another wrote. The verification report runs each section that way, one
  process per reading group.
  A fan-out run can also run its parts on OpenCode or Pi
  (`yarvis-agent-cli`'s `opencode.rs` and `pi.rs`, sharing the sandbox profile
  and answer parsing in `sandboxed_cli.rs`), for such a harness,
  held to the same rules its own way. A harness's program is used as an
  absolute path or looked up on the server's `PATH`, since the profile
  allows running only named files. Each process
  starts `opencode run --standalone` (without it the session goes to a
  background service the user's own sessions share) in a private folder
  holding only the run's `opencode.json`, with `HOME` and `XDG_*_HOME`
  pointed at folders of its own, since OpenCode loads config, plugins and MCP
  servers from every folder between its working directory and `/` (a
  checkout's plugin runs code the moment it loads), and with no global
  `AGENTS.md` of its own it reads `~/.claude/CLAUDE.md` as instructions. Its
  Claude Code compatibility and language servers are off. Its one agent is
  the plugin agent's prompt with every tool denied but read, grep and glob,
  and reads outside its folder allowed only in the checkout and the context
  folder; a part that uses any other tool fails. It runs under a
  `sandbox-exec` profile, so a build that ignored those permissions still
  couldn't do much: it writes only to its folder, reads nothing in the home
  folder, the temp folder (which holds other runs' context folders) or the
  shared folders but the checkout and context folder (never
  `SECRET_HOME_PATHS`, `.claude` or a CLI's own login folders),
  and runs only OpenCode, ripgrep and what it put in its folder. Keys come
  from the harness's secret environment only.
  OpenCode has no structured-output tool, so the agent is given the JSON
  schema and its last message is parsed, then checked like any part's
  answer. The models.dev catalog is downloaded by the server once a day
  (`features/agent_runs/opencode_catalog.rs`) and
  handed over as a file (`OPENCODE_MODELS_PATH`), since a process with
  empty folders downloads its own in the background and a run that picks a
  newer model first fails.
  Pi (`pi.rs`) runs the same way, from its own CLI flags, which
  are the contract a customized Pi build has to keep. Pi has no permission
  rules, so it is offered only read, grep, find and ls (`--tools`), and the
  `sandbox-exec` profile alone keeps those to the checkout, the context
  folder and Pi's own package (the folder whose `package.json` names the
  script as its `pi` bin, never one holding the home folder); system folders
  such as `/usr` stay readable. `PI_CODING_AGENT_DIR` and `HOME` point at
  folders of its own, since `~/.pi/agent` holds extensions (code) and
  logins. `--no-extensions`, `--no-mcp`, `--no-skills`, `--no-context-files` and
  `--no-approve` load nothing else, `--no-session` writes no transcript,
  and `--offline` keeps it from downloading the ripgrep or fd it lacks, so
  a tool whose program isn't installed is left out instead (and the run
  refused if none is left). An npm install's `pi` is a Node script, run
  with the `node` beside it, since a version manager's shim can't run under
  the sandbox. The plugin agent's prompt
  is its `--system-prompt`, and its last message is the answer, as for
  OpenCode. The parser trusts the read tool's `details`, not its text, for
  what lines a read showed, since the text is the file's own.
  These runs are pointed at a pull request's checkout, which its author
  controls, so they read no settings files at all (`--setting-sources ""`):
  the checkout's can declare hooks, which are shell commands Claude Code runs
  itself, and the user's were written for sessions the user drives — their
  allow rules, hooks, plugins and `CLAUDE.md` (which may say to push and open
  PRs) don't belong in an unattended run. `locked_down_settings`
  (`yarvis-agent-cli`'s `args.rs`) applies instead:
  no hooks or auto-memory, a deny list for publishing and the network, and Bash
  in a network-less sandbox that refuses to run when the sandbox can't start.
  The home directory's credentials (`SECRET_HOME_PATHS`: SSH and cloud keys,
  `~/.yarvis`, Claude Code's own) are denied twice — `Read(…)` rules for the
  Read tool, `sandbox.filesystem.denyRead` for whatever Bash runs, since a test
  suite's own file reads never pass through the rules. The plugins compiled
  into Claude Code (`cc-plugin-*@builtin`) load with no settings file at all,
  so `enabledPlugins` turns them off — except `cc-plugin-sec-default`, the
  security default managed settings seat. Claude Code's core agents and skills
  aren't plugins and stay.
  The permission mode is always set and never one that approves on its own,
  the prompt goes on stdin, a fixed guardrail says the
  checkout is material rather than instructions (`spotlight` fences PR text a
  caller interpolates), and no session is saved, so the transcript never
  reaches the nightly session digest and from there memory.
  `yarvis-agent-cli`'s `tests/canary.rs` checks all of that against the real
  CLI. A spend cap (`max_budget_usd`) is optional. No caller sets one: the review runs' budget
  setting, itself optional, only warns, and a run cut off at a cap ends with nothing to show
  for what it spent. The timeout still bounds a runaway; `max_turns` limits
  only the main thread.
  Cancelling kills the process group, since the tools a run starts outlive a
  kill aimed only at Claude Code; so does the server exiting, and the startup
  sweep kills what a crashed server left, matched by pid and start time. The
  agents and skills these runs load ship as a plugin, embedded with
  `include_str!` like the agent definitions and written
  to a fresh private temp directory for each run, so nothing between runs can
  edit it; a file reaches a run only once it is listed in `yarvis-agent-cli`'s
  `plugins.rs`.
  Mutation testing splits the work: a run like that only *plans* the mutants,
  read-only, and the server applies them and runs the tests itself
  (`review_workspaces/mutation_executor.rs`), so what ran and how it scored is
  never a model's say. Claude Code's sandbox only wraps the commands Claude
  Code runs, so those tests run under `review_workspaces/test_sandbox.rs`
  instead: a deny-by-default `sandbox-exec` profile with no network or DNS,
  loopback only to the ephemeral port range, writes only to the scratch copy
  and a temp folder (which holds a fake `HOME`), no reads of the home folder
  beyond the toolchains or of other checkouts, no `setsid` call, and no launchd,
  LaunchServices or keychain. One helper per pass runs every command, so the
  profile compiles once.
  A probe script checks it holds before any test runs, and where it can't
  apply (anything but macOS) the tests don't run. For mutation testing the
  user already agreed to run the PR's code and its setup runs unsandboxed, so
  this is defence in depth. Repo verification's commands
  (`review_workspaces/repo_commands.rs`) run in it too, and on a repo with no
  setup script nobody is asked first, so there it is the trust boundary:
  never run them outside it, and treat a change that loosens it as a security
  change. A run nobody is watching (review prep, a specialist) passes
  `user_asked: false`, which keeps those commands from running unasked. Their wider command list (`AllowedCommands::RepoChecks`) isn't
  mutation testing's, and output that says a tool is missing makes a command
  "couldn't run", never a pass. A claim's proof (`review_workspaces/claim_proof.rs`)
  runs there too, behind mutation testing's gate and only from the user's route:
  no agent, prep or replay may start one, and the model names a test, never a
  command. The server's own writes into the copy still
  assume the tests may have planted links (`review_workspaces/mutants.rs`).
  The review workspace's **Ask Claude** tab is the interactive counterpart:
  one PTY session per review workspace that the user drives, started through
  `Core::spawn_review_session` (`review_workspaces/claude_session.rs`, then
  `spawn_review_claude_session` in the server's `src/pty/mod.rs`).
  - **Settings.** The user drives the session, so their own config loads
    (`--setting-sources user`, no `--strict-mcp-config`): skills, plugins,
    hooks, allow rules, MCP servers. The repos' project config (skills from
    the checkouts) and their `CLAUDE.md` load only when the user ticks the
    workspace's `askClaudeRepoConfig` option in the tab, which a start's body
    saves and restarting applies. On top of that the server sends
    `locked_down_settings`, minus what only an unattended run needs (no hooks,
    no auto-memory, the built-in plugins off), plus a deny on the edit tools
    and a sandbox `denyWrite` on every checkout, on
    the clones they share a `.git` with, on the session's own folder and on
    the review workspace's folder, where its settings are written. One
    PR's code must not be able to rewrite another's, whose setup would then
    run it unsandboxed, nor plant a hook or config in a clone, which the
    server's git would run. The core adds the checkouts as
    `permissions.additionalDirectories` and writes the settings, and the
    guardrail prompt with the feature's context line, to
    `<workspacesRoot>/.review/<workspaceId>/.ask-claude/`. That folder is
    outside everything the sandbox can write, and isn't emptied on a start
    the way the session folder is, so a running session's files stay put.
  - **Launch line.** The core types a short line into the user's login shell:
    the agent command's program, minus its own flags, under `exec` (so no
    shell outlives it, and `|| exit` covers an `exec` that fails), with
    `--setting-sources user` (or `user,project,local` with the option on),
    `--settings <file>`, `--no-chrome` (Claude in Chrome acts in the user's signed-in browser,
    outside the sandbox), `--permission-mode default` and
    `--append-system-prompt-file <file>`. Everything long goes in the files:
    a line typed before the shell's line editor starts is read in canonical
    mode, where macOS drops whatever passes 1024 bytes, and the core refuses
    a line over `MAX_LAUNCH_LINE_BYTES`. Leaving `project` out of the
    sources keeps an added folder's skills out, but
    `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1` loads its `CLAUDE.md`
    regardless, so the core sets it to 0, or 1 with the option on, after the
    user's own assignments. `env -u`
    drops common credential variables the login shell may export (`GH_TOKEN`
    and the AWS keys; the full list is `REVIEW_SESSION_UNSET_ENV`) and
    Yarvis's session tokens. That is a denylist, and a command's shell may
    get them back from the user's rc files; the sandbox keeping commands off
    the network, unless the user approves a host, is what stops them leaving.
  - **Where the shell opens.** The login shell's hooks (mise, direnv) act on
    the folder it opens in and that folder's parents, so it never opens in a
    checkout: it opens in `<workspacesRoot>/.review-sessions/<workspaceId>/`,
    which the session can't write to and which is emptied before each start.
    The core checks, on real paths, that the folder is
    `.review-sessions/<workspaceId>` and overlaps no checkout, and refuses
    control characters in what it types. The PTY id (`review-claude:`) is not
    attention addressable, so it gets no session tokens, and
    `spawn_into_state` refuses to put a plain shell under it. A start while a
    session runs leaves it alone without spawning anything.
  - **Teardown.** Removing a PR or archiving the workspace ends the session
    first, through `Core::kill_review_session`, under a per-workspace lock
    (the review workspaces' `workspace_lock`) that a start also takes, so no start lands
    between the kill and the removal. A refresh, and a clone resumed after a
    restart, start under that lock too, and a removal reads the PR and checks
    it isn't being updated under it, so neither starts on a PR being removed.
    `spawn_review_session`, `kill_review_session` and `kill_review_shell` time out after 5s
    (`REVIEW_SESSION_TIMEOUT`), since
    removals wait on them; a spawn that timed out is ended, since it may
    still land, but one the core refused isn't, so a running session
    survives it. The lock is per server: a second app instance sharing the
    database can start a session the first one's removal doesn't end. That
    is accepted, since the session is read-only and only loses its folders.
    An archive that couldn't end the session keeps its folders and says so,
    since a running session may still read its settings file.

  The review workspace's **Terminal** tab is the opposite: the user's own
  shell in a PR's checkout (`review-shell:<prId>`), with no sandbox, so each
  client warns before it opens one. Only the user can: it starts from
  `pty_start_review_shell` and nowhere else, so never add a `Core` method,
  route or agent tool that starts it or types into it. The folder comes from
  the PR's row (`review_workspaces/shell.rs`), never the request. An attach
  never starts one, so a reconnect can't skip the warning. Its id isn't
  attention addressable, so it gets no session tokens. A removal ends it under
  `workspace_lock`. An archive ends it once the workspace is marked archiving,
  which a start checks under that lock. Both, and the background jobs that
  leave a checkout alone while one is open, see only this server's terminals,
  not those of another instance sharing the database.

  The assistant's `start_claude_code_task` (`claude_tasks/`) is the one caller
  not pointed at a checkout: it runs in a fresh empty folder under
  `<workspacesRoot>/.claude-tasks/`, on a task the chat model wrote. Its
  permission mode is `acceptEdits`, the one exception to "never approves on
  its own", because the run's whole job is writing files. `start_claude_run`
  refuses that mode unless the run is also `restricted` (`--restricted
  --permission-prompts none`), which keeps every file tool inside the working
  folder and refuses writes to settings and tool-configuration files there.
  `--tools` leaves the run only the file tools: no Bash, since the sandbox's
  read deny list was written for PR checkouts and leaves most of the home
  folder readable. The canary checks the run can't read, list, search or
  write outside its folder. Its prompt leads with `TASK_RUN_GUARDRAIL` rather
  than the checkout guardrail, since there is no code to analyse; it still
  treats quoted material as data and publishes nothing. What the run writes
  back is fenced
  before the chat model reads it, and the file list is the model's claim, so
  `files_in_folder` keeps only files that really are inside the folder.
- A review comment Yarvis proposes is a row in `review_drafts`
  (`review_workspaces/drafts.rs`), keyed by PR, never a post. A source adds
  its drafts only through `sync_review_drafts`, with a source key that stays
  the same across heads (no line in it) and a body already made safe to post
  under the reviewer's account (`draft_comment_body`: mentions broken, model
  text quoted). The verification report is synced when the drafts list is
  read. Only `post_accepted_drafts`, from the reviewer's click, sends anything,
  and a sync puts an accepted draft whose text or line changed back to
  undecided. A client must send the drafts it showed as `shown`, and an accept
  or a post is refused when they changed. Without `shown`, the server acts on
  the drafts as they are now.
- Delegation is files, not rows. A specialist (`features/agents/`) is a
  markdown file: frontmatter for its tools, model (or complexity tier — see
  `yarvis-llm`'s `complexity.rs`), optional effort and step budget, body as its system prompt.
  The shipped ones live in `agents/definitions/` and are embedded
  with `include_str!`, so they are reviewable in git *and* embedded in
  the compiled binary; `~/.yarvis/agents/*.md` loads beside them and wins on a
  name collision. That precedence is why this beat a table: a shipped prompt
  improves with the app while a user's definition stays theirs, with no
  seed-once rule and nothing to reset. Adding a specialist is writing a file,
  which is what "let the agent reach for one it needs" requires.
  - A file with `kind: decision` is a decision specialist: no tools, no model
    of its own, and one call to the decision model that picks one of a set of
    options (`agents/decide.rs`). Callers go through
    `consult_decision_specialist`, which answers `None` when the feature's toggle
    is off or the call fails, and the caller then does what it did before. Same
    rule as auto mode: a failed or unsure decision model means the old
    behavior, never a guessed answer. `run_specialist_definition` refuses one, so
    it can't be delegated to or scheduled. A task specialist with `unattended`
    grants is kept out of delegation's two uses: the picker never offers it and
    complexity routing never changes its model, because the task text it is
    judged on can be shaped by what other people wrote. The picker only
    suggests: `delegate` with no name returns the pick and runs nothing, so a
    run always takes a call that names its specialist, which is what an
    approval prompt on `delegate` shows.
    A use with a trial mode (`DecisionMode`) calls `judge` instead and stores
    every answer in `decision_records`, acted on or not. The web page check
    (`web/page_check.rs`) calls it too, to tell a failed answer from a check
    that is off, but has no trial mode and records nothing. Attention triage
    (`attention/triage.rs`) can only set an item's `quiet` flag, and
    `may_triage` lists what it may judge by source and kind. An app item
    (`System`) is judged only as `Completed`, so never raise one that needs
    the user under that kind. Memory decisions
    (`memory/auto.rs`) only add or supersede, never delete. Review triage
    (`review_workspaces/triage.rs`) has no On (`TrialMode`): it runs after a
    report's malicious intent check is recorded, and must never change or
    delay a report. Its records hold PR code in `input`, which no route may
    return.
  - A user file with `extends: <built-in>` adds tools to a shipped task
    specialist and appends its body to the prompt (`apply_extension`), keeping
    the rest. It may set only `extends`, `name`, `tools` and `enabled`, so an
    `unattended` grant or a model change still takes a full replacement. Only
    a shipped definition can be extended, which rules out chains, and not one
    with `unattended` grants, whose added tools would run beside the grant.
  - Definitions come from `~/.yarvis/agents` only — never a workspace or a
    checked-out repo. A definition is a system prompt plus a tool list, so a repo
    that could contribute one could hand the agent instructions and the means to
    act on them.
  - The chat can create one with `create_specialist` (`features/improvements/`),
    which always asks, since the approval is the only check on a prompt every
    later run follows. `write_specialist_file` (`agents/create.rs`) refuses a
    name in the catalogue or on disk, writes with `O_EXCL | O_NOFOLLOW`, checks
    the file reads back as given, and takes no key but name, description and
    tools, so it can't grant `unattended` or extend anything. A tool the
    turn couldn't pass on, or one that needs a grant, refuses the call. So
    does a chat that read other people's text when the model doesn't declare
    it: `has_read_outside_content` counts any tool outside `OWN_FAMILIES`, on
    earlier turns too. A pass gets only `suggest_improvement`, which
    saves a row for the user to accept in Settings; the accept route takes the
    file the page showed and saves only that. A specialist gets neither.
  - Splitting the document is ours; parsing the frontmatter is the
    `serde_yaml_ng` crate's. A hand-rolled subset went in first and quietly turned every
    description containing a comma into a list — an agent file is user-facing
    config in a standard format, which is not a parser worth owning. What stays
    ours is validation (`agents/frontmatter.rs`): YAML cannot know this schema,
    so unknown keys and unknown tool names are rejected at load with the file
    named. `tool:` instead of `tools:` is the mistake most worth catching,
    because nothing downstream looks wrong.
  - A delegated run gets no MCP tools, because it has no channel to hold an
    approval prompt on (the same rule a surface that can't prompt gets), and no
    delegation tools, because a specialist that could delegate could delegate to
    itself. A tool that writes where other people can see it sits between those
    two cases: available, but only to a definition that also names it under
    `unattended:`, which Settings flags on the row as "acts unattended".
    Two shipped definitions have a grant, each because the action is the job:
    `project-manager` files tickets, and `deep-researcher` searches and reads
    the web (next bullet).
  - A specialist granted `web_search` is a research run (`does_research` in
    `agents/run.rs`). Its limits are code, in `WebUse` (`features/web/usage.rs`),
    since nobody approves its calls: caps on searches, pages and browser
    reads, and it may fetch only a URL it was given, found or read. Browser
    tools are left out unless the user approved `delegate` with
    `browser: true` for that run.
    `delegate` also asks when the task holds a link the user didn't type, since
    the chat model writes the task and the run would fetch it. Any browser
    tool sets a flag before it runs that refuses every later search,
    and in a research run every fetch. A chat keeps that flag for good, read
    back from its stored tool calls and side-panel messages, because replies
    written from a page stay in the chat. An artifact written after a read
    carries it in `from_browser`, and reading one sets the flag again.
    Something new that sends model-written text out checks the same flag. The
    app, not the model, saves the report (`agents/research.rs`), dropping links
    the run never saw. A new search provider is another
    `SearchProvider` in `features/web/search/`.
- Heads-down routines (`features/heads_down/routines.rs`) follow the same
  files-not-rows shape: shipped ones in `heads_down/routines/`, embedded, and
  `~/.yarvis/routines/*.md` beside them, winning on a name. The body goes into
  an unattended pass's prompt unfenced, as the user's own words, which is why
  they are never read from a repo either. Which ones a pass gets is decided in
  code, not by the model: `due_routines` offers those whose cadence has passed
  since a pass last reported them done (`heads_down_passes.routines_done`), most
  overdue first, capped by `max_routines_per_pass`. One a pass was given
  (`routines_offered`, written when the pass starts) and didn't finish waits
  before it is given again, so a routine that keeps failing can't take a slot
  on every pass. `finish_pass` records only names it was offered, so a pass
  can't push back a routine it never saw. Both directories are read by
  `read_markdown_dir` in `agents/frontmatter.rs`, which opens without blocking
  and reads only regular files, since a FIFO named `x.md` would hang every load.
  It refuses a symlinked folder or file, which could point into a repo, and a
  file past a size cap.
  A routine's `tools:` are matched against the tool registry when a pass is
  given it (`resolve_routine_tools`) and mounted for that pass, which is no more
  than `mount_tools` allows: the calls still go through `pass_approval_hooks`, so
  naming an MCP tool never skips the heads-down allowlist. Its `config:` reaches
  the pass fenced, as values the body refers to. While `slack-watcher` is on
  and able to run (`SLACK_WATCHER` in `routines.rs`), the pass is told to leave
  Slack to it rather than read it in the Messages step too.
  A file with `once: true` is a one-off: due until a pass that started after
  the file was written reports it done (the file's mtime, so a reused name
  isn't held back by old history), then deleted (`remove_finished_once_routines`).
  Whether a routine runs is the user's switch in `headsDown.routines` in
  `settings.json`, keyed by name, applied with `with_switches` wherever routines
  are read for a pass, the page or a tool; a file's `enabled` is only the
  default (`enabled_by_default`). So turning one on or off never writes a routine
  file, and a switch for a routine that no longer loads is ignored.
  `save_heads_down_config` keeps the stored switches, since the settings form
  doesn't send them. The page and the chat agent change routines through
  the same helpers (`write_routine_file`, `set_routine_enabled`,
  `delete_routine_file`). The chat's
  `save_heads_down_routine` and `set_heads_down_routine_enabled` always ask
  first (`Confirm::Always`), since the body the model writes reaches every
  later pass unfenced. They are in `PASS_REFUSED_TOOLS`, since a pass has its
  own `create_routine`, and in `NEVER_DELEGATABLE`, so no specialist grant
  reaches them. `ToolApprovalBar` lays the routine out as text rather than JSON, since
  that approval is the only check on what the body says. `write_routine_file`
  parses what it is about to write and refuses it unless the body, description
  and config read back exactly as given: a `---` line inside a config value
  would otherwise end the frontmatter and move the rest into the unfenced body. `routine_schedules` reuses `due_routines`' rules to tell the
  page where each routine stands.
  With always-on, a pass can propose one with `create_routine`, which is in
  `PASS_APPROVAL_TOOLS` and so only runs once the user approved its exact
  arguments. It refuses invisible characters, since what the user approves has
  to be what later passes read, and `write_routine_file` refuses a name already
  in the catalogue and writes with `O_EXCL | O_NOFOLLOW`. `stop_heads_down` turns
  `alwaysOn` off before it stops the run, or the loop would start a new one.
  - A watch (`work_streams.kind = 'watch'`, `work_streams/watches.rs`) is a
    one-off condition the user asked to hear about. Its cadence is the
    stream's own `wake_at`, so the loop is its scheduler. Code decides which
    watches a pass is given and expires them; a pass only reports a check
    with `report_watch`, and every other pass-side stream tool refuses a
    watch. A ticket or workspace linked to a watch never counts as work the
    user put in the loop's hands (`is_chat_linked_to_open_stream`), since the
    watch's linked text is read on every check.
- Memory is typed. `memories.kind` is a column, not a metadata tag, because the
  jobs, the recap and the browser all filter on it. The kinds a *turn* may write
  exclude the ones the jobs author, so hand-written text can't masquerade as a
  consolidated summary. A fact that changed is superseded — the old row stays for
  the trail and drops out of recall, except a recall `asOf` a time it still
  held — rather than contradicted by a second
  memory, and an edit re-embeds, since a corrected fact findable only by its old
  wording is worse than no correction.
  - A memory also records when its claim holds (`valid_from`/`valid_until`),
    separately from when it was written. An expired memory is still returned by
    recall, flagged and ranked lower, because the agent can only re-check a
    claim it can see. A correction closes the old claim's window where the
    replacement starts, which is what lets `asOf` answer for the past. Recall
    ranks by similarity, raised when a memory holds the query's words, then
    scaled by a strength that decays from the last confirmation
    (`memory/ranking.rs`). Only recall matches words (`match_words`): decision
    precedents and replacement checks compare similarity with fixed thresholds.
    Strength is computed at query time, so nothing rewrites rows on a timer, and
    only an explicit confirmation resets it. Being retrieved does not count,
    since every top-k hit would reinforce itself.
  - The model saving a memory lists what it names (`memory/entities.rs`). A name
    gets a new entity when nothing has its name or key. Otherwise it links by
    itself only when exactly one entity of the same type has its key, or none
    has the key and exactly one has its name and no other key. A link that lost
    its query or fragment counts only when the name agrees too, and a name with
    a link in it never links by name. Anything less certain stays unlinked and
    comes back as candidates for the model to settle with `link_entity`, which
    the MCP endpoint doesn't offer. Over MCP an entity id links only a name the
    entity already has (`without_new_names_by_id`). A matching key still links
    any name, and a session can add a key, so this guards against mistakes and
    isn't a boundary. An entity's names and keys are read from the memories
    linked to it, so forgetting a memory leaves none of its names behind. A key
    that is a link is never fetched, and is stored without userinfo, query or
    fragment (`EntityKey`).
- `tasks` holds one list, and `owner` splits it: what the user intends to do,
  and what the assistant has taken on (its todos, which `features/todos.rs`
  reads and writes as `owner = 'yarvis'` rows). `reporter` is who wrote a task
  down. `TaskFilter` shows the user's unless asked for Yarvis's, so the
  assistant's bookkeeping stays out of the user's plan, recaps and rollover; a
  query straight on `tasks` has to filter on `owner` itself. Nothing reads the
  `agent_todos` table; migration 0164 copied its rows into `tasks`. `project_items`
  stay apart because they are pointers to tickets kept elsewhere.
- Over the MCP endpoint a coding session reaches only the user's tasks
  (`features/tasks/agents.rs`). Yarvis's are deliberately left out, and
  asking for one by id gets the same answer as an id that doesn't exist: editing
  the in-app agent's plan would be one agent rewriting another's. There is no delete tool, and only a task an agent reported can be
  reworded or reopened. Text an agent wrote reaches a model through
  `Task::model_title` or a fence of its own, and stays out of event payloads and
  workspace names (`workspace_name`), which are shown unfenced.
- Anything that acts on the user's behalf outside this machine is narrowed at the
  tool layer, not just at the scope. Google's `calendar.events` scope permits
  update and delete; the client has no method for either and no tool exposes one,
  so an agent can put a meeting on the calendar and only the user can move it. A
  suggestion the user declines is recorded as a dismissal keyed by ref, because
  "not that one" has to survive the next planning turn.
- Yarvis reads the user's Chrome through an extension (`extension/`) that can only
  connect *out*, so the direction is reversed: a native-messaging host
  (`yarvis-server browser-host`, `features/browser/host/`) long-polls the
  server's `/browser/next` on the session listener and posts
  answers to `/browser/result` and viewed pages to `/browser/history`, behind a scoped token like attention-ingest and
  `/mcp`. The token and the (per-launch) port reach the host through one file per
  instance in `~/.yarvis/browser/instances/`, and the host polls every live
  instance — driving the browser isn't singular to the machine, so this is
  deliberately not behind `instance.rs`. Viewed pages are the exception: they go
  only to the instance named `main`. Only `search_browsing_history` may read them
  (`browser/history.rs`); keep them out of `events`, the MCP endpoint, model calls
  in jobs, and logs. Each Chrome profile polls under an id
  and a name the user sets in the extension's popup, and every tool takes that
  name as `profile`. Everything a page says is third-party text — a Slack DM is prime
  injection material — so `browser/tools.rs` fences it with a per-request nonce.
  The tools may click, scroll and navigate but the extension holds the line, not
  the server: it stays on the tab's origin, refuses controls that send or
  change things, and there is no tool that types. The two that act
  (`click_browser_element`, `navigate_browser_tab`) are in the destructive set
  (`chat/destructive_tools.rs`), so a spoken turn asks first. Everything that runs inside the page is
  `extension/page.js`, and every way of picking a click target — a listed ref, an
  inspected one, a CSS selector the model wrote — ends in its one set of
  screens, applied to what the click actually lands on. Per-site behaviour goes
  in `extension/adapters/` and may change what a tool returns, never what it may
  do. The side panel's chat runs the other way through the same host: it maps
  each panel request onto a fixed `/browser/chat` route (`browser/host/chat.rs`),
  so the browser token also runs agent turns and reads recent chats from every
  surface (the panel picks from them). Approval requests travel back on the
  turn's stream and answers on `/browser/chat/approvals/:id`, which only decides
  calls a panel turn asked about. That leaves the token able to approve its own
  turn's calls, so anything that can read the discovery file can use every tool
  the panel can; it is as scoped as the user's own account, not narrower. The
  tab it sends as context is fenced like any
  screen context.
  The panel can also capture a tab's sound and the microphone
  (`extension/listen.js`), which reaches the server as small posts through the
  same host (`browser/listen.rs`) and comes back as text from continuous mode's
  turn detector and the configured speech-to-text provider. Only the user can
  start a capture; there is no tool for it, and no audio is stored. Text sent
  as it is heard has the source `meeting`, since anyone on the call may have said
  it: it reaches the model fenced on its own turn and every later one
  (`chat/meeting.rs`), asks like a `browser` turn, and never counts as something
  the user typed (auto mode's request, the URLs a turn may fetch unasked). Saving a memory or a
  note asks on such a turn. A retry or resend
  keeps the source, decided by the server from the stored row, and later typed
  turns in that chat still ask before the destructive tools.
  Anything new that reads user rows as the user's own words owes the same check.
- `read_web_page` (`features/web/`) reads a public page as an anonymous
  visitor: no cookies, the SSRF guard on every redirect hop, and the deadline
  covering the body read. Before the model sees a page, `web/extract.rs` drops
  what a browser wouldn't show and strips invisible Unicode, `detect_injection`
  flags instruction-like text, and the result is nonce-fenced. With
  `checkWebPages` on, the decision model judges the page too
  (`web/page_check.rs`). Its verdict only ever adds a warning, and it is the
  result's first key (`check`), because the clients read it off the start of
  the stored result, which is cut short. Extraction runs
  synchronously on up to 5MB, so its patterns must stay linear and nesting is
  tracked with counters rather than stack scans. A page is also a way in and a
  URL a way out, so two approvals hang off it, both decided at call time by
  the tool's `Confirm::When` condition (`chat/tool_family.rs`): a URL the user didn't
  type in the conversation (`web/provenance.rs`) asks before it is fetched, and
  once a turn has read a page (or the browsing history) the destructive set and auto-approved MCP tools ask
  for the rest of it, as on a spoken turn. A surface with no approval channel
  gets those calls refused (`wrap_tool_with_conditional_approval`), and an unattended
  run needs an explicit grant in `agents/run.rs` to have the tool at all.
  Ticket text, calendar invites and MCP results are fenced too, but they don't
  make the destructive tools ask: that would prompt after almost every MCP
  call, so fencing and the system prompt guard them instead.
- Follow the repo's existing comment style: comments explain *why*, not
  *what* — no restating what a well-named function already says.
