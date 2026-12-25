# Development

This page is for working on Yarvis itself. To get a dev build running for the
first time, start with [Getting started](getting-started.md). For conventions
an agent (or a person) should follow when changing the code, read
[`AGENTS.md`](../AGENTS.md).

## Architecture

Three pieces, each with a clear owner:

- **yarvis-server** (`server/`). A Rust (axum) server that owns secrets,
  settings, every terminal session and the app's features: it reads and
  writes Postgres (and owns its schema), makes every LLM call, and runs
  memory, the background jobs and the Telegram bot (`src/features/`, served
  at `/api/sidecar/api/<path>`). It also serves the built web UI. See
  [client-server.md](client-server.md). The features were ported from a Bun
  sidecar, since removed ([rust-port.md](rust-port.md)).
- **Tauri app** (`src-tauri/`). A thin desktop client: the window, tray,
  notifications, global hotkeys, clipboard history and alarm takeovers. It
  starts a local yarvis-server (the default) or connects to one on another
  machine, keeps its device token in the Keychain, and points its window at the
  server, which serves the UI.
- **React frontend** (`src/`). Vite, TypeScript and Tailwind. yarvis-server
  serves it and is the only thing it talks to, on the page's own origin with a
  device token. Core commands (settings, secrets, terminal control) go through
  `core()` to `/api/core`, feature calls through `/api/sidecar/api`, and
  events and terminals over WebSockets. Inside the Tauri window, the clipboard
  history, window focus and alarm takeover go to the Tauri bridge instead. See
  [client-server.md](client-server.md).

Data lives in PostgreSQL with pgvector. Non-secret settings live in
`~/.yarvis/settings.json`. See [Configuration](configuration.md).

## Commands

Run these from the repo root.

```bash
bun run tauri dev                 # the full app: builds server/, starts Vite, then the Tauri app starts the server
bun run tauri:build               # a release bundle with the server (see Nightly builds)
bun run dev:instance <name>       # a second copy beside your main one
bun run dev:server <name>         # a second server and web app with its own data
bun run e2e                       # the server and built UI in Chromium (see docs/client-server.md)
bun run demo                      # record screenshots and video of the UI (see demo/README.md)

bun run test:affected             # the tests your change can reach (see Running tests)
bun run test                      # every frontend test (src/) and dev-script test (scripts/)
bun run voice:test-turns          # continuous voice's Python turn logic; needs uv
bun run typecheck                 # frontend tsc --noEmit
bun run build                     # typecheck + vite build

bun run check                     # biome lint + format check
bun run check:write               # the same, fixing what it can

cargo fmt --manifest-path server/Cargo.toml --all
cargo clippy --manifest-path server/Cargo.toml --all-targets --no-deps -- -D warnings
cargo test --manifest-path server/Cargo.toml --all-targets   # needs TEST_DATABASE_URL (see Test database)

cargo fmt --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets --no-deps -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --all-targets
(cd src-tauri && cargo audit)     # run from src-tauri/ so its accepted-advisory list applies
```

### Debug info

Dev and test builds of `server/` and `src-tauri/` keep only file and line debug
info (`debug = "line-tables-only"` in each `Cargo.toml`), which makes them
faster to build and smaller: about half the size for the server. Panics and
backtraces still show file and line, but a debugger can't show variables. To use
a debugger, build with full debug info:

```bash
CARGO_PROFILE_DEV_DEBUG=full cargo test --manifest-path server/Cargo.toml -p yarvis-git
CARGO_PROFILE_DEV_DEBUG=full bun run tauri dev      # the app and its server
```

Cargo keeps both kinds of build in `target`. To get the space back, run
`cargo clean --manifest-path server/Cargo.toml`, and the same for
`src-tauri/Cargo.toml` if you built the app. That removes the normal build too,
so the next one starts from scratch. Release builds have no debug info either
way.

### Changing the schema

yarvis-server owns the `public` schema. It migrates it with sqlx
(`server/crates/yarvis-db`) when it starts. To change the schema:

1. Add a new file in `server/crates/yarvis-db/migrations/`, named
   `<version>_<what_it_does>.sql`, with a version above every existing one.
   `sqlx::migrate!` embeds every file in the folder. Never edit a migration
   that has run: that breaks its checksum.
2. Leave `server/crates/yarvis-db/legacy_drizzle/` alone. It is frozen. It
   only catches up a database Drizzle built before handing it to sqlx (see
   `yarvis-db/src/legacy.rs`).

yarvis-server's own tables (the `yarvis_server` schema: devices, events,
approvals, security keys) migrate from
`server/crates/yarvis-server/migrations/`. Add the file there and append it
to `MIGRATIONS` in `src/store.rs`; never edit one that has shipped.

## Running tests

While you work, and before you open a pull request, run the tests your change
can reach:

```bash
bun run test:affected                 # every suite the change touches
bun run test:affected server          # one suite: frontend, server, tauri or macos
bun run test:affected --base HEAD~1   # changes since another commit
bun run test:affected --all           # every test in those suites
```

It compares your working tree with where your branch left `origin/main`, and
prints what it picked and why. The server's tests need `TEST_DATABASE_URL`
([Test database](#test-database)) and
[cargo-nextest](https://nexte.st) (`brew install cargo-nextest`).

- **Frontend:** the test files that import a changed file, directly or not
  (`bun test --changed`). A change Bun can't trace through imports runs the
  whole suite: the lockfile, `package.json`, the test preloads and config, or
  `ci.yml` itself. A few tests that read repo files from disk or scan the
  source tree run every time (`alwaysRun` in `scripts/affected-tests.ts`).
- **Server:** every unit test, every other crate's tests and the auth, vault
  and PTY tests always run. Only `tests/app`, where nearly all the time goes,
  is narrowed. A changed feature (`src/features/<name>`) runs the `tests/app`
  modules named after it, those named after a feature that uses it directly,
  and those that call it. The safety modules always run (`ALWAYS_RUN` in
  `scripts/affected-server-tests.ts`). Everything runs for a change the script
  can't trace to a feature: a migration, another crate, code outside
  `src/features`, `Cargo.lock`, the test helpers, or a deleted file. It also
  does for the few features the rest rely on (`SHARED_FEATURES`).
- **src-tauri and the Mac app:** the whole suite, when that folder changed.

It doesn't run the Android app's tests (`apps/android/README.md`), the
end-to-end test or the voice turn tests.

The server's features depend on each other in a loop, so the script stops at
direct users rather than selecting nearly everything. A change can still break
a feature further away. The nightly run catches that.

## Test database

The server's tests run against a real Postgres. Create a separate test
database once:

```bash
createdb yarvis_test
psql -d yarvis_test -c 'CREATE EXTENSION IF NOT EXISTS vector;'
```

Then run the tests with `TEST_DATABASE_URL` pointing at it:

```bash
TEST_DATABASE_URL=postgres://localhost:5432/yarvis_test bun run test:affected server
```

The tests fail at once without `TEST_DATABASE_URL`. Never point it at your
real `yarvis` database. The role needs `CREATEDB`, because nearly every test
gets a database of its own beside that one:

- The first test to need a set of migrations runs them once, in a template
  database (`yarvis_testdb_template_<time>_<hash>`). The hash is of the
  migrations, so a changed one gets a new template. After changing the code
  that runs them, drop the template by hand.
- Each test clones the template (`yarvis_testdb_clone_<time>_<random>`) and
  drops its clone when it ends, passed or failed. A clone is about 12 MB.
- A killed run can't drop its clones. Later tests drop clones older than an
  hour, and templates older than a day, that nothing is connected to. A
  template still wanted is built again.

Tests that run migrations, or open several stores or the binary on one schema,
make a schema in the `TEST_DATABASE_URL` database instead
(`yarvis_test_<time>_<random>` or `yarvis_dbtest_<time>_<random>`), and a run
drops the ones older than an hour. The code is in
`server/crates/yarvis-db/src/testing/clones.rs`. The end-to-end
test (`bun run e2e`) needs it too, and the `psql` CLI.

Settings kept in `settings.json` (custom providers, voice config and so on)
aren't in Postgres, so a fresh database doesn't reset them.
`yarvis_server::testing::state` gives each test its own `settings.json` in a
temp folder, so a test never writes your real one.

The lockdown on headless agent runs (`server/crates/yarvis-agent-cli`) is
checked against the real Claude Code by its `tests/canary.rs`. It needs a
signed-in `claude` and network access, so it is ignored by default and no
suite runs it:

```bash
cargo test --manifest-path server/Cargo.toml -p yarvis-agent-cli --test canary -- --ignored --nocapture
```

Run it after upgrading Claude Code or changing how those runs are started. It
covers Claude Code only. An OpenCode run's lockdown (`opencode.rs` in the same
crate) is checked by
the tests against a fake `opencode` and, for the sandbox profile, the real
`sandbox-exec`; check it against a real OpenCode by hand after upgrading
OpenCode, with a checkout whose `opencode.json` and `.opencode/plugins` try
to run code. A Pi run (`pi.rs`) is the same: a fake `pi` in the
tests, the real `sandbox-exec` running Node under its profile, and a real Pi
by hand after upgrading it.

Frontend tests use `bun test` with happy-dom. The preload in
`src/test/setup.ts` registers the DOM, pins the timezone and stubs the Tauri
APIs. Component tests stub the feature API client (`src/lib/api`) through
`stubSidecarApi` in `src/test/sidecarApi.ts` (cleared with `resetSidecarApi`
in `afterAll`), never their own `mock.module` of it, and render with `renderToHtml` from `src/test/render.tsx`.

## Git hooks and CI

`bun install` installs a lefthook pre-commit hook. On staged files it runs:

- `biome check --write`, re-staging what it fixes,
- a check that `bun.lock` names no private registry (see `AGENTS.md`),
- `cargo fmt`, re-staging what it fixes,
- `cargo clippy -D warnings`, which blocks the commit if it fails.

CI (`.github/workflows/ci.yml`) runs the frontend tests, the server's tests
(against a `pgvector/pgvector:pg16` container whose role can create
databases), the frontend and `video/` typechecks, Biome, `bun audit --prod`,
`cargo fmt --check`, `cargo clippy`, `cargo test` and `cargo audit`.

The server's checks are split over several jobs:

- **Server lint** runs `cargo fmt --check` and `cargo clippy`.
- **Server test build** builds the tests once, saves them as a
  [nextest archive](https://nexte.st/docs/ci-features/archiving/), and runs the
  doctests.
- **Server tests** is three jobs that each run a third of the selected tests
  from that archive, on a Postgres of their own. To change how many there are,
  edit the `shard` list in `ci.yml`.
- **Server (fmt, clippy, test)** passes only when all of those did. Use this
  one as the required check.

The archive is kept for three days. After that, re-run every job rather than
only the failed ones.

On a pull request, the frontend and server jobs run only the tests the change
can reach, picked as in [Running tests](#running-tests). A push to main does
the same for what it changed since the commit main was at before. If that
commit can't be fetched, everything runs.

Whole jobs are gated by folder too: the `src-tauri` jobs (fmt, clippy, tests)
run only when `src-tauri/` changed, the server jobs only when `server/` or the
scripts that pick its tests did, and
the native macOS and Android app jobs work the same way for `apps/macos/` and
`apps/android/`. `cargo audit` always runs, since a new advisory doesn't need a
code change.

The end-to-end job runs on every change, but builds the server only when
something it is built from changed. Otherwise it reuses the binary a run on
main saved. `scripts/e2e-server-cache.ts` works out the key: `server/`,
`.cargo/`, `ci.yml`, the Rust toolchain, the runner image, and the names of the
files in `docs/`. The text of the docs isn't in it, so an end-to-end test that
reads a page through the server needs `docs` moved to `BY_CONTENT` there. Only
main saves a binary, and the nightly run always builds.

Every night the same workflow runs everything on main. It also does when
started by hand (`gh workflow run ci.yml`), and on every push to main once
`VERIFY_MODE` is `enforce`, because the automatic revert of a bad auto-merge
acts on the push's own run. GitHub emails a failed nightly run to whoever last
edited the schedule in `ci.yml`.

Dependabot (`.github/dependabot.yml`) opens weekly version updates for Bun,
Cargo, uv, Gradle, Swift and GitHub Actions, with most minor and patch bumps
grouped into one PR per ecosystem. It waits 7 days after a release, like
`bunfig.toml` and `.cargo/config.toml`. A new project needs an entry in
`dependabot.yml`, which `scripts/dependabot.test.ts` checks. Some things stay
manual:

- The Bun pin (see `AGENTS.md`).
- Security updates for Bun packages, which Dependabot doesn't offer. CI's
  `bun audit --prod` covers only the root's production dependencies, not dev
  dependencies or `video/`.
- A Cargo PR that bumps a crate the bridge uses fails CI until
  `server/crates/yarvis-bridge/Cargo.image.lock` is updated to match.
- A uv PR that bumps a speech package fails CI until the versions in
  `server/crates/yarvis-server/src/features/voice/server.rs` match.

## Verifying a PR for merge

The `/verify-pr` Claude Code skill checks a PR is ready to merge and posts a
short verification report on it. The report covers the goal, diff coverage,
whether the new tests fail without the change, how many small breaking edits to
the changed lines the tests catch (mutation testing with Stryker, for
TypeScript), reliability, security, complexity, maintainability and UI. It runs
locally, since it needs the test database and the demo harness.
`scripts/verify/` holds the parts that measure and post.
[How PRs merge through verification](verification.md) shows how the report,
the CI gate, the merge reviewer and `/approve` fit together, and why reports
are signed. This section is the reference for the settings and rules.

Only run it on another contributor's PR the way the skill says to. Their
tests and scripts would run with your `gh` login, so the skill measures their
PR without running any of its code.

The `Verify` workflow (`.github/workflows/verify.yml`) reacts to two kinds of
PR comment from users with write access, and acts as the yarvis GitHub App:

- **A report** from a user in `VERIFY_TRUSTED_USER_IDS`, signed by a key in
  `VERIFY_ALLOWED_SIGNERS`, for this PR and its current head. The workflow
  sets a `Verification report` commit status on that commit. The status is
  always a success: it records that a current report exists, and its
  description carries the verdict. If the PR is a maintainer's, not a draft,
  low or standard risk, and the report's verdict is `auto`, the bot also
  approves it and turns on squash auto-merge. A `visual` verdict waits for you
  to look at the screenshots and comment `/approve`. A push makes the report
  stale, so run `/verify-pr` again, or `/verify-pr <N> --recheck` to
  re-verify only what the last report flagged plus the new commits.
- **`/approve`** from a trusted user. The bot approves the current head and
  turns on auto-merge, marking a draft ready first. This is how a maintainer
  merges their own PR, since GitHub won't let them approve it. On an outside
  contributor's PR, write `/approve <sha>` with the commit you reviewed, so a
  push made after you read the diff isn't approved with it. Anything else after
  `/approve` is ignored.

Low- and standard-risk PRs can merge on a report alone; high-risk ones need
`/approve`. A PR's tier is the strictest of three things:

- **The risk assessment** in the report: how much harm the change could do,
  judged from what it does, whatever part of the app it is in. A UI change
  that writes a secret, launches a command, changes which tools ask before
  running, or sends data somewhere new is high risk. One that only moves
  things around on screen is low. The `/verify-pr` skill makes this call and
  signs it into the report.
- **A floor from the changed paths** (`scripts/verify/tier.ts`, from both
  sides of any rename), which the assessment can't lower. It is high for the
  verifier itself and its workflows, agent instructions and hooks
  (`CLAUDE.md`, `AGENTS.md`, `.claude/`), secrets and shell access, app
  permissions, feature request handling, agent tool approvals, the MCP
  server, settings, or what the Chrome extension may do. A dependency change
  that only adds, removes or bumps registry packages, a migration that only
  adds tables, columns, types or plain indexes, and more than 300 changed
  lines of code, are standard. "Only adds" is an allowlist of exact statement
  shapes in `server/crates/yarvis-db/migrations/` (`scripts/verify/tier.ts`);
  anything else in a migration is assessed. Install
  hooks, `verify:` scripts, lockfile sources outside the registry, the root
  `bunfig.toml`, `tsconfig.json` and `.npmrc`, any `node_modules/` or nested
  package or tsconfig outside `video/`, `.github/actions/`,
  and any `.github/` change whose added lines name a secret, a write
  permission or a trigger that runs with them are high. The skill's supply-chain check raises a dependency
  change to high when it finds a real risk.
- **Files sent for assessment.** Other workflows and `.github/` files, git
  hooks, build and test config, the database schema, other migrations, and
  any other dependency-file edit (a script, a hook, a git or path source) are
  flagged rather than marked high. The skill rates each one standard or high
  from what the change does, and signs the paths it rated; the gate counts a
  flagged file the report didn't rate as high. Anything else starts low: no area is presumed
  safe or risky.

Tests, docs and lockfiles don't count toward the line limits.

Separately from the tier, the report scores the PR's **impact**: how likely
it is to break something, and how far that would spread. The skill lists
each independent change with its kind (passive, reorganization, addition,
removal, interface or logic), its reach (leaf, local, shared or core, helped
by the importer counts `collect` takes from the import graph), and whether
tests prove it. Unlike the review workspace's report, it takes no `internal`
flag, since this band can auto-merge. `scripts/verify/shared/impact.ts` turns
that into a band from 1 to 5 with a fixed table, then raises it when the PR
bundles many changes. Additions don't count toward that, since only other
new code reaches them. The report checks the classification against the facts and never scores below
them: a `proven` claim coverage doesn't back counts as partly tested, a
change that could alter behaviour (logic, interface, removal, or an unproven
reorganization) counts at no less than its files' measured reach, and a
changed code file the review left out counts as an unlisted logic change,
at `shared` reach when the import graph doesn't cover it. Only a logic or
interface entry can cover a folder. A band of 4 makes the verdict at least `agent`, and the report lists those
changes under "Needs attention" with what to check. A band of 5 makes it
`human`. The table and thresholds are first guesses. The band is signed into
the report data so calibration can later check them against reverts.

The workflow and the gate always run as they are on the default branch, so a
change to either takes effect once it merges. They need these repository
settings:

- `YARVIS_BOT_CLIENT_ID` (variable) and `YARVIS_BOT_PRIVATE_KEY` (secret): the
  yarvis GitHub App's client ID and private key. The app needs read and write
  access to actions, contents, pull requests, issues and commit statuses. The
  key is a secret of the `yarvis-bot` environment, not of the repo, and that
  environment only accepts runs on `main`. Only `verify.yml` and
  `verify-revert.yml` name it, so no other workflow, and no PR branch, can
  read the key.
- `VERIFY_TRUSTED_USER_IDS` (variable): comma-separated numeric GitHub user
  IDs whose reports and `/approve` count (`gh api users/<login> --jq .id`).
  IDs, not logins, because a login freed by a rename can be taken by someone
  else. Defaults to `2670128` (bennettaur).
- `VERIFY_MODE` (variable): `shadow` (the default) sets the status but never
  auto-approves. `enforce` lets a passing report approve. `/approve` works in
  both. Before switching to `enforce`, make `Verification report` a required
  status check in the `Protect Main` ruleset. Once it is required, nothing
  merges, `/approve` included, without a signed report for the current head.
- `VERIFY_ALLOWED_SIGNERS` (variable): the public keys allowed to sign, one
  OpenSSH allowed_signers line each. With none, the gate accepts no report.

#### Signing reports

`verify:report` signs each report's data block, which names the repo, the PR
and the commit, with your git SSH signing key (`user.signingkey`, through
`gpg.ssh.program`, so a key in 1Password works). Set `yarvis.verifySigningKey`
to use a different key. The gate checks the signature with `ssh-keygen -Y
verify`, so a report posted with a stolen GitHub token, or by a test running
under your `gh` login, isn't accepted unless it was also signed on your
machine. Each key is limited to one namespace, so a key allowed to approve
merges can't sign a report.

What a signature proves is narrower than it sounds. It shows the report was
signed on a machine holding your key, after 1Password let that session use
it. It doesn't show the report came from an honest `/verify-pr` run: a
prompt-injected agent in a session 1Password has approved could sign other
text. The gate's own tier and checks are the backstop, so approve 1Password
for the shortest time it offers. A signed report also counts for only six
hours after it was signed, so an old one can't be re-posted later to merge.

To allow your key, print its line and add it to the variable:

```bash
bun run --silent verify:signers
gh variable set VERIFY_ALLOWED_SIGNERS --body "$(bun run --silent verify:signers)"
```

The second command replaces the variable's whole value, so use it only for
the first key; otherwise add the line in the repo's settings.

### The merge reviewer

A report's `agent` verdict means it looks right but someone should read the
diff before it merges. That someone can be Yarvis's `merge-reviewer`
specialist (see `docs/features/pr-review.md`). It posts a signed agent-review
comment, and the gate approves on it in enforce mode only when:

- the comment is from a trusted user and signed by a key allowed for agent
  reviews (namespace `yarvis-agent-review`);
- it names the PR, its current commit and the exact latest signed report, so
  a new report needs a new review;
- that report's verdict is `agent` with no blocking finding, the change isn't
  high risk by the stricter of the gate's own floor and the report's signed
  tier, the author is trusted and it isn't a draft.

Each review also counts for only six hours after it was signed, and a signed
reject of a report stands even if an approve of the same report is posted
after it. Reviews must be signed by the principal `yarvis-merge-reviewer` and
reports by `verify-pr` (or `verify-pr-<name>` for another maintainer), so even an allowed_signers line missing its
`namespaces=` limit can't let one key do the other's job.

Its key lives in Yarvis's Settings → Credentials. `bun run verify:agent-key`
writes one to `merge-reviewer.key`, readable only by you, and prints its
`VERIFY_ALLOWED_SIGNERS` line. Add that line beside your report key's line in
the repo's settings rather than with `gh variable set`, which would replace
it. Paste the key file's line into Settings, then delete the file. The bot's approval on
these starts `Agent-approved:`, which calibration reports as its own path and
auto-revert treats like an auto-merge.

### When an auto-merge breaks main

The `Verify revert` workflow (`.github/workflows/verify-revert.yml`) runs when
CI fails on a push to `main`. If the gate auto-approved the PR behind that
commit, CI was passing on the commit before it, and no revert exists yet, it
re-runs the failed jobs once. If they fail again, it opens a revert PR through
GitHub's own revert and comments on the original. A maintainer merges the
revert, or closes it and fixes forward. PRs a person approved, `/approve`
included, are left alone.

### Checking the thresholds

`bun run verify:calibrate --days 60` lists each verdict, and each way PRs were
approved, against how many of those merges were later reverted or caused a
regression. Reverts are found from GitHub's `Reverts owner/repo#N` line. For a
fix that doesn't revert, add a line `Regression-from: #N` to the fix PR's
description, so it counts too.

## Signed approvals

Yarvis can approve a pull request with a hardware security key (`POST
/api/sidecar/api/signed-approvals` in [client-server.md](client-server.md)). It
posts the signature on the PR as a comment. The `Signed approval` workflow
(`.github/workflows/signed-approval.yml`) checks that comment without trusting
Yarvis, and sets a `Signed approval` status on the commit that was signed. This
is for the yarvis repo only.

The check (`scripts/approvals/approval.ts`) passes only when:

- a key in `.github/approval-keys.json` on `main` made the signature, touched
  and with its PIN, from the page address listed for that key;
- the key can't be copied off its device, so no synced passkeys;
- the statement it signed names this repo, this PR and a merge into `main`;
- it was posted within ten minutes of the expiry it was signed with.

The status goes on the signed commit, so a push leaves the new head without
one. A bad approval sets no status and only logs why, since anyone can post
one. The signature counter isn't checked here, because the workflow keeps
nothing between runs.

A status can't be taken back. If you approve a commit and then find a problem,
that commit can still be merged later: someone who can push could move a branch
back to it. Removing a key from the file doesn't undo what it approved either.

### Setting it up

Nothing requires the status yet, and the workflow skips itself until it is set
up. Do these in order:

1. Take repo administration away from every GitHub login that yarvis-server and
   your agent sessions can use, your own `gh` login included. An owner's
   classic `repo` token can edit rulesets and environments, so it can switch
   this check off or read the app's key. A fine-grained token without the
   Administration, Environments, Secrets, Variables and Workflows permissions
   can't. Without this step the check still stops mistakes, but not an attacker
   who has that token.
2. Create a GitHub App with one permission, read and write on commit statuses,
   and install it on this repo only. Don't reuse the yarvis app: yarvis-server
   holds that key, and the point is that the server can't set this status.
3. Create the `signed-approval` environment, allow only `main` to deploy to it,
   and add the app's private key there as the secret
   `APPROVAL_APP_PRIVATE_KEY`. As a repo secret, any branch's workflow could
   read it. Then delete the downloaded `.pem` file, which anything running as
   you could read.
4. Set the repo variable `APPROVAL_APP_CLIENT_ID` to the app's client ID.
5. Register at least two security keys in Yarvis, so losing one doesn't lock you
   out, and merge a PR that puts what `GET /api/security-keys/export` returns
   (**Copy public keys** under Settings → Devices copies it) in
   `.github/approval-keys.json`. This is the one step that trusts the server:
   nothing here can tell whether an exported key is really on your device, so do
   it when you have no reason to doubt that machine.
6. Approve a PR with each key and check the status appears.
7. In the `Protect Main` ruleset, require `Signed approval` **from that app**,
   and leave the bypass list empty. With any source allowed, a workflow on any
   branch could set it.
8. Until step 7, a PR could still merge without a signature and change what is
   trusted here. So read the key file, `scripts/approvals/`,
   `scripts/verify/exec.ts` and every workflow that names the environment as
   they now are on `main`. Then generate a new private key for the app, replace
   the secret, and delete the old key on GitHub and the new `.pem` file.

From then on every PR needs a signature, including one that changes the key
file.

## Running more than one instance

A branch under development can run beside the copy you use every day. Give the
second one a name:

```bash
bun run dev:instance migration-test
```

The name picks a bundle identifier (`com.mikebennett.yarvis.migration-test`)
and a pair of Vite ports in the 1430–1489 range, with the local server 6000
above the first. The pair comes from the name, so it's the same every launch.
If something else holds one of the three ports, the launcher moves to the next
free pair. The second Vite port is the HMR socket, used when `TAURI_DEV_HOST`
is set. `YARVIS_DEV_PORT` pins a port instead, and fails if it is taken.
Because macOS derives the app data directory from the identifier, each instance
gets its own `connection.json`, its own `server.toml` and its own Keychain
device token. Its server keeps its tables in a schema named after the instance
(`yarvis_server_migration_test`), so it has its own account and devices even on
the shared database. The window title shows the name.

Use `dev:instance` rather than setting `YARVIS_INSTANCE` on a plain
`bun run tauri dev`. The variable alone makes the process skip the hotkeys and
background workers, but it keeps the main bundle identifier, so it shares the
main instance's local server config and device token.

### What the instances share

Both instances read the **same secrets item** and the **same
`~/.yarvis/settings.json`**. By default they also share the database, so the
second instance sees your real data, alarms included. That is usually what you
want. Only the instance running background workers rings alarms.
`YARVIS_CLAUDE_COMMAND` changes the agent command for one instance without
touching the shared file.

To give an instance its own database (for testing a migration, say):

```bash
createdb yarvis_dev
psql -d yarvis_dev -c 'CREATE EXTENSION IF NOT EXISTS vector;'

YARVIS_DATABASE_URL="postgres://localhost:5432/yarvis_dev" \
  bun run dev:instance migration-test
```

`YARVIS_DATABASE_URL` is the database for that instance's server.
Every secret still comes from the shared item. A connection string on the
command line ends up in your shell history and in `ps` output. Export it or use
`.pgpass` if it has a password.

### Work only one instance does

Some work must happen in exactly one process. A named instance leaves it to the
main one:

| What | Why only once | Override |
| --- | --- | --- |
| Telegram bot | Telegram rejects a second long-poll on the same token | `YARVIS_BACKGROUND_WORKERS=1` |
| Workspace and PR poller | Doubles API traffic and writes the same rows twice | `YARVIS_BACKGROUND_WORKERS=1` |
| Resuming interrupted kick-offs | Would start two agent sessions in one workspace | `YARVIS_BACKGROUND_WORKERS=1` |
| Stale PR-guide sweep | Deletes rows on a schedule | `YARVIS_BACKGROUND_WORKERS=1` |
| Alarm scheduler | Two processes would race to ring each alarm | `YARVIS_BACKGROUND_WORKERS=1` |
| Background jobs | Write memories and the activity log, calling an LLM or GitHub on a schedule. This includes scheduled tasks, so a second instance never runs the ones scheduled in its chats | `YARVIS_BACKGROUND_WORKERS=1` |
| Starting the speech server automatically | Two instances would race for its port | `YARVIS_BACKGROUND_WORKERS=1` |
| Global hotkeys (`Control+Shift+Space`, `Control+Shift+V`) | Only one process can hold a hotkey | `YARVIS_GLOBAL_SHORTCUTS=1` |

Set an override to `1` on the instance that should do the work, or `0` on the
main instance to make it stop. Only `1`/`true` and `0`/`false` are read.

A separate database covers only the rows. The Telegram token still comes from
the shared Keychain, so turning workers on in a second instance splits your real
bot traffic between two processes. Give it its own bot token first. The
workspace poller also doubles GitHub API traffic against your rate limit.

Workspaces are shared too: both instances create worktrees under
`YARVIS_WORKSPACES_ROOT`. Point one elsewhere to keep them apart.

## Trying a branch in a browser

`bun run dev:server` runs a second yarvis-server and the web app, with its own
database, settings and secrets, so a branch doesn't use your real data. It
doesn't start the desktop app.

```bash
bun run dev:server migration-test
```

You need `psql` on your `PATH`, and pgvector installed for that Postgres. The
command builds the server, creates the database if it's missing, starts the
server, then Vite. The first run also asks for a passphrase for the instance's
own vault and shows a recovery key once. Write it down, since nothing stores it
for you. When both are up it prints:

- the web address, in the same port range `dev:instance` uses;
- the server's own address, 6000 ports above, for the Mac app;
- the file holding the setup code. Open the web address and enter the code to
  create this instance's account;
- the instance's name, folder and database, and whether the background workers
  run.

Ctrl-C stops the server and Vite, and nothing else. On the next start you
unlock the vault in the web app with its passphrase. The same name can't run twice at
once.

| Option | Effect |
| --- | --- |
| `--workers` | Also run the pollers, jobs, alarms and Telegram bot, and resume agent sessions after a restart. They are off otherwise. |
| `--origin <url>` | Another address the server is reached on. Repeat it for more than one. Pass it on every start. |
| `YARVIS_DEV_POSTGRES_URL` | The Postgres server to use, such as `postgres://me@localhost:5433`. Default `postgres://localhost:5432`. A database name in it is ignored. |

To use the Android app with it, publish the server's port, not Vite's, with
`tailscale serve`, on an HTTPS port your main server doesn't use. Start the
instance once to see its port. If a later start prints a different one, because
something else was using it, run `tailscale serve` again:

```bash
tailscale serve --bg --https=8443 <server port>
bun run dev:server migration-test --origin https://my-mac.tail1234.ts.net:8443
```

### Where it keeps things

The name is lowercased, anything but letters and digits becomes a dash, and it is
cut at 48 characters, so `Feature/X` becomes `feature-x`. Keep the name and your
home folder's path under 56 characters together, or locked Factory builders may
not start: their socket's path gets too long.

Everything is in `~/.yarvis-dev/<name>/`: `server.toml` (rewritten on every
start), `data/` with the vault and setup code, `settings/`, `workspaces/`,
`agents/`, `routines/` and `browser/`. The database is `yarvis_dev_<name>`, with
underscores for dashes. The command never drops or resets it. It marks the
database with a comment holding the id in `database-id`, and won't use one of
that name without it. Your shell's other `YARVIS_*`
variables aren't passed on, so nothing points it at your main instance. That
includes `YARVIS_DEV_PORT`: the port can't be pinned.

`server.toml` holds the database URL, with its password if it has one, and only
your user can read it.

### What isn't isolated

- **Real accounts.** A GitHub token you save in it acts on the real GitHub, and
  the same goes for any other service. `--workers` with your main Telegram bot's
  token splits that bot's messages between the two servers.
- **Your logins.** Claude Code sessions use your own `~/.claude`: its login,
  settings and session history. `git`, `gh` and your SSH agent are yours too,
  except a Yarvis server's own ssh-agent, which is left out. That goes by the
  socket: any named `ssh-agent.sock` or in `~/.yarvis`, so one of your own with
  that name is left out too.
- **The shell's environment.** Provider keys exported there
  (`ANTHROPIC_API_KEY` and the like) are used when the vault has none. So are
  `GITHUB_TOKEN`, `AZURE_DEVOPS_TOKEN`, `VERIFY_AGENT_SIGNING_KEY` and the `AWS_*`
  variables. Unset them first if the test server shouldn't act as you.
- **The Postgres login.** A terminal or agent in the instance can reach your
  other databases if that login can, as in any shell.
- **The Cargo target folder.** If your main app is `tauri dev` from the same
  checkout, or from one with the same `CARGO_TARGET_DIR`, this build replaces the
  `yarvis-server` binary it runs. Use a separate worktree, and unset
  `CARGO_TARGET_DIR` if a Yarvis terminal set it.
- **Its files aren't hidden from agents.** The rules that keep agents out of
  `~/.yarvis` don't cover `~/.yarvis-dev`, so an agent run by either instance
  may be able to read `server.toml`, the setup code and the settings there. Use
  tokens with limited access in a test server.
- **The speech server's port.** Both default to 8000, so whichever starts first
  serves both. Change the port in one of them to run two.
- **Shared folders.** The Hugging Face model cache, `~/Downloads/Yarvis Voice`,
  the system temp folder and the container images the Factory builds.
- **The Chrome extension** doesn't find this instance, so browser tools don't
  work in it.
- **Migrations go one way.** A database a newer branch has migrated may not
  start on an older one. Use a different name per branch, or remove the
  instance and start again.

### Removing an instance

Stop it first, and use the folder and database names it printed. This deletes its
data, secrets and workspaces for good, including uncommitted work in those
workspaces:

```bash
rm -rf ~/.yarvis-dev/migration-test
dropdb yarvis_dev_migration_test
```

If you set `YARVIS_DEV_POSTGRES_URL`, give `dropdb` that server with `-h`, `-p`
and `-U`.

If you published it, also run `tailscale serve --https=8443 off`.

## Nightly builds

`.github/workflows/nightly.yml` publishes a `.dmg` to the
[`nightly` release](https://github.com/bennettaur/yarvis/releases/tag/nightly).
It also tests and builds the native clients and attaches them: the macOS app
from `apps/macos/scripts/make-app.sh`, zipped, and a debug APK of the Android
app.

Build a release locally with `bun run tauri:build`, not `bun run tauri build`.
It layers `src-tauri/tauri.release.conf.json` over the main config, which
builds `server/` in release mode (`bun run server:compile`), bundles it as
`binaries/yarvis-server` with `externalBin`, and ships the built UI (`dist/`)
as a resource. Those entries stay out of `tauri.conf.json` because `tauri-build`
checks that an `externalBin` exists on every cargo build, including `cargo
clippy` in the pre-commit hook. In local mode the app writes the bundle's paths
into the server's `server.toml` (`src-tauri/src/local_server.rs`) and starts the
server with the `PATH` of your login shell (`src-tauri/src/login_path.rs`),
since an app opened from Finder gets one without Homebrew or mise on it. The
server passes that `PATH` on to the Claude Code runs it starts and to every
terminal.

`tauri.conf.json`'s `frontendDist` is `src-tauri/connect/`, the app's own
connect page. A release build's UI is built to `dist/` and served by the
server. A dev build's window loads the Vite dev server instead, for hot reload,
and Vite proxies `/api` (WebSockets included) to the local server, which
listens 6000 ports above Vite (7420 beside the default 1420). The app waits for
Vite before starting the server, since `tauri dev` starts Vite only after
`server/` has built.

The nightly is ad-hoc code-signed but not notarized, so macOS blocks the first
launch:

1. Drag **Yarvis** into `/Applications` and open it. macOS refuses.
2. Open **System Settings → Privacy & Security**, find the message about Yarvis
   near the bottom, and click **Open Anyway**.

That approves this one app and keeps the quarantine and malware checks in place
for everything else. `xattr -dr com.apple.quarantine /Applications/Yarvis.app`
also works, but it turns those checks off for the bundle for good.

An app with no signature at all is reported as "damaged" with no override
([#189](https://github.com/bennettaur/yarvis/issues/189)). The ad-hoc signature
prevents that.

Notarizing removes the extra step. It needs an Apple Developer account. Once
there is one, set `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`,
`APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID` as
repository secrets, and the nightly workflow signs and notarizes with no other
changes.

## Project layout

```
src/            React frontend (Vite + TS + Tailwind)
  lib/          feature API client (api.ts), Keychain wrappers, Omni Chat context registry,
                notifications, cross-tab nav (nav.ts), unsaved editor buffers
                (fileDrafts.ts) and cursor/scroll positions (editorPlaces.ts),
                and the voice loop (useVoice.ts and friends)
    pr/         provider-agnostic PR data layer: GitHub and Azure transports, cache,
                refs, per-file viewed state, link parsing, diff parsing and context
                expansion, guide, insight and stack clients
    issues/     provider-neutral issue data layer (GitHub, JIRA, Azure Boards) and
                start-work flow
    jira/       JIRA data layer: detail, transitions, comments, create
    azureBoards/ Azure Boards data layer: detail, state and field edits, comments,
                start-work
    find/       find-on-page engine
  components/   one panel per tab (Chat, Tasks, PRs, Memory, Calendar, Terminal,
                Workspaces, …)
    voice/      the mic button and voice controls shared by the chat surfaces
    ai-elements/ chat building blocks adapted from Vercel's AI Elements
                (conversation, message, reasoning, tool, prompt input), on the
                app's own types and `Markdown`
    ui/         the shadcn/ui primitives those need (button, badge,
                collapsible); their colour names map onto the zinc/indigo
                scale in `index.css`, so themes reach them
    pr/         PR dashboard and embedded review: lists, diffs, context expansion,
                change minimap, guide panel, insight cards, stack list
    issue/      Issues tab views
    field/      Agent Field: the canvas and chiptune engine, its page, and the
                prompts answered over it
    files/      shared file-tree rows
    editor/     CodeMirror 6 wrapper behind the workspace file editor
    review/editor/ read-only Monaco file and diff views for PR review: line
                comment/ask buttons, React view zones, review:// models and a
                go-to-definition hook. Monaco rather than CodeMirror for its
                diff editor and language workers; loaded lazily, never edits
    review/navigation/ go-to-definition and references for review tabs: a
                PR's TypeScript imports fed to Monaco's worker, the server's
                text search for every other language
    workspaces/ workspace detail views, Omni widgets, self-review comments, editor
    shell/      nav rail, top bar, boot screen, tab shortcuts, cheat sheet
    omni/       Omni view, the chat-built widget canvas
    omnichat/   Omni Chat, the summon-from-anywhere chat overlay
    memory/     memory library, activity log, artifacts, projects
    clipboard/  clipboard palette
    onboarding/ first-run setup guide and the app tour
    find/       find-on-page bar (Cmd+F)
  omni/         json-render registry, the component catalog (catalog.ts; its
                test keeps the server's Omni system prompt in step), layout
                primitives
server/         yarvis-server, a Cargo workspace (see docs/client-server.md)
  crates/yarvis-server/
    src/pty/       terminal and agent sessions, and the guards on what is typed
    src/session_listener.rs  the loopback listener for /ingest, /mcp and /browser
    src/features/  the app's features, served under /api/sidecar/api:
      core/          the methods features act on sessions through (spawning,
                     sending, saving OAuth credentials and a signed-in GitHub
                     token, a harness's environment for a verification run)
      scopes.rs      which device scope each feature route needs
      startup.rs     startup work, /api/sidecar/health and /api/sidecar/api/status
      chat/          streaming multi-provider chat and tools (agent.rs: the shared turn)
      llm/           provider context for model resolution, and the llm routes
      voice/         speech to text, text to speech, the speech server and
                     continuous mode's turn detector (turn_detector.rs)
      clipboard/     saved clipboard entries and the credential screen (screening.rs)
      telegram/      Telegram bot
      tasks/         daily and weekly tasks, dedupe, "did I already finish this?"
      events/        the local activity log
      memory/        pgvector memory, notes, ingestion, recaps
      web/           reading public web pages, with hidden text and injections screened,
                     and web search
      projects/      projects: status, focus, tracked tickets with priorities
      todos/         the tasks the assistant owns, as its todo tools see them
      artifacts/     markdown documents and diagrams the assistant writes and reads back
      work_streams/  threads of work heads-down mode pushes forward, their links, and watches
      heads_down/    the heads-down loop: passes, its tool policy, questions, messages and routines
      agents/        specialists and bounded delegated runs; decision
                     specialists (decide.rs), their playground route and
                     the record of what they decided
      improvements/  what Yarvis suggests would help it, and the tool that
                     creates a specialist
      agent_runs/    headless Claude Code, OpenCode and Pi runs streamed to the
                     UI, and the models.dev catalog OpenCode runs read
      claude_tasks/  tasks the assistant hands to a headless Claude Code run in
                     an empty folder, with no workspace
      help/          the user docs, embedded, and the tools the Yarvis guide reads them with
      jobs/          scheduler and jobs: consolidation, nightly rollup, transcript
                     digest, GitHub review sync, and your own scheduled jobs
      keep_awake/    the Keep awake switch: holds caffeinate for the nav button
                     and while heads-down mode runs, when its settings ask
      scheduled_tasks/ prompts the assistant schedules for itself in a chat,
                     their tools, and the job that runs them
      digest/        dangling work, next-work ranking, weekly summary, dismissals,
                     stalled-work reminders
      github/        GitHub PR dashboard and review, sign-in (device flow)
      azure/         Azure DevOps PR dashboard and review
      pr/            provider-neutral PR review: guides, insights, code tools, CI evidence,
                     workspace-on-a-PR, stacks
      issues/        provider-neutral issue routes and start-work
      jira/          JIRA routes and tools
      azure_boards/  Azure Boards work item routes and tools
      google/        Google Calendar OAuth, reads, and create
      alarms/        alarms: the list, when each is due, the scheduler
      omni.rs        Omni UI generation (system prompt in omni_prompt.md) and
                     saved layouts
      workspaces/    repo registry, worktree provisioning, base-branch sync,
                     teardown, self-review comments, gh-stack bridge, file editor
      review_workspaces/ PRs checked out for review: blobless clones, a detached
                     worktree per PR, local diffs and file reads, setup consent,
                     definition/reference search by git grep, and the
                     verification checklist: one run per section, the report
                     put together from each section's newest result
                     (`verification.rs`, `checklist.rs`)
      review_prep/   review prep: its queue and verification slots, the upkeep
                     job that archives what it opened, and the alerts for PRs
                     updated since your review (`updates.rs`)
      mcp/           MCP client: connected servers, OAuth, tool registry, approvals
      mcp_server/    the MCP endpoint Yarvis serves
      attention/     attention stream: hook ingest, SSE, clearing, held
                     permission prompts
      questions/     questions agents ask over MCP, and their answers
      activity/      live agent activity: the Claude Code hook ingest, the
                     Agent Field page's hub and SSE stream, and what each
                     session is doing
      channel/       the channel to a workspace's agent session, and its relay
                     (`yarvis-server channel-relay`)
      browser/       the browser tools, the side panel's chat and tab
                     listening, the browsing history, and the native-messaging host (`yarvis-server browser-host`)
      logs/          the redacted in-memory log tail Settings → Diagnostics reads
    assets/voice/  the turn detector's Python script, embedded in the binary
  crates/yarvis-db/
    migrations/    sqlx migrations for the app schema (embedded by sqlx::migrate!)
    legacy_drizzle/ frozen Drizzle migrations that catch up an older database
  crates/yarvis-llm/   model providers, the model catalog (catalog.rs), the
                       decision model, and guarded outbound fetches
  crates/yarvis-forge/ GitHub, Azure DevOps, Azure Boards and JIRA clients
  crates/yarvis-git/   hardened git and gh runners, and the symlink scan
  crates/yarvis-agent-cli/ headless Claude Code, OpenCode and Pi launches, their
                       lockdown, and the Claude Code plugins shipped to them
  crates/yarvis-bridge/ the factory container bridge: the container side (built
                       into the base image) and the host end (`host/`)
src-tauri/      thin desktop client (Tauri v2)
  connect/              the app's own page: progress and the local/remote choice
  src/server_link.rs    connects the window to a server, grants its origin the bridge
  src/local_server.rs   starts, pairs with and supervises the bundled yarvis-server
  src/connection.rs     connection.json: local or remote, and the remote URL
  src/device_token.rs   the device token, in the Keychain
  src/instance.rs       which instance this process is, and what it owns
  src/alarms.rs         rings a due alarm: full-screen takeover, notification, sound
  src/clipboard.rs      clipboard read/write and in-memory clip history
scripts/        dev tooling (dev-instance.ts, dev-server.ts)
demo/           Playwright demo recordings: mocked Rust core, seeded demo DB (see demo/README.md)
video/          the showcase video: a standalone Remotion package (see video/README.md)
```
