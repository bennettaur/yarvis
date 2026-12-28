# Automations and scheduled jobs

The **Automations** tab lists everything that runs without you, soonest first:

| Kind | What it is | Turn it off | Get rid of it |
| --- | --- | --- | --- |
| **Job** | Your own prompt on a cron schedule, covered on this page | Its checkbox | Delete |
| **Routine** | Something [heads-down](heads-down.md#routines) passes keep doing, read from a file | Its checkbox | Delete, for your own files |
| **Watch** | A [condition](heads-down.md#watches) heads down looks for and tells you about once | Its checkbox, which pauses it | Done, once you have your answer, or Drop |
| **Chat task** | A prompt the assistant [scheduled for itself](assistant.md#scheduled-tasks) in a chat | | Cancel |
| **Wake-up** | A reminder a heads-down pass left for a [later pass](heads-down.md#coming-back-later) | | Cancel |

Each row shows how it last went and when it runs next. Click one for its
details, or use its ✕ to delete, drop or cancel it, which asks first. A wake-up
that a running pass already has can't be cancelled. Routines,
watches and wake-ups run only inside a heads-down pass, so theirs is the time
of the next pass, or "after" the time they come due, and the row says why when
no pass is coming. A pass checks at most five watches, so any past that say they
wait for a later one. The page updates itself when a pass changes something or a
time it shows passes. What is off is under **Off**, and
[Yarvis's own jobs](#background-jobs-that-ship-with-the-app) are folded at the
bottom. When one kind can't be loaded, the page says so and shows the rest.

**New** adds a job, a routine or a watch. Only the assistant schedules chat
tasks: ask it in a chat. A watch added here is checked every hour for 7 days.

In the Android app the page is under **More → Automations**. It reads the lists
again every 30 seconds while it is open, and the scheduled jobs every 5 while one
runs. A watch's comments are with its work stream on the **Heads down** tab.

## Scheduled jobs

Each job is a cron schedule, a prompt, and the agent that answers it. Every run
is kept with what the agent said. Use one for things like a weekday-morning
summary of what's waiting on you, or a nightly check in a repo.

A job needs an LLM provider and the database. See
[Getting started](../getting-started.md). A Claude Code job also needs Claude
Code installed.

1. Open the **Automations** tab. It has no number shortcut, so click it in the
   nav rail or cycle to it with **Cmd+Shift+]**.
2. Press **New**, keep **Job**, and fill in:
   - **Schedule.** A cron expression in this machine's local time. For
     example, `0 9 * * 1-5` is 9:00 on weekdays. The editor offers a few
     presets.
   - **Prompt.** What the agent should do.
   - **Agent.** Who runs it (see below).
3. Save. A job whose schedule doesn't parse is refused rather than stored.

Other controls:

- **Run now** runs a job off-schedule. Its output appears in the history a
  moment later. It is off while the job is already running.
- The search box filters the whole list by name, kind or description.
- Right-click a job for **Run now**, **Edit** and **Delete**, which asks first.
- Opening another row, or **New**, with unsaved edits asks before dropping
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

These are code, not jobs you can edit. Most write memory and the activity
log rather than output you read, and they are what lets the assistant answer
"what did I do yesterday?". The scheduled-tasks job is the exception: it runs
the tasks the assistant schedules for itself. Their status and a manual
trigger are under **Built-in jobs** at the bottom of the Automations tab, with
when each next runs.

| Job | When | What it does |
| --- | --- | --- |
| GitHub review sync (`github-review-sync`) | Every hour. Needs a GitHub token. | Copies the approvals and change requests you gave on github.com into the activity log. Reviews you submitted in Yarvis are already there and are not logged twice. The first run reads the last 14 days. Covers every repo the token can see, private ones included. |
| Revert investigation (`revert-investigation`) | Every hour. Needs a GitHub token. | Looks in your registered repos for a merged revert of a PR you wrote, or one a Yarvis workspace opened: a PR titled "Revert ..." that names the original, or a commit on the default branch saying "This reverts commit ...". Each one is handled once, and the first run looks back 3 days. It raises a [bell item](workspaces.md#revert-investigations) and tells you when a write-up is ready. |
| Transcript digest (`cc-session-digest`) | Daily at 02:00. **Off until you turn it on.** | Reads new or grown Claude Code transcripts under `~/.claude/projects` in the directories you allow, or in all Yarvis workspaces, and writes a `session-summary` memory for each. Also writes an `agent-feedback` memory when a session held instructions about how an agent should behave. |
| Event consolidation (`consolidate-events`) | Every 4 hours | Folds activity-log events nobody has summarized yet into one `activity-summary` memory |
| Daily rollup (`daily-rollup`) | Daily at 03:00 | Folds yesterday's activity and session summaries into a single `day-summary` |
| Review prep upkeep (`review-prep`) | Every 15 minutes | Archives the review workspaces that [review prep](review-workspaces.md#review-prep) opened once you're done with their PRs, or asks you to when one can't be archived on its own. Resolves a prepared PR's attention items once its workspace is archived, and picks up a prep a restart interrupted. |
| Reflect report (`reflect-report`) | Every hour. **Off until you pick a schedule.** | Makes the [Reflect](reflect.md) report for the week or two weeks that just ended, once, and tells you it is ready. With 10 or more answers it also starts a Claude Code run that suggests changes. |
| PR updates (`pr-updates`) | Every 5 minutes | Checks the PRs you reviewed that are still in a review workspace for new commits, and once they stop arriving fetches them, runs What's changed over them and tells you. See [PR updated since your review](review-workspaces.md#pr-updated-since-your-review). |
| Stalled work (`stalled-work`) | Every 30 minutes, in working hours | Reminds you about reviews you started and left, prepared reviews you haven't opened, and heads-down questions waiting on you. See [Reminders about stalled work](assistant.md#reminders-about-stalled-work). |
| Disk watchdog (`disk-watchdog`) | Every 5 minutes | Checks the free space on the disks holding the workspaces folder and the temp folder, and rings the bell once when it drops below the warning or pause line. See [Disk space](workspaces.md#disk-space). |
| Env file expiry (`env-file-expiry`) | Every minute | Removes env files filled in from 1Password once their time limit passes. See [Secrets from 1Password](workspaces.md#secrets-from-1password). |
| Browsing history expiry (`browsing-history-expiry`) | Every hour | Deletes recorded [browsing history](browser.md#browsing-history) older than the limit you set. |
| Decision record expiry (`decision-record-expiry`) | Every day | Deletes the decision model's [recorded answers](assistant.md#uses-you-can-try-first) older than 30 days. |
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
  included, and every one you create later, without asking again.

All Yarvis workspaces covers sessions started inside a workspace's folder. It
leaves out these, because their sessions mostly follow text you didn't write,
and a summary can become guidance the assistant reads:

- review workspaces,
- workspaces opened from a pull request, your own included,
- factory plans and builds,
- revert investigations,
- sessions on [recurring findings](review-workspaces.md#stopping-a-problem-from-recurring),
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
