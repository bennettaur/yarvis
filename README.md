<p align="center">
  <img src="src-tauri/icons/128x128@2x.png" alt="" width="128" height="128">
</p>

<h1 align="center">Yarvis</h1>

<p align="center">
  Leverage a second brain to help manage your workload, context switch, and simply remember where you left off.
</p>

<p align="center">
  <a href="https://bennettaur.github.io/yarvis/">Demo site</a> ·
  <a href="https://bennettaur.github.io/yarvis/video/">Showcase video</a> ·
  <a href="docs/getting-started.md">Getting started</a> ·
  <a href="https://github.com/bennettaur/yarvis/releases/tag/nightly">Nightly build</a>
</p>

A personal-assistant desktop app for macOS, built for developers who run
several coding agents at once.

You tell the Yarvis assistant what matters this week. It keeps track of your
projects, tasks and what you actually did. It starts work in isolated
workspaces with a Claude Code session on each, and it answers "where did I
leave off?" and "what should I do next?". Around it sit the tools a working
day needs: terminals, PR review with guided tours, your calendar with
full-screen meeting alarms, voice, a clipboard palette, and MCP (connect
servers to Yarvis, and let Claude Code use Yarvis's memory and your task list).

## Demo

<a href="https://bennettaur.github.io/yarvis/video/">
  <img src="docs/images/showcase-reel.gif" alt="Yarvis starting work on a ticket, then showing which of several parallel workspaces needs you" width="100%">
</a>

Check out the [quick showcase](https://bennettaur.github.io/yarvis/video/), or
watch the more
[in-depth walkthrough](https://bennettaur.github.io/yarvis/video/?cut=walkthrough).
The [demo site](https://bennettaur.github.io/yarvis/) has screenshots of the
real app too.

## Quick start

You need macOS, [Homebrew](https://brew.sh), and the Xcode Command Line Tools
(`xcode-select --install`). Setup takes about 30 minutes, most of it the first
Rust compile.

Prefer to be walked through it? Install
[Claude Code](https://claude.com/claude-code), clone the repo, run `claude` in
it, and type `/yarvis-setup`.

1. Install [mise](https://mise.jdx.dev) and clone the repo:

   ```bash
   brew install mise
   git clone https://github.com/bennettaur/yarvis.git && cd yarvis
   ```

2. Set up everything else:

   ```bash
   mise run yarvis-init
   ```

   This installs Bun, Rust, and PostgreSQL 17 with pgvector. It creates the
   `yarvis` database and installs the app's dependencies. If mise asks whether
   to trust the repo's config, say yes. It's safe to re-run. If a Postgres is
   already running on `localhost:5432`, it uses that one, which then needs
   pgvector. Homebrew's pgvector works with Postgres 17 and 18.

3. Start the app:

   ```bash
   mise exec -- bun run tauri dev
   ```

   If mise is [activated](https://mise.jdx.dev/getting-started.html) in your
   shell, `bun run tauri dev` is enough.

4. In the app, follow the setup guide that opens on first launch. To do it by
   hand, open **Settings → Credentials** and save one LLM provider key
   (Anthropic, Gemini or Cerebras). The app uses the database at
   `postgres://localhost:5432/yarvis` unless you set another. Then open **Chat** (Cmd+1), pick the
   provider and a model at the top, and say hello.

That database URL has no password because Homebrew's Postgres trusts every
local connection. If other people or programs share your Mac, see
[Getting started](docs/getting-started.md#2-install-postgresql-with-pgvector)
for how to add one.

[Getting started](docs/getting-started.md) is the full guide: requirements,
optional features like GitHub, workspaces and voice, and troubleshooting. A
prebuilt `.dmg` is on the
[nightly release](https://github.com/bennettaur/yarvis/releases/tag/nightly),
but it isn't notarized, so macOS blocks its first launch.
[Development](docs/development.md#nightly-builds) explains how to open it.

## Features

| Feature | What it does |
| --- | --- |
| [The assistant](docs/features/assistant.md) | Plans your week with you, remembers what matters, tracks projects and priorities, starts and steers work |
| [Chat and Omni Chat](docs/features/quick-chat.md) | The Chat tab, and Omni Chat: summon the assistant over any screen with Control+Shift+Space |
| [Workspaces](docs/features/workspaces.md) | Multi-repo git worktrees, each with its own Claude Code session, diffs, self-review and stacked PRs |
| [Terminals](docs/features/terminals.md) | Tabbed, split terminals that keep running while you switch views |
| [PR review](docs/features/pr-review.md) | GitHub and Azure DevOps reviews with guided tours and per-line questions |
| [Review workspaces](docs/features/review-workspaces.md) | Review PRs checked out locally, in tabs, side by side, several at once |
| [Reflect](docs/features/reflect.md) | Reports on which PR checks find real problems and which are noise |
| [Issues and tasks](docs/features/issues-and-tasks.md) | GitHub issues, JIRA tickets and Azure Boards work items, your task list, and one-click "Start work" |
| [Omni view](docs/features/omni-view.md) | Describe a dashboard and get one, built from live widgets |
| [Agent Field](docs/features/agent-field.md) | An 8-bit, chiptune visualizer of what your Claude Code sessions and Yarvis are doing right now |
| [Voice](docs/features/voice.md) | Talk to the assistant and hear it answer, fully local if you like |
| [Calendar and alarms](docs/features/calendar-and-alarms.md) | Google Calendar, and full-screen meeting alarms |
| [Clipboard](docs/features/clipboard.md) | Copy buttons everywhere, and a palette of saved snippets and history |
| [MCP](docs/features/mcp.md) | Connect MCP servers to Yarvis, and give Claude Code sessions Yarvis's memory, your task list and a way to ask you questions |
| [Browser](docs/features/browser.md) | Let the assistant read Slack, Gmail, Calendar and other pages open in your Chrome |
| [Telegram](docs/features/telegram.md) | Drive the assistant from your phone |
| [Signing in and devices](docs/features/devices.md) | Sign in to the server from a browser or the desktop app, and give each device its own token and scopes that you can revoke |
| [Heads-down mode](docs/features/heads-down.md) | Let Yarvis keep your work moving on its own while you focus, asking only what it must |
| [Automations](docs/features/scheduled-jobs.md) | See everything that runs without you, and run a prompt on a cron schedule |
| [Keyboard shortcuts](docs/features/keyboard-shortcuts.md) | Every shortcut in one place |

## More docs

- [Configuration](docs/configuration.md): where secrets and settings live,
  the `settings.json` reference, embeddings, 1Password, and environment
  variables. There is a starter [`settings.example.json`](docs/settings.example.json).
- [Running the server](docs/server.md): running `yarvis-server` on its own,
  reaching it over Tailscale or a Caddy reverse proxy, connecting the Android
  app, and signing commits with 1Password's SSH agent.
- [Running the local speech server](docs/voice-server.md): the local
  speech-to-text and text-to-speech server for voice.
- [Development](docs/development.md): architecture, commands, tests, running a
  second instance, nightly builds, and the project layout.
- [Showcase deck](docs/showcase/yarvis-showcase.html): a slide deck on the
  weekly workflow. Open it in a browser.
- [Showcase video source](video/README.md): the reel and walkthrough, rendered
  with Remotion from the app's own components.
- [`AGENTS.md`](AGENTS.md): conventions for changing the code.
- [`ROADMAP.md`](ROADMAP.md): what's shipped and what's next.

## How it's built

Three pieces. yarvis-server (Rust, in `server/`) owns the Postgres schema (with
pgvector), secrets, settings and terminals, makes the LLM calls, runs the
background jobs and serves the built web UI. A thin Tauri v2 app (`src-tauri/`)
gives it a window, tray, hotkeys and alarms, and starts a local server or
connects to a remote one. A React frontend (`src/`) draws the UI and talks only
to the server. See [Development](docs/development.md#architecture).
