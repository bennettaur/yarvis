# Porting the sidecar into yarvis-server

The Bun sidecar (`sidecar/`) was moved into the Rust server one module at a
time, and the port is finished. While it ran, yarvis-server answered the
routes that had been ported and proxied every other `/api/sidecar/...`
request to the sidecar. The cutover removed the sidecar, its supervisor, the
proxy and the control socket. Every feature now runs in yarvis-server, still
at `/api/sidecar/api/<path>` so every client keeps working. This file records
how the port was done and keeps the conventions the Rust follows.

Performance matters: the point of the port was one process that uses less
memory and CPU than Bun plus Rust. Write the Rust the way you would for a hot
path, and when you see a gain you don't take, add it to the list at the end of
this file.

## What replaced what

| Sidecar | Server |
| --- | --- |
| The Bun process and its supervisor (`src/sidecar.rs`) | The features run in the server process (`src/features/`) |
| The `/api/sidecar/*` proxy (`src/sidecar_proxy.rs`) | Native routes at `/api/sidecar/api/<path>`, behind `features::scopes::native_guard` and its `SCOPE_RULES` (`src/features/scopes.rs`). `/api/sidecar/health`, `/api/sidecar/api/status` and `/api/sidecar/api/db/health` come from `features/startup.rs` |
| The control socket (`src/control.rs`, `core-control.sock`, `controlClient.ts`) | `Core` (`src/features/core/mod.rs`): the same methods as in-process calls, with the same guards (`src/pty/guards.rs`, the slash-command allowlist, `harness::check_assistant_may_launch`, resume only through a `ResumeGrant` from the startup sweep) |
| The sidecar's loopback port for `/ingest/*`, `/mcp`, `/browser/*` and `/ingest/channel` | A second listener on 127.0.0.1 with an OS-picked port (`src/session_listener.rs`), which refuses a `Host` that isn't `127.0.0.1` or `localhost`. Sessions find it through `YARVIS_SERVER_PORT`, with `YARVIS_SIDECAR_PORT` still set to the same port |
| Session tokens derived from the sidecar's bearer | `src/session_tokens.rs`: one random set per server process, and a signing key for `YARVIS_SESSION_TOKEN` that only the server holds |
| Secrets injected as env vars at spawn, and `restart_sidecar` to apply a change | The server reads the secret item when it needs a value, through a short-lived cache that a write updates. A saved MCP secret calls that server's `/refresh` |
| `sidecar/src/settings/store.ts` | `SettingsStore`'s section API (`src/settings.rs`) |
| Drizzle migrations | sqlx (`server/crates/yarvis-db/migrations`); Drizzle is frozen (`yarvis_db::legacy`) |
| `logs/sidecar.log` and `lib/log.ts` | A redacted in-memory tail at `/api/sidecar/api/logs` (`features/logs/`); the desktop app writes the server's output to `~/Library/Logs/com.mikebennett.yarvis/server.log` |
| `yarvis-sidecar channel-relay` | `yarvis-server channel-relay`. On start the server rewrites an open workspace's `.mcp.json` relay entry that names another binary |
| `scripts/browser/host.ts`, `chat.ts`, `frames.ts`, `instances.ts` | `yarvis-server browser-host` (`features/browser/host/`), installed by `scripts/browser/install.ts` |
| The turn detector script and its supervisor | `server/crates/yarvis-server/assets/voice/turn_server.py`, started by the server; `/api/voice/turn-detector/socket` relays in process (`features/voice/socket.rs`) |
| `sidecar/src/omni/catalog.ts` | `src/omni/catalog.ts`; `src/omni/prompt.test.ts` keeps `features/omni_prompt.md` in step |
| `scripts/compile-sidecar.ts`, the `sidecar:*` scripts, the `workspaces` entry in `package.json` | Gone. `tauri.release.conf.json` bundles only `binaries/yarvis-server`, and `[sidecar]` in `server.toml` is accepted and ignored |

## Where things go

| What | Where |
| --- | --- |
| App data (the old Drizzle schema): pool, migrations, test schemas, `Timestamp` | `server/crates/yarvis-db` |
| LLM providers, tool loop, streaming, embeddings (replaces the AI SDK) | `server/crates/yarvis-llm` |
| A feature's service and routes (the old `sidecar/src/<module>/`) | `server/crates/yarvis-server/src/features/<module>.rs`, or a folder for a big one |
| Its tests | `server/crates/yarvis-server/tests/app/<module>.rs`, added to `tests/app/main.rs` |

Each Rust module is named after the sidecar folder it came from, in snake
case (`reviewWorkspaces` became `review_workspaces`), so either is easy to
find from the other. A new feature mounts its router in `features::router`
under `/api/sidecar/api/<path>`. Keep route paths, methods, status codes and
JSON field names stable: the web UI, the macOS app (`apps/macos`) and the
Android app decode them. Prefer tests that go through the HTTP route
(`Api::call`) or the public service functions over tests of private helpers.

### Live updates across processes

A stream or loop in the server that reacts to changes in a table (the alarm
list's SSE stream and its scheduler, say) has to hear of writes a second
instance sharing the database makes. An in-process channel can't. Use
`db_notify` instead:

1. In a migration, add the `notify_change()` trigger to the table
   (`AFTER INSERT OR UPDATE OR DELETE ... FOR EACH ROW`, as
   `0002_notify_changes.sql` does for `alarms`). It sends a `NOTIFY` on the
   channel `yarvis_<table>`, carrying the schema. The prefix keeps the
   channels apart from other apps' on a shared Postgres.
2. Add the channel to the list `AppState::new` passes to `DbNotify::new`.
3. Subscribe with `state.db_notify.subscribe("yarvis_<table>")`. Treat
   `DbNotice::Resync` and a `Lagged` receive like a change: re-read.
   `Resync` comes after every LISTEN, the first included, so a change made
   before the listener started isn't missed either. Drain what's queued
   before re-reading, so a burst costs one re-read. Notices from other
   schemas (other instances, test schemas) never reach subscribers.
4. A stream waits for `db_notify.listening()` before it starts, so a change
   made once the client is connected is never missed. This also keeps tests
   deterministic.

A subscriber that needs to know which row changed uses `notify_row_change()`
instead (`0003_attention_notify.sql`, on `attention_items`). It sends
`<schema>:<id>`, which arrives as `DbNotice::RowChanged(id)`. That defeats
Postgres's folding of identical notices in a transaction, so a statement
that touches 50 rows sends 50: the attention stream drains the queue,
reads the ids in one `WHERE id = ANY($1)`, serializes each frame once and
fans it out to every open stream (`features/attention/hub.rs`). Only the id
goes in the payload, since NOTIFY caps it at 8000 bytes. The function works
on any table with an `id` column, and sends the old row's id on a delete.

The attention stream has no message that tells a client to re-read. So on a
`Resync`, a `Lagged` receive, or a failed read of the changed rows, the hub
ends every open stream, and a stream that falls behind the hub's own buffer
ends alone. The web UI (`src/lib/attentionStore.ts`), the macOS app
(`AttentionModel.runStream`) and the Android app
(`AttentionRepository.attentionLoop`) all reconnect when the stream ends and
re-read `GET /api/attention`, so they catch up. The sidecar's stream had
nothing to recover from: its in-process publish couldn't miss a write.

The listener holds one connection from the app pool for as long as it runs;
`MAX_CONNECTIONS` in `yarvis-db` counts it.

The server's own writes come back the same way, so don't publish them in
process as well, or subscribers hear each change twice. `main` starts the
listener on every instance with a database, background workers or not.

It began as the bridge to the sidecar's writes during the port. With the
sidecar gone, it carries the writes of other instances sharing the database.

## Conventions

- **Database.** `state.db.pool()?` gives the `PgPool` (and a 503 while the
  database is down). Use `sqlx::query_as` with runtime SQL and `#[derive(sqlx::FromRow)]`
  rows; `sqlx::QueryBuilder` for filters that vary. Postgres enums get a
  `#[derive(sqlx::Type)]` enum with `type_name` set. Column names are snake
  case; serialize rows with `#[serde(rename_all = "camelCase")]`, which is what
  Drizzle returned.
- **Timestamps.** Every timestamp in a response is `yarvis_db::Timestamp`. It
  serializes as JavaScript did (`2026-09-01T07:00:00.000Z`), which the native
  apps' decoders expect, and parses what the routes accepted.
- **Schema changes.** A new file in `yarvis-db/migrations/`, named
  `<version>_<what_it_does>.sql`. `sqlx::migrate!` embeds every file in the
  folder, so there is no list to edit. Take the next free number in your
  workstream's block (see "Migration numbers" below). Never edit a migration
  that has run: sqlx checksums its text. `legacy_drizzle/` is frozen.
- **Request bodies.** Take `Bytes` and parse with `features::json_body`, which
  turns a bad body into a 400 the way the sidecar's `safeParse` did. Zod's
  `z.object` ignores unknown keys, so don't use `deny_unknown_fields`. Repeat
  the zod limits (`min`, `max`, enums) by hand. zod 4's `.max()` counts code
  points, so compare `chars().count()`, not the byte or UTF-16 length.
  `json_body` may borrow from the body (`Cow<str>` with `#[serde(borrow)]`),
  so a route that only reads its strings needn't copy them.
  A PATCH field that can be cleared is `features::Patch<T>`, which tells an
  absent field from `null`.
  For a body cap above axum's 2 MB default, take `axum::body::Body` and read
  it with `features::read_body`, which goes through `http_body_util::Limited`
  and answers 413 past the cap. The default limit applies only to the
  `Bytes` and `Json` extractors.
- **Query strings.** `features::QueryPairs` for keys that repeat
  (`?type=a&type=b`); `axum::extract::Query` otherwise.
- **Errors.** Return `ApiError`; it serializes as `{ "error", "detail"? }`,
  which `readErrorDetail` in the web UI already reads. Where the sidecar
  answered `{ error: <zod object> }`, a string message is fine.
- **Scopes.** Nothing to do per route: `native_guard` applies `SCOPE_RULES`
  and puts the `DeviceContext` in the request's extensions
  (`Extension<DeviceContext>`), which replaced the sidecar's
  `X-Yarvis-Device-Id` header. A route that needs a new scope rule adds it to
  `SCOPE_RULES` in `features/scopes.rs`.
- **Logging.** `tracing`, with the sidecar's `[scope]` prefix in the message.
- **Secrets and settings.** In-process now: read the secret blob and
  `SettingsStore` from `AppState` instead of the env vars the supervisor
  injected into the sidecar. The invariants in `AGENTS.md` about the secret
  store (never write after a failed read, hold the write lock) still apply.
  `SecretBlob::read_root` serves a copy cached for up to 60 s, so a route can
  read the blob per request without paying a 1Password call each time. This
  process's own writes refresh it; another process's write shows up within
  the minute. Async code calls `read_root_async`, which runs the read on the
  blocking pool, rather than wrapping `read_root` in `spawn_blocking` itself.
  From a handler, `features::secrets_root(&state)` does that and maps a
  failed read to a logged 500. A credential the sidecar read from its
  environment (it inherited the server's, with the blob's values set over
  it) keeps that fallback: the blob's non-empty value first, then a
  non-empty environment variable (`features::llm::secret_or_env`). For the
  LLM keys that is `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` and
  `CEREBRAS_API_KEY`; other credentials, such as `AZURE_DEVOPS_TOKEN`, go
  through the same helper.
  A module whose sidecar code used `readSection`/`withSection` keeps the same
  top-level key in `settings.json` and goes through `SettingsStore`:
  `read_section::<T>(key)`, and `with_section(key, |current: Option<T>|
  (update, result))`, where `update` is a `SectionUpdate`: `Save(section)`,
  `Remove` (the sidecar's `next: undefined`) or `Keep`, which writes nothing
  (a request that failed validation). From a handler, call the `_async`
  versions; they run on the blocking pool. A `SectionError` converts into
  `ApiError` as a 500 that leaves the section's contents out of the body and
  the log. Define a struct `T` for the section with
  `#[serde(rename_all = "camelCase")]` and a
  `#[serde(flatten)] extra: serde_json::Map<String, Value>` field, on every
  nested struct too, so keys this build doesn't model survive a save.
  Deliberate differences from the sidecar:
  - The sidecar only casts. Here a section that doesn't fit `T` is
    `SectionError::Mismatch`, and `with_section` writes nothing. Decide per
    module whether that means "use the defaults" or a 500, log it once
    there (`read_section` doesn't log, since chat reads `chatConfig` every
    turn), and never save over it.
  - A file that isn't a JSON object reads as empty on both sides, but here
    every write refuses it (`SectionError::Unreadable`, and the setters'
    error names the file) instead of replacing it.
    `settings_are_readable()` tells a missing file (fine) from such a file.
  - `with_section` refuses a key the server's own `Settings` owns
    (`SERVER_FIELDS`); the sidecar's `withSection` refuses the same list.
  - An empty `YARVIS_SETTINGS_PATH` falls back to `~/.yarvis/settings.json`
    here; the sidecar's `??` keeps the empty string.

  The startup copy of the old Postgres config tables into these sections
  (`features::settings`) runs in `start_core`, after the server is already
  listening. On a first start, the first ported module that reads one of
  those sections can run before the copy lands, so it must wait for the
  migration or treat a missing section as "nothing saved yet".
- **Model resolution.** Build the `ProviderContext` for `resolve_model` with
  `features::llm::provider_context(&state.secrets, &state.settings)`; it
  takes no `AppState`, so a background job can call it too. It reads the
  secrets once, and gathers the built-in keys (with the environment fallback
  above), the custom providers this build can resolve with their
  credentials, the `providerModels` rows, `ANTHROPIC_BASE_URL`, and Bedrock
  from the environment. Its `ProviderContextError` converts into `ApiError`
  as a 500. `provider_context_with` takes the environment lookup for the
  keys and `ANTHROPIC_BASE_URL`, for tests. Differences from the sidecar:
  - An empty `ANTHROPIC_API_KEY=""` (or Gemini or Cerebras key) is unset
    here. The sidecar listed that provider as available, then failed to
    resolve its models. A blank `ANTHROPIC_BASE_URL` is likewise unset; the
    sidecar's SDK threw on it.
  - Bedrock, on both sides, takes credentials from the environment only
    (`AWS_BEARER_TOKEN_BEDROCK`, or `AWS_ACCESS_KEY_ID` and
    `AWS_SECRET_ACCESS_KEY`). `~/.aws` profiles, SSO and instance metadata
    (IMDS) are not read.
- **Security rules in `AGENTS.md`** (fencing third-party text in prompts,
  `resolve_in_worktree`, hardened git env, symlink refusal, the approval rules
  for tools, SSRF-guarded fetches) are part of the features' behavior. Keep
  the checks and their tests with the code; never drop one to make a change
  simpler.

### Migration numbers

While the last modules were ported in parallel, each workstream took its
migration versions from its own block of ten, so two branches never picked the
same number. sqlx applies them in version order, and gaps are fine. A new
migration takes a number above every one already in `migrations/`.

| Versions | Who |
| --- | --- |
| `0001`–`0003` | already merged (baseline, alarm and attention notify triggers) |
| `0004`–`0099` | the integrator |
| `01N0`–`01N9` | phase 0 workstream N (0A = `0100`, 0B = `0110`, ... 0G = `0160`) |
| `02N0`–`02N9` | phase 1 workstream N (1A = `0200`, ... 1H = `0270`) |
| `03N0`–`03N9` | phase 2 workstream N (2A = `0300`, ... 2H = `0370`) |
| `04N0`–`04N9` | phase 3 workstream N (3A = `0400`, ... 3E = `0440`) |
| `0500`–`0509` | the cutover |

### Workstream notes and the security checklist

`docs/rust-port/notes/` has one file per workstream, listed in its
`README.md`. Each records what its port does differently from the sidecar.
`docs/rust-port/security-checklist.md` maps each security rule in
`AGENTS.md` to the workstream that carried it over, with the test that proves
each one. A rule a port changed on purpose stays unticked, with a note in that
workstream's file.

## Libraries

| Bun | Rust |
| --- | --- |
| hono | axum (already the server's) |
| drizzle-orm, postgres | sqlx (runtime queries) |
| ai, @ai-sdk/* | `yarvis-llm` |
| zod | serde + hand-written checks |
| croner | `croner` crate, or `cron` if it parses the same expressions |
| fetch (to a fixed, trusted host such as Google) | `reqwest` with rustls; one client per service, kept in `AppState` so connections are reused |
| yaml | `serde_yaml_ng` (maintained fork) |
| diff | `similar` |
| htmlparser2 | `html5ever`/`scraper`, or a hand-rolled tokenizer where the sidecar's extraction depends on its exact behavior |
| JavaScript regexes without lookahead | `regex` (linear time). Lookaheads are rewritten as alternations; `\s` is spelled out as JavaScript's set and `\b` is ASCII (`(?-u:\b)`), as in a JS regex without the `u` flag. Used by clipboard screening |
| @modelcontextprotocol/sdk, @ai-sdk/mcp, @hono/mcp | `rmcp` |
| pgvector (Drizzle's `vector` column) | `features::memory::vector::VectorRef`, a hand-written `Encode` of the binary `vector` format. The `pgvector` crate supports only sqlx 0.8. Swap to it when it supports 0.9 |
| `lib/guardedFetch.ts` with the pinned transport, for a GET of a URL nobody vetted | `yarvis_llm::untrusted::get_untrusted`: a resolver that refuses private addresses, so the address checked is the one connected to, the check on every redirect hop, a size cap and one deadline |

Pick another crate only with a reason, and write it down here.

## Commands

```bash
cd server
mise exec -- cargo fmt --all
mise exec -- cargo clippy --all-targets --no-deps -- -D warnings
TEST_DATABASE_URL=postgres://localhost:5432/yarvis_test mise exec -- cargo test --test app <module>
TEST_DATABASE_URL=postgres://localhost:5432/yarvis_test mise exec -- cargo test --all-targets --no-fail-fast
```

The test role must be able to create databases (the migration tests need a
`public` schema of their own). In Claude Code's sandbox, the tests that bind a
Unix socket or open a PTY fail with "Operation not permitted"; that is the
sandbox, not the code.

## Status

The port is finished and the sidecar is removed. Every module runs in
`server/crates/yarvis-server/src/features/`, and "What replaced what" above
lists what took the place of the sidecar's process, proxy and control socket.
The cutover's own notes are in `docs/rust-port/notes/cutover.md`.

The table below records the modules that moved before the parallel
workstreams, as each one landed, with what it does differently from the
sidecar. Where a row says something still ran in Bun, a later workstream
moved it. The workstreams' differences are in `docs/rust-port/notes/`.

| Module | State when it moved |
| --- | --- |
| db (migrations) | done: sqlx baseline, Drizzle catch-up |
| cc | done (routes, parsers, file readers). Any `read`-scope device can read every transcript and the whole prompt history, as through the proxy; narrowing that is a product decision |
| events | done (service, routes); `tools.ts` moves with chat |
| todos | done (service, routes); `tools.ts` moves with chat |
| settings | done: the section API on `SettingsStore` (`store.ts` stays for unported modules) and `migrateStructuralConfig`, which runs at server startup |
| alarms | done (service, routes, stream, scheduler); `tools.ts` moves with chat. The sidecar's tools still write alarms; the server hears of it through `db_notify` |
| google | calendar routes, token store and refresh, OAuth callback done; `tools.ts` and `getEvent` (only the tools use it) move with chat |
| tasks | done (service, routes, reconcile, similarity); `tools.ts` moves with chat |
| projects | done (service, routes); `tools.ts` moves with chat |
| clipboard | done (service, routes, screening) |
| attention | routes under `/api/attention` (list, stream, patch, clear) and the service; the stream is fed by the `attention_items_notify_change` trigger (through `db_notify`), so rows the sidecar writes reach it. Still in Bun: `/ingest/*` (hooks call the sidecar's port with the attention token), `/api/attention/permissions` (shares in-memory state with `/ingest/permission`), `raise.ts`, `category.ts`, `navTarget.ts`, `permissions.ts`. Changes from the sidecar: the stream also sends the items a `completed` item resolves, which the sidecar stored but never published; `PATCH` with a malformed id is a 404, not a 500; the stream ends when the listener reconnects or falls behind (see "Live updates across processes"); deleting a workspace streams its items, with `workspaceId` null (the foreign key's `ON DELETE SET NULL` fires the trigger), where the sidecar sent nothing. The `sessionKey` length check counts code points, as zod 4's `.max()` does (`"😀"` passes `.max(1)`), so a key of 256 emoji is accepted by both, though it is 512 UTF-16 units in a browser. Any `read`-scope device sees every item, hook payloads included, as through the proxy and as with `cc`; narrowing that is a product decision. Follow-up: the sidecar's own `/api/attention` routes are still mounted, and a trailing-slash path (`/api/attention/`) still reaches them through the proxy; at the end of the port, unmount all of them except `/permissions` |
| llm | `yarvis-llm` crate in place. `features::llm` reads the `providerModels` section; the llm routes (`/api/model-catalog` and the rest) are not ported yet |
| customProviders | done (service, routes, connection and model tests), on `yarvis-llm` for model resolution and the guarded GET. `features::llm` reads the `providerModels` section; its routes (`/api/model-catalog`) move with llm. The sidecar's `urlSafety.ts` now refuses all of fec0::/10, as `yarvis-llm` does, and both refuse control characters in a provider name. Differs from the sidecar: the model list is capped at 8 MiB, and a malformed section is a 500 rather than read as it is |
| omni | done (service, routes). `catalog.ts` stays the source of the system prompt (the web UI types its renderers from it), and moved with the cutover to `src/omni/catalog.ts`; the server embeds a generated copy, `features/omni_prompt.md`, which `src/omni/prompt.test.ts` keeps in step. `features::llm::provider_context` gathers what `resolve_model` reads. Differs from the sidecar: a 400 carries a string, not zod's error object; a key changed in Settings applies without a restart; bodies are capped at 40 MiB |
| memory | done (store, embedder, embeddings config, ranking, validity, decisions, ingest, recap, debug, routes). `tools.ts` and `PendingQuestions`' callers move with chat. `tasks_completed_between` is in `features::tasks` for the recap. Differs from the sidecar: routes that don't embed (list, delete, recap without a model) no longer fail on a bad embeddings config. Secrets are read per embedding request, so a provider change needs no restart before a re-embed, and an unreadable secrets store is an error rather than a quiet switch to the hash embedder. A malformed id on `DELETE /{id}` answers `{deleted:false}` instead of a 500. A search `limit` is clamped to 0–100 instead of passed through (a negative or fractional one was a 500). A row with a kind this build doesn't know is a 500 (the sidecar scored it `NaN`), and a memory with a zero vector (hash-embedded text with no ASCII words) scores as unrelated instead of `NaN`. The embeddings `baseUrl` must pass the outbound-URL check (loopback allowed), on save and when the embedder is chosen. An ingest that fails in the database answers 500 without the database's message; a provider or fetch failure is still a 502. The recap fences its material with a nonce (`features::fencing`, from `lib/fencing.ts`), as the sidecar's recap now does too |
| voice | done for config, providers, `/transcribe`, `/speak`, saved voices and their clips, and the Voice Studio (`features/voice/`). The speech clients use `yarvis-llm`'s guarded same-origin requests, and `/speak` streams the provider's audio as it arrives. The speech server (`/voice/server…`) and the turn detector (`/voice/turn-detector…`) stayed in the sidecar at first, which supervised both processes; both later moved into the server. Differs from the sidecar: a redirect to another origin is refused rather than re-checked and followed, and the address is checked statically, not pinned at connect (as for custom providers); JSON bodies are capped at 5 MiB and a studio take at 64 MiB; a secrets read that fails lists the built-in providers as unavailable but fails a speech call with a 500; a malformed `voiceConfig` or `voiceProfiles` section, or a clip file that can't be written, is a 500 rather than a 400 |

## Optimizations noticed, not taken

- Each test creates a schema and runs the 1,500-line baseline (~100 ms).
  Cloning a migrated template database (`CREATE DATABASE ... TEMPLATE`) per
  test binary and handing out schemas from a pool would cut that.
- `features` lives in the `yarvis-server` crate. If incremental builds get
  slow as modules land, split the big modules (workspaces, review workspaces,
  PR) into crates of their own.
- `page_events` runs the list and the count as two queries; a
  `count(*) OVER ()` window would do it in one round trip and one scan. An
  `OFFSET` past the end then returns no total, so it needs a fallback count.
- Event search (`?q=`) matches `payload::text` with `ILIKE`, a sequential
  scan that grows with the log, which has no retention. A `pg_trgm` GIN index
  or a generated `tsvector` would fix it; a `(type, occurred_at)` index would
  serve the filtered browse and `last_workspace_views`. Each is a new
  migration.
- `update_todo` reads the row, then writes it, then logs the event. One
  `UPDATE` with `notes = notes || jsonb_build_array(...)` and a `CASE` for
  `closed_at` would save a round trip and stop two concurrent notes from
  losing one (the sidecar has the same race).
- `QueryBuilder` filters produce a different SQL text per combination, each a
  prepared statement in sqlx's per-connection cache (100 by default). Fine
  now; watch it as more modules use the pattern.
- The pools keep no idle connection (`min_connections` 0), so the first query
  after 10 quiet minutes pays a connect. `.min_connections(1)` would avoid it.
- `Store` (the server's schema) and `Db` (the app's) repeat the same pool
  setup and `migrate_with_retry`. The `Store` pool still pings before every
  acquire; `Db` pings only connections idle over 30 s. Share one helper.
- `testing::new_schema` drops stale test schemas on every call. A
  process-wide `OnceCell` would do it once per test binary (the store's
  harness has the same pattern).
- `settings.json` has no cross-process lock. Each server serializes its own
  writes, but a save from a second instance sharing the file can still land
  between the other's read and write and undo it. The app has always
  accepted that.
  Each save writes its own uniquely named temp file, so two saves can't mix
  their bytes, but the later rename still wins.
- Every section read parses the whole file, and every write re-reads it.
  Nothing is cached because another process may write it. A cache keyed on
  the file's mtime and size would skip most parses on the hot paths (chat
  reads `chatConfig` every turn).
- `serde_json` here is built without `preserve_order`, so the server writes
  `settings.json` with its keys sorted. Harmless, but a save reorders a file
  written by hand or by an older build.
- A save doesn't fsync the temp file before the rename, so a
  power loss right after a save can leave an empty `settings.json`.
- A server setter (`SettingsStore::update`) parses the file twice: once into
  `Settings`, then again as a document to overlay the fields onto. One parse
  into a `Map`, with `Settings` decoded from it, would do.
- `read_section` parses the whole document into `Value`s to pull one key out.
  If sections grow, parsing into `Map<String, Box<RawValue>>` (serde_json's
  `raw_value` feature) and decoding only the one wanted would skip the rest.
- Read a module's section once per turn or request and pass it down, rather
  than calling `read_section` per token, event or tool call.
- The alarm scheduler sleeps until the next alarm is due, but never past 30 s
  (`MAX_WAIT` in `features/alarms.rs`): a timer can come back late after the
  machine sleeps. Changes from other processes arrive through `db_notify`,
  and a resync covers any missed while its connection was down, so the cap
  is only there for sleep. Checking the wall clock on wake (a short periodic
  tick comparing `Instant` and `SystemTime`) would let it go.
- The scheduler's own claim comes back to it as a notice, which costs one
  empty check per ring. Skipping notices that arrive during a check would
  save it, at the risk of missing another process's change made then.
- The calendar routes read the client secret from the secret store on every
  request (a Keychain or `op` call, on a blocking thread). The sidecar had it
  in its environment. A cache needs invalidating across processes, since the
  desktop app writes the secret too, so it isn't done yet.
- `get_valid_access_token` can refresh twice when two calendar requests find
  the token expired at once (the sidecar has the same race). Both write the
  same row, so it costs a call to Google, not data. A per-process mutex
  around the refresh would make it one call.
- `find_meeting_alarm` filters by label with no index; `alarms` has only
  `(status, fire_at)`. Fine at hundreds of rows. An index on `label` would
  help if the history grows.
- `cc` `list_sessions` and `list_projects` parse every transcript in a
  project one after another on a single blocking thread. A project with
  hundreds of sessions would finish sooner with the files spread over the
  blocking pool (or a small thread scope), and `list_sessions` would be cheaper
  still if the summary were cached by (path, mtime, size), since a transcript
  that hasn't changed summarizes the same.
- `cc` `recent_history` parses all of `history.jsonl` to return the newest
  few. Reading backwards from the end of the file would stop after `limit`
  lines (with no `project` filter), which matters once the file is large.
- `cc` `latest_session_file` stats every transcript in the project to find the
  newest, and the workspace views call it per workspace. A `read_dir` loop that
  keeps only the newest (no `Vec`, no sort) would do, and so would caching it
  per project dir with the directory's own mtime.
- `cc` `get_transcript` builds the whole entry list, then the response from
  it. Streaming the JSON array as entries are parsed would hold neither.
- `parse_session_summary` and `parse_recent_activity` allocate a `String` per
  timestamp they keep; reusing one buffer (and only copying at the end) would
  save an allocation per line.
- `read_tail_activity` reads the tail into a `Vec`, then parses it with
  `read_until`, which copies each line again. Splitting the in-memory slice on
  `\n` would parse the lines where they sit.
- The `cc` directory listings join and `stat` each file name; `DirEntry::metadata`
  skips the path lookup.
- `project_overview` reads the project, then its items and open tasks. The
  sidecar did the same, so a missing project costs one query; running all three
  at once would save a round trip on the common path and waste two on a 404.
- `upsert_project` on an existing name reads, then updates, then logs. A
  single `INSERT ... ON CONFLICT (lower(name)) DO UPDATE SET summary =
  coalesce(nullif(projects.summary, ''), excluded.summary), ...` would do the
  gap-filling in one statement, but the created-or-found flag and the
  `project.updated` event need `xmax = 0` and a changed-columns check; not
  worth the subtlety for a call that runs once per mention.
- `completion_candidates` loads every open task and up to 200 events and
  compares them pairwise in memory. Fine for a personal list; an inverted
  index from token to task would make it linear in events.
- `similarity` compares by building a `HashSet<String>` per title. Interning
  tokens (or hashing them to `u64`) would avoid the allocations, which only
  matters if the open list grows past a few hundred tasks.
- `complete_tasks` (a confirmed reconciliation) writes one event per task, one
  insert each. A multi-row insert would do it in one round trip.
- The `tasks` table has no index beyond its primary key. Every list scans it;
  fine for a personal list, but `(status, scope, target_date)` would serve the
  default listing if it ever grows.
- Events are written outside the transaction of the change they record, in
  every ported module, so a crash between the two loses the event. A
  data-modifying CTE (`WITH changed AS (UPDATE ... RETURNING *) INSERT INTO
  events ...`) would make them atomic; it is a cross-cutting change.
- `project_overview` ordered open tasks by `target_date` alone, as the sidecar
  did, which leaves ties in no stable order. The port adds `created_at` as a
  tiebreaker (no existing expectation depends on the old order).
- Clipboard screening's rule set runs at about 660 MB/s on clean text, and
  the entropy fallback's token split costs more than the set, so a literal
  prefilter (`aho-corasick`) isn't needed (`credential-url` has no literal
  prefix to filter on anyway). The tokenizer could work on bytes instead of
  chars; it must keep splitting on JavaScript's whitespace and treat any
  non-ASCII byte as poisoning its token.
- The clipboard list's `ORDER BY` can't use `clipboard_entries_ranking_idx`,
  and `ILIKE '%q%'` scans the table. Fine at personal scale; if it grows, add a
  `(pinned DESC, last_used_at DESC NULLS LAST, created_at DESC)` index and
  `pg_trgm`.
- Clipboard entries' label and tags aren't screened for credentials, only the
  content, as in the sidecar. Worth an issue.
- `/scan` parses a body of up to 500 texts with borrowed strings, but a text
  with astral characters (rare) is copied once to count them as two units.
  Rewriting the patterns to count code points would drop that copy at the cost
  of departing from the sidecar's lengths.
- Clipboard entry ids are checked by shape, then parsed again by `Uuid`
  (`features::parse_uuid`). Postgres could take the string and cast it
  (`$1::uuid`), skipping the parse on the Rust side.
- The `db_notify` listener holds one connection of the app pool. A dedicated
  connection outside the pool (`PgListener::connect` with the URL) would
  leave all 16 to the routes.
- `create_attention` opens a transaction even when the item isn't
  `completed` and there is nothing to resolve first. The insert alone would
  do then, saving the `BEGIN`/`COMMIT` round trips.
- `/speak` streams the provider's audio without a `Content-Length`. Passing
  the provider's length through when it sends one would let the player know
  the clip's duration up front.
- The OpenAI-audio transcription copies the recording once into a single
  multipart buffer. Sending the parts as a chained stream would skip that
  copy (recordings are capped at 25 MiB).
- The model test parses `settings.json` twice (`customProviders` and
  `providerModels`). One read handing back both sections would halve that.
- `list_custom_providers` deserializes every row into owned `String`s and
  re-encodes it. A borrowed `RawValue` pass-through for the fields the route
  doesn't touch would skip that, if the list grows.
- `provider_context` parses `settings.json` twice on every Omni generation (the
  custom providers and the catalogue). One read of both sections would do.
- `save_layout` takes two round trips and two concurrent saves of a new name can
  both insert (as in the sidecar). A unique index on `name` and one
  `INSERT ... ON CONFLICT` would fix both; it needs a migration that first
  removes any duplicates.
- Getting a layout decodes `spec` into a `Value` only to re-encode it. A
  `RawValue` column would pass it through.
- The Omni event stream sends no SSE keep-alive, so an idle connection can be
  dropped while a model thinks. Before enabling axum's `KeepAlive`, check that
  the web `streamSSE` and the macOS `OmniAPI` parsers skip `:` comment lines.
- Every memory route that embeds reads `settings.json` and the secrets blob
  to pick the embedder; the sidecar picked once at startup. The blob read is
  cached (see `SecretBlob::read_root` above), so only the settings parse is
  paid per search or write.
- `MemoryStore::confirm` reads the row, then updates it: two round trips. The
  new `valid_until` could be computed in the `UPDATE` itself.
- The memory list runs the page and the count as two concurrent queries. The
  same `count(*) OVER ()` note as `page_events` applies.
- A re-embed sends 64 texts per embedding call, as the sidecar did. The
  OpenAI client already batches 100 at a time, so 100 would halve the calls
  for a big store. It now pages by id and writes each batch with one
  `UPDATE ... FROM unnest(...)`, where the sidecar loaded every row first
  and sent one `UPDATE` per memory.
- Search reads `max(limit, min(limit * 4, 40))` candidates by distance and
  re-ranks them in Rust by strength and validity. Ranking in SQL would need
  the decay formula there too. Not worth it at these sizes.
- The hash embedder's 1536-float vector is built fresh per call. Fine, since
  it is only the no-provider fallback.
