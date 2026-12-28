# Yarvis Roadmap

Status of the build against the original vision. The full V1 plan lives at
`~/.claude/plans/we-are-going-to-polymorphic-lightning.md`.

## Shipped

- **Foundation** — Tauri v2 (Rust core) + React/Vite/TS frontend + Bun sidecar,
  local PostgreSQL 17 + pgvector, macOS Keychain secret storage, sidecar
  supervision with live reload. Migrations apply automatically on sidecar
  startup; a boot screen gates the UI on sidecar `/health` readiness.
- **Desktop shell** — full-bleed layout with a left icon nav rail and a top bar
  with live sidecar status (sharp, flat aesthetic, indigo accent), replacing the
  earlier centered card layout. Static pages remain.
- **Chat** — multi-provider streaming (Anthropic / AWS Bedrock / Gemini /
  Cerebras) with session + message persistence.
- **Work tracking** — daily/weekly tasks driven by chat tool-calls
  ("I plan to…", "what's left?", roll yesterday forward) plus a Tasks UI.
- **Memory** — `MemoryService` over pgvector with remember/recall tools in chat.
  Embeddings come from a configurable OpenAI-compatible provider (an internal
  proxy or a local Ollama server), with Gemini as a fallback when keyed and the
  column dimension is 768, and an offline hash embedder otherwise. The column is
  `vector(1024)`; each memory records the embedder identity (kind/model/dim), so
  a provider or dimension change is detected and surfaced as a "re-embed needed"
  health warning in Settings (with a re-embed action).
- **Claude Code session introspection** — browse `~/.claude` projects, session
  transcripts, and plans (Sessions tab). A nightly job also digests new or
  extended transcripts into `session-summary` memories, and pulls out any
  guidance about how an agent should behave as a separate `agent-feedback`
  memory.
- **The assistant loop** — the event log covers the working day (review verdicts,
  comments and merges on both providers, issue/JIRA writes, every workspace
  lifecycle step) and is searchable and paginated, from the UI (Memory →
  Activity) and from the agent. Background jobs keep it current and consolidate
  it: a 30-minute sync of the review verdicts given on github.com, four-hourly
  windows into `activity-summary` memories, an overnight rollup into a
  `day-summary`. Memory is typed by `kind`, and a fact that changed is superseded
  rather than contradicted. Projects hold status, weekly focus and tracked
  tickets with priorities; the assistant's own todos are tasks it
  owns on the shared list, with a progress log and `blocked`/`wont_do` outcomes
  (Memory → Projects, Tasks → Yarvis). Planning reads all of it: `suggest_next_work` ranks dangling work
  (own PRs, reviews requested, reviews started and unfinished, live workspaces,
  overdue tasks), promotes a review when the week has been light on reviewing,
  and forgets nothing the user turned down; `work_summary` assembles the material
  for a weekly recap. Tasks stop duplicating, and completion evidence (an
  archived workspace, a merged PR whose title matches) is surfaced for
  confirmation rather than applied. Multi-step work is delegated to specialists
  defined as markdown files — frontmatter for tools, model and step budget, body
  as the prompt — shipped in `agents/definitions/` and extended from
  `~/.yarvis/agents/*.md`, which the background jobs share. The calendar can now book an event
  (create only; no update or delete exists).
- **PR dashboard (GitHub + Azure DevOps)** — my PRs and review-requested, split
  into tabs and grouped by repo, newest-first; each row is clickable into the
  in-app review and shows a draft label, CI/merge status, and relative dates.
  Stars and saved filters too. A provider toggle switches between GitHub and
  Azure DevOps, which share one provider-agnostic UI (PRs tab).
- **Voice** — speak to the chat agent and hear it answer, from the Chat tab and
  Omni Chat rather than a tab of its own: each carries a mic button plus
  speak-replies and continuous toggles, and a spoken turn uses that chat's own
  model and session. Speech to text and text to speech run on Hugging Face
  Inference or any OpenAI-audio endpoint (a local whisper/Kokoro server reuses
  its custom-provider entry), configured once under Settings → Voice and stored
  in Postgres so every surface — including the Telegram bot, once it grows voice
  notes (#226) — shares one setup. Replies are synthesized a sentence at a time
  as they stream, so speech starts a sentence behind the model rather than a
  whole answer behind it. Push-to-talk by default, with an opt-in continuous
  mode: the mic stays open, a local Silero VAD + Smart Turn detector ends each
  turn, turns finished mid-reply are queued, and talking stops the reply. Because
  a transcript is never proof-read, the agent's irreversible tools ask for
  confirmation on a spoken turn.
- **Alarms** — full-screen takeover + escalating sound/notification, with
  acknowledge/snooze, plus a Join-meeting action on meeting-derived alarms that
  opens the meet link and ends the alarm (Alarms tab).
- **Embedded PR review** — in-app PR detail view (description, normalized checks,
  review threads, file diffs) rendered with markdown and per-line diff coloring
  (PRs tab → row click). Decomposed into reusable, prop-driven components that
  share one cached fetch per PR; the detail view places the changed-file list
  beside the diffs and has a collapsible checks section. Works for both GitHub
  (GraphQL + REST diffs) and Azure DevOps (REST; per-file diffs computed with
  jsdiff since Azure has no unified-diff endpoint). Clicking a diff line opens a
  composer that posts a single-line comment to the PR, and existing review
  threads render inline at their line — for both providers. A static header at
  the top of the detail view shows a star toggle (the same star as the list
  rows), a derived lifecycle status
  (Draft / CI failing / Awaiting review / Ready to merge) plus a review toolbar
  that publishes a draft (GitHub `markPullRequestReadyForReview`; Azure
  `isDraft=false` PATCH), approves, or requests changes (GitHub native review
  submission; Azure votes 10 / -10 with the comment posted as a PR-level thread
  when provided). Per-file "Viewed" pill checkboxes mark files done — synced
  to github.com natively via GraphQL on GitHub, and persisted to localStorage
  on Azure (no provider equivalent). Toggling a file viewed collapses its diff
  (and re-expands when unmarked). A "Reviewers" panel lists requested reviewers
  alongside anyone who has already reviewed, with a per-verdict badge (approved
  / changes requested / pending / commented / dismissed) and a compact summary
  in the collapsed header — GitHub via `reviewRequests` + `latestReviews`,
  Azure via reviewer vote codes on the PR payload. The provider toggle only
  shows providers whose viewer probe lands, so an unconfigured option never
  flashes.
- **Diff reading** — files open on their own as the reader scrolls toward them
  (an IntersectionObserver rooted on the review pane, which is what lets the
  margin reach past its bottom edge), with "Collapse all" / "Expand all" for
  the whole set. A Unified/Split toggle, persisted across PRs, puts the old
  file beside the new one with the nth deletion of a run across from the nth
  addition. Each gap between hunks carries a marker that reveals the code the
  patch left out — twenty lines at either end or the whole stretch — and a
  per-file "Whole file" toggle opens every gap at once, with a strip down the
  edge marking where in the file the changes fall. Gap markers size themselves
  from the hunk headers, so a file's full text is only fetched once context is
  actually asked for; those fetches share a concurrency gate with the per-file
  diffs so expanding a large Azure review can't fan out into hundreds of
  simultaneous requests. A copy button beside the filename — in the diff header
  and on a hovered file-list row — puts the full repo-relative path on the
  clipboard, stripped of the control and bidi characters a path from a provider
  is allowed to carry.
- **PR guided tour** — an agent explores a pull request with provider-backed
  read/search tools, records what connects to what in a scratch graph, and lays
  out a reading order from the outside in: the request that arrives, then what
  handles it, down to what it finally writes. Each step names a file and line
  range with a sentence or two on why it comes there, plus optional background.
  Files that rarely repay a close read are checked rather than toured: data
  files, schemas and models collapse into one sanity-check step, test files into
  another, each naming every file it covered. Moving past any step marks the
  files it accounted for viewed, so a sanity check clears its whole set at once
  and the last step's Finish credits the rest; what a step may claim to cover is
  intersected at write time with the files the pull request actually changed and
  with what other steps walk through, since a covered file is marked viewed with
  the reviewer's own provider token rather than merely described to them. The
  same steps carry what the agent flagged — an unhandled failure
  path, a comment that has drifted from its code, a test that only exercises its
  own mocks, a path the change left untested — each a click away from the line
  it is about, so a guide reports problems as well as ordering the read.
  The guide is stored per PR against the commit it was generated at, so a push
  marks it stale rather than silently shifting its line numbers, and an
  in-progress guide holds one coalescing item in the attention stream showing
  which step the review is on. Cleanup is event-driven — approving, requesting
  changes, or merging retires the guide, a detail load that reports a closed PR
  retires it lazily, and a startup sweep drops anything untouched for 30 days —
  so no poller watches pull requests that have a guide. In the review the tour
  renders as a box docked to the bottom of the scroll pane (the diff moves under
  it as steps advance, so it can't scroll away from the reader) with the step
  count, the explanation, a badge naming the sanity check when the step is one,
  an expandable list of the other files it covered, the findings, an expandable
  context section, and back/next — Finish in place of next at the end. Landing
  on a step opens its file — overriding a deliberate collapse — scrolls to its
  lines, and marks them down the left edge, in both the unified and side-by-side
  views. Clicking a finding or a covered file drives the same focus without
  moving the reader's place in the tour.
- **Line insights** — a "?" beside any line asks the same tool-equipped agent
  about that code (shift-click extends from the last line asked about, so a
  block can be picked out without a drag that would fight the browser's own text
  selection). The answer is stored against those lines and renders inline,
  styled apart from review threads because it is the reviewer's own note rather
  than something the author sees — with a Post action that turns one into a real
  line comment when it is worth sharing. Insights carry the commit they were
  written against and are marked out of date once the PR moves past it. Unlike
  guides they are not swept: an answer about why code is the way it is outlives
  the pull request that prompted it. The chat agent can read both —
  `list_pr_reviews` answers "where did I leave off" from the guides and their
  progress, `search_pr_insights` looks through the recorded notes — read-only,
  since reporting on a review is useful and inventing one is not.
- **Issues dashboard (GitHub)** — a global Issues tab mirroring the PR
  dashboard: "Assigned to me" / "All open" / saved-filter views, grouped by
  repo, with stars, search, "in progress" badges, and a manual refresh. Issues
  are pulled from repos flagged with a per-repo "Pull issues" toggle, and new
  issues can be opened in any of those repos. The issue detail view (title,
  labels, assignees, markdown body, comments) grooms a ticket in place — editing
  its title and description, its labels and assignees, closing and reopening it,
  and posting comments. Labels and assignees are chosen from the sets the repo
  itself offers, fetched on first use of a picker, and each save replaces the
  whole set, so clearing a picker unlabels or unassigns. The view also has a
  "Start work" action that creates a workspace for the issue, links it,
  best-effort assigns the issue to the viewer and labels it in-progress on
  GitHub, then provisions the worktree and launches a Claude session seeded with
  the issue title + description (written to `.yarvis/brief.md` by
  provisioning). Every issue list row — GitHub and JIRA alike — carries that
  same action, so an issue you already know you want can be started without
  opening it. The whole sequence runs in the sidecar, which launches the session
  on the ticket as the last step of provisioning, so the UI only ever attaches
  and navigating away can't interrupt it. The chat agent drives the same flow
  conversationally via its `list_repo_issues` /
  `start_work_on_issue` tools. The data model, provider layer, and
  `/api/issues/:provider` routes are source-agnostic (keyed by provider /
  sourceKey / externalId) so JIRA can be added without a rewrite.
- **Memory & knowledge** — notes, daily/weekly recaps (tasks completed + notes,
  LLM-summarized or offline raw), document/URL ingestion (chunk → embed →
  store), and a management UI to search/delete (Memory tab). Reuses the
  `memories` table, typed by a `kind` column (fact, preference, note, doc, the
  three summary kinds, agent-feedback, project, decision) with corrections that
  supersede rather than contradict. Memories carry validity windows (expired
  ones are flagged for re-checking, and recall can ask `asOf` a past time), and
  recall ranks by similarity and matching words (Postgres full-text search),
  scaled by how long a memory has gone unconfirmed. A memory can list
  the people, projects and other things it names, and `lookup_entity` finds the
  memories about one. Merging two that turn out to be the same, and a screen to
  browse them, are still to do (#401).
- **Google Calendar** — desktop OAuth (`calendar.events`: read plus create, with
  no update or delete anywhere in the client or the tools) + a date-range events
  fetch backing a
  Calendar tab with a view switcher: agenda, a Sunday-start week grid, a month
  grid, and a scrolling day timeline (vertical/horizontal) with a current-time
  line. Every view arms meeting alarms just before start and shows whether one
  is already set. The week/month/day views are also Omni widgets.
- **Omni (dynamic UI)** — describe a workspace in natural language and an agent
  composes a live layout from a fixed component catalog: layout primitives
  (Row/Column/Grid/Panel/…) plus self-contained feature widgets (Tasks,
  Calendar, CalendarWeek, CalendarMonth, CalendarDay, Memory, PRs, Sessions,
  Alarms, Settings, Chat, Terminal, WorkspaceList, and a Workspace widget named
  by id) and the decomposed
  PR-review widgets (PrDescription/PrChecks/PrFileList/PrFileDiffs) that name a
  single PR by owner/repo/number and share one cached fetch. Widgets accept an
  optional fixed `height` so duplicates scroll independently. Streamed from the
  sidecar `/api/omni/generate` and rendered with `@json-render`; the canvas
  scrolls and the builder panel collapses; layouts can be named, saved
  (`omni_layouts`), and reloaded (Omni tab).
- **Terminal** — a live shell backed by a real PTY in the Rust core
  (`portable-pty`), rendered with xterm.js. Sessions are keyed by a stable id
  and live in the core independent of the webview, so the shell survives tab
  switches and Omni re-renders (scrollback is captured and replayed on
  reattach). Available as a standalone Terminal tab and as an Omni widget. In
  every terminal-tab strip (standalone Terminal tab and each workspace's
  terminal), tabs can be dragged to reorder them; the new order persists.
- **Workspaces** — one or many repo worktrees pulled into a folder for a
  contextual task. A repo registry + git-worktree engine in the sidecar (clone,
  refresh default branch, cut worktrees off `origin/<default>`, run per-repo
  setup scripts; metadata in Postgres); a Workspaces sidebar tab with a
  per-workspace terminal at the parent folder + per-repo run-script terminals; a
  right-hand All files / Changed / Comments / PR-checks / Stack column, the
  first four backed by a background PR poller and the last read on demand; task
  linkage that auto-completes a linked task on archive
  (recording a summary + merged-PR URL); and `WorkspaceList` / `Workspace` Omni
  widgets. The
  worktree engine also answers the working-directory question in "Claude Code
  delegation" below. Both file views group their rows into the same collapsible
  folder tree PR review uses. Files / Changes views auto-refresh every 5 seconds
  while visible (paused when the tab is hidden); the open workspace's detail view
  re-polls every 20 seconds so PR / checks cache updates from the background
  poller appear without re-selecting. Archived workspaces are hidden by
  default with a "Show archived (N)" toggle; the active selection and the
  show-archived state are persisted to localStorage so navigating away and
  back returns to the same workspace. The New Workspace form has inline
  "+ Add new" repo creation so a fresh repo can be registered without leaving
  the page. The PR-checks panel's "Review in yarvis" button hands off to the
  PRs tab (via an in-app event bus) and opens the detail view directly,
  alongside an "Open externally ↗" button for the provider's web UI. A changed
  file's diff takes local self-review comments — a single line, or a range
  dragged down the line-number gutter — stored against the file, the lines, and
  the worktree's HEAD, and never sent to a PR provider. The Comments tab lists
  them across every repo in the workspace with a copy-for-the-agent button,
  resolve/reopen, and delete; a completed archive deletes them all. Any file in
  the worktree also opens in an editor tab (CodeMirror, grammar from the file's
  name), whose save carries the hash it was read with so it cannot land on top
  of what the agent session wrote in the meantime. The column also finds every
  other worktree of a repo's clone inside the workspace folder — the usual shape
  of a stack built one worktree per branch — and a picker switches All files,
  Changed, PR checks and Stack between them without a checkout. Changed measures
  a stacked worktree from the branch below it, so each layer shows only its own
  changes; another worktree's PR checks are looked up on demand rather than
  polled, and its diffs take no self-review comments.
- **Omni Chat + keyboard navigation** — a global `Control+Shift+Space` hotkey
  (registered in the Rust core) raises a centered chat overlay over any tab; Esc
  hides it while the session keeps streaming in the background, and re-summoning
  resumes the same persisted conversation. Each mounted view contributes a context
  snapshot via the `useOmniChatContext` hook → a frontend page-context registry;
  the active snapshot is sent to the agent as a nonce-delimited, non-instruction
  screen-context message (kept out of the system prompt). A `request_attention`
  tool lets the agent raise a nav-rail badge + an OS notification when it finishes
  background work or needs a decision. The agent also holds workspace tools: it
  can list repos and their open issues, spin up workspaces (from repos, from an
  issue like the "Start work" button, or scratch) and start agent sessions —
  started on a brief, from a linked task's title and notes, text the agent
  composes, or both, so the session begins work instead of waiting at an empty
  prompt; with neither it opens bare for you to drive
  (remote-controllable only when the request came in over Telegram, where there
  is no local tab to drive), report a workspace's PR / CI-check / mergeable
  status, and archive workspaces — all from natural language, and reachable from
  Chat, Omni, and the Telegram bot alike. Two of those tools operate in bulk
  across workspaces: one merges each workspace branch's base into it and pushes
  what merged cleanly, skipping any worktree that is dirty, mid-rebase, or off
  its own branch, and leaving a conflicted merge in place rather than aborting
  it; the other types a follow-up instruction into a workspace's running agent
  session over the core's control channel, refusing unless the configured agent
  is what is reading that prompt. Tab shortcuts too: Cmd/Ctrl+1–9 jump to a
  tab, Cmd/Ctrl+Shift+[ / ] cycle through them.
- **Telegram remote control** — chat with Yarvis and issue control commands from
  Telegram. A long-poll bot in the sidecar drives the same chat agent (extracted
  into a shared `runAgentTurn`), persists a chat→session mapping plus the chosen
  provider/model (`telegram_chats`), and supports `/new_chat`, `/chats`,
  `/switch`, `/model`, `/setmodel`, and `/whoami`. Access is gated by a chat-id
  allowlist and restricted to private chats; the bot token + allowlist are stored
  in the Keychain like other secrets. An optional TOTP second factor (`/unlock`)
  gates the bot behind a time-boxed window with rate-limited lockout and desktop
  alerts, to defend against Telegram-account takeover.
- **Clipboard book** — a permanent home for the snippets worth copying twice
  (identity ids, CLI commands, links), reachable from anywhere with
  Control+Shift+V. Entries live in `clipboard_entries` and are searched by label,
  content, and tag; pinned-then-most-recently-used ordering means an empty search
  already offers the usual suspects. The Rust core samples the clipboard on a
  timer to build a history of the last 100 clips, in memory and never persisted,
  which the palette also searches and can promote into permanent entries. A
  credential screen in the server (`features/clipboard/screening.rs`) refuses to store
  anything credential-shaped and withholds flagged clips from history, so the
  feature can't become an accidental secret store — those stay in the Keychain.
- **Event log (Phase 2)** — a local, on-device trail of meaningful actions
  (chat started, task created/completed via backend hooks; PR viewed, review
  guide generated and stepped through, line insight recorded and revisited, and
  alarm created from the UI), persisted to an `events` table and served over
  `POST`/`GET /api/events`. Event types are a fixed allowlist; recording is
  best-effort so a logging failure never breaks the triggering action. UI
  navigation and Omni layouts are deliberately not events. Reconciling events
  into memories is Phase 3 (not yet built).

## Remaining to build

### 1. Claude Code delegation
Dispatch coding tasks to Claude Code from the app (e.g. "fix all my failing
PRs" → check out the PR branch and run an agent to fix it).
- **Mostly covered:** the [factory](docs/features/factory.md) queues issues and
  ideas, builds each in a workspace of its own, reviews the PR and ships it.
- **Workspace tools:** the workspace tools above bulk-operate across
  branches and can hand follow-up work to a workspace's agent — but through its
  PTY session, which means no structured progress and no confirmation that the
  instruction was carried out. What remains is the in-sidecar SDK run.
- **Approach:** `@anthropic-ai/claude-agent-sdk` `query()` in the Bun sidecar,
  pointed at a working directory; stream progress to the UI; tie into the PR
  dashboard to target failing PRs.
- **Needs from you:** guardrail decisions — which repos/paths are allowed,
  permission mode (auto-accept edits vs. prompt), whether to sandbox, how to get
  the branch locally (find existing clone vs. fresh checkout to a scratch dir),
  and Agent SDK auth/billing (Anthropic key vs. Bedrock).
- **Builds on:** GitHub dashboard. Bun is already the runtime (Agent SDK is
  Bun-first).

### 2. Google Calendar verification
The integration is built but unexercised.
- **Needs from you:** create a Google Cloud OAuth app (Desktop client), register
  the loopback redirect `http://127.0.0.1:<sidecar-port>/oauth/google/callback`,
  and enter the client id/secret in Settings. Then connect from the Calendar tab
  and confirm the auth → token-exchange → events → alarm flow end to end, plus
  the create path: ask the assistant to book something and check the event lands
  (it asks for approval first, every time). A grant made before the scope widened
  to `calendar.events` reads but cannot create — Settings reports that, and
  reconnecting is the fix, so verify that path too.
- **Possible follow-ups:** background auto-sync of alarms (today arming is
  manual per event or "set alarms for all"); a "joined" signal beyond
  acknowledging the alarm; per-event lead-time configuration.

### 3. Memory & knowledge follow-ups
The core is shipped; optional extensions remain.
- **OpenMemory / LongMemory backend: decided against.** `openmemory-js` was
  deferred because it booted its own server on import. Its successor,
  LongMemory 1.0 (evaluated Oct 2026), is SQLite-only, has no delete, list or
  kind filter, keeps the whole graph in process memory (so instances sharing a
  database wouldn't see each other's writes), and shipped without a test suite.
  Instead, the ideas worth having are built into the pgvector store: validity
  windows with revalidation, `asOf` recall, and decay-weighted ranking.
- **Recall follow-ups:** dedup on write (restating a fact should confirm the
  existing memory rather than add a copy), and `correct_memory` /
  `confirm_memory` over the MCP endpoint so a coding session can revalidate an
  expired memory too. A future-dated correction supersedes the old memory
  straight away, so plain recall loses what holds until the change starts. The
  decay half-lives, floor and word weight in `memory/ranking.rs` are first
  guesses and want tuning against real recall.
- **Needs from you:** an embeddings provider for good-quality semantic recall —
  either a local Ollama server (no key) or a proxy/Gemini key, configured in
  Settings → Embeddings. Works offline via the hash embedder at lower quality
  otherwise. (The current embedder path is OpenAI-compatible or Gemini; Bedrock
  embeddings are not wired up.)

### 4. Event reconciliation follow-ups
The reconciliation pass itself is shipped — four-hourly window summaries, an
overnight day rollup, the nightly transcript digest, and the GitHub review
sync, all under `server/crates/yarvis-server/src/features/jobs/`. What remains is around the edges:
- **More activity from outside the app.** Approvals and change requests given
  on github.com are synced into the activity log every hour
  (`github-review-sync`, deduped on `events.external_id`). Still missing:
  comments left on github.com, PRs opened outside Yarvis, and anything done on
  dev.azure.com.
- **Per-job model selection.** Each specialist can name a provider/model and
  otherwise falls back to the default chat model, so a cheap model for the
  summarizers is configuration rather than code — but there is no UI for
  choosing one per job yet.

## Cross-cutting / polish / tech debt

- **Packaging & distribution:** notarize the release bundle. `bun run
  tauri:build` already bundles the compiled sidecar, but the nightly is only
  ad-hoc signed.
- **Live verification:** exercise the credential-gated paths once keys are
  entered — chat streaming + task tool-calls, GitHub queries, Gemini embeddings.
- **Tray + autostart:** the plugins are installed but not yet wired to behaviors
  (run in tray, launch at login, focus on alarm).
- **Secret storage review:** confirm Keychain coverage; consider Stronghold for
  defense-in-depth. Note: Google OAuth access/refresh tokens are persisted in
  Postgres (`google_tokens`) rather than the Keychain — fine for a local
  single-user app, but a candidate to move to the Keychain or encrypt at rest.
- **Rust tests:** unit-test alarm due-logic and sidecar arg construction.
- **Chat polish:** optional per-session model pinning; markdown rendering of
  assistant messages (a reusable `Markdown` component now exists — used by the
  PR review and Memory tabs — and could be wired into the chat transcript).
- **Alarm tuning:** choose fullscreen-takeover vs. maximize + always-on-top;
  recurring alarms.

## Suggested order

1. **Google Calendar verification** — set up the OAuth app and exercise the
   already-built flow end to end.
2. **Claude Code delegation** — high value; needs your guardrail decisions first.
3. **Packaging** — when you're ready to run it as a real installed app.
