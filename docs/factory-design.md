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
- [Shaping](#shaping)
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

- Shape work before anything is built: research a pitch, talk it through with
  you, and write requirements and acceptance criteria. Explore anything your
  tools can reach, not only the repos Yarvis already knows. See
  [Shaping](#shaping).
- From shaping, work with whatever is configured. A missing line, repo or
  playbook is a gap the hand-off fills in with you, not a reason to stop.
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
| **Shaping run** | A pitch or a feature you want to talk through, turned into a requirements doc by research and an interview. It is not a queue item, and needs no line or repo. | `factory_shaping_runs`, scratch workspace |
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
| **Conductor turn** (dropped) | A short LLM turn on the line's orchestrator model, scoped to one run, that makes a judgement call and returns a decision. | Hidden chat, like a heads-down pass |
| **Retro** | A weekly heads-down routine that reads what runs needed correcting on and suggests playbook, line or instruction changes. | A shipped routine |

## Shaping

Shaping turns an idea into requirements you agree with. It comes before the
build pipeline, and it is useful on its own: plenty of shaped work is never
built, or is built by someone else. A shaping run is separate from a build
run. It is not a queue item and belongs to no line.

How much the factory trusts work follows where the work came from:

- **Fed issues**, such as the self-improve line's yarvis issues, are mostly
  automatic. Others can write them, so the controls sit on the source: the
  feeder's trust rules and the `fed_confirm` request (see
  [Feeder trust](#feeder-trust)).
- **Shaped work** comes from a discussion you led, with your direction. Once
  you accept the plan, the build stops only where you asked to check in, and
  otherwise goes on after its automatic checks.

It starts in one of two ways:

- **A pitch.** A few lines on an idea. The session researches first, then
  interviews you with what it found.
- **A feature to talk through.** You already know roughly what you want. The
  session interviews you first, then does discovery to check the plan against
  what exists.

Discovery means finding which repos, services, docs and teams the work
touches. Either way, the session does the same four things, in the order that
fits, and goes back to an earlier one when it learns something that changes
the plan:

```
 Pitch | feature to talk through
        ▼
 Research ...... the problem, prior art, docs, tickets, related systems
 Interview ..... you and the session, as many rounds as it takes
 Requirements .. write and edit requirements and acceptance criteria with you
 Discovery ..... which repos, services and teams the work touches
        ▼
 Requirements doc ─► done, or accept the plan and hand off to a build run
```

### Nothing has to be configured first

A shaping run names no line and no repo. Shaping finds the repos the work
needs, and you approve any that are missing when you accept the plan (see
[Hand-off](#hand-off)).

A build run today must have one `repo_id`, and that repo must be on the
line's `repos` (`factory/queue.rs`). The planning workspace is also built only
from registered repos. Shaping has neither limit.

### The shaping session

Shaping is one Claude Code session in a scratch workspace (a workspace with no
repos, which Yarvis already supports). You talk to it directly, in its
terminal on the run page. The build pipeline's refine step caps how many
rounds of questions it sends you (`maxQuestionRounds`). The interview has no
cap: it is a conversation, and it ends when you accept the plan. The run page
shows the requirements doc as it grows. When you're away, the session's
questions and permission prompts reach the attention bell.

You drive it, so it is trusted like any Claude Code session you start
yourself. It loads your own settings: MCP servers, skills, plugins, permission
mode and allow rules. You approve its tool calls the way you already do. That
is what makes research and discovery work without factory config: the MCP
servers you use every day (docs, tickets, dashboards, Slack, code search) are
there, and no repo's `tooling` playbook has to name them. It is the one
factory session that doesn't start with `--strict-mcp-config` (see
[Credentials and tools per role](#credentials-and-tools-per-role)).

Yarvis adds one thing: a hook on web fetch. A session that has read private
code or MCP results could send them out in a URL, or reach `localhost` and
hosts on a work VPN, since Claude Code's WebFetch has no private-address
guard. The hook:

- lets through a URL you typed in the session (a `UserPromptSubmit` hook
  sends each prompt you type to the server, which keeps its URLs for the run);
- refuses a host that resolves to a private address, always;
- asks you about any other URL, a search result's included, since an
  injected page can steer what gets searched for.

A typed URL matches only exactly, after normalizing, so typing a site's home
page doesn't let through the same site with data in the query. A private
address means loopback, RFC 1918, link-local (cloud metadata at
`169.254.169.254` included), CGNAT `100.64.0.0/10` (Tailscale), IPv6 unique
local and IPv4-mapped forms, and `0.0.0.0`, and the check applies to typed
URLs too. The server keeps only the URLs from each prompt, never the prompt
text.

Claude Code's permission rules match domains, not where a URL came from, so
this needs a `PreToolUse` hook backed by the server's list.

The hook narrows one way out, for a model that isn't working against it. It is
not a sandbox. Bash (`curl`, `gh api`), MCP tools and search queries can carry
data out too, and the session runs as you, so it could change its own settings
or reach the server's list. Those are trusted the way your own sessions are,
through your approvals.

Your own sessions can also act outside the hand-off: write memories, edit your
`~/.claude` skills and settings, push with your login. A shaping session can do
the same, and the factory doesn't stop it, since it is your session. The
hand-off is the one intended way from shaping into unattended work.

### Pulling in repos

Discovery will often find code that matters but has no repo row in Yarvis. The
session clones it into the workspace's `repos/` folder with `git` or `gh`, as
you would, using your login and your approvals. Nothing is registered in
Yarvis yet. The doc's list of repos says which ones it cloned and which are
registered.

Registering happens when you accept the plan. A clone the session made is
only for reading. Registering takes the accepted URL, and is refused if the
folder the clone would go in already exists. The first build clones it, on the
remote's default branch. A build always works in a registered repo's own
workspace.

The session's clones are deleted when its workspace is archived, and neither
they nor the typed URLs go into a config export.

### The requirements doc

The session writes one markdown file in its `docs/` folder, shown on the run
page. You can edit it there, and the session reads your edits on its next
turn. It holds:

- the problem, and who has it;
- requirements;
- acceptance criteria, in the same form refine writes;
- what is out of scope;
- open questions, with who could answer each;
- findings, each with its source (a ticket, a doc, a file in a repo, a URL),
  so you can check it;
- the repos and services the work touches, and which are registered.

You can export it as markdown.

### Hand-off

**Accept the plan** is one review of everything the build will use:

- the requirements doc, shown as raw text with HTML comments, collapsed
  sections, invisible and direction-changing characters, and links whose
  target differs from their text called out, since the rendered page can hide
  those;
- each repo to register, drafted by the session (clone URL with its owner or
  organization shown plainly, and playbook text such
  as `buildAndTest` and `tooling`, shown the same raw way), which you can edit
  or drop;
- the line to build on;
- where the build checks in with you. For run gate B (tickets and checks), run
  gate C (sign-off once everything merges) and merging, you pick **check in**
  (`ask`) or **automatic** (`auto`), starting from the line's settings. An
  automatic gate still goes through its checks: breakdown review, PR review,
  CI and GitHub's branch rules. Protected paths can't be turned off
  here, as a line can't turn them off, and on yarvis merging is always a
  check-in (see [GitHub identity and merging](#github-identity-and-merging)).

Then you choose:

- **Stop here.** The run is done, and the doc stays on the run page.
- **Build it.** A build run starts from what you accepted.

This is the boundary between a session you watch and work that runs
unattended, so a few rules apply to what crosses it:

- **The exact version.** The session keeps running while you review, so the
  page sends back a hash of the doc and the repo drafts it showed, along with
  the repos, criteria and line you settled on. The server refuses the accept if any of it changed since, and
  the build run starts from a copy of that version, as the feeder copies a
  ticket's text. A later edit needs a new accept.
- **The doc stays fenced.** It quotes web pages, other people's tickets and
  code, so the whole doc reaches the build run fenced with a per-request nonce,
  like ticket text. The criteria are fenced too, and the planner is told you
  accepted them.
- **Repo settings are yours once accepted.** Yarvis follows playbook text as
  your own words (see [Per-repo configuration](#per-repo-configuration)), which
  is why it is part of what you review. A setup script isn't part of the plan,
  since it runs unsandboxed in every build workspace: you add it in Settings.
  Once registered, a repo's skills,
  agents and `CLAUDE.md` load in the build sessions that work on it, and the
  review says so.

Accepting the plan is run gate A for the build run, so the build doesn't ask
you about the same criteria twice. A shaped doc is refine's third kind of
source, beside a description and a source ticket (see [Refine](#refine)):
refine asks no more questions and carries the criteria over unchanged. It
still says when the work is too big for one PR, and criteria review still runs
if the line says so. A criteria review that flags something asks you before
the run goes on, since you haven't seen its verdict.

Building needs a line and registered repos, and the hand-off fills in what's
missing instead of failing:

- A repo the doc names that isn't registered is in the plan you accept.
- You pick the line when you accept. The built-in **default** line (see
  [Lines](#lines)) is always there to pick.
- A registered repo with empty playbook keys still builds. The builder gets
  the doc's findings for that repo, fenced, and asks you when it is stuck.

A plan for several repos becomes one build run with a ticket per repo, each
with its share of the criteria. One planner checks them all in one planning
workspace, gate A is passed once, and then each ticket is built, reviewed and
shipped on its own. A plan has one live run at a time.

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
 Run gate C ........................ you, or skipped per line ─► Done
```

Run gates B and C still happen when breakdown is skipped, unless the line sets
them to `auto` or `skip`. As built, a line splits work into tickets when it is
too big for one PR, or always, and a run that isn't split has no gate B.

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

From a shaped requirements doc, it asks no questions and carries the accepted
criteria over unchanged. It still says when the work is too big for one PR.
See [Hand-off](#hand-off).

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

**Conductor turns were dropped.** The engine reminds a session that goes quiet
and then asks you, which has been enough, and a model judging stuck runs is one
more thing that can go wrong. With them go the orchestrator model's turn
limits. The rest of this section, and other mentions of conductor turns, record
the original idea: when the engine hits something code can't decide, it queues
a conductor turn on the line's orchestrator model. Examples:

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

  **Not built.** A second unattended session that needs a browser, a deployed
  copy of the change and test accounts has too many ways to fail that say
  nothing about the change, and each would stop a run. Instead the builder gets
  the **Test environment** playbook, tries the change there, and reports what
  it did and saw for each criterion. Heads-down still runs **Test in staging**
  before a PR merges, on a repo with that playbook. The other mentions of an
  environment checker describe the part that isn't built, and so do those of
  the **check plan**: it was the list this session would have worked through.
  The PR reviewer already goes through the ticket's criteria one by one.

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
  Shaping sessions are the exception: they are yours, and keep your own
  tools, as in [The shaping session](#the-shaping-session).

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

Each key is plain text, up to 4000 characters, as today. `deploy` stays one key:
a repo whose staging and production deploys differ says so in it.

### Repo gates

Dropped. A list of gates per repo would mostly repeat what already holds a PR
back: GitHub's branch rules cover CI and human approval, the factory's own
review covers verification, and protected paths cover changes a person has to
see. A `custom` gate judged by a model would also be the least dependable of
the lot. A line with `merge: auto` merges once the reviewer passed the PR
without needing a person, a check passed, none failed, and GitHub reports
every branch rule met.

### Protected paths

A repo also lists **protected paths**. A PR touching one never merges without
you, whatever the line says. The engine checks the files a PR touches when its
review ends, and a protected one sends the PR to you whatever the verdict. A
path is a file or folder from the repo's root, with no wildcards. See
[Safety](#safety) for the yarvis repo's list.

### Portability

**Export factory config** makes one file with:

- your lines, the in-flight warning and the time limit;
- the playbooks and protected paths of the repos you pick.

Harnesses are referenced by name. Secrets stored in the secret store are left
out. The file is scanned for credentials, and export shows you all of it before
you copy it. Export carries what you wrote into another environment, so moving
a work setup to a personal machine is your call to make.

**Import** writes nothing until you confirm, and it is strict about loosening:

- It shows every new or changed playbook in full, and refuses invisible characters, as routine
  proposals do.
- Each change that lets a line do more needs its own confirmation:
  - a line moving from `merge: ask` to `auto`;
  - a run gate set to `auto`, or left out where that means `auto`;
  - a checker skipped, or fed tickets no longer confirmed;
  - a feeder author added, or a label it needed dropped;
  - another repo, harness or local model URL, or less isolation.

It adds and replaces, and removes nothing, so a protected path can't be lost to
an import. Settings saves it through the calls it already had, so there is no
second way to write lines. Import doesn't mark what came from it: nothing would
read the mark, and the confirmation is where it matters.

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
  merge: ask                 # ask: you approve; auto: merges once its review and CI pass
  maxFixRounds: 2
  inFlight: { limit: 1, mode: hold }   # mode: warn | hold
  feeder:                    # optional; keeps the queue topped up
    kind: github-issues
    repo: bennettaur/yarvis
    authorIds: [2670128]     # numeric GitHub user ids, not logins
    keepQueued: 3
```

Refine always runs. A line can't skip it, because every run needs criteria.

There is also a built-in **default** line, used when a shaped doc is handed
off and you have no line to pick. It takes any registered repo and
`source: any`. Every run gate is `ask`, `merge` is `ask`, and it uses the
default harness and limits. You can't edit it, but you can copy it into a line
of your own.

`auto` run gates still go through their reviews. They just don't wait for you.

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
- It refuses issues that unattended agents, such as the `project-manager`
  specialist, opened or edited through Yarvis's own issue tools. Yarvis records
  where each issue `create_repo_issue` opens came from (`factory_created_issues`,
  with a pending row written before the call) and each edit an unwatched turn
  makes through `update_repo_issue` (`factory_issue_edits`). A chat call counts
  as the user's only when they confirmed it or the turn read nothing untrusted.
  Issues filed through `file_yarvis_issue`, which always asks you, are fine.
- It does not refuse an issue a factory session filed or edited with its own
  `gh`: that runs with the user's login and GitHub records it as theirs. The
  `fed_confirm` request, which shows the copied ticket before anything builds,
  is the control for that, and a line may turn it off only with a label filter.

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
there. As built, a run has one ticket per repo of the plan it came from, or one
for any other source, until breakdown replaces them at run gate B. Each goes through build, PR review and shipping by itself
once the run's planning is done. Whether they also become tracker items depends on the line:

- **From a source ticket:** the run's ticket mirrors it, and the PR links back.
  If refine splits it, the new tickets become children of the source ticket.
- **From a description:** tickets go to the line's `tracker`, or each repo's
  `repos.tracker` when the line doesn't set one. `none` keeps them internal. For
  EcoVadis that is Azure Boards: a parent item for the run, a child per ticket,
  and each PR linked to its ticket.

How PRs link to tickets: on GitHub, PR bodies get `Closes #N`, or
`Part of #N` when the run was split. On JIRA, the key
goes in the branch name and PR title. On Azure Boards, the work item gets an
artifact link to the PR. That needs new client work (see
[What we reuse, change and add](#what-we-reuse-change-and-add)).

As built (`factory/tracker.rs`), a job of its own files the tickets once planning is
done, on a line whose `tracker` is set. A repo's own `repos.tracker` isn't
used. On GitHub each is an issue in its own repo that says "Part of #N", not a
sub-issue. The builder never sees the item: the job comments the PR's link
on a GitHub issue, or adds it to a work item as a hyperlink, and closes the
item itself once the PR merges. That works whether or not the item was filed
before the builder started. Each ticket is filed at most once, since a create
whose reply was lost may have worked.

How tickets get filed is a line setting rather than a playbook, because the
engine does it in code, not an agent. Text conventions such as title format or
area path notes can go in a line's optional `ticketNotes`, which refine and
breakdown read.

## What you see

### The Factory page

- **Queue:** items in admission order, with drag to reorder. Line filters, each
  line's in-flight count against its limit, and the orchestrator turn queue.
- **Board:** one row per run, with stages as columns. Each run's tickets are
  cards under it, at their own stage. As built, a run is one card at the stage
  of its ticket least far along, with its tickets, their stages and their PRs
  listed on it. A card shows what it waits on in one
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
  ranks above a question holding one step. The Factory page uses that order.
  The bell keeps its own, since it mixes factory items with everything else.
- **Walk through everything in one go.** **Work through what's on me** shows the
  top-ranked request by itself on the Factory page. Answering one moves to the
  next, with each gate's summary ready.
- **Chase reviews from playbooks.** The PR tail uses the repo's `pickReviewer`
  playbook, and heads-down's standing guidance where a repo has none. At
  Wealthsimple that could be: "Post the PR in #team-reviews with a one-line
  summary. If nobody picks it up in 4 working hours, DM the repo's CODEOWNERS.
  Follow up once a day." Heads-down already bumps a review request on the next
  working day. A separate factory-wide **Getting reviews** setting was cut: it
  would be a second place for the same instructions, and the two could disagree.
- **Flag stalls.** A run or ticket that has sat in one stage longer than usual
  for that stage gets flagged on the board, with what it waits on. Longer than
  usual means longer than every stay there on that line in the last 30 days.
- **Track time per stage.** Each stage's time is recorded, so the board can show
  where each line's work waits longest. For most lines that will be review,
  which tells you whether to change the review playbook or the line's gates.
- **Learn from corrections.** Gate answers, notes, reported problems and the
  checkers' findings are already stored with their runs. The retro suggests
  playbook, line and instruction changes from them, which you apply, like the
  review-reflection routine does. It runs once a week over every run rather than
  at the end of each: one run's corrections are rarely a pattern, and a model
  run per merged PR would mostly report nothing.
- **Optional daily note.** A shipped routine, off by default, leaves a note in
  the bell: what merged, what ended another way, what's waiting on you and
  what's waiting on others.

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
  [Build order](#build-order)). Your approval is always needed.

### Wealthsimple, work environment

- Orchestrator: a frontier model through your provider config, with more turns
  at once. Builder: Claude Code.
- Runs span several repos, so breakdown matters more. Refine and breakdown get
  the MCP servers named in each repo's `tooling` playbook. That gives discovery
  the docs, tickets and dashboards connected there.
- `inFlight: { limit: N, mode: warn }`, with a factory-wide threshold too.
- Heads-down's standing guidance says how to get reviews, with the Slack MCP
  tools, and each repo's `pickReviewer` adds the channel or team for that repo.
  Posting runs through heads-down, which asks before reaching people unless you
  allowed the tool for heads-down.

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
them, and that approval is always needed. After your
approval and CI, the engine merges through the app. No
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
   nonce, the repo, the PR number, the head SHA, the base branch, the action
   and an expiry about 2 minutes out. It stores the challenge. The base branch
   is signed because an approval of a PR into a feature branch would otherwise
   still count after the PR was pointed at main.
3. **Signing.** The client shows what it is about to sign, and a successful
   biometric or security-key touch unlocks one signature over it.
4. **Checking.** The server checks the signature against the registered key,
   that the nonce is unused and unexpired, and that the PR's head is still the
   signed SHA. It posts the signed approval to the PR and has the bot approve.
5. **CI verifies it too.** A GitHub Action checks the posted signature against
   the public keys committed in the repo, and sets a required status on the
   signed SHA. A PR whose head is any other commit doesn't have it. So a
   compromised yarvis-server, which holds the app's key, still can't produce
   an approval that passes. The status comes from a second GitHub App that can
   do nothing else, whose key only that workflow can read. GitHub Actions' own
   token wouldn't do, since a workflow on any branch could set the same status.
   This holds only while neither the server nor your sessions have a GitHub
   token that can edit the repo's rulesets or environments, which an owner's
   classic `repo` token can.

The server side of steps 2 to 4, the Action and the web UI are built. The Mac
and Android apps can't sign yet, and the status isn't required until the setup in
[development.md](development.md#signed-approvals) is done.

Factory PRs: one needs a signature only on a repo set to require one
(`repos.require_signed_approval`, off by default), and changing that setting
needs a fresh sign-in. The posted comment shows the address of the page you
signed from, since WebAuthn signs it. On a public repo, signing from a tailnet
address makes that hostname public; signing on `localhost` doesn't.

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
  refused. For now the web path means a security key: the server pins the
  YubiKey and Google Titan FIDO attestation CAs and accepts only `packed`
  attestation that chains to one (`security_keys/webauthn.rs`). A key signs
  only from the origin it was registered from (`localhost`, or an HTTPS origin
  in `auth.origins`), so approving from a tailnet name needs a key
  registered there.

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
The server itself only asks for a fresh admin sign-in or TOTP code before it
stores a key, since its table isn't what the Action trusts: the key file on
the base branch is, and adding a public key to the repo is itself a PR that
needs a signed approval.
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
  from you, so an approval GitHub requires has to come from another maintainer.
  `merge: auto` merges with your login, within GitHub's branch rules.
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
  `yarvis-server github-read`, like the channel relay). It never holds a
  token: each call sends its raw arguments, with the terminal's
  `YARVIS_SESSION_TOKEN`, to `/ingest/github-read` on the session listener.
  A locked builder, whose sandbox blocks loopback, reaches that route through
  a Unix socket of its own (see Mode A).
  The server checks them against a read-only allowlist, pins `--repo` to the
  run's repo, and runs `gh` itself with a read-only installation token
  (`contents`, `pull_requests`, `checks`, `statuses` and `actions`, all read).
  This replaced an earlier design that handed the builder an hour-long
  read-only token.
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

### Builder isolation

The app identity protects the merge. It doesn't protect you from the builder.
A builder still runs as your Unix user, and a prompt-injected one can act as
you on GitHub. Inside today's Claude Code sandbox, all of these were tested and
worked:

- `security find-internet-password -s github.com` and `git credential-osxkeychain
  get` read your GitHub login from the login Keychain;
- `gh auth token` prints your `gh` token, which `gh` keeps in the Keychain;
- `git push` signs in through the 1Password SSH agent socket, which your own
  Claude Code settings allow in every sandbox (`allowUnixSockets`).

The plan is to build two isolation modes beside today's, and pick per line by
measuring them:

- **`host`** (the default): today's builder.
- **`locked`**: Claude Code's own sandbox, locked down, with your user settings
  left out.
- **`container`**: the builder runs in a Linux VM through Apple's `container`
  CLI, with no credentials of yours inside it.

Both new modes need the repo set to `githubIdentity: app`. A locked or
container builder has no way to push or open a PR, and on an `app` repo it
doesn't need one: the engine publishes. See
[Decisions](#decisions) for extending them to `user` repos.

#### What both modes share

**`gh` goes through Yarvis.** PR 6's wrapper hands the builder a read-only
installation token and runs the real `gh` with it. That needs GitHub egress
from the sandbox, and the token can be copied out and used for an hour. In
both new modes the wrapper never holds a token:

- The shim parses its arguments against a short allowlist: `pr view`, `pr
  diff`, `pr checks`, `run view` (with `--log` and `--log-failed`), `run list`,
  `issue view`, and `api` with `GET` only.
- It sends a structured request (kind, PR or run number, `api` path) to a new
  session listener route, `/ingest/github-read`, with the terminal's session
  token, as the credential route does today.
- The server makes the call itself with the run's read-only installation
  token and returns the output. An `api` path must start with
  `repos/<owner>/<repo>/` of the run's repo, with no `..` and no query
  qualifiers the reviewer tools would refuse.
- Anything else fails with a message naming the commands that work.

The builder can't `git fetch` from GitHub either. The engine fetches the base
for it (see the per-mode sections).

**The engine scans what it publishes.** A builder that reads a secret it
shouldn't have can still leak it through the one channel that always leaves:
the commit and PR text the engine publishes, on a public repo. Before
`createCommitOnBranch` and before any PR body or review reply, the engine
checks the content for credential shapes (`redact_secrets`'s patterns) and for
exact matches of the secrets it holds itself (your saved GitHub token, the
provider keys in the secret blob). A match escalates to you with the file and
line, and nothing is published. This applies in `host` mode too.

**Every run records its mode**, on the run row from the line snapshot, so the
comparison below can group by it.

#### Mode A: `locked`

The builder still runs on your Mac, in its ticket workspace, as today. What
changes is what its Claude Code loads and what its sandbox lets through.

**Launch.** The core types the agent command's program, minus its flags, under
`exec`, like the review workspace's **Ask Claude** launch:

- `--setting-sources project,local`, so `~/.claude/settings.json` doesn't
  load: its hooks, allow rules, `env`, `enabledPlugins` and sandbox entries
  (the 1Password and Yarvis SSH agent sockets in `allowUnixSockets`) are gone.
  Project here is the workspace root's `.claude/settings.json`, which Yarvis
  writes with its own hooks. The repo's own `.claude/settings.json` sits one
  level down and doesn't load.
- `--settings <file>`, a file Yarvis writes outside anything the sandbox can
  write, like `.ask-claude/`. It holds:
  - `sandbox.enabled: true`, `sandbox.failIfUnavailable: true` and
    `sandbox.allowUnsandboxedCommands: false`, so `dangerouslyDisableSandbox`
    is ignored and no command runs unsandboxed when the sandbox can't start;
  - `sandbox.excludedCommands: []`;
  - `sandbox.network.allowedDomains`: the package registries the repo needs
    (crates.io and `static.crates.io`, `registry.npmjs.org`, PyPI and
    `files.pythonhosted.org`, the Bun and rustup download hosts), and no GitHub
    host;
  - `allowUnixSockets` holding one path: the builder's own `gh` socket. The
    sandbox blocks loopback, so the `gh` wrapper can't reach
    `/ingest/github-read` on the session listener's `127.0.0.1` port. Each
    locked builder session gets a Unix socket of its own instead,
    `~/.yarvis/gh/<random>.sock`, beside `settings.json` (the folder
    `0700`, the socket `0600`), removed when the session's shell exits. It serves only
    `POST /ingest/github-read`, only for that session's key, and passes each
    request to the session listener, where the attention-token, session-token
    and build checks run as for any other caller. Claude Code admits only the
    listed path, so every other socket (the 1Password and Yarvis SSH agents,
    the login session's agent, Docker, a local Postgres) stays blocked; the
    canary checks both. The other options were `allowLocalBinding: true`,
    which opens every loopback port to every command, and an MCP tool in
    place of `gh`, which a builder's scripts and habits don't call;
  - `permissions.deny`: `WebFetch`, `WebSearch`, and `Read(…)` on
    `SECRET_HOME_PATHS`, with the same paths in `sandbox.filesystem.denyRead`
    (as `locked_down_settings` does);
  - `disableAllHooks` is **not** set, since Yarvis's own hooks in the project
    settings report idle, permission and registration.
- `--strict-mcp-config --mcp-config <file>` with the Yarvis endpoint only.
- `--no-chrome`, since Claude in Chrome acts in your signed-in browser outside
  the sandbox.
- `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, since auto memory is read whatever the
  setting sources say.
- `env -u` on `REVIEW_SESSION_UNSET_ENV` (`GH_TOKEN`, the AWS keys and the
  rest) on top of PR 6's launch prefix (no SSH agent, empty `GH_CONFIG_DIR`, no
  credential helper).

**Permission mode.** Today's builders run in `auto`. Without the `user`
source, Claude Code may show the "auto mode accepted" dialog again on every
start, which would block an unattended launch. If that can't be pre-accepted
from `--settings`, the locked builder runs in `acceptEdits` with
`sandbox.autoAllowBashIfSandboxed: true` instead: file edits in the workspace
and sandboxed commands go through without asking, and everything else asks,
which raises a bell item. I haven't tested which of the two works.

**Bringing your skills, agents and plugins back.** Leaving out the `user`
source very likely drops `~/.claude/skills`, `~/.claude/agents`,
`~/.claude/commands` and `~/.claude/CLAUDE.md` too. The docs tie them to that
source for the SDK and don't say for the CLI, so this needs checking with
`/skills` and `/memory` in a locked session. Assuming they drop, the core puts
back what carries no credential and runs no code outside the sandbox:

- **Your own skills, agents and commands** are copied into a fresh per-run
  folder, `<workspacesRoot>/.factory-assets/<runId>/.claude/{skills,agents,commands}`,
  and passed with `--add-dir`. Claude Code loads `.claude/skills`, `agents` and
  `commands` from an added folder when the `project` source is on, under their
  own names. A copy per run means a builder that edits one changes only its
  own run. The folder also gets a sandbox `denyWrite` and `Edit(…)` deny,
  since `--add-dir` makes it a working folder.
- **Plugins** carry hooks, MCP servers, LSP servers and monitors, all of which
  run outside the sandbox as you. The core copies each plugin you have enabled
  into the per-run folder without `hooks/`, `.mcp.json`, LSP or monitor
  entries, and loads it with `--plugin-dir`. Skills keep their plugin
  namespace and `${CLAUDE_PLUGIN_ROOT}` still resolves. A plugin whose skills
  only work through its MCP server stays broken, and that's accepted.
- **Your `CLAUDE.md`** is copied in with its `@` imports resolved (yours
  imports `RTK.md`), and loaded with
  `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1`. It's your own text, so it
  goes in unfenced. Some of it won't apply: yours says to open a draft PR with
  `gh pr create`, and to log work in Notion. The factory brief already says it
  wins over repo instructions, and it says the same about yours. A line can
  turn this off (`userInstructions: omit`).
- The copy follows `claude_assets.rs`' rules: symlinked entries are refused,
  entries must have the expected shape, and names read back are plain entry
  names.

The repos' own skills keep coming in through `claude_assets.rs` as today.

**What it closes.**

- Your SSH agent: no socket reaches it.
- Your `gh` login and git credential files: denied to Read and to Bash, and no
  GitHub host is reachable, so a token found anywhere can't be used from a
  sandboxed command.
- Your MCP servers and hooks: not loaded.
- Unsandboxed commands: refused.
- WebFetch and WebSearch, which run outside the sandbox and could carry a
  secret out in a URL: denied. Deny rules hold in every permission mode,
  `auto` included, so this doesn't depend on the auto-mode classifier.

**What's left.** Locked mode narrows what a builder can do with your
credentials. It doesn't take them away.

- **The Keychain stays readable from Bash.** Claude Code's sandbox allows a
  default set of Mach services, and that set includes what `security` needs:
  that's how the tests above worked. `sandbox.network.allowMachLookup` adds
  services and nothing removes one, and the credentials preset doesn't cover
  the Keychain. So a locked builder can still read your GitHub token. What it
  can't do is use it from the sandbox, since GitHub isn't reachable.
- **Leaks through allowed hosts.** The sandbox proxy checks host names only, so
  domain fronting through a CDN that serves an allowed registry may reach
  another site. I don't know which of the registries' CDNs still allow it.
- **Leaks through what's published.** A secret written into the change or the
  summary leaves with the commit. The publish scan catches known secrets and
  credential shapes, not a token encoded to dodge it.
- **Outside Seatbelt.** Claude Code's own process, Read, Edit and Write, hooks
  and MCP servers run as you without the sandbox. In locked mode the hooks are
  Yarvis's own, the only MCP server is Yarvis's endpoint over HTTP, and Read is
  held back by a deny list. A deny list misses what it doesn't name: anything
  readable in your home folder that isn't on `SECRET_HOME_PATHS` is readable.
- **Settings files.** Claude Code's sandbox refuses writes to `.claude`
  settings, `.mcp.json`, `.git/hooks` and `.git/config` by default, which is
  what keeps a builder from adding a hook that runs unsandboxed next start. As
  today, Yarvis relies on Claude Code for that.
- **Not a boundary by Claude Code's own account.** Its docs say the sandbox
  isn't a security boundary and point to a container or VM for limiting
  Claude Code itself.

A stronger variant would run the builder's whole Claude Code under a
`sandbox-exec` profile of Yarvis's own that denies the Keychain's Mach
services, like `test_sandbox.rs` does for tests. Claude Code would then need
its login through `CLAUDE_CODE_OAUTH_TOKEN`, since its own credential is in
the Keychain. I don't know whether Claude Code's sandbox can start inside
another Seatbelt profile. It's worth a prototype, not a plan.

**What a builder loses compared with `host`.**

- Your hooks (RTK's command rewriting included), your MCP servers, and Claude
  in Chrome.
- Network beyond the registries: no docs lookups, no web pages, no git
  dependencies from GitHub, no `gh` beyond the allowlist.
- Unix sockets: a local Postgres reached by socket, Docker, the 1Password
  agent for signing (not needed; the engine publishes).
- Anything that only works unsandboxed. I haven't checked whether the yarvis
  repo's `cargo test` reaches its Postgres on `localhost` through the sandbox
  without an extra setting.
- Your skills and plugins only as far as the copy above brings them back.

#### Mode B: `container`

The builder runs in a Linux VM. Nothing of yours is inside it: no Keychain, no
home folder, no SSH agent, and no token that works anywhere but through
Yarvis.

**What `container` gives.** From the docs of the open-source `apple/container`
CLI, at 1.7.1 (November 2026). I haven't run any of this.

- Each container is its own lightweight VM on Virtualization.framework, on
  Apple silicon. It's built for macOS 26. macOS 15 runs it, without
  container networks and with fragile default networking.
- Bind mounts are virtiofs, and can be read-only. The docs recommend named
  volumes for I/O. File ownership inside the VM isn't documented.
- `container exec` takes `-i`, `-t`, `-u`, `-w` and `-e`. A bug where
  resizing the terminal failed to send `SIGWINCH` was fixed in October 2026,
  in the `run` path. I don't know whether `exec -t` handles a full-screen TUI
  well.
- Networking is vmnet with an IP per container. There's no built-in host name
  for the Mac. The documented way to reach the host's loopback is `sudo
  container system dns create host.container.internal --localhost <ip>`,
  which needs sudo, turns off iCloud Private Relay and is lost on restart.
  `container network create --internal` makes a host-only network (macOS 26).
  The docs list no egress allowlist. A third-party test says `--network none`
  cuts all networking; the official reference doesn't document it.
- `container build` takes a Dockerfile and runs BuildKit in a builder VM.
  arm64 images run natively and amd64 under Rosetta.
- `--cpus` and `--memory` (defaults 4 CPUs and 1 GB). The VM doesn't give
  freed memory back until it restarts, and freed disk needs `container
  clean`.
- No published startup times.
- Labels (`--label`, `container ls -l key=value`), `--rm`, `stop`, `rm`,
  `copy` in and out of a running container, `--user`. No restart policy, and
  what happens to containers after a reboot isn't documented.
- `--ssh` forwards your real SSH agent into the container. Yarvis never
  passes it.

**The tunnel: how the container reaches Yarvis.** The session listener binds
`127.0.0.1` and refuses any `Host` that isn't loopback (the DNS-rebinding
check). A container can't reach it without sudo and the DNS trick, and the
trick sends a `Host` the listener refuses. So the container gets no route to
the Mac at all. Instead:

- yarvis-server starts `container exec -i <c> /opt/yarvis/bridge` and keeps its
  stdin and stdout as a pipe. The bridge is a small Linux binary (a Linux arm64
  build of `yarvis-server bridge`, built and shipped with the app).
- Inside, the bridge listens on `127.0.0.1:<port>` and forwards each
  connection over the pipe, multiplexed. On the host, yarvis-server sends it
  on to the session listener with a loopback `Host`.
- **Credentials live on the host side of the pipe.** The host side drops any
  `Authorization`, `X-Yarvis-Session-Key` and `X-Yarvis-Session-Token`
  headers the container sent, and adds the right ones for that run's agent
  terminal. So the container holds no `YARVIS_MCP_TOKEN`, no session token
  and no ingest token. Its identity is the pipe it arrived on, which only the
  server can open. The factory's step scoping and `HIDDEN_FROM_FACTORY_STEPS`
  apply as for any build terminal.
- Only the routes a build needs pass: `/mcp`, the hook routes under
  `/ingest/*` and `/ingest/github-read`. The browser routes and the old
  credential route don't.
- The same pipe carries an egress proxy. The container runs with no network
  (`--network none` if it works, otherwise an `--internal` network; see
  below), and `HTTPS_PROXY` points at the bridge. The host side allows
  `CONNECT` to the package registries and the Anthropic API only.

If `--network none` doesn't work, an `--internal` network still reaches the
Mac's vmnet address. Then any host service listening on all interfaces
(Postgres set up that way, yarvis-server's main listener when it's exposed for
the phone) is reachable from the builder. That's a reason to prefer no network
and the pipe over the documented host-access route.

**Claude Code's login.** Claude Code in the container needs a credential. The
options:

- `CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token`: a one-year token on your
  subscription. Its scopes look wider than inference
  (`user:profile user:inference user:sessions:claude_code`), the docs don't
  say how to revoke one, and anyone who copies it can spend your plan's usage.
- An API key from a Console workspace made for the factory, with a spend limit:
  revocable, capped, billed per token rather than from your plan.
- **Either, injected by the host side.** The container gets
  `ANTHROPIC_BASE_URL` pointing at the bridge and a placeholder key. The host
  side swaps in the real credential and forwards to the Anthropic API. The
  container then holds nothing worth stealing. Claude Code supports a base URL
  for LLM gateways with an API key. I don't know whether a subscription OAuth
  token works through a gateway like this, or whether that's allowed.

I'd start with a factory API key, injected. Which credential to use is your
call (see below).

**Git.** The container never sees the shared clone or its object store.

- **In.** At build start the engine makes a git bundle of the base branch from
  its own bare snapshot repo (`factory/snapshots/`, fetched from the remote,
  which no session can write), copies it in with `container copy`, and the
  container clones from it onto the ticket branch.
- **Out.** When the builder reports done, the engine runs `container exec git
  bundle create - <published>..HEAD` and reads the bundle from stdout. It
  fetches that into a per-ticket quarantine bare repo beside the snapshot repo,
  with `transfer.fsckObjects` on and `hardened_git_env`. Fetching a bundle
  re-hashes every object, which closes the shared-object-store gap for these
  builders. PR 6's publish path then reads the change from there with
  `--git-dir`, plumbing only, as it does today.
- **After publishing**, the engine bundles the published commit from the
  snapshot repo, copies it in, and resets the container's branch to it, the
  same reset PR 6 does in the worktree.
- **Fix rounds** start from that reset. Review findings and CI failures reach
  the builder as instructions, as today. When the base moves or the PR
  conflicts, the engine fetches the new base into the snapshot repo and copies
  in a bundle of it, and the builder merges it.

**PTY.** The core spawns the builder's PTY with `container exec -it -u builder
-w /work <c> claude …` as the program, under `exec`, instead of typing into a
login shell on the Mac. That means changes in the core:

- `foreground_is_agent` matches on registered pids, and pids inside the VM
  mean nothing on the Mac. For a container session the agent is the `container
  exec` process the core started, matched by pid and start time, and the
  SessionStart hook's pid isn't used.
- The channel relay checks its parent's command line. It's off for container
  sessions, so every send is typed.
- Hooks run inside the container and reach the session listener through the
  bridge, as above.
- You can still open the workspace's terminal, watch and type.

**What goes into the container.** The image has a `builder` user with a home
folder Yarvis fills at create time:

- `~/.claude/settings.json`: a sanitized merge of yours. Kept: `permissions`
  allow rules, `env` entries that aren't credential-shaped, `model`, output
  style. Dropped: `hooks` (they call host tools), `sandbox`, `apiKeyHelper`,
  `enabledPlugins` for anything not copied. Yarvis's own hooks are added.
- Your skills, agents and commands, as they are.
- Your enabled plugins without `hooks/`, `.mcp.json`, LSP and monitors, as in
  locked mode.
- Your `CLAUDE.md` with imports resolved, unless the line omits it.
- Never: `~/.claude.json` (it holds your MCP servers and account), anything in
  `SECRET_HOME_PATHS`, Claude Code's credentials, your shell rc files.

This is the fidelity the container buys: inside the VM, the `user` source can
stay on, because Yarvis wrote it. Copy, never bind-mount, so the builder can't
write back to your `~/.claude`.

Claude Code's own sandbox is off in the container. The VM is the boundary. The
permission mode stays `auto`, as on the host. `bypassPermissions` would also
be defensible inside a VM with nothing in it, but the doc's rule is that a
factory session never runs in a mode that approves everything, and I've kept
it.

**Builds and tests.** Three options:

- **Inside, with toolchains in the image.** The builder compiles and runs a
  single test as often as it likes, as on the host. Costs image size and a
  cold first build per ticket.
- **Outside, through an MCP tool** (`run_checks`: run the repo's **Build and
  test** command on the commit the engine last published, under
  `test_sandbox.rs`, and return the output). The builder would have to publish
  to test, every run would round-trip, and it can't run one test while
  debugging. It does give macOS-only checks.
- **CI only.** Simplest, slowest loop, and every failed attempt is a published
  commit.

I recommend inside, with CI as the final word as it is today. Builders that
can't run their tests make more fix rounds, and fix rounds are what the
comparison measures. `run_checks` can come later for repos that also need a
macOS check.

**Images.**

- **Base image**, from a Containerfile embedded in the server binary: Debian
  slim on arm64, git, ripgrep, Rust through rustup, Bun, Node, Python with
  `uv`, a Claude Code version pinned to the host's, the bridge, and the `gh`
  shim (no real `gh`). Built locally with `container build` the first time a
  container line runs, and tagged by the Containerfile's hash.
- **Per-repo layer**, from a new playbook key, `containerSetup`: a script you
  write in Settings (toolchain versions, system packages, Postgres for the
  yarvis repo's server tests). It's your text, so it runs as written, in a
  `RUN` step. The layer also fetches dependencies from the lockfiles at the
  base commit (`cargo fetch`, `bun install --frozen-lockfile`). Tagged by the
  hash of the base image, the script and the lockfiles, and rebuilt when any
  changes.
- **No shared writable caches between runs.** A cargo or Bun cache volume
  shared across runs would let one builder plant something the next one
  runs. Dependencies come from the image, and the build output is per ticket.
  The Rust cold build is slow on the yarvis repo. If it hurts, the layer can
  build at the base commit too, so `target/` starts warm.

**Lifecycle.**

Each ticket of a run gets its own container. `<runId>` below is the run's id
for its first ticket, and the ticket's own id for any other.

- **Create** at build start: `container run -d --name yarvis-run-<runId>
  --label yarvis.factory=1 --label yarvis.run=<runId> --label
  yarvis.instance=<instance> --cpus <n> --memory <m> <image> sleep infinity`,
  then copy in the home folder and the bundle, then start the bridge and the
  session.
- **Keep** it across steps and fix rounds. A builder session that dies is
  started again with another `exec` in the same container, through
  `spawn_agent_session` as today.
- **Remove** it when the run ends (merged, failed or cancelled) or its
  workspace is archived, after copying out the Claude Code transcript for the
  run's history and the comparison.
- **Crash recovery.** The startup sweep, behind `instance.rs`, lists
  `container ls -a -l yarvis.factory=1`. It removes containers whose run has
  ended or that belong to no run, and leaves those whose run is in flight.
  "Run" here is the ticket the container was made for.
  For those, the engine restarts the bridge and the session.
- **A container that's gone** (after a reboot, if they don't survive one) is
  recreated from the last published commit. Unpublished work is lost unless
  the engine copied a bundle out at the last step end, which it does anyway
  to publish. A builder mid-step loses that step's work and the step is
  retried.
- `container clean` runs after removals, since freed disk isn't returned
  otherwise.

**Linux only.** Lines whose repos build macOS things stay on `host` or
`locked`: the Tauri app, `apps/macos` and anything Swift. On the yarvis repo,
`server/` and the frontend build on Linux, which is what CI does. But
`test_sandbox.rs`' tests skip off macOS, and a ticket that touches `src-tauri/`
or `apps/macos/` can't be checked in the container. A repo says whether it can
build in a container (`repos.containerBuilds: true`), and the factory refuses
`container` for one that can't.

**What it closes.** Everything in the opening list: the Keychain, the SSH
agent, your `gh` and git logins and your home folder aren't in the VM.
Yarvis's tokens and Claude Code's credential stay on the host side of the
pipe. GitHub isn't reachable, and the gh shim never holds a token.

**What's left.**

- **Leaks through what's published**, as in locked mode, though there's much
  less to leak: the repo's own code and whatever the builder was told.
- **Leaks through the registries**, through domain fronting, if the egress
  proxy only checks host names.
- **The pipe** is new attack surface on the host. The host side has to treat
  every byte as hostile: a route allowlist, size limits, and header rules it
  enforces itself.
- **A VM escape**, through Virtualization.framework or the `container`
  runtime. Unlikely, but `container` is young (1.x, active development).
- **Spend.** A builder can burn its Claude budget. A factory API key with a
  spend limit caps that.
- **Bad code.** A builder can still write something malicious into the PR.
  Review and your approval are the defence, as now.

**What a builder loses compared with `host`.**

- macOS: no Swift, Xcode, Tauri app bundle, Keychain or `sandbox-exec`.
- Host services: Postgres and anything else has to run in the container.
- Your MCP servers. Most need your logins or the Mac. A stdio server with no
  credentials could be added to the image later.
- Network beyond the registries and the Anthropic API.
- Speed, possibly: container start, image builds and a cold Rust build. I
  have no numbers yet.

#### Choosing a mode

A line setting, `builderIsolation: host | locked | container`, default `host`,
saved like the rest of the line (a core-owned setting no tool can write). A
repo can set a floor, `repos.minBuilderIsolation`, so a repo you care about
never builds less isolated than you chose, whichever line it's on. The run
uses the stricter of the two. The engine refuses `container` for a repo
without `containerBuilds`, and both new modes for a repo that isn't
`githubIdentity: app`. The mode is copied into the run's snapshot, like the
harness, so editing the line mid-run doesn't change it.

Both new modes are Claude Code only at first. OpenCode and Pi load config
their own way (see `opencode.rs` and `pi.rs`) and would need their own
versions.

#### Comparing them

What to record per run (most of it already lands in `factory_events` and the
step rows):

- **Outcome**: merged, failed, cancelled, or escalated, and why.
- **Fix rounds**: PR reviewer rounds and CI failure rounds, separately.
- **Time**: build step wall time, time to first commit, time to merge;
  container create and image build time on their own.
- **Cost**: tokens and dollars per run, from the Claude Code transcript (on
  the host from `~/.claude/projects/`, from the container from the copy taken
  at removal).
- **Friction**: sandbox denials and blocked hosts in the transcript, commands
  that failed for lack of a tool, bell items the builder raised, and whether
  you typed into the session.

Two ways to run the comparison:

- **A replay set.** Pick 3 closed issues on the yarvis repo whose fixes
  merged. Queue each on a host, a locked and a container line, from the
  commit before its fix, with publishing turned off (the engine stops after
  the PR reviewer passes). The reviewer's verdict, fix rounds, time and cost
  compare like for like. It costs three builds per issue, so run it once per
  mode change, not continuously.
- **Live alternation.** For real work, a line can alternate modes ticket by
  ticket, so both get similar tickets over time. Noisier, but it's real work.

The Factory page gets a small table: per mode, runs, success rate, median fix
rounds, median build time and median cost.

#### PRs, in order

1. **The setting and the numbers.** `builderIsolation` on lines (only `host`
   accepted yet), the repo floor and `containerBuilds`, the mode on the run
   row, and the per-run metrics above. Host runs start building a baseline.
2. **`gh` through Yarvis, and the publish scan.** `/ingest/github-read`, the
   allowlist shim, and the secret scan before every publish (all modes).
3. **Locked launch.** The settings file, flags, environment and permission
   mode, plus a canary test against the real CLI, like `tests/canary.rs`:
   from a locked session, the 1Password socket, `gh` and `git push` fail,
   WebFetch is refused, and `security` succeeds (so the doc stays honest
   about the Keychain).
4. **Locked assets.** The per-run assets folder, plugin copies without hooks
   or servers, and `CLAUDE.md` with `userInstructions`. Locked mode can be
   compared from here.
5. **Container runtime and images.** Detect `container` and its version,
   check `container system` is running, the embedded base Containerfile,
   `containerSetup` and the cached per-repo layer, and Settings to rebuild.
6. **The bridge.** The Linux bridge build, the pipe, header injection, the
   route allowlist, the egress proxy and the injected Claude credential.
7. **Container builds.** Create, keep and remove; bundles in and out through
   the quarantine repo into PR 6's publish path; the PTY over `container
   exec` and the foreground check; the home folder copy; the startup sweep.
   Container mode can be compared from here.
8. **The comparison.** Publishing off for replay runs, and the table on the
   Factory page.

PRs 3–4 and 5–7 don't depend on each other, so they can be built side by side.

#### What I'm unsure of

- Whether leaving out the `user` source also drops `~/.claude/skills`,
  `agents`, `commands` and `CLAUDE.md` in the CLI. The docs only say so for
  the SDK.
- Whether the auto-mode dialog blocks a locked start, and whether
  `--settings` can pre-accept it.
- Whether Claude Code's sandbox can start inside an outer `sandbox-exec`
  profile, which the Keychain-blocking variant needs.
- Whether `--network none` works in `container` (only a third-party test
  says so), how `exec -t` handles a full-screen TUI, how fast a container
  starts, and whether containers survive a reboot.
- Whether a subscription OAuth token works through an injecting gateway, and
  what a leaked setup-token can do beyond inference.
- Which of the registries' CDNs allow domain fronting.
- Whether the yarvis repo's server tests reach Postgres from a locked
  sandbox without extra settings.
- How many yarvis tickets touch `src-tauri/` or `apps/macos/`, which decides
  how much of the self-improve line a container can take.

#### Decisions

Settled with you on 2026-12-15:

- **Claude credential in the container.** Support all three: an Anthropic
  API key, a subscription OAuth token, and a local provider that speaks the
  Anthropic API (such as a qwen model behind a local server, or Ollama). The
  line picks one. The host side of the bridge adds the credential or points
  `ANTHROPIC_BASE_URL` at the local provider, so the container holds no key.
- **Instructions.** Factory builds get a factory-specific `CLAUDE.md`, edited
  in Settings, instead of your own. Your own is left out.
- **`user` repos.** The engine may push the builder's commits with your login
  from the server on repos where the app can't be installed. The builder
  never holds the login.
- **Build tooling.** Toolchains go in the image, and builders run builds and
  tests inside the container. Swift builds and tests are skipped there, and CI
  gives that feedback.
- **macOS 26** is required for container lines.
- **Comparison.** A replay set of 3 closed issues, built once per mode, as a
  starting check. After that, feedback on live runs.

### Protected paths on the yarvis repo

Every factory PR on the yarvis repo needs your approval, so protected paths
don't block merges there. They raise the PR's risk in your approval request, so
you know to read it closely. The list lives in `repos.protected_paths` like any
repo's, one path per line:

```
server/crates/yarvis-server/src/features/factory
server/crates/yarvis-server/src/features/channel
server/crates/yarvis-server/src/features/heads_down/policy.rs
server/crates/yarvis-server/src/features/heads_down/auto_approve.rs
server/crates/yarvis-server/src/features/workspaces/sandbox_paths.rs
server/crates/yarvis-server/src/features/review_workspaces/verification
server/crates/yarvis-server/src/features/review_workspaces/verification.rs
server/crates/yarvis-server/src/pty
server/crates/yarvis-server/src/secret_store
server/crates/yarvis-server/src/harness.rs
server/crates/yarvis-server/src/agent_policy.rs
server/crates/yarvis-server/src/session_tokens.rs
server/crates/yarvis-server/src/ssh_agent.rs
server/crates/yarvis-agent-cli/src/args.rs
.github/workflows
AGENTS.md
```

### Credentials and tools per role

| Role | MCP servers | Other |
| --- | --- | --- |
| Planner (refine, breakdown, check plan) | the Yarvis endpoint, plus servers named in the repos' `tooling` | read-only intent; no PR creation |
| Builder | the Yarvis endpoint only | on `app` repos, a read-only app token and no push rights (the engine publishes); on `user` repos, your login. No Slack or mail servers |
| Environment checker | the Yarvis endpoint, plus servers named in `testEnvironment` | no push rights to the ticket branch |
| Headless checkers | none | locked-down `start_claude_run` |
| Shaping | your own, from your Claude Code settings | your own settings and approvals, as in a session you start; a hook on web fetch |

Factory sessions start with `--strict-mcp-config`, so only the servers above
load, not everything in your user config. Shaping is the exception: you drive
it, and its research needs your servers. See
[The shaping session](#the-shaping-session). Other factory sessions always
have their permission mode set, and never one that approves everything on its
own. A shaping session uses yours.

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
  created_at, updated_at`. As built, `stage` covers the planning and
  what follows the builds (`refine`, `criteria_review`, `gate_a`, `breakdown`, `breakdown_review`,
  `gate_b`, `integration`, `gate_c`), `breakdown` holds the split last proposed, and `status` is `queued`,
  `building`, `pr_open` or how the run ended. `repo_id` is the repo the source
  ticket lives in, or the plan's first. Everything about one PR, its criteria
  included, is on a ticket. The run's `status` follows its tickets: `building`
  while any is planned, built or reviewed, then `pr_open` while any ships, and
  then the worst way one ended (`failed`, then `closed`, `cancelled`,
  `handed_off`, `merged`).
- `factory_criteria`: `run_id, key, version, text, acceptance_criteria jsonb,
  status (draft, approved, superseded)`.
- `factory_tickets`: `run_id, key, repo_id, title, scope, covers, depends_on,
  expected_paths, complexity, status, tracker_ref jsonb, workspace_id, pr_url,
  ship_stream_id, state jsonb`. As built, each run has one per
  repo, made when the run is queued. Gate B replaces them with the breakdown's,
  which have a `number` and may share a repo. Unique indexes hold at most one
  that counts per repo without a number, and one per number. Breakdown's
  columns are `number, title, scope, depends_on, expected_paths`; what a
  ticket covers is copied into its `criteria`. The others are
  `run_id, position, repo_id, criteria, repo_private, error,
  notes_read_through, replaced_at, status, status_changed_at, workspace_id, github_identity,
  builder_isolation, builder_instance, container_seeded_at,
  container_session_stopped_at, pr_number, pr_url, pr_node_id, pr_branch,
  published_head_sha, shipped_head_sha, shipped_base_ref, pr_checked_at,
  pr_ready_at, approval_review_id, approval_sha, approved_at,
  app_claimed_until, work_stream_id, work_stream_owned, ship_stage,
  ship_stage_changed_at, created_at, updated_at`. `status` is `waiting` until
  the plan is through, then `build_queued`, `build`, `pr_review`, `pr_open`, and last
  `merged`, `closed`, `handed_off`, `failed` or `cancelled`. The run's status
  is written with it in the same transaction. Building a failed or closed
  ticket again adds a row at the next `position` and sets `replaced_at` on the
  old one. The ticket at position 0 names its container, quarantine repo and
  refs by the run's id, and any other by its own. Its tracker item is
  in `tracker_kind`, `tracker_number` and `tracker_url`, and what was done to it
  in `tracker_tried_at`, `tracker_linked_at` and `tracker_closed_at`.
- `factory_checks`: `run_id, ticket_id, key, kind, description, plan`.
- `factory_steps`: `run_id, ticket_id, role, round, harness, workspace_id,
  session_key, agent_run_id, status, outcome, summary, output jsonb,
  started_at, finished_at`. `ticket_id` is null for `refine`,
  `criteria_review`, `breakdown` and `breakdown_review`, which are about the whole run, and set for `build` and
  `pr_review`. One step can be live per ticket, and one for the run itself.
- `factory_requests`: `run_id, type, blocks, title, body, options, answer,
  answered_by, answered_via, status, attention_item_id, step_id, created_at,
  answered_at`. As built it also has a `ticket_id`, null when the request is
  about the whole run. `factory_pr_reviews` has one too, never null.
- `factory_evidence`: `step_id, check_id, result, summary, artifacts jsonb`.
- `factory_shaping_runs`: `id, stream_id, title, pitch, status (active,
  accepted, done, abandoned), workspace_id, doc_versions jsonb (each accepted
  version's text and hash), typed_urls jsonb (for the web fetch hook),
  build_run_ids, created_at, updated_at`.
- `factory_events`: append-only. `run_id, kind, entity, entity_id, before,
  after, at`. As built it also has a `ticket_id`, null when the event is about
  the whole run.

Changes to existing tables:

- `work_streams.kind` gains `factory`.
- `workspaces` needs no column for grouping: the list reads each workspace's run
  from `factory_runs.planning_workspace_id` and `factory_tickets.workspace_id`.
- `repos` gains `gates jsonb`, `protected_paths jsonb` and `github_identity`
  (`user` or `app`, default `user`). The new playbook keys go in the existing
  `playbooks` jsonb.

Settings: `factory.lines`, `factory.orchestratorLimits` (turns per provider)
and the factory-wide warning threshold are core-owned. So is
`factory.githubApp`, the app's client ID. Its private key goes in the secret
store.

The engine is a loop owned by one instance through `instance.rs`, like
heads-down's. It isn't only a scheduled job, because events wake it too:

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
design mocks (its Gate D), deploy hours and automatic monitoring verdicts.
A note to the run stands in for its change requests, and **Report a problem**
for its bug triage.

## What we reuse, change and add

**Reuse as is:**

- workspaces, harnesses, `Core::spawn_agent_session` and `send_instruction`;
- Claude Code hooks for idle, stopped and permission signals;
- `start_claude_run` and the fan-out verification report for headless checkers;
- attention items, the request window and stalled-work reminders;
- custom providers for the orchestrator model;
- heads-down's merge rules and feedback handoff for the PR tail.

**Change:**

- **Ship streams:** let the engine open one (today only you can). Add an Azure DevOps merge check, which is
  GitHub-only today.
- **Work streams:** a `factory` kind whose status only the engine writes.
- **Repo settings:** the new playbook keys and protected paths.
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
   - A missing report escalates to you (conductor turns were dropped).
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
3. **Shaping, descriptions and multi-ticket runs.**
   - Shaping runs in a scratch workspace: the session, the web fetch hook, the
     requirements doc on the run page, and accepting the plan, with repo
     registration and the built-in default line. See [Shaping](#shaping).
   - Build runs that span repos, so a shaped feature can be built as one run
     with a ticket per repo.
   - Refine with questions, criteria review and run gate A.
   - Breakdown and its review, the check plan and run gate B.
   - Parallel tickets with path overlap, the integration check and run gate C.
   - Tracker ticket creation for GitHub and Azure Boards, with ADO relation
     writes.
   - Group workspaces by run.
4. **Environments and reviews.**
   - The new playbook keys and protected paths for other repos.
   - The environment checker, with its own worktree, evidence and captures.
   - ADO support in ship streams.
   - The ranked "on you" list.
5. **Learning and portability.**
   - Bug reports against merged work, each queued as a new run. A change
     request mid-run is a note to the run.
   - Retro and corrections, and stage timing.
   - Export and import, and the daily note.

Export and import could move earlier if you want the Wealthsimple setup soon.

Shaping doesn't depend on phase 2, so it can start before the verify gate is
retired.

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
- **Gaps in the web fetch hook.** The hook checks a host's address before
  WebFetch runs, and WebFetch then resolves the name again, so a host that
  answers differently the second time gets past the private-address check.
  Two things I haven't checked:
  - Whether a hook's "ask" still reaches you under a permission mode that
    approves on its own, or in auto mode. If not, the hook should refuse
    instead of asking in those modes.
  - Whether WebFetch follows a redirect to another host on its own. I believe
    it hands the new URL back to the model, so the next fetch goes through the
    hook, but I haven't confirmed it.
