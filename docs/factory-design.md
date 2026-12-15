# The Yarvis factory: design

Status: draft for review. Nothing here is built yet.

The factory turns a description or a tracker ticket into merged code. Agents
turn the work into acceptance criteria, split it into tickets, build each
ticket as a pull request in a workspace you can watch, and check it. Then the
PR moves through CI, review, merge and deploy, under the repo's rules. You
decide at a few gates. You can drive all of it from a chat with the assistant,
and anything blocked on you reaches the attention bell.

Yarvis is single-user, and so is this design: "you" is the one person who owns
the Yarvis install. The example lines (self-improve, EcoVadis, Wealthsimple) are
the owner's own setups, used to test the design.

This doc covers:

- [Goals](#goals)
- [Yarvis pieces this builds on](#yarvis-pieces-this-builds-on)
- [Concepts](#concepts)
- [How a run flows](#how-a-run-flows)
- [Who drives what](#who-drives-what)
- [Sessions and workspaces](#sessions-and-workspaces)
- [Per-repo configuration](#per-repo-configuration)
- [Lines](#lines)
- [The queue and limits](#the-queue-and-limits)
- [Gates and requests](#gates-and-requests)
- [Tickets and trackers](#tickets-and-trackers)
- [What you see](#what-you-see)
- [Pushing work forward](#pushing-work-forward)
- [The three example lines](#the-three-example-lines)
- [Safety](#safety)
- [Data model](#data-model)
- [Compared with the slack-intake factory](#compared-with-the-slack-intake-factory)
- [What we reuse, change and add](#what-we-reuse-change-and-add)
- [Build order](#build-order)
- [Open questions](#open-questions)

## Goals

- Start a run from a description, a tracker ticket (GitHub issue, Azure Boards
  work item, JIRA issue) or existing PRs.
- Run each step with a coding agent picked per line: Claude Code, a Claude Code
  harness pointed at another provider, OpenCode or Pi. Run it in a workspace
  you can open and watch.
- Let any configured provider be the orchestrator model, including a local Qwen
  model. Keep that model off the critical path for routine stage changes.
- Keep a queue of work, with priorities you can reorder, and limits you set.
- Per repo, describe how to test against real environments, which tools exist,
  how to deploy, and which checks must pass before merge.
- Keep pushing work to merged. Answer its questions, chase reviewers and fix
  feedback, and bring you only what needs you.
- Make the config portable: export it from one Yarvis and import it into
  another.

Non-goals for the first version: multiple users, per-PR environments,
cross-repo coordinated deploys, feature-flag control.

## Yarvis pieces this builds on

The rest of the doc uses these existing Yarvis terms:

- **Workspace:** a folder holding a git worktree per repo, with a coding-agent
  session in a terminal tab. Provisioning creates the worktrees, runs setup
  scripts and writes the session's hooks and MCP config.
- **Harness:** a saved way to start a coding agent (Claude Code, OpenCode, Pi or
  a custom command) with its own environment. The core starts only harnesses you
  ticked **The assistant may start this harness** for.
- **Attention bell:** the list of everything waiting on you. Claude Code hooks
  raise items when a session is idle or blocked on a permission prompt. Yarvis
  raises items for questions and alerts.
- **MCP endpoint:** the MCP server Yarvis serves to workspace sessions. Each
  terminal holds a session token that proves which workspace and terminal it
  is. It offers tools like `ask_user` and `link_pull_request`.
- **Work stream:** one thread of work the assistant tracks, with a status, a
  "waiting on" line, links (tickets, workspaces, PRs) and a category.
- **Ship stream:** a work stream that carries one PR through fixed stages:
  CI, reviewer, review feedback, staging test, merge, deploy, monitoring and
  production test.
- **Heads-down mode:** an unattended loop. Each **pass** is a fresh LLM turn
  that reads the open work streams and pushes them forward under approval
  rules. Examples: tell a session to fix CI, ask for a review, merge within
  working hours. **Always-on** keeps it running without a planning chat.
  **Routines** are markdown files it runs on a schedule.
- **Repo playbook:** per-repo prompts, one per shipping step, stored in Yarvis
  Settings. Agents follow them as your own words.
- **Verification report and `/verify-pr`:** two kinds of PR check by headless
  Claude Code runs. On the yarvis repo today, `/verify-pr` posts a signed report
  that the `verify.yml` workflow (the "verify gate") reads to approve and
  auto-merge the PR. The factory retires that workflow; see
  [Retiring the verify gate](#retiring-the-verify-gate).
- **Fencing:** text from outside parties (tickets, PR comments, pages) reaches a
  model wrapped in nonce tags and marked as data, not instructions.

The design borrows its pipeline from the slack-intake factory
(`slack-intake/factory/`). That is a separate Python service built for one team
at EcoVadis. You don't need to know it to read this doc.
[Compared with the slack-intake factory](#compared-with-the-slack-intake-factory)
lists what carries over and what doesn't.

## Concepts

| Concept | What it is | Built on |
| --- | --- | --- |
| **Line** | A named workflow profile: which stages run, which gates need you, the coding harness, the orchestrator model, the tracker, merge policy, priority and limits. | New, core-owned settings |
| **Queue item** | One piece of work waiting to enter a line: a description, a source ticket or PRs. | New table |
| **Run** | One queue item going through the factory. It is also a work stream of kind `factory`. | New table + `work_streams` |
| **Source ticket** | The tracker item a run started from, if any. | `issue_links` |
| **Ticket** | The factory's unit of work: one reviewable PR in one repo, with acceptance criteria, dependencies and expected paths. | New table |
| **Step** | One agent session doing one job: refine, review, build, check. | New table |
| **Planner session** | A session that keeps its context across steps and is resumed with feedback. Slack-intake calls these elephants. | Workspace session |
| **Checker session** | A session that starts fresh and sees only what it checks, so it can't be talked into agreeing with the work. Slack-intake calls these goldfish. | Headless run or fresh workspace session |
| **Request** | Something waiting on a person: a run gate, a question, an escalation. | New table, raised into the bell |
| **Run gate** | A point where a run waits for approval of its plan: A (criteria), B (tickets and checks), C (sign-off after all tickets merge). | Requests |
| **Repo gate** | A rule a PR must meet before merge, such as `ci_green`. | `repos.gates` |
| **Conductor turn** | A short LLM turn on the line's orchestrator model, scoped to one run, that makes a judgement call and returns a decision. | Hidden chat, like a heads-down pass |
| **Retro** | A checker run at the end of a run that reviews what needed correcting and proposes playbook or skill changes. | Headless run |

## How a run flows

```
 Queue item (description | source ticket | PRs)
        │  admitted under the line's limits
        ▼
 Refine ............................ planner session, planning workspace
  │  description: requirements + acceptance criteria, asks questions
  │  source ticket: judge completeness, write acceptance criteria,
  │                 ask only about real gaps
  ▼
 Criteria review ................... checker, headless       (line may skip)
  ▼
 Run gate A ........................ you, or auto per line
  ▼
 Breakdown into tickets ............ planner session           (one-ticket runs skip)
 Breakdown review .................. checker, headless         (one-ticket runs skip)
 Check plan ........................ planner session
  ▼
 Run gate B ........................ you, or auto per line
  ▼
 Per ticket, in parallel where expected paths don't overlap:
 ┌──────────────────────────────────────────────────────────────────────┐
 │ Build ........................ planner session, ticket workspace     │
 │   ─► draft PR                                                        │
 │ PR review .................... checker, headless (verification       │
 │                                report or /verify-pr)                 │
 │ Environment check ............ checker, fresh session, own worktree  │
 │   failures go back to the builder, up to the line's fix rounds       │
 │ PR tail ...................... a ship stream, driven by heads-down   │
 │   CI ─► reviewer ─► feedback ─► staging ─► merge ─► deploy ─►        │
 │   monitoring ─► production test                                      │
 └──────────────────────────────────────────────────────────────────────┘
  ▼
 Integration check ................. checker                   (multi-ticket runs)
 Run gate C ........................ you, or skipped per line
 Retro ─► Done
```

Run gates B and C still happen when breakdown is skipped, unless the line sets
them to `auto` or `skip`.

### Refine

Every run gets acceptance criteria, because they are what the checkers check.

From a description, refine gathers requirements and writes criteria. It asks
questions through requests, up to the line's `maxQuestionRounds` (default 3).

From a source ticket, it first judges how complete the ticket is:

- **Complete enough:** it writes criteria from the ticket and moves on, with no
  questions.
- **Gaps that change what gets built:** it asks about those only, then writes
  the criteria.
- **Too vague to build:** it says why. The line's `onVague` setting decides
  whether the run stops (`stop`) or waits for your answer (`ask`).
- **Too big for one PR:** it says so. The run goes on to breakdown, even on a
  line that normally skips it.

A run that starts from existing PRs writes criteria from the PRs, plans their
checks and goes to the PR tail. That is slack-intake's "ship existing PRs" mode,
and it reuses the ship stream.

## Who drives what

**Code owns the state machine.** A factory engine in the server owns the queue
and admits work. It moves runs and tickets between stages, enforces gates,
counts fix rounds and schedules parallel tickets. Stage changes are rows and
code, not a model's judgement, so a slow model can't stall them and a confused
one can't skip a gate.

**Agents do each step's work.** Each step is a coding-agent session (see
[Sessions and workspaces](#sessions-and-workspaces)). It reports its result
through factory tools on Yarvis's MCP endpoint.

**Conductor turns make judgement calls.** When the engine hits something code
can't decide, it queues a conductor turn on the line's orchestrator model.
Examples:

- A session went idle without reporting.
- A failure needs reading.
- A builder and reviewer still disagree after the round limit.
- A gate needs a summary.

The turn is scoped to one run. It reads the run's state and fenced recaps of
its sessions. It ends by calling `conductor_decide` with one of a fixed set of
decisions:

- `retry_step` (with a templated reason);
- `resume_with_template` (one of a few engine-written messages, such as "you
  haven't reported; call `factory_complete_step`");
- `escalate` (opens a request to you, with the turn's notes in the body);
- `fail_step`;
- `wait` (until a given time).

It has no tool that types free text into a session. Model-written text goes only
into a request body for you to read. This is deliberate. A recap holds ticket
text and PR comments, so text the conductor composes is the easiest way for
injected instructions to reach a builder.

**Heads-down pushes the PR tail and can feed the queue.** Once a ticket's PR
passes the factory's own checks, the engine opens a ship stream for it.
Heads-down then does what it already does for ship streams:

- gets CI green;
- asks for a review where the repo's playbook says;
- hands review feedback to the session;
- merges under its merging rules;
- deploys and watches.

It can also enqueue tracker items onto a line through `factory_enqueue`, within
the rules in [The queue and limits](#the-queue-and-limits). It never steps a
run's stages, and it never answers a run gate or an approval.

Why this split:

- With Qwen, a pass is slow and only a couple run at once. If every stage change
  waited on a pass, the factory would be as slow as the model. Most stage
  changes need no model.
- A pass reads every stream from scratch. A run with six tickets in six stages
  is a lot to re-read every pass, and a model stepping a state machine drifts.
- Ship streams already chase reviewers, hand off feedback and merge under
  working-hours rules. The factory hands that work off instead of rebuilding it.

## Sessions and workspaces

### Planner sessions

- **Planning workspace, one per run.** Refine, breakdown and the check plan run
  in one Claude Code session there. It stays live between steps and gets each
  next step or round as an instruction. The workspace holds checkouts of the
  run's repos, so the planner can read code. It makes no PRs.
- **Ticket workspace, one per ticket.** The builder lives here, on the ticket's
  branch. It gets review comments, CI failures, environment-check failures and
  conflicts as instructions, the way workspaces handle PR work today.

Both are normal workspaces. You can open one, read the transcript, type into it
or take over. The workspace list gets a **Group by factory run** option, and
the run page links to each of its workspaces.

If a planner session has died, the engine starts a new one through
`spawn_agent_session`, with the step's brief and the last step's summary. It
never builds a `ResumeGrant`. Resuming a Claude Code conversation stays with the
startup sweep, as `AGENTS.md` requires.

The builder's harness comes from the line.

### Checker sessions

- **Criteria review and breakdown review:** headless `start_claude_run` runs,
  read-only, with a JSON answer schema.
- **PR review:** the existing verification report, a fan-out of locked-down
  headless runs. On the yarvis repo it runs `/verify-pr`'s analysis, which the
  factory keeps when the verify gate retires.
- **Environment check:** this needs network access, the repo's test environment
  and MCP tools such as Playwright, which locked-down headless runs don't have.
  It runs as a fresh workspace session with these rules:
  - It works in its own worktree, checked out at the PR's head commit. It never
    runs in the builder's worktree, because the builder can change `CLAUDE.md`,
    `.claude/` and test fixtures there.
  - The builder is idle while it runs.
  - It loads your user settings only, not the repo's project settings, as the
    review workspace's **Ask Claude** session does.
  - Its brief holds the ticket's criteria, the check plan and the repo's
    **Test environment** playbook. It never sees the builder's transcript.
  - It may write tests and nothing else. The engine compares the worktree's
    commits and working tree with the PR head and fails the step if anything
    outside the repo's test paths changed. Its worktree has no push rights to
    the ticket branch. Tests it wrote go to the builder as a patch to review.

  Its evidence is the checker's own claim, recorded by code. It is not proof,
  and it's labelled that way where gates use it.

### How a session reports back

Today an instruction to a session is confirmed as delivered, never as done. The
factory needs a structured result, so Yarvis's MCP endpoint gets factory tools.
They are offered only to a session whose session token maps to a live factory
step:

| Tool | Allowed in |
| --- | --- |
| `factory_get_context` | every step: the run, its criteria, its tickets, this step's task |
| `factory_upsert_criteria` | refine |
| `factory_upsert_ticket` | refine, breakdown |
| `factory_upsert_check` | check plan |
| `factory_record_evidence` | environment check |
| `factory_ask_human` | planner steps: files a question as a request and returns at once |
| `factory_complete_step` | every step: outcome (`done`, `waiting_for_human`, `blocked`, `failed`), summary, data |

A session never waits on a person. It calls `factory_ask_human`, then
`factory_complete_step` with `waiting_for_human`, and ends its turn. When you
answer, the engine sends the answer to the session as its next instruction. The
existing `ask_user` tool, which can block for up to a day, isn't offered to
factory sessions.

Rules for these tools:

- The role comes from the step that is live when the tool is called, not from
  when the session started. The planning session moves through refine,
  breakdown and the check plan, and its permissions follow. Completing a step
  ends that step's binding.
- `factory_upsert_ticket` accepts only repos in the run's repo list.
  `depends_on` must name tickets in the same run. `expected_paths` must be
  relative, with no `..`.
- `factory_complete_step` checks `data` against the step's schema.
- Identity comes from the session token, never from arguments.
- Factory sessions get no memory write tools (`remember`, `take_note`,
  `forget`). Heads-down passes don't get them either, for the same reason: a
  fact planted from ticket text would outlive the run. `recall` is off on lines
  whose repos are public, so private memories can't end up in a public PR.

As `AGENTS.md` says, the session token is not a boundary against a process
running as the same user. [Safety](#safety) covers what that means here.

If a session ends its turn (the Stop hook fires) without calling
`factory_complete_step`, the engine sends one templated reminder. If the session
still doesn't report, a conductor turn decides what to do. Before conductor
turns exist (phase 1), the engine opens a request to you instead.

### Skills

The slack-intake skills (`factory-requirements`, `factory-breakdown`,
`factory-build`, `factory-review-pr`, `factory-verify` and the rest) are
rewritten for Yarvis's tools and shipped embedded, like the verification
plugin. Provisioning copies them into the workspace's `.claude` and records them
in `.yarvis-copied.json`, as it does for repo skills. They are never read from a
repo.

## Per-repo configuration

Repo config stays in Yarvis (**Settings → Repositories**), never in the repo.
Someone else can write text in a repo, and agents follow playbooks as your own
words, so playbook text only ever comes from your own Settings. Keeping it in
Yarvis also makes it portable: it moves with an export, not with a branch.

The existing playbook keys stay:

| Key | What it says |
| --- | --- |
| `ci` | How to handle failing or flaky checks. |
| `pickReviewer` | Who should review, and how to ask them. |
| `feedback` | How to handle review comments. |
| `reviewBeforeMerge` | What must be true of the review before merging. |
| `merge` | How to merge (squash, merge queue). |
| `testStaging`, `deploy`, `monitorDeploy`, `monitorProduction`, `testProduction`, `revert` | The post-PR steps. |
| `verify` | What the playbook check in the verification report runs. |

New keys:

| Key | What you write there |
| --- | --- |
| `buildAndTest` | How to build, lint and run tests locally, beyond the setup script. Which commands are slow or flaky. |
| `testEnvironment` | What to test against and how. For example: "Use Playwright against https://staging.example.com. Create a test user with the `test-users` MCP tool. Seed data with `bin/seed`." |
| `tooling` | Tools and what each is for: CLIs, internal dashboards, and MCP servers by name. MCP servers named here are the ones factory sessions may get (see [Credentials and tools per role](#credentials-and-tools-per-role)). |
| `deployStaging`, `deployProduction` | An optional split of `deploy` when the two differ. |

Each key is plain text, up to 4000 characters, as today.

### Repo gates

`reviewBeforeMerge` today is text that a pass judges. The factory needs checks
that code can run, so a repo also gets a list of **repo gates**:

| Gate | Checked by |
| --- | --- |
| `ci_green` | code, from the PR's checks |
| `human_pr_approval` | code: an approval on the head commit from a maintainer who is a person, isn't a bot and isn't the PR's own author identity (bot approvals don't count; on `app` repos, only approvals the engine submitted from your tap count) |
| `verify_verdict` (with the highest verdict allowed, such as `agent`) | code, from the report the engine's own review run stored |
| `env_check_passed` | code records the environment checker's claim; see above |
| `chat_approval` | code, from a request you answered in the app |
| `staging_test_passed` | the ship stream's stage result |
| `custom` (text) | a conductor turn. It can block or escalate, but on a line that merges without you it can't pass a PR on its own. |

A line can add repo gates but never remove one. When a repo has gates, the ship
stream's merge stage checks them instead of only judging `reviewBeforeMerge`.

### Protected paths

A repo also lists **protected paths**. A PR touching one never merges without
you, whatever the line says. The engine enforces this at the ship stream's merge stage. See
[Safety](#safety) for the yarvis repo's list.

### Portability

**Export factory config** writes one file with:

- your lines and factory settings;
- the playbooks, repo gates and protected paths of the repos you pick.

Harnesses and MCP servers are referenced by name. Secrets stored in the secret
store are left out. Playbook text is scanned for anything shaped like a
credential, and export shows you the whole file before writing it. Export
carries what you wrote into another environment, so moving a work setup to a
personal machine is your call to make.

**Import** writes nothing until you confirm, and it is strict about loosening:

- It shows every playbook in full, and refuses invisible characters, as routine
  proposals do.
- Each change that loosens something needs its own confirmation:
  - a line moving from `merge: ask` to `auto`;
  - a run gate or repo gate removed or set to `auto`;
  - a feeder author added;
  - a protected path removed;
  - a new harness named.
- It records on each key that it came from an import.

## Lines

A line is a named profile under `factory.lines`. Lines decide what runs
unattended, so they are a core-owned setting, like `allowedSlashCommands`. You
change them in Settings or by import, and no assistant or factory tool can write
them.

```yaml
- id: self-improve
  name: Yarvis self-improve
  priority: low              # low | normal | high | urgent
  repos: [bennettaur/yarvis]
  source: ticket             # description | ticket | prs | any
  stages:
    criteriaReview: skip     # run | skip
    breakdown: skip          # run | skip (refine can still force it)
    envCheck: run
    integration: skip
    retro: run
  runGates:                  # ask: waits for you; auto: goes on after its
    A: auto                  #   review; skip: not used on this line
    B: auto
    C: skip
  onVague: stop              # stop | ask
  maxQuestionRounds: 3
  harness: claude            # builder harness id
  checkerHarness: claude     # environment check harness id
  orchestrator: { provider: "custom:qwen", model: "<local model id>" }
  tracker: github            # overrides the repo's tracker; none = internal only
  merge: ask                 # ask: you approve; auto: merges once repo gates pass
  maxFixRounds: 2
  inFlight: { limit: 1, mode: hold }   # mode: warn | hold
  feeder:                    # optional; keeps the queue topped up
    kind: github-issues
    repo: bennettaur/yarvis
    authorIds: [2670128]     # numeric GitHub user ids, not logins
    keepQueued: 3
```

Refine always runs. A line can't skip it, because every run needs criteria.

`auto` run gates still go through their reviews. They just don't wait for you.
A line can't turn off a repo gate such as `human_pr_approval`.

The harnesses a line names must be ones you ticked **The assistant may start
this harness** for. The core already refuses others.

You pick a line when work is queued. The assistant picks one from what you say
("queue this for EcoVadis") and asks when it can't tell.

## The queue and limits

### Queue items

Work enters as a queue item with a line, a priority (the line's by default) and
a position. The **Queue** tab lists items in admission order. You can drag to
reorder them, change an item's line or priority, or remove one.

Sources:

- **You, in a chat or Omni Chat** (the quick chat box): "queue: add CSV export to
  the EcoVadis report page". The assistant proposes the item and you confirm.
- **A ticket link or key** you paste.
- **A line's feeder**, which keeps `keepQueued` items waiting from a tracker
  query. Feeders are code, not routines, so they cost no model turns.
- **Heads-down**, through `factory_enqueue`. A pass may only enqueue a tracker
  reference, never description text. The engine re-runs the line's feeder
  filter on it at admission. On a line with `merge: auto`, an item a pass
  enqueued waits for your confirmation.

`factory_enqueue`, `factory_tell_run` and `factory_abandon_run` always ask you
first when the chat assistant calls them.

### Feeder trust

On a line that merges without you, the feeder decides what becomes a builder's
task. So it is strict:

- Authors are matched by numeric user id. A login can be freed and registered
  again.
- The feeder takes a copy of the title and body when it enqueues, and the run
  builds from that copy.
- It refuses an issue whose edit history includes anyone not on the author
  list.
- Comments and linked issues or pages never go into the brief.
- It refuses issues created by factory sessions or by unattended agents, such as
  the `project-manager` specialist. For that, Yarvis starts recording the ids of
  issues its own tools create. Issues filed through `file_yarvis_issue`, which always asks you,
  are fine.

Your account is the author for anything that runs with your GitHub login, so
"authored by you" is a weaker check than it sounds. See
[Open questions](#open-questions).

### Admission

The engine admits items in this order: highest item priority first, then
position. An item is admitted when its line's `inFlight` rule allows it:

- `mode: hold`: it waits while the line already has `limit` runs in flight.
- `mode: warn`: it is admitted anyway. Going past `limit` shows a warning.

Limits are per line. There is also a factory-wide warning threshold across all
lines. Priority only affects admission. It never stops a running run.

Example: the self-improve line holds at 1. When you queue EcoVadis work, that
item has its own line and no hold, so it is admitted right away. Its priority
matters where both lines share something limited. The main one is orchestrator
turns: with 2 Qwen turns at once, EcoVadis's conductor turns go ahead of
self-improve's.

### Limits

| Knob | Kind | Why |
| --- | --- | --- |
| **Orchestrator turns at once**, per provider | hard limit you set (for example 2 for the local Qwen) | A local model can only serve so many turns. Turns queue behind it, highest run priority first. |
| **Runs in flight**, per line, plus a factory-wide threshold | `hold` or `warn`, per line | Shows when you're starting more than you can finish. |
| **Coding sessions** | no limit | Your Claude subscription and machine are the real limits. The run page shows how many are live. |

A run is "in flight" from admission until it is done, including while it waits
on you or on reviewers. When you go past a warning threshold:

- the Queue tab shows the count in amber;
- the assistant mentions it the next time you queue something ("You have 6 in
  flight, 4 waiting on review. Want me to chase those first?").

Inside a run, a ticket starts building when its dependencies are done and its
expected paths don't overlap with a ticket already in flight.

## Gates and requests

A **request** is anything waiting on a person:

- **Type:** `gate`, `question`, `approval` or `escalation`.
- **What it blocks:** the run, a run gate, a ticket or a step.
- **Options:** up to three, one recommended.
- **Answer**, with who answered (`answered_by`: you, heads-down, conductor) and
  through what surface (`answered_via`).

Every request is also an attention item in the **Build** category. Clicking it
opens the window that already answers heads-down questions, which then shows the
next open one. The request title is always written by the app. Model-written
text goes in the body. An unanswered request gets the existing stalled-work
reminder.

Who may answer:

- **Run gates and approvals:** only you, through a UI action in the app. The
  chat assistant can record your answer with `factory_answer`, which always asks
  you to confirm. On a line that merges without you, answers from Telegram
  require its one-time code.
- **Questions:** you. A line can also let heads-down answer `question` requests
  whose answer you've given before (decision memory). It never answers gates or
  approvals.
- **Claude Code permission prompts in factory sessions:** only you, through the
  bell, as today. No conductor turn or pass answers them.

Gate answers work as in slack-intake:

- **Approve:** move on.
- **Approve with a comment:** the authors amend, with no new review round.
- **Reject with a comment:** a new round, with your comment as feedback.
- **Reject without a comment:** it asks what you want instead, and offers to
  abandon the run.

Your answers are kept as corrections against the step that made the work. The
retro reads them.

A gate shows what changed since the last round, the reviewers' findings and how
each was resolved. For run gate B it also shows the tickets and their checks.
For a PR it shows the verification report and the environment check's
screenshots and API captures. Model-written summaries always sit next to the
raw criteria or diff, since the model read text other people wrote.

## Tickets and trackers

A run's tickets live in the factory's table, and the engine schedules from
there. Whether they also become tracker items depends on the line:

- **From a source ticket:** the run's ticket mirrors it, and the PR links back.
  If refine splits it, the new tickets become children of the source ticket.
- **From a description:** tickets go to the line's `tracker`, or each repo's
  `repos.tracker` when the line doesn't set one. `none` keeps them internal. For
  EcoVadis that is Azure Boards: a parent item for the run, a child per ticket,
  and each PR linked to its ticket.

How PRs link to tickets: on GitHub, PR bodies get `Closes #N`. On JIRA, the key
goes in the branch name and PR title. On Azure Boards, the work item gets an
artifact link to the PR. That needs new client work (see
[What we reuse, change and add](#what-we-reuse-change-and-add)).

How tickets get filed is a line setting rather than a playbook, because the
engine does it in code, not an agent. Text conventions such as title format or
area path notes can go in a line's optional `ticketNotes`, which refine and
breakdown read.

## What you see

### The Factory page

- **Queue:** items in admission order, with drag to reorder. Line filters, each
  line's in-flight count against its limit, and the orchestrator turn queue.
- **Board:** one row per run, with stages as columns. Each run's tickets are
  cards under it, at their own stage. A card shows what it waits on in one
  line: "Gate B: you", "PR #41: review from @dana, asked 2h ago", "CI: fixing,
  round 2".
- **Run page:**
  - a timeline from the run's events;
  - the criteria and their versions;
  - the tickets and their dependencies;
  - each step's outcome and summary, with a link to its workspace or headless
    run;
  - the PRs and their ship stream stages;
  - open requests;
  - a **Tell the run something** box.

### Everywhere else

- The **attention bell** gets factory requests, as above.
- **Work streams:** each run is a work stream of kind `factory`. The engine
  writes its status and "waiting on" from the run's state, so the Heads down page
  and the assistant see factory work next to the rest. Only the engine changes a
  factory stream's status.
- **Workspaces:** grouped by run when you choose.
- **Chat:** the assistant gets `factory_*` tools:
  - `factory_enqueue`, `factory_queue`, `factory_reorder`;
  - `factory_run_status`;
  - `factory_answer`, which records your answer and always asks you to confirm;
  - `factory_tell_run`, `factory_pause_run`, `factory_abandon_run`.

  The assistant answers "What's blocked on me?" from open requests and stream
  states.

## Pushing work forward

The factory spends most of its time waiting on people, for reviews, gates and
answers. These features aim at that wait:

- **Rank what's on you by what it unblocks.** A run gate B holding five tickets
  ranks above a question holding one step. The bell and the Factory page use
  that order.
- **Walk through everything in one go.** **Work through what's on me** opens the
  request window on the top-ranked request. Answering one moves to the next,
  with each gate's summary ready.
- **Chase reviews from playbooks.** The PR tail uses the repo's `pickReviewer`
  playbook, plus a factory-wide default under **Factory settings → Getting
  reviews**. At Wealthsimple that could be: "Post the PR in #team-reviews with a
  one-line summary. If nobody picks it up in 4 working hours, DM the repo's
  CODEOWNERS. Follow up once a day." Heads-down already bumps a review request on
  the next working day. The factory adds an escalation to you after two bumps.
- **Flag stalls.** A run or ticket that has sat in one stage longer than usual
  for that stage gets flagged on the board, with what it waits on. A conductor
  turn tries to unstick it before it reaches you.
- **Track time per stage.** Each stage's time is recorded, so the board can show
  where each line's work waits longest. For most lines that will be review,
  which tells you whether to change the review playbook or the line's gates.
- **Learn from corrections.** Gate edits, rejected findings and reviewer comments
  are recorded as corrections. The retro proposes playbook and skill changes
  from them, as suggestions you apply, like the review-reflection routine does
  today.
- **Optional daily note.** A shipped routine, off by default, leaves a note in
  the bell: what merged, what moved, what's waiting on you and what's waiting on
  others.

## The three example lines

### Self-improve, personal environment

- Orchestrator: the local Qwen model, 2 turns at once. Builder: Claude Code on
  your subscription.
- Feeder: open `bennettaur/yarvis` issues authored by you (by numeric id), with 3
  kept queued.
- `source: ticket`. Refine judges completeness and writes criteria. No
  criteria review and no breakdown. Run gates A and B are `auto`, and the line
  holds at 1 run in flight.
- `merge: ask`, the only option on yarvis while sessions can reach your login.
  The yarvis bot opens each PR and you approve it with one tap.
  See [GitHub identity and merging](#github-identity-and-merging).
- Heads-down runs always-on with the same Qwen model, so it drives the ship
  streams.

### EcoVadis, personal environment

These are EcoVadis repos worked on from the personal Yarvis.

- Priority `high`. Its conductor turns go ahead of self-improve's.
- `source: description`, the full flow, run gates A, B and C on `ask`.
- `tracker: azure-boards` with an area path: a parent item per run, a child per
  ticket, each PR linked.
- PR tail: an ADO repo, so ship streams need ADO support (see
  [Build order](#build-order)). `human_pr_approval` is a repo gate.

### Wealthsimple, work environment

- Orchestrator: a frontier model through your provider config, with more turns
  at once. Builder: Claude Code.
- Runs span several repos, so breakdown matters more. Refine and breakdown get
  the MCP servers named in each repo's `tooling` playbook. That gives discovery
  the docs, tickets and dashboards connected there.
- `inFlight: { limit: N, mode: warn }`, with a factory-wide threshold too.
- The factory-wide **Getting reviews** instructions use the Slack MCP tools, and
  each repo's `pickReviewer` adds the channel or team for that repo. Posting runs
  through heads-down, which asks before reaching people unless you allowed the
  tool for heads-down.

## Safety

The factory runs agents unattended, on tasks that come from ticket text, and
some lines merge without you. Fencing doesn't stop an agent from doing its task,
so the protection here comes from:

- trusting where tasks come from (the feeder rules above);
- limiting what sessions can reach;
- making sure the checks that allow a merge can't be produced by the session
  being checked.

### GitHub identity and merging

Builder sessions run as your Unix user. Today their shell has your `gh` login
and may have your SSH agent. That causes two problems on the yarvis repo:

- **`/approve`:** `approveRefusal` in `scripts/verify/gate.ts` accepts a bare
  `/approve` from a trusted account on a PR by a trusted author. A session using
  your login is both, so it can comment `/approve` and auto-merge its own PR.
  This is true of any workspace session on the yarvis repo today.
- **The signed report:** `/verify-pr` signs with your SSH key. If the session's
  agent is 1Password's, a builder can write, sign and post its own report.

The plan fixes both by changing who opens PRs and who merges them, instead of
hardening the verify gate.

**The yarvis bot opens PRs, and you approve them.** On the yarvis repo, the
existing yarvis bot GitHub App becomes the factory's identity. Factory PRs are
authored by the bot. You are a different account, so GitHub lets you approve
them, and that approval is the `human_pr_approval` repo gate. After your
approval, CI and the other repo gates, the engine merges through the app. No
model can produce the thing that allows a merge.

This replaces `verify.yml`'s approve-and-auto-merge flow (see
[Retiring the verify gate](#retiring-the-verify-gate)). It costs the
self-improve line one tap per PR.

To keep that tap quick, **Approve** on the factory's request (in the app, or
from the "on you" list) submits a GitHub approval as you through your saved
token. Only you can answer it, through the UI, under the usual rule for gates.
Agent tools, chat tools and heads-down can't, and Telegram needs its one-time
code.

An approval counts only when all of these hold:

- the engine submitted it from your tap, matched by the GitHub review id it
  recorded;
- the review is still `APPROVED` and wasn't dismissed;
- its `commit_id` is the PR's current head;
- that head is a commit the engine published itself.

A session running with your `gh` login could approve a bot PR as you, and on
GitHub that looks the same as your own click. That's why approvals from
anywhere else don't count. If you approve on GitHub instead, the engine sees
the approval and asks you to confirm it in Yarvis before merging. The merge
call passes the approved SHA, so a push after your approval fails the merge.

#### Your own PRs

Today `verify.yml` is also how your own PRs merge. The bot approves them on a
`/approve`, since GitHub won't let you approve your own PR. Retiring it takes
that path away from PRs that you, or your ordinary workspace sessions, open as
you.

The replacement is an approval signed by a key that only one of your devices
holds, unlocked by your fingerprint, face or security key for each approval.
It works from any client you've registered, so approving doesn't need you at
the machine running yarvis-server.

Each client keeps its key where its platform offers hardware-held keys:

| Client | Where the key lives | What unlocks it |
|---|---|---|
| Android app | Android Keystore (StrongBox, or the TEE), with key attestation | `BiometricPrompt` with a `CryptoObject`, `BIOMETRIC_STRONG`; key invalidated on new enrollment |
| Mac app | Secure Enclave (`kSecAccessControlBiometryCurrentSet`) | Touch ID |
| Web, any browser | A WebAuthn credential | The authenticator's user verification |

The native apps sign the challenge directly. The web UI uses WebAuthn, with
the challenge set to a hash of the approval, so the assertion signs the
approval. Both are P-256 ECDSA, so the server and the GitHub Action verify
either with the same code plus a WebAuthn wrapper.

1. **Registering a client.** The client creates the key and sends its public
   key, with an attestation where the platform gives one. The private key
   never leaves the chip.
2. **Asking.** You tap Approve. The server makes a challenge: a single-use
   nonce, the repo, the PR number, the head SHA, the action (approve or merge)
   and an expiry about 2 minutes out. It stores the challenge.
3. **Signing.** The client shows what it is about to sign, and a successful
   biometric or security-key touch unlocks one signature over it.
4. **Checking.** The server checks the signature against the registered key,
   that the nonce is unused and unexpired, and that the PR's head is still the
   signed SHA. It posts the signed approval to the PR and has the bot approve.
5. **CI verifies it too.** A required GitHub Action checks the posted
   signature against the public keys committed in the repo, and fails unless
   the signed SHA is the PR's head. So a compromised yarvis-server, which
   holds the app's key, still can't produce an approval that passes.

The web is weaker in two ways:

- **What you see.** The native apps render the payload from their own code.
  On the web, the page that shows "approve #123 at abc1234" is served by
  yarvis-server, and the browser's own WebAuthn prompt names only the site.
  A compromised server could show one PR and ask you to sign another. The CI
  check still binds the signature to a real PR and SHA, but not to the one
  you thought you were approving.
- **Which device.** Browsers keep passkeys in a synced password manager
  (Google Password Manager, iCloud Keychain, 1Password), so the key isn't tied
  to one device, and the user check can be a PIN or a password. A hardware
  security key (a YubiKey, say) is device-bound, and its attestation proves
  it. The server asks for attestation at registration and accepts only
  authenticators known to be device-bound, so every client works the same
  way as the phone: one key, held by one device. Synced passkeys are
  refused. I haven't checked whether Chrome can be made to create a
  non-synced platform passkey on a Mac or Windows machine; if it can't, the
  web path means a security key.

Why this shape:

- **It proves the device and the person.** The signature shows the request
  came from a device you registered, that someone passed its biometric just
  now, and which commit they approved. A push after the approval changes the
  head, so the approval no longer matches.
- **Native keys where there's an app.** The apps could use passkeys too, but
  a synced passkey proves the account rather than a device, and its user
  check can be a PIN. A key the app makes in the chip proves both.
- **Not the 1Password CLI.** Its approval lasts for the whole terminal
  session, up to 10 minutes idle, and covers child processes such as a Claude
  Code session in the same tab. It would also hand over the app's long-lived
  key.
- **The CI check, not only the server's.** A check only in the server stops
  agents, a stolen device token and the factory's own sessions, but not a
  compromised server. Verifying against keys in the repo does.

Registering a key is the root of trust, so a new client is approved by one
already registered, or registered in person on the Mac with a TOTP code.
Adding a public key to the repo is itself a PR that needs a signed approval.
Register at least two, such as the phone and the Mac, so losing one doesn't
leave you unable to merge.

I haven't checked how the Android app pairs today, or whether it already keeps
a key in Keystore.

Two options I didn't pick:

- **A button in the Chrome extension.** The browser token sits in a discovery
  file under `~/.yarvis/browser/instances/` that sessions can read, and the
  extension refuses page controls that send or change things.
- **Being a bypass actor on main's ruleset.** Simplest, but then any session
  using your login can merge anything.

#### What each identity offers

`repos.githubIdentity` decides how factory sessions reach GitHub:

- `user` (the default): sessions use your `gh` login, as every workspace
  session does today. This is the only option where the app can't be
  installed, such as the work org. The factory can't be a PR author separate
  from you, so `human_pr_approval` has to come from another maintainer.
  `merge: auto` isn't offered.
- `app`: the engine opens PRs and pushes as the app. In practice this means the
  yarvis repo. Main's ruleset requires a review and the bot can't approve its
  own PR, so `merge: ask` is the only option here too, until credential hiding
  lands.

#### How `app` works

Builders hold no write credential. The engine does all writing.

- **The server holds the key.** The app's client ID goes in settings and its
  private key in the secret store. No session ever sees the key or a write
  token. The engine's own tokens get `contents: write` and
  `pull_requests: write`, and never `workflows`.
- **The builder commits locally.** The engine sets `commit.gpgsign` off in the
  ticket worktree, so your 1Password key never signs a builder's commits. The
  builder doesn't push.
- **The engine publishes signed commits.** The yarvis repo requires signed
  commits, and an app can't register a signing key. GitHub signs commits that
  an app creates through its API. So when the builder finishes a step, the
  engine makes one commit on the PR branch with `createCommitOnBranch`, using
  an installation token. It passes `expectedHeadOid`, the head it last
  published, so anything pushed to the branch in between makes the call fail
  and the step escalate to you. GitHub signs the commit as the bot. The engine
  then resets the worktree's branch to the published commit, so the next step
  starts from what's on GitHub.
- **Reading the change safely.** The session controls its worktree, including
  the `.git` file that says where its git data lives. It can also write parts
  of the shared clone's git folder. So the engine never lets git discover the
  repo from the worktree:
  - It runs git with `--git-dir` pinned to the main clone's common git folder,
    with global and system config off, under `hardened_git_env`.
  - It reads the builder's branch ref from there, not through the worktree.
  - It uses plumbing only: `diff-tree -r -z --raw --no-renames` with
    `--no-ext-diff --no-textconv`, then `cat-file --batch` for the contents.
  - It caps the number of files, each file's size and the total.
  - It refuses the change if the builder's head doesn't descend from the head
    the engine published.
- **What the API can't carry.** `createCommitOnBranch` only adds and deletes
  file contents. The engine refuses these changes and asks you, and you push
  that one by hand:
  - a file mode change (the executable bit);
  - a symlink, or a submodule (gitlink);
  - anything over the size caps;
  - anything under `.github/workflows/`, which the token can't write.
- **One commit per hand-off.** A builder's several local commits become one
  signed commit. Its message is the builder's commit subjects. The engine
  strips trailers such as `Co-authored-by` and `Signed-off-by`, so the bot
  doesn't vouch for names the builder wrote.
- **The engine opens and updates the PR**, as the bot, from the builder's
  summary.
- **Review replies.** The builder answers review comments through a factory
  tool. The engine posts the reply as the bot on the bot's own PR.
- **Reading CI.** Builders still need to read checks and logs. The session gets
  a `gh` wrapper on its `PATH` (the server binary, run as
  `yarvis-server github-credential`, like the channel relay). Each call shows
  the terminal's `YARVIS_SESSION_TOKEN` to the session listener and gets a
  read-only installation token: `contents`, `pull_requests`, `checks`,
  `statuses` and `actions`, all read. These tokens last an hour, so the wrapper
  asks each time rather than holding one.
- **Merging.** The engine squash-merges through the app, passing the approved
  SHA. I believe GitHub signs squash and merge commits made through the API,
  and that rebase-merge isn't allowed when signed commits are required. I
  haven't checked either.
- **Fallback.** If minting fails, the step fails and escalates to you. It never
  quietly falls back to your login.

Since write tokens never leave the server, the app's power to approve or push
to other PRs is limited to what the engine's code does. Main's ruleset should:

- require a review and status checks;
- dismiss stale approvals when new commits are pushed;
- require approval of the most recent push;
- have no bypass actors (unless you choose the bypass option under
  [Your own PRs](#your-own-prs)).

What this doesn't buy: a hostile session still runs as your Unix user. It could
skip the wrapper and use your `gh` login or SSH key to push to a bot PR's
branch as you, or approve the PR as you and merge it directly, without going
through the engine. GitHub can't tell that apart from you doing it. The
engine's head and approval checks catch the first case for merges it does
itself, but not a merge done outside it. Only hiding your credentials from
factory sessions closes this, which Yarvis doesn't do today. Retiring
`verify.yml` removes the easiest route, a bare `/approve`, which is open to
every session on the yarvis repo today.

#### Retiring the verify gate

The factory takes over what `verify.yml` did, so these go:

- `verify.yml` and `scripts/verify/gate.ts`;
- the signing flow: `signing.ts`, `signers.ts`, `shared/sshsig.ts`,
  `VERIFY_ALLOWED_SIGNERS`, and the server's `features/verify/sshsig.rs`;
- the `merge-reviewer` specialist, `post_merge_review` (`features/verify/tools.rs`),
  `features/verify/agent_review.rs`, `agentReview.ts` and `agentKey.ts`;
- the `verify:signers` and `verify:agent-key` scripts in `package.json`;
- `verify-revert.yml` and `revert.ts`. You approve every merge now, so an
  automatic revert matters less. If you want one, it needs a `monitorDeploy`
  playbook step for yarvis, and a revert still waits for you there.

These stay, used by the factory's PR review step:

- `/verify-pr`'s analysis: `collect.ts`, `baseline.ts`, `reach.ts`,
  `diffCoverage.ts`, `mutation.ts`, `exec.ts` and the review agents. The report
  becomes evidence on the run and a comment on the PR, unsigned, since nothing
  merges on it any more.
- `report.ts` and `calibrate.ts`, with their signing code removed.
- `tier.ts`'s risk classification, which marks high-risk PRs in your approval
  request.
- `features/verify/impact.rs`, which `report.ts` and
  `review_workspaces::verification` both use.

`AGENTS.md` changes in two places: the "Finishing a pull request" steps, and the
paragraph in "Commands" saying `verify.yml` holds write access. The `verify-pr`
skill changes too. Agents stop marking PRs ready for the gate, and `/verify-pr`
stops talking about auto-merge. `docs/verification.md`, `docs/development.md`
and `docs/features/pr-review.md` describe the gate and need the same update.

Retiring the gate is its own PR. It goes in after the factory can open, review
and merge PRs on the yarvis repo, and after signed device approvals
work for your own PRs, so there's no gap with neither.

### Protected paths on the yarvis repo

Every factory PR on the yarvis repo needs your approval, so protected paths
don't block merges there. They raise the PR's risk in your approval request, so
you know to read it closely. The list lives in `repos.protected_paths` like any
repo's, and should include:

- the factory engine and its embedded skills (`features/factory/**`, once they
  exist);
- `harness.rs`, `src/pty/guards.rs`, `src/pty/env.rs`, `session_tokens.rs`,
  `ssh_agent.rs`, `secret_store/`;
- `heads_down/policy.rs`, `heads_down/auto_approve.rs`;
- `workspaces/sandbox_paths.rs`, `features/channel/`;
- the agent policy module, `yarvis-agent-cli`'s `args.rs`;
- `review_workspaces/verification/`, `.github/workflows/`, `AGENTS.md`.

### Credentials and tools per role

| Role | MCP servers | Other |
| --- | --- | --- |
| Planner (refine, breakdown, check plan) | the Yarvis endpoint, plus servers named in the repos' `tooling` | read-only intent; no PR creation |
| Builder | the Yarvis endpoint only | on `app` repos, a read-only app token and no push rights (the engine publishes); on `user` repos, your login. No Slack or mail servers |
| Environment checker | the Yarvis endpoint, plus servers named in `testEnvironment` | no push rights to the ticket branch |
| Headless checkers | none | locked-down `start_claude_run` |

Factory sessions start with `--strict-mcp-config`, so only the servers above
load, not everything in your user config. The permission mode is always set,
and never one that approves everything on its own.

`hardened_git_env`, the symlink refusal and the integrity checks protect
Yarvis's own git from a session. They don't limit what a session can do with
credentials it can reach. That's why this table matters.

### Conductor turns

A conductor turn reads text other people wrote, through session recaps. It
returns only a fixed decision (see [Who drives what](#who-drives-what)). It
can't type into sessions, call MCP tools, merge or answer requests. Its free
text goes only into requests you read.

### Other rules

- **PR feedback to builders** reuses heads-down's existing handoff. Only
  threads from the repo's owners, members and collaborators are handed on, and
  outsiders' threads come to you. CI logs and checker failures reach the builder
  fenced.
- **Merging through heads-down** follows its existing rules: working hours,
  risk and open feedback.
- **Event history** holds ticket text, which can include personal data from JIRA
  or ADO. `factory_events` keeps snapshots for 90 days, then keeps only the
  event kinds and ids.

## Data model

New tables in the `public` schema:

- `factory_queue_items`: `id, line_id, source jsonb (description | ticket ref |
  prs), source_snapshot, title, priority, position (float, for reordering),
  status (queued, admitted, cancelled), run_id, created_by (user | feeder |
  heads-down), confirmed_at, created_at`.
- `factory_runs`: `id, line_id, stream_id, title, description, source_kind,
  stage, status (active, done, abandoned, failed), paused_at, config jsonb (the
  line as it was at admission), state jsonb, repo_ids, planning_workspace_id,
  created_at, updated_at`.
- `factory_criteria`: `run_id, key, version, text, acceptance_criteria jsonb,
  status (draft, approved, superseded)`.
- `factory_tickets`: `run_id, key, repo_id, title, scope, covers, depends_on,
  expected_paths, complexity, status, tracker_ref jsonb, workspace_id, pr_url,
  ship_stream_id, state jsonb`.
- `factory_checks`: `run_id, ticket_id, key, kind, description, plan`.
- `factory_steps`: `run_id, ticket_id, role, round, harness, workspace_id,
  session_key, agent_run_id, status, outcome, summary, output jsonb,
  started_at, finished_at`.
- `factory_requests`: `run_id, type, blocks, title, body, options, answer,
  answered_by, answered_via, status, attention_item_id, step_id, created_at,
  answered_at`.
- `factory_evidence`: `step_id, check_id, result, summary, artifacts jsonb`.
- `factory_events`: append-only. `run_id, kind, entity, entity_id, before,
  after, at`.

Changes to existing tables:

- `work_streams.kind` gains `factory`.
- `workspaces` gains `factory_run_id` (nullable), for grouping.
- `repos` gains `gates jsonb`, `protected_paths jsonb` and `github_identity`
  (`user` or `app`, default `user`). The new playbook keys go in the existing
  `playbooks` jsonb.

Settings: `factory.lines`, `factory.orchestratorLimits` (turns per provider)
and the factory-wide warning threshold are core-owned. So is
`factory.githubApp`, the app's client ID. Its private key goes in the secret
store. `factory.reviews` (the factory-wide review instructions) is a normal
setting.

The engine is a loop owned by one instance through `instance.rs`, like
heads-down's. It isn't a scheduled job, because the job scheduler runs jobs one
after another. It wakes on:

- factory MCP calls;
- Stop hooks from factory sessions;
- answered requests;
- the workspace poller seeing a PR change;
- a 60-second tick.

Each change is one transaction that writes the new state and an event, so after
a crash it resumes from the last written stage.

## Compared with the slack-intake factory

The slack-intake factory (`slack-intake/factory/`, called "Lucia Caminos" there)
is a Python service with a worker, podman sandboxes, its own agent API and an
Azure DevOps PAT held only by the orchestrator.

What carries over:

- The pipeline: requirements, reviews, run gates, breakdown, a check plan,
  per-ticket build, review, CI, environment check, merge, deploy, integration
  check and retro.
- Planner sessions that are resumed and checker sessions that start fresh.
- Agents report through tools, and never wait on a person.
- Tickets with `depends_on` and `expected_paths`, built in parallel where paths
  don't overlap.
- Run gates with rounds, amend-on-approve, and corrections recorded for the
  retro.

What's different:

| | slack-intake | Yarvis factory |
| --- | --- | --- |
| Runtime | Python worker, podman containers, its own agent API | Yarvis server, workspaces, harnesses, the MCP endpoint |
| Isolation | A container per session with no credentials; the orchestrator pushes git bundles | Claude Code's sandbox on your machine. Sessions run as your Unix user. On repos set to `app` they act on GitHub as a GitHub App. |
| Providers | ADO only | GitHub and ADO for PRs; GitHub, Azure Boards and JIRA for tickets |
| Tickets | Internal only (ADO board sync was deferred) | Internal, or mirrored to the tracker per line |
| Queue | None: the job table is FIFO by due time, no priority, no cross-run limit | Lines, priority, reordering, per-line limits |
| Deploys | ADO classic releases, App Insights probes, flag service | Repo playbook text, followed through the ship stream |
| Human inbox | Per run; a cross-run inbox was deferred | The attention bell, across everything |
| Repo config | `.evfactory.yaml` in the repo | Yarvis Settings only |
| Model choice | Claude only, per role, auto-sized by ticket | Any harness for coding, any provider for orchestration |

What slack-intake has that this design leaves for later: feature-flag rollouts,
design mocks (its Gate D), deploy hours, automatic monitoring verdicts, change
requests mid-run and bug triage. The last two are in phase 4.

## What we reuse, change and add

**Reuse as is:**

- workspaces, harnesses, `Core::spawn_agent_session` and `send_instruction`;
- Claude Code hooks for idle, stopped and permission signals;
- `start_claude_run` and the fan-out verification report for headless checkers;
- attention items, the request window and stalled-work reminders;
- custom providers for the orchestrator model;
- heads-down's merge rules and feedback handoff for the PR tail.

**Change:**

- **Ship streams:** let the engine open one (today only you can). Check repo
  gates and protected paths at merge. Add an Azure DevOps merge check, which is
  GitHub-only today.
- **Work streams:** a `factory` kind whose status only the engine writes.
- **Repo settings:** the new playbook keys, repo gates and protected paths.
- **Workspace list:** group by run.
- **Azure Boards client:** write parent/child relations and PR artifact links.
  It writes fields and comments only today.
- **Yarvis MCP endpoint:** factory tools, scoped by step role through the
  session token. No memory write tools for factory sessions.
- **Verify gate:** retired once the factory can merge on the yarvis repo. See
  [Retiring the verify gate](#retiring-the-verify-gate).

**Add:**

- the factory engine;
- the queue, lines and feeders;
- conductor turns;
- the factory tables;
- the Factory page;
- the factory skills;
- the assistant's `factory_*` tools;
- export and import.

**Consolidate:**

- Review prep, which keeps a few PRs ready for you to review and backlogs the
  rest, has the same shape as the factory queue: a backlog, slots and a limit.
  Build admission as a small shared queue module, and move review prep onto it
  later.
- `claude_tasks`, the assistant's headless task in an empty folder, overlaps a
  one-ticket run on a scratch workspace. Keep it for quick jobs with no repo.
- The ROADMAP's "Claude Code delegation" item is mostly covered by workspaces
  today and fully by this. Update the roadmap when phase 1 lands.

## Build order

Each phase is usable on its own.

1. **Source ticket to PR, one line.**
   - Lines (configured in Settings), the queue and admission with `hold`, the
     self-improve feeder with its trust rules.
   - Runs as work streams.
   - Refine for source tickets, in a planning workspace.
   - The builder in a ticket workspace.
   - The factory MCP tools, with role scoping and no memory writes.
   - The verification report as PR review, then hand-off to a ship stream.
   - A missing report escalates to you (conductor turns come in phase 3).
   - A basic Factory page with the queue and board, and assistant tools to
     enqueue, reorder and read status.

   On the yarvis repo this phase includes the app identity, since the yarvis
   repo requires signed commits:
   - `repos.githubIdentity`, publishing signed commits with
     `createCommitOnBranch`, opening PRs as the bot, and the read-only `gh`
     wrapper.
   - **Approve** in Yarvis, submitting your GitHub approval, and merging
     through the app.
2. **Retire the verify gate.**
   - Signed device approvals for your own PRs (device registration, the
     challenge and signature, and the GitHub Action that verifies it), before anything is
     removed.
   - Main's ruleset: dismiss stale approvals, require approval of the most
     recent push, no bypass actors.
   - Remove `verify.yml`, `verify-revert.yml`, the signing flow and the
     `merge-reviewer` specialist, as listed in
     [Retiring the verify gate](#retiring-the-verify-gate).
   - Update `AGENTS.md`, the `verify-pr` skill and the docs that describe the
     gate.
3. **Descriptions and multi-ticket runs.**
   - Refine with questions, criteria review and run gate A.
   - Breakdown and its review, the check plan and run gate B.
   - Parallel tickets with path overlap, the integration check and run gate C.
   - Tracker ticket creation for GitHub and Azure Boards, with ADO relation
     writes.
   - Group workspaces by run.
4. **Environments and reviews.**
   - The new playbook keys, repo gates and protected paths for other repos.
   - The environment checker, with its own worktree, evidence and captures.
   - ADO support in ship streams, and factory-wide review instructions.
   - Conductor turns and orchestrator turn limits.
   - The ranked "on you" list.
5. **Learning and portability.**
   - Change requests mid-run and bug reports against a run.
   - Retro and corrections, and stage timing.
   - Export and import, and the daily note.

Export and import could move earlier if you want the Wealthsimple setup soon.

## Open questions

- **How much to trust "authored by you".** Anything running with your GitHub
  login creates issues as you. The feeder rules above narrow it. A stricter
  option is to need one tap in Yarvis before a fed item starts. With every
  yarvis PR already needing your approval, this matters less: a bad ticket
  costs a build, not a merge.
- **Credential hiding.** With the bot opening PRs, a session using your `gh`
  login could approve and merge its own PR as you. Hiding your `gh` login and
  SSH agent from factory sessions closes that. It's bigger work, and it's what
  would let a line merge without you on the yarvis repo later.
- **Signed-commit limits.** `createCommitOnBranch` can't carry executable bits,
  symlinks or large binaries. Those changes need you to push by hand. I expect
  them to be rare on yarvis, but I haven't measured it.
- **Qwen's tool calling.** Conductor turns and heads-down passes need reliable
  tool calls. I haven't tested the local Qwen model on Yarvis's tool sets. If it
  struggles, conductor turns can fall back to escalating, since code owns the
  stages.
- **Line-level orchestrator vs heads-down's model.** Heads-down uses one model
  per machine. If two lines on the same machine want different orchestrators,
  their conductor turns follow the line, but their PR tails follow heads-down's
  model.
- **Non-Claude builders.** Hooks and the attention bell only work for Claude
  Code harnesses today. A line with an OpenCode or Pi builder can only notice a
  finished step through the reminder-then-escalate path, which is slower and less
  exact.
- **Wealthsimple multi-repo runs.** Cross-repo deploy ordering (deploy the API
  before the client) needs coordinated deploys, which slack-intake hasn't built
  either. Phase 3 handles dependencies between tickets, not deploy ordering.
- **Scripted deploys.** The factory follows the repo's deploy playbook through
  the ship stream, as heads-down does today. Scripted deploys (an Azure release,
  a GitHub Actions dispatch) would be a new playbook kind.
