# Workspaces

A workspace is a folder where one piece of work happens. It holds a git
worktree for each repo the work touches, all on one branch, and a Claude Code
session started at the folder's root. You can run several workspaces at once,
one per ticket or PR, without them stepping on each other's checkouts. Yarvis
tracks each workspace's pull requests and CI, and tells you when a session is
waiting on you.

On this page:

- [Set up](#set-up)
- [Secrets from 1Password](#secrets-from-1password)
- [Create a workspace](#create-a-workspace) and [what provisioning does](#what-provisioning-does)
- [Add a repo to a workspace](#add-a-repo-to-a-workspace)
- [The agent tab](#the-agent-tab)
- [The workspace list](#the-workspace-list) and its PR badges
- [The right column](#the-right-column): files, diffs, self-review, PR checks, stacks
- [Working across workspaces with the assistant](#working-across-workspaces-with-the-assistant)
- [Archiving](#archiving)
- [The attention bell](#the-attention-bell)

## Set up

1. Install [Claude Code](https://claude.com/claude-code). Each workspace runs
   `claude` in its agent tab.
2. Add your repos under **Settings → Repositories**. For each one, give:
   - **Clone URL**, for example `git@github.com:owner/repo.git`.
   - **Display name** (optional). It defaults to the repo name.
   - **Setup script** (optional). It runs in each new worktree, for example
     `bun install`.
   - **Run script** (optional). It adds a **Run** button that starts the app,
     for example `bun run dev`.
   - **Env template** (optional). It adds a button that writes an env file from
     plain values and secrets in 1Password. See
     [Secrets from 1Password](#secrets-from-1password).
   - **Pull issues**. Tick it to show the repo's issues on the Issues tab.
   - **Playbooks** (optional). See [Repo playbooks](#repo-playbooks).
   - **Verification checks** (optional). The verification report checks its
     PRs run when none are picked, by review prep among others. Untouched, it
     uses Yarvis's defaults. Repo verification runs only when ticked here; see
     [Repo and playbook verification](review-workspaces.md#repo-and-playbook-verification).
   - **Decision checks** (optional, experimental). Yes/no questions about
     its PRs, your own or built in. See
     [Decision checks](review-workspaces.md#decision-checks-experimental).
3. Optional: install the GitHub CLI and the stack extension for the
   [Stack tab](#stacked-pull-requests)'s grouping and merge button:
   ```bash
   brew install gh
   gh extension install github/gh-stack
   ```
4. Optional: save a GitHub or Azure DevOps token in **Settings → Credentials**
   so workspaces show PR state and checks. See
   [Configuration](../configuration.md).

Workspaces keep their clones and worktrees under `~/dev/yarvis-workspaces`.
Set the `YARVIS_WORKSPACES_ROOT` environment variable to use another folder.

### Secrets from 1Password

A repo can have an env template, so its workspaces don't need a hand-made
`.env`. Under **Settings → Repositories**, write one line per variable:

```
PORT=3000
API_KEY=op://Dev/my-service/api-key
export DATABASE_URL="{{ op://Dev/my-service/database/url }}"
```

- A value that is one 1Password
  [secret reference](https://www.1password.dev/cli/secret-reference-syntax/) is
  read from 1Password when you fill the file.
- Any other value is plain, and goes into the file as you wrote it. 1Password
  never sees it. **Plain values and comments are ordinary settings**: Yarvis
  saves them in its database, and any device or client that can read from
  this server can see them. Use a reference for anything secret.
- A line that looks like it holds a real secret gets a warning under the
  template. You can still save it. The check knows common key formats and names
  like `DB_PASSWORD`, but it can't catch everything.
- A reference inside a longer value isn't filled in. Yarvis warns about that
  too. Put the whole value in 1Password instead.
- An unquoted value is used exactly as typed, `$` included, and Yarvis adds
  quotes to it in the file where they are needed. A `#` after a space starts a
  comment, so quote a value that has one. A value you quoted yourself is
  written as you typed it, quotes included.
- Yarvis won't save a line it can't write safely, and says which one. That is a
  mistyped `op://` reference, a quote that isn't closed, curly quotes, a value
  that ends in a backslash, or an unquoted value that needs quotes of its own,
  such as `it's $5`.
- Names in a reference can hold letters, digits, spaces, `-`, `_` and `.`. For
  a vault or item with anything else in its name, use its ID.
- **Env file path** is where the file goes in the worktree. The default is
  `.env`. The folder it names has to exist already.
- **Remove env file after (minutes)** is an optional time limit, up to a week.

You need the 1Password CLI, set up as in
[Configuration](../configuration.md#1password-instead-of-the-keychain).
Where Yarvis keeps its own secrets doesn't matter.

In the workspace, press **Fill .env** beside the repo (the button names
your path). If the template has a reference, 1Password asks you to approve, on the machine the server runs on,
and Yarvis waits up to a minute for that. Then it writes the file. Nothing is read from 1Password until
you press it, and the assistant has no tool that does it. **Refill** reads the
values again, and **Remove secrets** deletes the file.

**The filled file holds the secrets in plain text.** Anything that can read
the worktree can read it, which includes the workspace's coding agent and
whatever you run there. An agent that repeats a value in its reply can carry it
into the session's recap and a ticket drafted from it. Fill the file only when
you need it, and use a time limit.
What Yarvis does about it:

- The file is readable only by you (mode 0600). Values from 1Password are
  never logged, saved in the database or shown in the app: the editor and the diff view refuse
  the file. A terminal still prints it if you ask it to.
- Git has to ignore the path. If it doesn't, or the file is tracked, Yarvis
  refuses and asks you to add it to `.gitignore`.
- A file that is already there and that Yarvis didn't write is never
  overwritten or deleted. Yarvis knows its own file by the first line. If that
  line changes, Yarvis leaves the file alone and says so when you press
  **Remove secrets**, and deleting it is up to you. Don't add your own lines
  below it: a refill or a removal takes them too.
- Archiving removes the file first, even when the archive then stops on
  uncommitted work. A file past its time limit is removed within about a
  minute. That can take longer while another
  [background job](scheduled-jobs.md#background-jobs-that-ship-with-the-app) is
  running, and waits for the next start if Yarvis wasn't running.

Values from 1Password are quoted so dotenv libraries and `source .env` read them back. A few
can't be written in a way they all agree on, and Yarvis says which variable it
was: a value that ends in a backslash or has two in a row, or one that holds a
single quote together with a double quote, backslash, `$` or backtick. Vite and
Next.js replace `$NAME` inside any value, quoted or not. `docker run --env-file` doesn't strip quotes, so it sees them
as part of the value.

Only the repo's own worktree is filled, not worktrees an agent added beside
it. A workspace whose code runs in a container has no worktree to fill.

### Repo playbooks

Each repo can carry prompts for working in it and for each step of shipping
a PR, from CI to production, one text area each under **Settings →
Repositories → Playbooks**:

- **Build and test**: how to build, lint and run tests locally beyond the
  setup script, and which commands are slow or flaky. The
  [factory](factory.md) puts it in every builder's brief for the repo.
- **Tooling**: the tools to use in the repo and what each is for, such as
  CLIs, internal dashboards and MCP servers by name. The factory's briefs
  carry it too.
- **Test environment**: what to test a change against and how, such as a URL, how
  to get a test user and how to seed data. Factory builders try the change there
  before they report it done. Builders that are locked down or in a container
  can't reach a URL.
- **Container setup**: a shell script run as root when the repo's
  [container image](factory.md#container-builders) is built. It shows only
  for a repo that builds in a container.
- **CI**: how to handle failing or flaky checks.
- **Pick a reviewer**: who should review a PR, and how to choose.
- **Review feedback**: how to handle review comments and change requests.
- **Review before merge**: what must be true of the review before anything
  merges, such as approvals, checks or who must sign off. A
  [ship stream](heads-down.md#shipping-a-pr) checks each item before it
  merges, and asks you about anything unmet instead of merging.
- **Merge**: how to merge, e.g. squash or a merge queue. Every merging rule
  still applies, and enabling auto-merge or queueing the PR counts as
  merging.
- **Test in staging**, **Deploy**, **Monitor the deploy**, **Monitor production**,
  **Test in production** and **Revert**.
- **Verify a PR**: what the
  [playbook verification](review-workspaces.md#repo-and-playbook-verification)
  check runs on a PR.

Write them in plain text, up to 4000 characters each. A repo with none saved
has no playbook.

Playbooks are stored in Yarvis, never read from the repo. An agent follows them
as your own words, so only your Settings can supply them, the same reason
routines are read only from `~/.yarvis`. The assistant and heads-down passes read
a repo's playbook with the `get_repo_playbook` tool, giving the repo's name or
`owner/repo`. It returns only the prompts you filled in, and an empty result
means there is no playbook to follow. Reading one doesn't let an agent merge,
deploy or revert without asking: those still wait for your approval.

### The agent command

**Settings → Repositories → Agent** sets the agent tab's title and the command
it runs. The defaults are `Claude` and `claude --permission-mode auto`. Add
flags there, such as a model or a different permission mode. The
`YARVIS_CLAUDE_COMMAND` environment variable overrides the stored command.

### Agent harnesses

The same section can add other **agent harnesses**: Pi, OpenCode, a custom
command (such as a sandbox launcher), or a second Claude Code with its own
environment, for example one pointed at another model provider. Each harness
has a name, an id, a kind, a command and, optionally:

- **Prompt arguments**, which say how an instruction is passed when the
  session starts on one (an issue's **Start work**, or the assistant handing
  it a brief). Put `{prompt}` where the instruction goes, as in
  `--task {prompt} --interactive`. Left blank, the instruction is added at the
  end, except for OpenCode, which gets `--prompt {prompt}`.
- **Environment variables**, set for the session as written. They are not
  shell-expanded, so `~` and `$HOME` stay literal.
- **Secret variables**: names whose values are stored with your other secrets
  (Keychain or 1Password) rather than in `settings.json`. Save the harness
  first, then enter each value. A session won't start while one is missing.

Pick the **default** harness there too. Opening a workspace starts the
default. When more than one harness is configured, the New Workspace form has a
picker, and so does the workspace header beside the start-session button; the
form's pick carries over to the session the new workspace starts, and the agent
tab is titled after the harness that session runs.

The assistant can start a session with a named harness when you ask it to, but
only the default, the built-in agent, and harnesses you tick **The assistant may
start this harness** for. A harness can run with fewer guardrails than your
default, and what steers the assistant's choice can be text it read in an issue
or a PR, so each one is off until you turn it on. The Rust core enforces this,
not only the assistant's instructions. That list is the whole boundary: an
unattended [heads-down](heads-down.md) pass that starts work on a planned
ticket can also pick any harness on it, without asking.

When the assistant starts work on a ticket with a named harness and the
session doesn't launch right away, Yarvis retries it on the next start. If by
then you've removed that harness or unticked it, the retry uses your default
instead.

A session the server launches itself — any **Start work**, whether started
straight from an issue or task or through the New Workspace form — goes
through the assistant's list: a pick that isn't on it runs on your default
instead.
The picker in the form offers every harness you configured, because a session
you start from the workspace itself has no such limit.

A Claude Code harness whose command runs `claude` itself, or an OpenCode or
Pi harness whose command runs `opencode` or `pi` itself, not through a wrapper such as
`ssh box claude`, can also run a PR's [verification
checks](review-workspaces.md), picked in **Settings → PR review** or on the
Verification tab. Those runs use only the harness's program, found on the
`PATH` Yarvis started with unless it's an absolute path, and its
environment, plain and secret, not the rest of its command, so a variable
the run needs belongs in the environment list rather than before the
program in the command. A harness that sets `HOME`, `CLAUDE_CONFIG_DIR`,
`NODE_OPTIONS`, `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`, an
`XDG_*_HOME` folder, or any `BUN_*` variable, isn't offered, and neither is
an OpenCode harness that sets an `OPENCODE_*` variable other than the Zen key
`OPENCODE_API_KEY`, or a Pi harness that sets a `PI_*` variable: those would move the files a run over someone else's
code is kept from reading, or change how the harness runs. The assistant can't pick a harness for the checks, but the
ones it starts use the harness set in Settings. Any program running as you
can ask the app for a harness's secret variables this way, so keep them to
keys scoped for this use.

An OpenCode harness runs the checks without your own OpenCode setup, the way
a Claude Code run loads none of your settings: each check's process gets
empty config and data folders and a home folder of its own, so your
`opencode.json`, plugins, MCP servers, agents and `/connect` logins don't
apply, and neither does your `~/.claude/CLAUDE.md`, which OpenCode otherwise
reads. A provider's key goes
in the harness's secret environment instead (`ANTHROPIC_API_KEY`,
`OPENROUTER_API_KEY` and so on); OpenCode Zen's free models need none. Under
**Settings → PR review** you give the harness an OpenCode model for each of
the three tiers the checks run on (`provider/model`, with `#variant` for a
reasoning effort, since the effort choices apply only to Claude Code). A
check whose tier has no model doesn't start, and says which to set. Yarvis
downloads [models.dev](https://models.dev)'s model list once a day and hands
it to each process, so a model newer than your OpenCode build still works.
OpenCode runs need macOS, since the sandbox they run in is macOS's.

A Pi harness runs the checks the same way, without your own Pi setup: no
extensions, skills, MCP servers, `AGENTS.md` or `/login` logins from
`~/.pi/agent`, and no saved session. Its provider key goes in the harness's
secret environment (Pi reads OpenCode Zen's from `OPENCODE_API_KEY`), and
you give it a Pi model for each tier, as `provider/model` with `:level` for
a thinking level (`anthropic/claude-sonnet-5-5:high`). Pi has no permission
rules of its own, so it is offered only its read, grep, find and ls tools,
and the macOS sandbox is what keeps them to the checkout. Grep needs
ripgrep (`rg`) and find needs `fd` on your `PATH`; Yarvis doesn't let Pi
download them, and leaves a tool out when its program is missing. Install
Pi with npm, so the `node` it runs with sits beside it. Pi runs need macOS,
like OpenCode's.

Only Claude Code harnesses can be resumed after a restart or started with
Remote Control. Asking for Remote Control with another kind fails rather than
starting a session you can't reach.

Things that come from Claude Code's hooks in the workspace's
`.claude/settings.json` don't work for other kinds yet: their sessions don't
register with the workspace, raise attention-bell items, or show on the Agent
Field page. The assistant can still type an instruction into one, once it
recognises the harness's program holding the prompt. Channel messaging only
works for the built-in agent's command.

A harness's variables, secret ones included, are set in the terminal's shell,
so every command the agent runs there can read them.

The same section lists the **allowed slash commands**: the commands and skills
the assistant may run in a workspace's session (see
[Running a slash command in a session](#running-a-slash-command-in-a-session)).
`/compact` is always allowed. Add others by name, separated by spaces, for
example `/do-code-review`. A plugin skill takes its plugin prefix, as in
`/code-review-team-core:do-code-review`. Only add commands that are safe to
run without you watching. Commands that change what the session may do or who
it acts as, such as `/permissions`, `/hooks`, `/mcp`, `/plugin` or `/login`, are
refused even if listed, and so are ones that send the transcript away, like
`/bug`.

Allowing a command lets the assistant choose the text after it. A skill acts on
that text with its own tools, so only allow skills whose arguments you'd be
happy for the assistant to write. A name runs whatever skill the workspace has
under it, which can come from a repo, so prefer a plugin's full
`plugin:skill` name where there is one.

## Use it

### Create a workspace

There are four ways to start one.

**From the Workspaces tab**

1. Open **Workspaces** (Cmd+4) and press **New**.
2. Enter a name.
3. Tick the repos the work needs. Leave all repos unticked for a scratch
   workspace: a plain folder to run an agent in.

   Each repo gets a new branch unless you fill in its branch field. Pick a
   suggestion, or type or paste any branch on the remote. You don't have to
   wait for the suggestions to load. A branch that can't be fetched shows up
   as a setup error on that repo.
4. Optionally link a task.
5. With more than one harness configured, pick the **agent** the workspace's
   session runs. It starts on your default until you choose another.
6. Press **Create**.

**From an issue or task.** Press **Start work** on a GitHub issue, a JIRA
ticket, an Azure Boards work item, or a task. Yarvis creates the workspace, writes the work into
`.yarvis/brief.md`, and starts the agent on it. See
[Issues and tasks](issues-and-tasks.md).

**From a pull request.** On a PR's page, press **Start workspace**. You get a
workspace checked out on the PR's branch, with an agent at a blank prompt. The
workspace is linked to that PR from the start. If a workspace is already on
the PR's branch, Yarvis opens that one and links the PR to it. See
[PR review](pr-review.md#work-on-the-pr).

**By asking the assistant.** Tell the assistant what you want, for example
"start a workspace in the api repo to add rate limiting". It creates the
workspace and starts the session on a brief it writes from your conversation.
See [The assistant](assistant.md). If the repo is not in Settings → Repositories
yet, the assistant adds it first. It asks you to approve the exact repo each
time, whether you typed or spoke.

### Rename a workspace

Press **Rename** next to the workspace's name in its header, type the new name,
and press Enter or click away to save. Escape keeps the old name.

Only the name shown in Yarvis changes. The folder and the branch keep the name
the workspace was created with, because a running agent session works in that
folder and the branch may already be pushed. The `AGENTS.md` in the workspace
folder also keeps the old name. It is only rewritten if provisioning runs
again, such as a retry after a failure or when a repo is added.

### What provisioning does

Creating a workspace starts provisioning in the server. For each repo it
clones the repo (once, then reuses the clone), creates a git worktree, and runs
the setup script. The workspace shows the log while this runs.

Provisioning runs in the background. You can leave the screen and come back:
reopening the workspace rejoins the run and its log. If the workspace was
started from **Start work**, a task, or the assistant, the server still
launches the agent on that work once provisioning finishes, even if you've left
the screen.

Claude starts at the workspace root, not inside one repo. So provisioning also
writes these files into the root:

| File | What it's for |
| --- | --- |
| `AGENTS.md` and `CLAUDE.md` | Tells the agent which repos are present and on what branch, and to record a PR it opens with `link_pull_request`. It also tells it about the shared [task list](mcp.md#sharing-the-task-list). `CLAUDE.md` just includes `AGENTS.md`. |
| `.claude/settings.json` | The hooks that tell Yarvis when the session needs you, let you answer its permission prompts from the app (and clear them once you answer in the terminal), register each Claude Code session with the workspace, approve the `yarvis` MCP server, and let the session's sandbox write to each repo's clone |
| `.claude/skills/`, `.claude/agents/` | Copies of each repo's own skills and agents |
| `.claude/.yarvis-copied.json` | A list of the copies above, so they can be cleaned up |
| `.mcp.json` | Points the session at Yarvis's MCP endpoint, so it can read and write Yarvis memory, share your task list, work through this workspace's review comments, and add worktrees. See [MCP](mcp.md). |
| `.yarvis/brief.md` | The work the session was started on, when there is one |

Some details:

- **Skills and agents are copied** because Claude Code only loads them from the
  folder it starts in, and has no setting to load them from elsewhere.
- **Name clashes.** When two repos ship the same skill or agent name, both
  copies get the repo's folder name as a prefix. The same happens when a repo's
  entry clashes with one you added to the workspace root yourself. A renamed
  agent's frontmatter `name` is rewritten to match, because that is the name an
  agent answers to.
- **Copies are refreshed on every provision.** Because
  `.claude/.yarvis-copied.json` lists every copy, a repo that leaves the
  workspace takes its copies with it. Anything you added by hand is
  left alone.
- **`.claude/settings.json` and `.mcp.json` are merged, not overwritten.**
  Other keys and other MCP servers you have there stay.
- **A session can't edit the root's `.mcp.json`.** The `yarvis` server in it is
  approved by name, so Yarvis denies those edits in `.claude/settings.json`.
  See [MCP](mcp.md#sessions-yarvis-launches-need-no-setup) for the limits.
- **The sandbox can commit.** A worktree's git data lives in the repo's clone
  under `.repos/`, outside the workspace folder, which Claude Code's sandbox
  doesn't let a session write to by default. Yarvis adds what this workspace's
  commits need to `sandbox.filesystem.allowWrite`: its worktree's folder under
  `.git/worktrees`, the object store, and its own branch and that branch's
  remote-tracking ref. A worktree added with `add_worktree` gets the same
  (see [Other worktrees](#other-worktrees-in-the-workspace)). Commits, rebases
  and pushes on those branches then run inside the sandbox instead of asking
  you each time. Paths you added yourself stay. Yarvis also turns off fetching
  tags on each clone (`remote.origin.tagOpt`), since nothing in Yarvis uses
  them.
- **What still asks.** The clone is shared by every workspace on that repo, and
  parts of its `.git` decide what git runs, so these stay out of the sandbox's
  reach (`sandbox.filesystem.denyWrite`): the git config, hooks, submodule git
  folders, `commondir`, `info`, replace refs, packed refs and tags. Tags are
  denied because git looks a short name like `origin/main` up as a tag before
  the remote branch, so a planted tag could change what that name means. So a
  command that writes any of these, like `git push -u` (which records the
  upstream in the config), creating or deleting a branch or a tag, a fetch that
  updates other branches' remote-tracking refs (a plain `git fetch` usually
  does), or running `git worktree add` (including the worktrees Claude Code
  makes for subagents), asks as before. The agent adds a worktree with
  `add_worktree` instead, which doesn't ask. Git packs refs on its own
  after some commits; inside the sandbox that step fails with a warning, and
  the commit itself still goes through.
- **No symlinks in a clone's git data.** Yarvis's own git runs outside the
  sandbox, so a symlink a session left in the parts of `.git` it can write
  would make Yarvis's fetch or merge write wherever the link points: another
  workspace's branch, or any of your files. git never makes symlinks there
  itself. Right before every git or `gh stack` command Yarvis runs on a clone or
  one of its worktrees, it looks for one in the clone's top-level entries,
  `refs`, `logs`, each worktree's folder under `.git/worktrees` and the object
  store's folders. If it finds one, it refuses the command and raises the same
  attention item as the checks below. Like them, it can't stop a session that
  is still running from planting a link between the check and the command.
- **Tampering checks.** A session can still stage a fake submodule whose git
  folder runs a command the next time anything runs `git status` in that
  worktree. Yarvis's own git runs with that switched off and names branches in
  full, but your terminal and Claude Code's don't. So Yarvis checks the repo
  for:
  - submodules `.gitmodules` doesn't declare, or whose `.git` points outside
    the clone
  - replace refs, and tags or branches named so that they shadow another
    branch (a tag called `origin/main`, say)
  - a redirected `commondir`, a worktree `.git` that points somewhere else, and
    a worktree put on a branch another worktree has checked out
  - a stopped rebase whose remaining steps run commands
  - a symlink in the clone's git data

  It checks when the workspace is provisioned, when a Claude Code session in it
  ends, before it merges or pushes for the workspace, and when you archive it.
  Anything found raises an attention item naming what and where, and Yarvis
  won't merge or push for that workspace until it's gone. Right before a merge
  or push, a check that can't run counts as a finding too. Look before you run
  git in that worktree yourself.

  This is best-effort detection, not a guarantee: a session that is still
  running can change things after a check, or clean up before the next one.
- **Known limit: the shared object store.** The sandbox has to write the
  clone's object store to commit, and every workspace on that repo shares it.
  A hijacked session can delete or corrupt objects, which breaks other
  workspaces on the same repo, and it can overwrite an existing object with
  different content. Git doesn't re-check an object's hash on checkout, so
  another workspace, or one provisioned later (whose setup script runs outside
  the sandbox), would check out the changed files. A fetch doesn't repair an
  object git already has. `git fsck` in the repo's clone under `.repos/` finds
  it.
- **Known limit: the check runs right before each command.** A session that is
  still running can swap a file for a symlink between Yarvis's check and its
  git command. Yarvis's merge could then overwrite the file the link points at.
- **`.yarvis/brief.md` is written last,** as the final step of provisioning.

### When provisioning fails

A failed provision opens on the failed repo's setup log, with two buttons:

- **Retry provisioning** picks up where the run stopped. Worktrees that were
  already created are reused, so the retry doesn't fail on the step that worked.
- **Ignore and use anyway** puts the workspace back in service. The agent
  session starts, the failed repos keep their error badges and logs, and retry
  stays on offer. A workspace started from a ticket still starts its session
  on that ticket.

Work a workspace was started on doesn't begin until provisioning succeeds or
you press **Ignore and use anyway**.

### Add a repo to a workspace

Ask the assistant, for example "add the billing-api repo to the rate limiting
workspace". It adds the repo, makes a worktree on the workspace's branch, and
runs the repo's setup script. It then rewrites `AGENTS.md`. It adds only a repo
you name in the conversation, never one named in an issue, PR, memory or file.

The new repo gets the workspace's own `yarvis/<slug>` branch. In a workspace
made from a pull request, this is not the branch of the PR.

Rules:

- **The workspace must be active or failed.** The assistant cannot add a repo
  while the workspace is being created, provisioned or archived.
- **The workspace stays active while the repo provisions.** If the repo fails,
  the workspace shows the failure and **Retry provisioning**.
- **A failed workspace retries all its failed repos.** This is the same as
  **Retry provisioning**.
- **A scratch workspace can get a repo too.**
- **A waiting agent can start.** If the workspace was started on a ticket and
  its agent never started, the agent starts when all repos are ready. The
  assistant tells you when this happens.
- **A running agent is not told.** It read `AGENTS.md` when it started. Ask the
  assistant to send it an instruction about the new repo.

On a spoken turn, the assistant asks before it adds a repo.

### The agent tab

Every workspace opens with one tab: the agent. Opening the workspace starts a
Claude Code session in it, or attaches to the one already running, and focuses
that tab. No shell tab opens with it. Press `+` or Cmd+T when you want one.

- **Closing the agent tab ends its session.** It stays closed until you leave
  the workspace.
- **Coming back starts a new session.** Returning from another workspace or
  another nav rail tab counts as opening the workspace again.
- **To bring it back sooner,** press the start-session button in the header.
- **Restarting Yarvis picks the session back up.** Quitting the app ends every
  session in its terminals. On the next start, Yarvis relaunches each active
  workspace's agent tab with `claude --resume`, continuing the Claude Code
  session that was running there. A session you exited, one you closed the
  tab on, one Yarvis stopped, and any in an archived workspace stay ended.
  The relaunched session doesn't have Remote Control on. This needs the
  workspace's registration hooks (see [Sending an instruction to a running session](#sending-an-instruction-to-a-running-session)),
  and a Claude Code harness: another agent isn't relaunched. The session is
  relaunched with the harness it was started with. In an agent team it's the
  lead that comes back, never a teammate from a tmux pane. A session
  running inside tmux in the agent tab isn't relaunched either, whether you or
  your shell started tmux. Nor is one Yarvis can't tell was running in the tab
  itself.

Workspace tabs are terminals, so everything in [Terminals](terminals.md)
applies, including splits. A workspace's tabs can also hold diffs, the file
editor, setup logs, its agent team, and the **Run** pane for a repo's run script.

To keep a file or diff open beside the agent, drag its tab over the content
area. See [Two tabs at once](terminals.md#two-tabs-at-once). Each workspace
remembers its own split.

### Agent teams

When Claude Code runs an [agent team](https://code.claude.com/docs/en/agent-teams)
with teammates in split panes, it keeps their terminals in a tmux server of its
own. That takes `"teammateMode": "tmux"` in `~/.claude/settings.json`, and tmux
on the server's machine.

Press **Teammates** in the workspace's header to see them in a tab, one card
each, with the teammate's name, what it is doing and its model. The terminals
are the real ones: click into one and type, and the teammate gets it. Until it
has the keyboard focus, a terminal gets nothing from you, and scrolling over it
scrolls the tab. If the connection to a terminal is lost, its card says so. The `tmux attach` command Claude Code prints still works beside the
tab, and the tab never resizes a window you have open that way. With no such
window open, tmux may resize the panes to make room for every teammate.

- **Layout.** Switch between **Grid** and **Row**, and drag **Card size** to
  set how wide a card is, or in the grid how narrow one may get. tmux decides
  how many columns a terminal has, so a wider card means bigger text, up to your
  terminal font size. A card too narrow to read scrolls sideways.
- **Fold or widen a card.** Click a card's header to fold it, and the button on
  its right to give it the full width. Folding only hides the terminal. The
  teammate keeps working.
- **Beside the lead.** Drag the tab over the content area to see the team next
  to the agent tab. See [Two tabs at once](terminals.md#two-tabs-at-once).
- **Scrolled back in tmux.** While a tmux window of yours is scrolled back in a
  teammate's pane, typing in its card does nothing, and the card says so. Press
  `q` in that window to leave scrollback.

The tab says so when it finds no team, and when the server can't find tmux.
Teammates that run inside the lead's own terminal have no terminal to show. The
tab can't find a team whose lead you started inside your own tmux, since its
panes are in your session, or one whose lead started before the workspace had
the hooks from [Sending an instruction to a running
session](#sending-an-instruction-to-a-running-session). The Mac app has the
same tab.

In the Android app, **Teammates** on a workspace lists them, and tapping one opens
its terminal. Text shrinks to fit the columns tmux gives it. **A+** makes it
bigger, and you can then drag it sideways. Tap the terminal before you type.

### Remote Control

Remote Control lets you pick up a Claude Code session from claude.ai/code or
the Claude mobile app. Yarvis turns it on only for sessions started from
[Telegram](telegram.md), by adding `--remote-control <session name>` to the
command, since you're away from the machine then.

Sessions you start at the laptop (by opening a workspace, pressing **Start
work**, or asking the in-app assistant) don't get it. They open in a tab you
are already looking at. Turn on Remote Control from inside the session if you need it
later. Leaving it off by default also means a non-Claude harness isn't
handed a flag it doesn't know.

## The workspace list

Drag the line between the list and the open workspace to make the list wider
or narrower. The width is remembered.

The list is grouped by repo, and workspaces that share several repos get a
group of their own. Once the list has a workspace a
[factory](factory.md) run made, **Group by** appears above it. Pick **Factory
run** to put each run's planning and build workspaces under one heading, newest
run first. The heading is the ticket's title and its issue number, and clicking
it opens the run's page. Workspaces that belong to no run stay grouped by repo
below. This browser remembers the choice, and so does the Android app.

A workspace with a linked pull request shows its number after the name, such as
`#123`, both in the list and in the open workspace's header. With several, a PR
on the workspace's own branch comes first, then an open one, then a merged one.
Within a repo the newest wins a tie. Between repos the first repo by name does.
The number stays after the workspace is archived.

To jump to a workspace from anywhere in the app, press **Cmd+K** and type a
few words of its name, a repo name or a PR number. Press Cmd+K then Enter
straight away to go back to the workspace or review you had open before. See
[the quick switcher](keyboard-shortcuts.md#quick-switcher).

Each row shows the workspace's status and a badge for each pull request linked
to it. A workspace with more than 5 shows a count for each state instead, such
as `✗ 2  ◆ 4`. A factory build that runs in a container shows **In
container**: its code is in the container, not on this Mac, so the workspace has
no files, changes or worktrees column, and you can't start a session in it (see
[Running a build in a container](factory.md#running-a-build-in-a-container)). A
repo can have several PRs: one per layer of a stack, an earlier PR on the same
branch, or one linked by number. The badge shows whatever needs acting on first,
so a red build on an approved PR still reads as failing. Hover a badge to see
the repo, PR number and state, or a count's state name.

| Badge | Meaning |
| --- | --- |
| `◇` | Open, awaiting review |
| `◌` | Draft |
| `●` | Checks running |
| `✗` | Checks failing |
| `⚠` | Merge conflicts |
| `✎` | Changes requested |
| `★` | Ready to merge |
| `✓` | Approved |
| `◆` | Merged |
| `⊘` | Closed |

`★` means nothing more is needed from anyone: approved, and the provider calls
the merge clean. `✓` is an approval that isn't a green light yet. Something
still blocks the merge: a branch-protection rule (required reviewers,
CODEOWNERS, required checks), a base the branch must be updated against, or a
merge state the provider hasn't worked out.

On GitHub, checks count both check runs (GitHub Actions and most apps) and
commit statuses (which many outside CI services post). On Azure DevOps, checks
come from the PR's build and status policies. Other policies, such as a minimum
number of reviewers, are not counted as checks. If the token can't read the
policies, the badge shows no checks. Azure DevOps doesn't report a merge
verdict here, so its badges never reach `★`.

Badges come from a background PR poll, paced to stay under your GitHub and
Azure DevOps rate limits:

- Every linked PR that isn't merged refreshes every 15 minutes, even while
  Yarvis is in the background. Merged PRs are not read again. GitHub PRs are
  read 25 to a request. Azure DevOps PRs are read one at a time.
- While you're in a workspace with Yarvis in front of you, its PRs refresh
  about once a minute, or every 15 minutes once merged or closed. Its branches
  are also searched about once a minute, which is how a new PR gets picked up.
- Other workspaces' branches are searched for new PRs every 15 minutes while
  the list is in front of you.

So a badge can lag a change by up to 15 minutes, or a minute for the workspace
you have open.

The assistant answers questions about a workspace's PR from the same cache.
When the answer has to be current, for example right after a push or before
it tells you checks passed, it reads GitHub or Azure DevOps directly instead,
and that read updates the badges too.

A workspace with something waiting on you is also marked in the list. See
[The attention bell](#the-attention-bell).

### Linking work

**Link work** in a workspace's header attaches an open task, a GitHub issue
from one of its repos, or a JIRA ticket by key or URL.

**New ticket** writes one for work that started without a ticket:

1. Pick the repo. The ticket goes where that repo's
   [Tickets go to](issues-and-tasks.md#which-tracker-a-repo-uses) setting says:
   GitHub issues, JIRA or Azure Boards. With nothing set, a repo on GitHub uses
   its own issues.
2. Press **Draft ticket**. A model writes a title and description from the
   workspace's brief, that repo's commit messages and list of changed files,
   and a recap of the Claude Code session if there is one. In a workspace with
   several repos it gets only the chosen repo's commit messages and list of
   changed files. It isn't given the code itself.
3. Edit the draft. You can also skip the draft and write it yourself.
4. Press **File ticket**. Nothing is filed before that. The new ticket is linked
   to the workspace.

Yarvis warns you when the ticket goes to a public GitHub repo, or when it can't
tell. Secrets Yarvis stores, and text that looks like a key or token, are masked
before the model sees them. A ticket that holds a stored secret or a common token
format, such as a GitHub or AWS key, is refused. Neither check catches
everything, so read the draft first.

The brief and the recap cover every repo in a workspace. They are left out when
there are several, so a ticket in a public repo can't pick up a private repo's
work from them. The same goes for a workspace the factory opened to build a plan
you shaped, since each repo's build shares the whole plan.

If the ticket is filed but can't be linked, the dialog shows the ticket and a
**Try linking again** button, which doesn't file it a second time. If the tracker
stops answering partway through, look there for the ticket before you file again:
Yarvis can't tell whether it was created.

The `ticket-drafter` specialist writes the draft, on your medium complexity
model. See [The assistant](assistant.md) for how to change a specialist.

### Linking a pull request

A workspace keeps every pull request it finds or is given, for each repo. The
status line under the workspace's header shows them, with state, checks,
merge conflicts, and "approved" or "changes requested" once a review has
decided. A PR from a branch other than the worktree's own, such as
a stack layer, is labelled with its branch. A closed PR is dimmed.

A repo with more than three PRs shows only its main PR, with a **Show N more
PRs** button for the rest. Beside the button is how many of them are in each
state, with the same icons as [the workspace list](#the-workspace-list), so you
can see a failing PR without opening the list. On the web and the Mac a long
list scrolls in place once opened; on Android it opens to its full length.

When the repo's branch is part of a [stack](#stacked-pull-requests), the status
line also says which layer you're on, as **PR n of m**, for the branch checked
out in the workspace's own worktree. That holds even when the poller hasn't
linked the layer, as happens when `gh stack add` checks each new branch out in
the same worktree. A picker beside it switches to another layer to show its
state and open it; it doesn't check the branch out. Like the Stack tab, this is
read when the workspace opens rather than polled. **Refresh** reads it again,
and refreshing the Stack tab updates it too.

Yarvis finds PRs by searching the repo's worktree branch and the branches of
the worktrees an agent added. Every PR on those branches is kept, not only the
newest, except one that was already closed or merged before its branch joined
the workspace: that is an earlier use of the same branch name.

- **Detect PRs again** searches now instead of waiting for the next poll. It
  only adds PRs.
- **Link PR** takes a PR number for that repo and adds it beside the others,
  wherever its branch is. Yarvis checks the PR exists before it saves the link.
- **Unlink** on a PR stops showing it. Searching its branch won't add it back.
  Linking it by number again does.

A workspace started from a PR is linked to that PR from the start.

Where something needs a single PR per repo, such as the right column's
**PR checks** or the stack view, it uses the main PR: the newest open PR on the
worktree's own branch, else the newest merged one there, else the newest of the
rest. Archiving only treats a merged PR as proof that a branch landed if the
PR merged from that branch.

The agent in the workspace can link a PR too, with the MCP tool
`link_pull_request` ([MCP](mcp.md#linking-a-pull-request)). Its `AGENTS.md`
tells it to link each PR it opens. A linked PR also gets a
[verification report](review-workspaces.md#reports-from-a-coding-session).

### Pulling, merging the base and pushing

The status line also says how each repo's branch stands, about every 30
seconds, after a fetch: `↓ 2 to pull` when the remote branch has commits the
worktree lacks, `base moved +3` when the base branch has moved on, and
`↑ 1 to push` when the worktree has commits the remote lacks. Beside them is a
button for each:

- **Pull** fast-forwards the branch to its remote branch. It never merges: if
  the branch has commits of its own as well, it says how far each side has
  moved and leaves the branch alone, for you or the agent to merge or rebase.
- **Merge `<base>`** merges the remote base branch into the branch, without
  pushing. A merge that conflicts is left in the worktree with its conflict
  markers, and the status line lists how many files. Resolve them yourself, or
  ask the agent to.
- **Push** pushes the branch and sets it as upstream. A rejected push shows
  git's reason.

Pull and **Merge** are refused while the worktree has uncommitted changes or
is part-way through a merge, rebase, cherry-pick or revert. All three are
refused when the worktree isn't on the workspace's own branch, or when the
clone's git data looks tampered with (see
[What provisioning does](#what-provisioning-does)).

Yarvis runs these with the repo's git hooks off, because the agent can write a
hook manager's config in the worktree and these commands run outside its
sandbox. That includes your own hooks, such as a secret scanner on
`pre-push`: run those from a terminal if you rely on them. Git LFS needs the
hooks too, so for a repo that stores files in LFS all three are refused. Use a
terminal there.

### Tracking a new branch

A workspace follows the branch it was created on. If the work moves to a new
branch in the repo's own worktree, such as one stacked on someone else's branch
you started from, the status line shows **On `<branch>`, tracking
`<branch>`** with a **Track current branch** button. Pressing it:

- makes the workspace track the checked-out branch, so PR tracking, push/pull
  counts and archive follow it;
- unlinks the PRs from the previous branch, which were linked for being on
  it. Linking one by number brings it back. A PR you unlinked yourself stays
  unlinked;
- lets the agent's sandbox commit and push to the new branch;
- searches for PRs again.

It refuses a detached HEAD, the repo's base or default branch, a branch that
isn't in the local clone, and a branch another active workspace uses. The
agent can do the same with the MCP tool `track_current_branch`
([MCP](mcp.md#tracking-the-checked-out-branch)), but only onto a branch
stacked on the one the workspace tracks.

## The right column

The column beside the terminals shows the workspace's files and PR state.

### All files and editing

**All files** lists the worktree. Clicking a file opens it in an editor tab.
The editor is CodeMirror with the file's own syntax highlighting. A file type
it doesn't know opens without colors.

To open a file by its path, such as one Claude just wrote, paste the path into
the field above the list and press Enter. It takes a full path (not one starting
with `~`), or one relative to the worktree or to the workspace folder. The file
has to be in one of the workspace's worktrees: a file elsewhere on the Mac, or
in the workspace folder itself, isn't opened. Ignored files work too.

A markdown file has **Edit** and **Preview** in its header, and one opened by its
path starts on **Preview**. The preview includes your unsaved edits. Raw HTML
isn't rendered, and images aren't loaded.

Binary files, files that aren't valid UTF-8, and files over 2 MB are described
instead of opened. Saving one back would rewrite bytes the editor never showed
you.

- **Cmd+S** (or **Save**) writes the file back to the worktree.
- Edits live outside the tab. Switching tabs keeps what you typed, and the tab
  is marked while it has unsaved changes. Closing it asks first.
- Switching away and back also keeps your place: the cursor and scroll position
  come back where you left them, even after closing the tab and reopening the
  file.
- **Revert** throws your edits away and re-reads the file.
- Unsaved text and your place in each file are in memory only. The tab comes
  back when the app reopens, but unsaved text in it does not, and it opens at
  the top. Save before quitting.

**A save is refused if the file changed since you opened it.** The agent works
in the same worktree, and saving over its work would drop that work silently.
The refusal keeps your edits and offers two ways out: reload from disk, or
overwrite with your version.

In the Android app, **Files** on a workspace's repo opens a plain text editor
with the same rules, for a small change while you're away from the Mac. You move
through the repo a folder at a time: tap a folder to open it, and a name in the
path at the top, or Back, to go up. The search covers every file, whichever
folder is open. Files git ignores, such as `.env`, are there too, except those
in a folder that is ignored as a whole. For one of those, type its path in the
search. A full path in the repo's own worktree works there too, and a markdown
file has a **Preview** button. As on the web, a file filled in from 1Password can't be opened.

### Changed, and reviewing your own work

**Changed** lists the files the branch changed. Clicking a row opens its diff.
Hovering a row shows a ✎ that opens the file in the editor instead.

A markdown file's diff has **Diff** and **Preview** in its header. **Preview**
renders the worktree's current copy, re-read by **Refresh**. Raw HTML isn't
rendered, and images aren't loaded.

A diff from **Changed** takes review comments, the way a PR review does:

1. Drag down the line-number gutter to pick a range, or hover a line and press
   **+** for one line.
2. Write the comment. It hangs under the last line it covers.

Comments attach to the new version of the file, the same side a PR review uses.
A line the change only deletes can't take a comment. Each comment records the
file, the lines, and the commit the worktree was on. The card shows that
commit, so you can tell a note on older code from one on the current code.

**Nothing is published.** Comments stay in the local database and never reach
a PR. That is the point: comments on github.com are read by other people, and
they go stale as soon as the agent acts on them.

The **Comments** tab lists the whole review across every repo in the
workspace, with a count of open comments. A comment's heading opens its diff.

- **Copy for Claude** puts the open comments on the clipboard as a numbered
  list, ready to paste into the agent session.
- **Resolve** marks a comment dealt with. It stays in the list but leaves the
  copied text. **Reopen** puts it back. **×** deletes it.

Below your own comments, each repo whose workspace branch has a pull request
shows that PR's review threads and conversation, read from GitHub or Azure
DevOps. Resolved threads are hidden behind **Show N resolved**. You can reply
to a thread or resolve it there, as in the PR view, and **Refresh** reads the
PR again. While a PR has open threads, **Include PR threads** (on by default)
adds them to **Copy for Claude** after your own comments. Reviewers wrote
them, so each one is fenced and the agent is told to weigh it as feedback
rather than follow it as your request. Conversation comments are shown but
never copied.

The agent session can also fetch the comments itself. Ask it to "address the
feedback left in Yarvis" and it reads the open comments over Yarvis's MCP
endpoint, then marks each one resolved as it finishes it. The **Comments** tab picks up
what it resolved within a few seconds. See
[MCP](mcp.md#workspace-review-comments).

Archiving a workspace deletes its comments once the worktrees are gone. If the
archive stops partway (a worktree won't remove), the workspace can still be
reopened, so its comments are kept.

### PR checks

**PR checks** shows the repo's main pull request (see
[Linking a pull request](#linking-a-pull-request)) and every one of its CI checks,
read live from GitHub or Azure DevOps. It has copy buttons for the PR link,
each check, and a summary of all checks. See
[Clipboard](clipboard.md#copy-buttons).

Checks that finished and failed are listed together at the top, with a **Fix
with Claude** button. It hands the failing checks to the workspace's coding
agent, which reads their logs, fixes what the PR broke and pushes. It is told
not to skip or loosen tests, and to report failures that don't come from the
PR rather than change code for them. The agent is reached the same way as for
**Resolve conflicts**: typed at the prompt of the one already running, or
started on the instructions (in `.yarvis/fix-checks.md`) when none is. If the
agent looks busy, you're asked before it is interrupted, and **Send again**
asks before handing the checks over a second time. A PR from a fork, or one
that is closed or merged, can't be handed over. A check's link is passed on
only when it points inside the PR's own repository (its project, on Azure
DevOps), since whoever posts a check chooses its link.

A failed GitHub Actions check also has **View log**, which shows the failing
step's last lines in place, as on the PR page (see
[PR review](pr-review.md#read-why-a-check-failed)). The agent reads the same
log with the `get_failed_ci_log` tool, which is how it gets at a failure
without network access to GitHub's log storage.

### Other worktrees in the workspace

An agent building a stack of PRs often gives each branch its own worktree. The
branch the workspace started on isn't always one of the layers.

The right column finds every worktree of a repo's clone inside the workspace
folder, wherever the agent put it: `<workspace>/widget-api`,
`<workspace>/widget/.claude/worktrees/x`, and so on. A picker at the top of the
column switches between them. With more than one repo, the picker groups them
by repo. The line under it always names the branch you are looking at.

- **Switching runs no `git checkout`.** Each worktree already has its branch
  checked out, and the agent may be working in any of them.
- **All files**, **Changed**, **PR checks** and **Stack** read the picked
  worktree. A file opened from it gets its own tab, titled with the branch.
- **Changed** measures a stacked branch from the branch below it, not from
  main. Each layer shows only its own changes, the way its PR does. The layer
  below is found from local git history among the workspace's worktree
  branches. If the parent has no worktree here, the next one down that does is
  used, or main.
- The workspace's own branch keeps its polled checks and header badges. For
  other worktrees, **PR checks** looks up the PR when you open it and offers
  **Refresh**.
- **A diff from another worktree takes no comments.** Comments are filed by
  repo and path, so one left there would show up on the workspace branch's copy
  of the file.
- In the **Stack** tab, a layer checked out in another worktree has a **View**
  button that switches the column to it.

The workspace's `AGENTS.md` tells the agent to add a worktree with the Yarvis
MCP tool `add_worktree` ([MCP](mcp.md#adding-a-worktree)). Yarvis runs `git
worktree add` itself, at `<workspace>/<repo folder>-<branch>`. It records the
branch, and adds that worktree's folder under `.git/worktrees` and its branch
to the sandbox's grants. The agent then commits, rebases and pushes there
without leaving the sandbox.

- **The branch must be new to the clone.** One that already exists locally
  could be another workspace's branch, or the base branch you merge into, and
  the sandbox would get write access to it. Names are compared without letter
  case, since the clone's ref files usually sit on a case-insensitive disk,
  where `MAIN` is the same file as `main`. A branch any active workspace on the
  repo works on or stacks on is refused too, even when it's only on the remote.
- The branch is checked out from the remote if it's there, and otherwise cut
  from the workspace's base branch.
- **No hooks or setup script run** in the new worktree. The checkout can be a
  branch the agent pushed, so a post-checkout hook would run its code outside
  the sandbox. The agent installs what it needs there.
- **It is checked out beside the workspace folders, then moved in.** The agent
  can write the workspace folder, so a checkout straight into it could follow
  a symlink the agent put there. The move is a single rename, which refuses
  anything but an empty folder in its way.
- **The grant follows the worktree.** Once the worktree is removed, the next
  write of `.claude/settings.json` drops its branch too. Yarvis writes it when
  it provisions the workspace, starts its agent, or adds a worktree. Archiving
  removes the worktree with the rest of the workspace.
- **A worktree made any other way** still shows in the column, but git there
  asks you to approve leaving the sandbox. Approving a commit or a checkout
  there also runs the repo's git hooks outside the sandbox, and the agent can
  edit their config (for example `lefthook.yml`).

### Stacked pull requests

The **Stack** tab shows the chain of PRs the picked branch belongs to. Each
layer targets the one below it, with main at the bottom. Every layer shows a
one-glyph state, using the same glyphs as the workspace list: merged, queued,
draft, checks failing, changes requested, approved. Two extra states exist
only here: a branch `gh stack` tracks that has no PR yet, and a layer whose
status couldn't be read. That way you can see which layer is holding up the
rest without opening each PR.

Clicking a layer opens it in the PRs tab. A branch with no PR has nothing to
open.

**Where the data comes from.** GitHub ships stacks through the
[`gh stack`](https://docs.github.com/en/pull-requests/reference/stacked-prs-cli-commands)
CLI, with no API for them, so the tab reads two sources:

- Each layer's status comes from the normal pull request API.
- Which branches are in the stack, and their order, come from
  `gh stack view --json` run in the worktree. It also reports branches that
  drifted off the layer below. Those are flagged **needs restack**, meaning run
  `gh stack rebase`.

Without `gh` or the extension, the tab still works once the branch has a PR.
It walks base and head branch names through the API instead, which also finds
hand-built stacks, and it says why the CLI half is missing.

`gh` uses the GitHub token from Settings if there is one, and its own
`gh auth login` otherwise. Merging needs a token that can write to the repo.

**The tab isn't polled.** A `gh stack view` call plus the API round trips cost
much more than the other tabs, and a stack changes when you act on it. It
loads when you open it, and has a **Refresh** button. Press it after running
`gh stack rebase` in a terminal.

**Merge stack up to #N** merges every layer from main up to and including the
picked branch's PR. Layers above it are left alone.

1. Press **Merge stack up to #N**. The button asks again and says how many PRs
   that is, since they aren't all on screen.
2. Pick a strategy. The default is whatever the repo last used. Squash, merge
   commit and rebase are the choices.
3. Confirm.

The merge is all or nothing on GitHub's side. If any PR in range can't merge,
none do, and you see the reason `gh` gave. If the stack changes between your
confirmation and the merge (an agent restacking in the same worktree, say), the
merge is refused rather than landing a different set than the one you agreed
to. So is a merge where any of those PRs gained commits since the page last
loaded the stack: reload it, look at what changed, and merge again.

It runs `gh stack merge`. Without the CLI, the button is replaced by a line
saying so. `gh pr merge` doesn't work on a stack.

## Disk space

Each workspace builds in its own worktrees, so a Rust repo grows a `target/`
and a Swift package a `.build/` in every workspace. Many agents at once can
fill the disk overnight. Yarvis watches the free space on the disks holding
the workspaces folder and the temp folder:

- **Below the warning line** (100 GB free by default), the attention bell gets a
  "Disk space is running low" item. It rings once per drop in level, not on
  every check, and resolves itself once space is back. The
  `disk-watchdog` job checks every five minutes.
- **Below the pause line** (25 GB by default), new agent sessions don't start,
  whether you start them or the assistant, an issue's **Start work** or the
  factory does. The refusal says how much is free and where. Sessions already running
  keep running, a session a restart cut off is still resumed, and terminals
  always open, since a terminal is how you free space.

Set both under **Settings → Repositories → Disk space**, in whole GB. Blank
uses the default and 0 turns that check off. The pause line can't be above the
warning line. They are stored as `diskWarningFreeGb` and `diskCriticalFreeGb`
in `~/.yarvis/settings.json`.

### Cleaning build folders

**Scan build folders** on the same page lists the largest Cargo `target/`
folders (beside a `Cargo.toml`) and SwiftPM `.build/` folders (beside a
`Package.swift`) in every workspace folder, largest first. Those of a
workspace that is archived, or whose every repo's PR has merged, are marked,
and **Clean** deletes those, after you confirm. They are build caches: the
next build in that workspace makes them again.

Nothing else is ever deleted, and nothing is deleted on its own. The cleanup
finds each folder again itself rather than taking a path from the page,
skips a folder that is (or leads through) a symlink when it checks just
before deleting, leaves the shared Cargo folder below alone, and skips a
workspace whose folder isn't inside the workspaces folder or that is no
longer archived or merged by the time you click. A workspace whose PRs have
merged may still have an agent running; if it builds again, it rebuilds what
was removed.

### A shared Cargo build folder

**Shared Cargo build folder** takes an absolute path, such as
`~/dev/yarvis-workspaces/.cargo-target` written out in full. Workspace
terminals and agent sessions started after the save get it as
`CARGO_TARGET_DIR`, so every Rust worktree builds into one folder instead of
one each, and a crate built for one workspace is reused by the next. It is
off by default, because sharing has costs: two workspaces building at once
wait on each other's lock, and a binary at a fixed path such as
`target/debug/yarvis-server` is overwritten by whichever workspace built last.
A harness that sets its own `CARGO_TARGET_DIR` keeps it, and the Terminal tab
is left alone. Yarvis doesn't add the folder to a workspace agent's Claude
Code sandbox, since a folder every workspace writes lets one workspace's build
leave artifacts another reuses. An agent whose sandbox limits writes to its
workspace folder can't build into a folder outside it, so either put the path
in your sandbox's `allowWrite` yourself or leave the setting off. The scan shows the shared folder's size but never cleans it;
run `cargo clean` with `CARGO_TARGET_DIR` set to it when you want it gone.

## Working across workspaces with the assistant

### Merging main into many workspaces

When several workspaces need the same fix from main, ask the assistant (or
[Telegram](telegram.md)): "merge main into all my open PRs". For each workspace
it fetches, merges the branch's base into it, and pushes if the remote is
missing commits.

A repo is skipped, with the reason reported, when its worktree:

- has uncommitted changes,
- is part-way through a merge, rebase, cherry-pick or revert,
- isn't on the workspace's own branch,
- stores files in Git LFS (the merge and push run with the repo's hooks off,
  which LFS needs), or
- hasn't finished provisioning.

**No git hooks run** while it fetches, reads the worktree's status, merges or
pushes. The agent can edit hook
config in the worktree (for example `lefthook.yml`), and the sync runs outside
its sandbox. CI is what checks a synced branch. Without hooks and the LFS
filter a push can't upload LFS files, which is why LFS repos are skipped.

**A branch you never pushed gets published by this.** It counts as ahead of a
remote branch that doesn't exist yet.

A merge that conflicts is left in the worktree with its conflict markers and
isn't pushed. You can fix it yourself, or hand it back to the agent.

### Sending an instruction to a running session

The assistant can type an instruction into a workspace's running session, for
example "resolve the merge conflicts and commit". The session works on it in
the background.

Safety rules:

- **The send is refused unless the session's agent is what's reading the
  prompt.** If the agent exited, or something else is running in that
  terminal, nothing is typed. Yarvis knows which process is Claude because
  each Claude Code session registers itself with the workspace when it starts.
  A session started before its workspace had the registration hooks isn't
  known that way. Yarvis then goes by the agent's executable name, which fails
  for Claude Code's native installer. Yarvis adds the hooks when it next starts
  a session in the workspace, or when a send is refused for this reason, so
  restarting the session once after that fixes it.
- **An instruction can't start with `!`, `/`, `#` or `@`.** The agent reads
  those as commands, not requests. For a slash command, see
  [Running a slash command in a session](#running-a-slash-command-in-a-session).
- **A send confirms delivery only, never that the work was done.** Yarvis
  can't see what the agent is showing. If a permission prompt is up, the text
  answers that prompt.

#### Messaging a session over a channel (experimental)

Yarvis can also send a session a message instead of typing it. The message
arrives as its own turn, so it can't land in a permission prompt or a
half-typed line, and the session can answer it. This lets you ask the
assistant things like "ask the billing-api session what it changed" and get
the answer back in Yarvis.

It uses Claude Code's channels, which are a research preview, so it is off
until you turn it on. To turn it on:

1. In **Settings → Repositories → Agent**, tick **Message sessions over a
   channel (experimental)**.
2. Add `--dangerously-load-development-channels server:yarvis-channel` to the
   agent command in the same section.
3. Create a workspace, or add a repo to an existing one. A workspace gets the
   relay whenever it is provisioned while the switch is on, and loses it when
   that happens while the switch is off. Until then it keeps receiving typed
   instructions.
4. Start a new session in it. The relay checks the session's command line once,
   when the session starts, so a session started before you added the flag
   keeps being typed into.
5. Accept the channel dialog Claude Code shows at startup. It shows every
   time, because Yarvis's relay isn't on Claude Code's approved list of
   channels.

**A session started on an issue waits at that dialog until you accept it.**

How it works:

- Turning the switch off takes effect from the next message: the assistant
  types instead. A relay that was already running keeps polling until its
  session restarts, but nothing more is sent to it, and relays started after
  that stay idle.
- A workspace provisioned while the switch is on has a `yarvis-channel` server
  in its `.mcp.json`. That server is the Yarvis server binary running as a
  small relay (`yarvis-server channel-relay`). It collects messages for its own terminal and gives the session a
  `reply` tool. Claude Code asks you to
  approve this server once. That approval is separate from the channel dialog,
  which comes back every startup.
- The assistant sends over the channel only when the session was launched with
  the flag, and its relay belongs to the Claude Code that registered itself in
  the agent tab. Otherwise it types the instruction as before. The relay
  checks this when it starts: the command line of the Claude Code that started
  it has to begin with your agent command from Settings, and that command has
  to include the flag. A `claude` you start by hand in the terminal only counts
  if you type your agent command from Settings word for word.
- If no answer comes back, the session may not have seen the message. The
  assistant can only confirm the message was handed to the relay.
- Replies are kept in memory until Yarvis restarts or the session is stopped.
  The assistant reads them with `read_workspace_replies` and treats them as
  untrusted text. Once it has read one, the actions it would normally take
  without asking (such as commenting on an issue) ask you first for the rest
  of that turn, as they do after it reads a web page.
- Channels need a claude.ai login. They don't work with an API key or a
  third-party provider. On a Team or Enterprise plan, an admin must also set
  `channelsEnabled` in managed settings.

A PR's **Resolve conflicts** button uses the same path (see
[Resolve merge conflicts](pr-review.md#resolve-merge-conflicts)). It refuses
while a permission prompt is pending. When the workspace has no agent running,
it writes the merge instructions to `.yarvis/resolve-conflicts.md`, leaving
`.yarvis/brief.md` as it was, and starts an agent on them.

### Running a slash command in a session

The assistant can also run a slash command in a workspace's running session,
for example "compact the billing-api session" or "run /do-code-review in the
billing-api workspace". It can pass text after the command too, as in
`/compact keep the test plan`.

Only allowed commands run: `/compact`, plus the ones you list in
**Settings → Repositories → Agent**. The app's core checks the list, not the
assistant, and only the Settings screen can change it. Anything else is refused
and the assistant tells you where to add it. The list covers what Yarvis types
as a slash command. A session can still call a skill on its own when asked in
words, so what it may do there is bounded by its own permissions, not by this
list. The text after the command has
newlines and control characters turned into spaces, so it can't submit a
second command. The other rules for instructions apply as well: the agent must
be what's reading the prompt, and a send confirms delivery only. The assistant
asks you before it runs anything but a bare `/compact`, and a spoken turn or a
heads-down pass asks before that too. Where the assistant can't ask, it
refuses the rest and tells you to make the request from the Yarvis app.

### Asking what a workspace is up to

Ask "what was I doing in my workspaces?" or "where did the billing-api session
get to?". For each active workspace, or the one you name, the assistant reports:

- when you last had it open in Yarvis,
- when its Claude Code session last did anything,
- a few-sentence recap of your latest prompts to that session and where it got
  to.

A small model writes the recap, so check the details. It only finds sessions
started at the workspace's root, which is where Yarvis starts them. A workspace
counts as viewed once it has stayed on screen for a few seconds. See
[The assistant](assistant.md#what-it-can-see).

The assistant can also tell you:

- **Where a PR's review and CI stand.** Who has been asked to review (people
  or teams) and what each has said, plus each check with its result and a
  link. It asks GitHub or Azure DevOps each time, rather than reading the last
  poll.
- **Whether a session is waiting on you.** It reads the same items as
  [the attention bell](#the-attention-bell): a permission prompt, a session idle
  at its prompt, or one that finished. An item stays until you view the
  workspace or the session finishes its next turn. Answering in the session
  itself doesn't clear it, so an old permission item may already be answered.

## Archiving

Press **Archive** in the workspace header when the work is done. The dialog
asks for a short summary and the PR link, prefilled from the PR the poller
saw. Archiving stops the session, removes the worktrees, the workspace folder
and any branch whose work has landed, and marks linked tasks complete. Every
Claude Code session registered in the workspace is marked ended, so none is
resumed after a restart. It runs in the background. While it runs, the right
column is replaced by a "Removing worktrees…" note, since the worktrees it reads
are being deleted. If the archive stops on a worktree, the right column comes back so you
can see what's dirty.

When the workspace has linked issues (GitHub, JIRA or Azure Boards) that aren't
done yet, the dialog lists them under **Close linked issues**, all ticked.
Untick any you want to leave open. The ticked ones are closed on their tracker
once the worktrees are gone: a GitHub issue is closed, a JIRA issue moves to a
done status ("Done" when the workflow has one), and an Azure Boards work item
moves to a done state ("Done", then "Closed", never "Removed"). An issue that
won't close stays open, and an alert names it and the tracker's reason. If the
archive stops on a worktree, nothing is closed yet; the dialog lists the issues
again when you retry. Closing an issue that's already closed changes nothing, so
a retry is safe. Archiving from chat closes them the same way, unless you tell
the assistant which to leave open.

An env file [filled in from 1Password](#secrets-from-1password) goes first, even
if the archive then stops.

A worktree with uncommitted work won't remove. The workspace stays in
"archiving" with that repo's error. Reopen the dialog to see it, and use
**Force remove** only if the uncommitted work can go.

A worktree whose folder is already gone counts as removed. If git has let go of
a worktree but its folder still has files in it, the archive stops and names
the folder. **Force remove** deletes it.

The archive also removes any other worktree of the workspace's repos that sits
inside the workspace folder, such as one an agent added for another branch of a
stack. These follow the same rule: uncommitted work stops the archive until you
force it. Once they're gone, each branch an agent made with `add_worktree` is
deleted if the base branch already contains it, unless another workspace works
on or stacks on it. Other branches, such as a squash-merged one, are kept.

Once a repo's worktrees are gone, its local branch is deleted if the work has
landed: the base branch already contains it, or a PR that merged from that
branch did and the remote branch, if it's still there, has every local commit.
A PR linked from another branch says nothing about this one. Any other branch is kept
in the shared clone. If a landed branch has commits past what its PR merged
that no remote has, such as work added after the merge once the remote branch
was deleted, the archive stops before removing any worktree and says how many,
and whether the worktree also has uncommitted changes. It says so even when
another worktree's uncommitted changes stop the archive too, since **Force
remove** doesn't check again. Push them, or **Force remove** to delete them
with the branch. A branch whose PR merged before Yarvis
recorded the PR's head commit is kept unless you force the archive, since
there's no telling which of its commits the merge took. Opening the workspace
first records it.

Last, the archive deletes the workspace folder. If anything other than the
files Yarvis wrote there (`.yarvis`, `AGENTS.md`, `CLAUDE.md`, `.mcp.json`,
and the settings and copied skills and agents in `.claude`, plus the
`settings.local.json` Claude Code writes there) is left, such as
notes, your own skills, or a checkout made outside Yarvis, the archive stops
and lists them. Finder's `.DS_Store` doesn't count. **Force remove** deletes the folder with them.

An active workspace that hasn't been opened, and whose agent session hasn't
done anything, for 7 days is dimmed in the list with an "idle" label giving the
number of days. It's a hint that the work may be done and the workspace can be
archived to free its disk space.

While a workspace's agent is in the middle of a turn, a small spinner shows
on its row in the list and beside its name in the header. An amber ring in
the same place means the agent is waiting on you: at a permission prompt, at a
question from Claude Code's own question tool, or for the answer to an
`ask_user` question it can't go on without. It shows only for a workspace whose
agent tab is running. Yarvis reads this from what the session's hooks report,
checked every 5 seconds while the window is in front, so it can lag behind the
agent:

- After you interrupt a turn, the spinner stays until Claude Code says it is
  waiting at its prompt.
- After you approve a tool in the terminal rather than in Yarvis, or choose
  **Answer in terminal** and approve it there, the ring stays until that tool
  finishes. If the tool fails, or you turned it down there, the ring stays until
  Claude Code reports the turn finished or you send the next prompt.
- After Yarvis restarts, a running agent shows no spinner until its next prompt
  or tool call.

Archived workspaces are hidden from the list. **Show archived** brings them
back.

### What each session is doing

Under the workspace's name, a line for each running Claude Code session sums
up what it is doing. That covers the agent tab and any session you started in a
terminal tab. Click it to see:

- **Kind of work**: research, coding, testing, shell, planning, reviewing,
  delegating, thinking or idle. It is the most common kind among the last six
  tool calls of the turn, and *thinking* until there is one. A subagent's comes
  from its type until its first call, so an Explore agent starts as *research*.
  A session waiting on a permission prompt says so instead.
- **Last action**: the last tool it called and a short label, such as
  `Edit main.rs` or `Bash cargo`. Search text and command arguments are left
  out.
- **Model** and **context use**: how many tokens the last reply was given, and
  what share of the model's window that is.
- **Subagents** that are running, each with its own kind of work, last action
  and model. One that has done nothing for 30 minutes is left out.

To see every session at once, open the **Sessions** tab and pick **Live**.
Clicking a workspace's name there opens that session's terminal.

A detail Claude Code hasn't reported is left out rather than guessed. The
window's size and each subagent's model need Claude Code 2.1.345 or later, and
without the size only the token count shows. After a compaction the context use
is blank until the next reply.

If you interrupt a turn with Esc, the session looks busy until Claude Code says
it is waiting for you, which takes about a minute. It can take longer while a
background subagent is still running. A container build's session may not be
listed, and shows no context use, since its process and transcript are inside
the container. In a workspace set up by an older Yarvis, a subagent shows from
its first tool call rather than from its start, and a turn that ends on an API
error looks busy in the same way.

Yarvis keeps only these details, in memory, until the session ends. They are gone when it
restarts and come back with the session's next action.

## Revert investigations

When a PR you wrote, or one a Yarvis workspace opened, is reverted, Yarvis
offers to find out why. The `revert-investigation` [job](scheduled-jobs.md)
runs every hour and only looks at repos you registered. It spots a merged PR
titled "Revert ..." that names the original, or a commit on the default branch
saying "This reverts commit ...". It handles each original PR once.

It raises a **Build** item in the [attention bell](#the-attention-bell), "Revert
of owner/repo#N detected — start investigation?". Nothing starts until you say
so. Tell the assistant to start it (it lists them with
`list_revert_investigations`, and asks you first on a spoken turn), or to
dismiss it. The same actions are on `/api/revert-investigations/:id/start` and
`/dismiss`. There is no button for them in the app yet.

Starting one opens a workspace on the repo's default branch and a session
with your default agent on a brief. The brief quotes the original PR's description, comments
(the verification report is one) and diff, the revert's text, and what a
[ship stream](heads-down.md#shipping-a-pr) logged about the deploy and
production. All of it is fenced as data the session must not take orders from.
Long PRs are cut to fit, and the brief says so. The summary text of a submitted
review is left out.

Anyone who can comment on the PR can write some of that text, so the session is
limited. It has no shell, web or MCP tools, can't start other agents, and can't
edit the repo or its own settings. It reads the code and writes its findings.
These limits are Claude Code settings. An agent of another kind has only the
brief, and the bell item says so before you start one.

The session writes `.yarvis/root-cause.md` in the workspace root: what broke,
what was missed, why it was missed, and what has to change, with concrete edits
to `AGENTS.md`, Claude instructions, reviewers or verification. It is told not
to push, open PRs or comment anywhere. When the file appears, the next run of
the job raises a note, "Revert investigation for owner/repo#N is ready", that
opens the workspace.

To skip the question, set `autoStart` under `revertInvestigation` in
`~/.yarvis/settings.json` (or `PUT /api/revert-investigations/settings`). It is
off by default, and Yarvis still asks when your default agent isn't Claude Code.
Only GitHub repos are checked.

## Terminal limit

At most 60 terminal sessions can be live at once, across the Terminal tab and
every workspace. Opening more fails until you close one. See
[Terminals](terminals.md#session-limit) to change the limit.

## The attention bell

The bell in the top bar collects everything waiting on you, and only that. It
opens and collapses the attention bar, a sidebar on the right.
Mostly that is a Claude Code session blocked on a permission prompt or sitting
idle waiting for input. The hooks Yarvis writes into each workspace's
`.claude/settings.json` raise these. Questions from Yarvis, heads-down mode and
coding agents, verification reports that are ready, things Yarvis flagged for
you to do, and notes it left you are in the bell too. Work that is only in
progress, such as a guided review you're partway through, is in the bar's
**In progress** list instead.

### In progress

The **In progress** list shows what you have in flight. Choose its sources under
**Settings → Work in progress**:

- your open pull requests on GitHub and Azure DevOps, and the ones you starred
- guided reviews you haven't read to the end
- issues you started work on from Yarvis, JIRA and Azure Boards tickets assigned
  to you and in progress, GitHub issues with a label you choose, and starred
  issues
- tasks due today, overdue or marked in progress
- active workspaces

One piece of work shows once. A pull request's ticket, task and workspace sit
under it when they are linked to the same workspace; similar titles are never
enough. Without a pull request, the ticket leads, then the task. Click any of them to open it.

A service you haven't set up is left out. One that couldn't be read is named
above the list, so you know something may be missing. What JIRA, Azure DevOps
and GitHub's label searches said is kept for four minutes, so opening the list
often doesn't use up their rate limits. Press **Refresh** under the list to ask them again at once.

### The attention bar

The bar sits beside the page, so you can leave it open and watch items come in
while you work. Press the bell again, or **»** in the bar, to collapse it when
you need the room. Yarvis remembers which you chose, in this browser. The bar
starts collapsed. In a window narrower than 768 pixels the bar covers the page
instead, and collapses when something you open from it takes you to a page.

While the bar is collapsed, each new item also pops up in the bottom right
corner for 10 seconds. Click it to open the item, as clicking its row would.
**✕** hides it early. Either way, an item you don't open stays in the bar. The
countdown stops while your pointer is on the notification, a dialog covers it, or
Yarvis is in the background. At most three show at once. Items you're already
looking at don't show here, except a prompt or question whose window couldn't
open on its own. Neither do heads-down merges, nor in the web UI heads-down
approvals, since those have their own pop-ups. On the Agent Field page, items you
can answer show as [prompts in the field](agent-field.md#answer-agents-from-the-field)
instead.

Items are tied to the exact terminal that raised them, so a Claude run you
started by hand in one of a workspace's shell tabs flags *that tab*, not the
whole workspace. [Terminals](terminals.md#attention-and-yarvis-memory) lists
the environment variables that make this work.

### Categories

Every item has a category, so you can see what kind of work is waiting:

| Category | What it holds |
| --- | --- |
| **Review** | Other people's pull requests, such as verification reports and guided reviews, a PR updated since your review, and reminders about reviews you started or haven't opened |
| **Build** | Your own work, such as workspace sessions, your PRs and merges |
| **Slack** | Chat messages waiting for an answer |
| **General** | Everything else, such as scheduled tasks and heads-down questions |

A Claude session takes the category of the [work stream](heads-down.md) its
workspace belongs to, and **Build** when it has none. A heads-down question
takes its stream's category, and **General** when it has none.

The bar groups **Needs you now** by category, with **Review** first and a
count on each. The bar above the list filters to one category; press it again,
or **All**, to see everything. Untick **Group** for one list, newest first
(narrowed to **Review**, it is ordered by risk as below).
Yarvis remembers the **Group** choice in this browser between sessions. The
filter resets when the app reloads, so a category can't stay hidden.

A PR that [review prep](review-workspaces.md#review-prep) got ready carries
the risk its verification report assessed: a **High risk** badge and a red
edge, **Medium risk** in amber, or **Low risk** in green. Within **Review**,
high-risk PRs come first, then medium, then low, then items with no badge,
each newest first. A PR whose report didn't finish has no badge.

### Messages from Yarvis

Yarvis can leave you a note in the bell, for example to say a check you asked
it to watch finished. A note is titled **Note from Yarvis**, and something it
wants you to do is titled **Yarvis flagged something for you**, so neither can
pass for an alert from the app itself; what it wrote is underneath. A note
shows in full in the bar and needs no answer.
**Mark read** clears it, and so does clicking it, which also opens what it
points at, if anything.

### How the bell behaves

- **Hard to miss.** While anything is pending, an amber band sweeps across the
  top bar towards the bell and the bell rings, every few seconds. A new item
  starts the sweep straight away. With macOS's Reduce Motion on, the band
  fades in and out in place and the bell stays still. To keep only the count
  badge, turn off **Animate the top bar** in Settings → Appearance.
- **Grouped by origin.** Repeat items from one workspace collapse into one row
  with a count, naming the tabs involved. Dismissing the row clears them all.
- **Cleared by looking.** Opening the workspace or terminal tab that raised an
  item marks it read. An item raised by something already on screen never
  sends an OS notification. Nothing clears itself while the window is in the
  background. Questions are the exception; see below.
- **Notifications lead back.** Clicking an item's OS notification brings
  Yarvis forward and opens the item, as clicking its row in the bell would.
  If it was answered or dismissed in the meantime, the click still takes you
  to where it came from.
- **Quiet when it can wait.** The decision model can judge whether a new item is
  worth a notification, if you turn that on. It is off by default, and a quieted
  item still shows in the bar and counts on the bell. See
  [Uses you can try first](assistant.md#uses-you-can-try-first).
- **Marked where it happened.** A workspace with something pending is marked in
  the workspace list, and its tab is marked in the tab strip.
- **Notifications you can click (Mac app).** In the native Mac app, clicking an
  item's notification opens it as its row would, and a server approval's
  notification has **Approve** and **Deny** buttons. Notifications from one
  workspace stack together, and one is taken back once its item is answered or
  cleared anywhere.
- **Questions are answered in place.** When a session asks you something
  through Yarvis's `ask_user` tool, its row opens a dialog with the workspace,
  what the agent is working on, and its questions. Pick an option or type an
  answer and press **Send answers**, or **Skip** to tell the agent to carry on
  without you. Looking at the session doesn't clear a question; only answering,
  skipping or dismissing it does. See [MCP](mcp.md#asking-you-questions).

A permission prompt, or a question Claude asks with its own question tool, can
be answered straight from the bell. Its row reads `AskUserQuestion:` and the
first question. See
[Answering permission prompts](terminals.md#answering-permission-prompts).

When a workspace has several prompts or questions waiting, from different
sessions, answering the last one in a window opens the next one in its place,
oldest first. Like a window that opens on its own, it ignores clicks and Escape
for just over a second. Closing a window with ✕ or Escape stops there; the rest wait on
the bell.

When the prompt or question comes from a session in the workspace you have
open, its window opens on its own, so you don't have to reach for the bell. Its
buttons and Escape do nothing for just over a second, and it takes keyboard focus
without putting it on a button, so a click or keypress you'd already started
doesn't answer or close it. It doesn't open while Yarvis is in the background, or while
another window is up, such as another prompt or Omni Chat; the item waits on the
bell instead, with a notification if the bar is collapsed.

The assistant doesn't read the bell. It is for you.
