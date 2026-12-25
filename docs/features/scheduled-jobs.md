# Scheduled jobs

The **Jobs** tab runs prompts on a schedule. Each job is a cron schedule, a
prompt, and the agent that answers it. Every run is kept with what the agent
said, so the tab is both the schedule and the log. Use it for things like a
weekday-morning summary of what's waiting on you, or a nightly check in a repo.

Yarvis also ships its own background jobs that keep the assistant's memory up
to date. Those are covered [at the end](#background-jobs-that-ship-with-the-app).

## Set up

A job needs an LLM provider and the database. See
[Getting started](../getting-started.md). A Claude Code job also needs Claude
Code installed.

## Use it

1. Open the **Jobs** tab. It has no number shortcut, so click it in the nav
   rail or cycle to it with **Cmd+Shift+]**.
2. Create a job and fill in:
   - **Schedule.** A cron expression in this machine's local time. For
     example, `0 9 * * 1-5` is 9:00 on weekdays. The editor offers a few
     presets.
   - **Prompt.** What the agent should do.
   - **Agent.** Who runs it (see below).
3. Save. A job whose schedule doesn't parse is refused rather than stored.

Other controls:

- **Run now** runs a job off-schedule. Its output appears in the history a
  moment later. It is off while the job is already running.
- The search box filters the list by name or description.
- Right-click a job for **Run now**, **Edit** and **Delete**, which asks first.
- Opening another job, or **New job**, with unsaved edits asks before dropping
  them.
- A job you switch off keeps its history and can still be run by hand.

A new job does **not** run as soon as you save it. It waits for its next
scheduled time. For example, a job set for 08:45 that you save at 17:00 first
runs at 08:45 the next day.

### Choosing the agent

There are two kinds:

- **Yarvis.** The default assistant, or one of your specialists. The default
  assistant gets the tools that are always available (tasks, memory, projects,
  todos, activity, planning) but can't delegate. A job has nobody watching it, so it gets no
  MCP tools either.
- **Claude Code.** A headless Claude Code session (`claude -p`) in a directory
  you name. You can also set a model and a permission mode.

### Claude Code jobs are a trust decision

A Claude Code job runs with no terminal attached, so nobody is there to answer
a permission prompt. What it can do is whatever its permission mode allows
without asking.

- `bypassPermissions` and `dontAsk` mean an unsupervised agent editing files
  and running commands in that directory on every run. The editor warns you
  when you pick one.
- It runs as you, in the directory you named.
- It reads that directory's own Claude Code configuration.

So the directory is a trust decision, not just a location. Point it somewhere
you trust.

Other limits on a Claude Code job:

- Like a delegated Yarvis run, it gets no MCP servers and can't start
  subagents.
- It runs the program named in the agent command (**Settings → Repositories →
  Agent**, for example `claude`), but not that command's flags, which are meant
  for interactive sessions.
- It doesn't inherit the app's environment. The provider keys and the
  server's own tokens stay out of its reach.

### Limits and retention

- A run is abandoned after 15 minutes.
- At most two scheduled runs go at once, counting the
  [background jobs](#background-jobs-that-ship-with-the-app) that build memories.
  Others that are due wait their turn. **Run now** never waits.
- Output is scrubbed of anything shaped like a credential, then cut to 20,000
  characters before it is stored.
- 100 runs are kept per job, and runs older than 90 days are deleted.

## Background jobs that ship with the app

These are code, not rows in the Jobs tab. Most write memory and the activity
log rather than output you read, and they are what lets the assistant answer
"what did I do yesterday?". The scheduled-tasks job is the exception: it runs
the tasks the assistant schedules for itself. Their status and a manual
trigger are under **Settings → Assistant**.

| Job | When | What it does |
| --- | --- | --- |
| GitHub review sync (`github-review-sync`) | Every hour. Needs a GitHub token. | Copies the approvals and change requests you gave on github.com into the activity log. Reviews you submitted in Yarvis are already there and are not logged twice. The first run reads the last 14 days. Covers every repo the token can see, private ones included. |
| Revert investigation (`revert-investigation`) | Every hour. Needs a GitHub token. | Looks in your registered repos for a merged revert of a PR you wrote, or one a Yarvis workspace opened: a PR titled "Revert ..." that names the original, or a commit on the default branch saying "This reverts commit ...". Each one is handled once, and the first run looks back 3 days. It raises a [bell item](workspaces.md#revert-investigations) and tells you when a write-up is ready. |
| Transcript digest (`cc-session-digest`) | Daily at 02:00. **Off until you turn it on.** | Reads new or grown Claude Code transcripts under `~/.claude/projects` in the directories you allow, or in all Yarvis workspaces, and writes a `session-summary` memory for each. Also writes an `agent-feedback` memory when a session held instructions about how an agent should behave. |
| Event consolidation (`consolidate-events`) | Every 4 hours | Folds activity-log events nobody has summarized yet into one `activity-summary` memory |
| Daily rollup (`daily-rollup`) | Daily at 03:00 | Folds yesterday's activity and session summaries into a single `day-summary` |
| Review prep upkeep (`review-prep`) | Every 15 minutes | Archives the review workspaces that [review prep](review-workspaces.md#review-prep) opened once you're done with their PRs, or asks you to when one can't be archived on its own. Resolves a prepared PR's attention items once its workspace is archived, and picks up a prep a restart interrupted. |
| PR updates (`pr-updates`) | Every 5 minutes | Checks the PRs you reviewed that are still in a review workspace for new commits, and once they stop arriving fetches them, runs What's changed over them and tells you. See [PR updated since your review](review-workspaces.md#pr-updated-since-your-review). |
| Stalled work (`stalled-work`) | Every 30 minutes, in working hours | Reminds you about reviews you started and left, prepared reviews you haven't opened, and heads-down questions waiting on you. See [Reminders about stalled work](assistant.md#reminders-about-stalled-work). |
| Disk watchdog (`disk-watchdog`) | Every 5 minutes | Checks the free space on the disks holding the workspaces folder and the temp folder, and rings the bell once when it drops below the warning or pause line. See [Disk space](workspaces.md#disk-space). |
| Env file expiry (`env-file-expiry`) | Every minute | Removes env files filled in from 1Password once their time limit passes. See [Secrets from 1Password](workspaces.md#secrets-from-1password). |
| Browsing history expiry (`browsing-history-expiry`) | Every hour | Deletes recorded [browsing history](browser.md#browsing-history) older than the limit you set. |
| Scheduled tasks (`scheduled-tasks`) | Every minute | Runs the tasks the assistant scheduled for itself, each as a turn in the chat that asked for it, and rings the bell with what it found. See [Scheduled tasks](assistant.md#scheduled-tasks). |

A few things about how the shipped jobs run:

- Jobs run side by side, so a slow one doesn't hold up the others. The four that
  build memories (GitHub review sync, transcript digest, event consolidation and
  daily rollup) run one after another, since later ones read what earlier ones
  wrote.
- A machine asleep at 02:00 still gets its run once, late. Daily jobs compare
  calendar days, not elapsed time.
- Events are marked processed only once their summary is stored. A failed or
  oversized run loses nothing and is picked up next time.
- If you run more than one copy of the app on the same database, only one runs
  the jobs. See [Development](../development.md#work-only-one-instance-does).

See [The assistant](assistant.md) for how these memories feed planning and
"where did we leave off?".

### The transcript digest

Transcripts are local files that often hold pasted secrets and other people's
data. Summarizing them sends them to your LLM provider. That's why the digest
is off by default. Turn it on under **Settings → Assistant** and choose what
it may read. With nothing chosen it digests nothing. There are two choices:

- **Projects it may read.** One Claude Code project directory at a time. A new
  workspace gets a directory of its own, so it isn't covered until you tick it.
- **All Yarvis workspaces, including new ones.** Off by default. It covers
  every workspace under your current workspaces folder, archived ones
  included, and every one you create later, without asking again. The Mac app
  doesn't show this choice yet, and saving there keeps it.

All Yarvis workspaces covers sessions started inside a workspace's folder. It
leaves out these, because their sessions mostly follow text you didn't write,
and a summary can become guidance the assistant reads:

- review workspaces,
- workspaces opened from a pull request, your own included,
- factory plans and builds,
- revert investigations,
- the assistant's own Claude Code tasks.

You can still tick any of them under **Other projects it may read**. A
workspace started from an issue, or one you created by hand on someone else's
branch, is not left out. [Offloaded tasks](mcp.md#offloading-tasks) are never
digested, even in a project you ticked, since a model wrote their instructions.

Each night it summarizes up to 24 sessions: the 12 most recent, then the 12
oldest it hasn't read, so a backlog shrinks from both ends. Very short
sessions don't count toward that. The rest wait for the next night, and the
job's result says how many are left. **Run now** does another batch.

A summary is filed under the day its session was last active. So a session
digested more than a day late is kept as a memory but isn't in any
`day-summary`.

## Writing your own specialist

A Yarvis job can run one of your own specialists instead of the default
assistant. A specialist is a markdown file in `~/.yarvis/agents/` that names its
tools and holds its system prompt. See
[Writing your own specialist](assistant.md#writing-your-own-specialist).
