# Factory

The factory works through a queue of GitHub issues for you. Each one gets a
workspace of its own and an agent session that builds it. When the session has
opened a draft pull request, the factory tells you it is ready for review and
starts the next ticket.

## Lines

Every ticket is queued on a line. A line is a named profile that says:

- which registered repos it builds in;
- which agent harness its builder sessions start with. It has to be the
  built-in agent, your default harness, or one you ticked **The assistant may
  start this harness** for, since nobody watches a build;
- its priority (low, normal, high or urgent), which tickets queued on it get;
- how many of its tickets build at once, and what happens at that limit
  (see [How many at once](#how-many-at-once));
- how its PRs merge. Only **You merge every PR** exists for now.

Add, edit and delete lines under **Settings → Repositories → Factory
lines**, and press **Save lines**. Settings refuses the whole list when a line
is incomplete, names a repo that isn't registered or a harness the assistant
may not start. Only you can change lines: no route or assistant tool writes
them, so neither the assistant nor a build can change what the factory runs.

## Queue a ticket

Open the **Factory** page, pick a line, then one of that line's repos, type
an issue number and press **Queue**. The issue has to be open. Until you have
a line, the page asks you to add one in Settings.

The factory copies the issue's title and body when you queue it, and the line
as it is then. The session
works from that copy, so editing the issue afterwards doesn't change what gets
built. To pick up an edit, cancel the run and queue the issue again. The same
goes for the line: a queued or running ticket keeps the harness and repos its
line had when you queued it. Each row on the Factory page shows the line's
name from then, even after you rename or delete the line.

An issue can only be in the queue once at a time. After its run finishes, fails
or is cancelled, you can queue it again.

Before the first build, trust your workspaces folder in Claude Code once: run
`claude` in it and choose **Yes, I trust this folder**. Every build starts in a
new folder under it, and an untrusted one stops at that question with nobody
there to answer it. The run then fails when its time limit runs out.

## What a build does

When a ticket reaches the front of the queue and there's room, the factory
opens a workspace for it, the same way **Start work** does on an issue. The
ticket's text reaches the session fenced, as the requirements for the change,
so a ticket can't change how the build runs. The repo's **Build and test** and
**Tooling** [playbook](workspaces.md#repo-playbooks) text goes in too, under
headings of its own and unfenced: you wrote it in Settings, so the session
follows it as your own instructions. The session is told to:

1. write acceptance criteria to `.yarvis/criteria.md` before writing code;
2. make the change, with tests;
3. run the repo's checks;
4. commit, push and open a **draft** pull request that closes the ticket;
5. link the PR to the workspace with `link_pull_request`.

The PR stays a draft. The session is told not to mark it ready, run
`/verify-pr` or approve it, even where the repo's own instructions say to carry
a PR further. You review every factory PR yourself.

Anyone who can file an issue on a repo can write a ticket, and the session
runs with your GitHub sign-in, so read an issue before you queue one you
didn't write.

You can watch any build: press **Workspace** on its row to open the workspace
and its terminal.

## Run states

- **Queued**: waiting its turn. Use the arrows to reorder the queue.
- **Building**: a session is working on it in its workspace.
- **PR ready**: the session linked a PR. The attention bell shows
  "Factory PR ready" with a link to the PR.
- **Failed**: the row says why. A build fails when its workspace couldn't be
  created or didn't provision, when the workspace was archived or deleted
  before a PR was linked, or when no PR was linked within the time limit.
  A build that times out has its session stopped.
- **Cancelled**: you cancelled it. Cancelling a build stops its session. The
  workspace stays, so you can look at it or archive it.

The factory checks its builds once a minute, so a run moves to **PR ready**
within about a minute of the PR being linked.

## How many at once

The queue runs highest priority first, then in queue order, across every
line. Each line has its own limit on builds at once (1 to 8) and a mode for
what happens at it:

- **Hold**: a ticket waits while its line already has that many building. A
  ticket on another line can still start.
- **Warn**: the ticket starts anyway. The Factory page shows the line's count
  over its limit in amber. A warn line still never builds more than eight
  tickets at once, since each one is a workspace and an agent session.

Across every line, the factory never builds more than 16 tickets at once, to
protect the machine. A ticket waits for a free slot past that, whatever its
line allows.

Raising a held line's limit lets its waiting tickets start on the next check.
Deleting a line doesn't cancel its queue: its waiting tickets still build,
with the repos, harness and limit the line had when you queued them. Cancel
them on the Factory page if you don't want them. Tickets queued before lines
existed build one at a time.

The Factory page shows how many tickets are building on each line against its
limit, and the total. **Warn past this many building**, in the same Settings
section, sets a threshold across every line: past it, the total shows in
amber. It only warns. It never stops a ticket from starting.

**Time limit** is how long a build may run without linking a PR before it
fails, two hours to start with. It is what frees the slot when a session
stops early or sits waiting at a prompt. **Pause** stops new builds from
starting. Builds already running carry on.

Both are kept in the `factory` section of `settings.json`. The lines and the
warning threshold are `factoryLines` and `factoryInFlightWarning`; see
[Configuration](../configuration.md).

Only the Yarvis instance that runs background workers starts builds. See
`docs/configuration.md` for `YARVIS_BACKGROUND_WORKERS`.

## What it doesn't do yet

The factory is being built in steps; `docs/factory-design.md` has the full
design. Not yet built:

- feeding tickets in automatically, or from a description rather than an issue;
- breaking a ticket into smaller ones, and review steps between them;
- checking the change in a test environment;
- merging, and the line settings that go with it. You review and merge
  factory PRs as you would any other.
