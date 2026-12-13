# The Yarvis factory: design

Status: draft for review. Nothing here is built yet.

The factory turns a description or a ticket into merged code. Agents refine the
work into acceptance criteria, split it into tickets, build each ticket as a
pull request in a workspace you can watch, and check it. Then they push it
through CI, review, merge and deploy. You decide at a few gates. You can drive
all of it from a chat with the assistant, and anything blocked on you reaches
the attention bell.

This doc covers:

- [Goals](#goals)
- [Where it comes from](#where-it-comes-from)
- [Concepts](#concepts)
- [How a run flows](#how-a-run-flows)
- [Who drives what](#who-drives-what)
- [Sessions and workspaces](#sessions-and-workspaces)
- [Per-repo configuration](#per-repo-configuration)
- [Lines](#lines)
- [The queue and concurrency](#the-queue-and-concurrency)
- [Gates and requests](#gates-and-requests)
- [Tickets and trackers](#tickets-and-trackers)
- [What you see](#what-you-see)
- [Pushing work forward](#pushing-work-forward)
- [The three example lines](#the-three-example-lines)
- [Safety](#safety)
- [Data model](#data-model)
- [What we reuse, change and add](#what-we-reuse-change-and-add)
- [Build order](#build-order)
- [Open questions](#open-questions)

## Goals

- Start a run from a description, a tracker ticket (GitHub issue, Azure Boards
  work item, JIRA issue) or existing PRs.
- Run each step with a coding agent you choose per line (Claude Code, a Claude
  Code harness pointed at another provider, OpenCode, Pi), in workspaces you can
  open and watch.
- Let the orchestrating model be any configured provider, including a local
  Qwen model, without that model being on the critical path for every step.
- Keep a queue of work with priorities you can reorder, and admit work into the
  factory according to configurable limits.
- Per repo: describe how to test against real environments, which tools exist,
  how to deploy, and which gates must pass.
- Keep pushing work to merged: answer its questions, chase reviewers, fix
  feedback, and bring you only what needs you.
- Make it portable: everything the factory needs is Yarvis config you can export
  from one environment and import into another.

Non-goals for the first version: per-PR environments, cross-repo coordinated
deploys, feature-flag control, multi-user approval roles.

## Where it comes from

The design ports the slack-intake factory (`slack-intake/factory/`, "Lucia
Caminos") onto Yarvis. What carries over is the shape of the pipeline:

- Stages: requirements → review → gate → breakdown → review → verification plan
  → gate → build per ticket → review → CI → verify → approve → merge → deploy →
  integration check → retro.
- **Elephants** plan and keep their session, resumed with feedback. **Goldfish**
  check and start fresh, so they can't be talked into agreeing with the work
  they review.
- Agents report through tools (`complete_task`, `ask_human`, `upsert_ticket`),
  and sessions never wait on a person: they ask, end, and get resumed with the
  answer.
- Tickets carry `depends_on` and `expected_paths`, so tickets whose files don't
  overlap build in parallel.
- Gates have rounds. A rejection with a comment starts a new round. Approval
  with a comment has the authors amend without another review round.

What doesn't carry over:

- **Its runtime.** It is a Python worker with podman sandboxes, its own agent
  API, and an Azure DevOps PAT held only by the orchestrator. Yarvis already has
  workspaces, harnesses, the PTY core, hooks, an MCP endpoint and approval
  rules, so the factory is built from those.
- **Its ADO-only deploy code** (classic releases, App Insights probes, flag
  service). Yarvis repos describe deploys in playbook text, followed by an
  agent, and that stays.
- **Its lack of a queue.** It has no priority and no limit across runs. Its job
  table is FIFO by due time. The queue is new here.

## Concepts

| Concept | What it is | Built on |
| --- | --- | --- |
| **Line** | A named workflow profile: entry stages, coding harness, orchestrator model, tracker, merge policy, priority, gates. "Self-improve", "EcoVadis", "Wealthsimple". | New, in `settings.json` |
| **Queue item** | One piece of work waiting to enter a line: a description, a ticket ref or PRs. | New table |
| **Run** | One queue item going through the factory. It is also a work stream of kind `factory`, so it has a status, a waiting-on, a category and links. | New table + `work_streams` |
| **Ticket** | One reviewable PR's worth of work in one repo, with acceptance criteria, deps and expected paths. It can mirror a tracker item. | New table, linked to `issue_links` / tracker |
| **Step** | One agent session doing one job: refine, review, build, verify. | New table, pointing at a workspace session or an `agent_runs` row |
| **Request** | Something waiting on a person: a gate, a question, an escalation. | New table, raised into `attention_items` |
| **Repo playbook** | Per-repo prompts, extended with test environment, tooling and gates. | `repos.playbooks` |
| **Conductor turn** | A short LLM turn on the line's orchestrator model, scoped to one run, for judgement calls. | Hidden chat, like a heads-down pass |

"Playbook" stays the name for the per-repo prompts. "Line" is the per-workflow
profile.

## How a run flows

```
 Queue item (description | ticket | PRs) ──► admitted by the line's limits
        │
        ▼
 Refine ─────────────────────────────────────────────────────────┐
  │ description: requirements + acceptance criteria, up to 3     │ elephant, in
  │   rounds of questions                                        │ the run's
  │ ticket: judge how complete it is; write acceptance criteria; │ planning
  │   ask only about real gaps                                   │ workspace
  ▼                                                              │
 Criteria review (goldfish, headless) ──► Gate A (per line)      │
  │                                                              │
  ▼                                                              │
 Breakdown into tickets (skipped when the run is one ticket) ────┤
  │ ──► breakdown review (goldfish) ──► verification plan        │
  ▼                                                              │
 Gate B (per line) ◄─────────────────────────────────────────────┘
  │
  ▼
 Per ticket, in parallel where expected paths don't overlap:
 ┌────────────────────────────────────────────────────────────────────────┐
 │ Build (elephant, ticket workspace) ──► draft PR                        │
 │   ──► PR review + verification report (goldfish, headless)             │
 │   ──► environment verification (goldfish, fresh session, real env)     │
 │   ──► fixes go back to the builder, up to N rounds                     │
 │   ──► PR tail: a ship stream per PR, driven by heads-down              │
 │         CI ─► reviewer ─► feedback ─► staging ─► merge ─► deploy ─►    │
 │         monitor ─► production test                                     │
 └────────────────────────────────────────────────────────────────────────┘
  │
  ▼
 Integration check (multi-ticket runs) ──► Gate C (per line) ──► Retro ──► Done
```

The refine step handles every entry point. From a description, it gathers
requirements and writes acceptance criteria, as the slack-intake requirements
agent does. From a ticket, it first judges how complete the ticket is:

- **Complete enough:** it writes acceptance criteria from the ticket and moves
  on, with no questions.
- **Gaps that change what gets built:** it asks about those only, through a
  request, then writes the criteria.
- **Too vague to build:** it says so. The line decides whether that ends the run
  or waits for you.

Every run ends up with acceptance criteria, which is what the verifier checks
against. A line lists which stages it runs and which gates need a person (see
[Lines](#lines)). A one-ticket run skips breakdown and its review. The
verification plan still runs, folded into the refine step's output.

A run that starts from existing PRs skips refine's questions and breakdown. It
writes criteria from the PRs, plans their checks and goes to the PR tail. That
is the slack-intake "ship existing PRs" mode, and it reuses the ship stream that
already exists.

## Who drives what

**Code owns the state machine.** A factory engine in the server holds the queue,
admits work, moves runs and tickets between stages, enforces gates, counts
fix rounds and schedules parallel tickets. Stage changes are rows and code, not
a model's judgement, so a slow model can't stall them and a confused one can't
skip a gate.

**Agents do the work in each step.** Each step is a coding-agent session (see
[Sessions and workspaces](#sessions-and-workspaces)) that reports its result
through factory tools on Yarvis's MCP endpoint.

**Conductor turns handle judgement.** When the engine hits something code can't
decide, it queues a conductor turn on the line's orchestrator model. Examples:

- A session went idle without reporting.
- A failure needs reading.
- A builder and reviewer disagree past the round limit.
- A gate needs a summary.
- A request was answered and it isn't obvious what to do next.

The turn is scoped to one run. It gets that run's state, the workspace tools for
that run's workspaces only, and the factory tools. It ends by telling the engine
what it decided. It runs in a hidden chat, under the same approval rules as a
heads-down pass.

**Heads-down mode pushes the PR tail and feeds the queue.** Once a ticket's PR
passes the factory's own checks, the engine opens a ship stream for it.
Heads-down then does what it already does for ship streams: get CI green, ask
for a review where the repo's playbook says, hand feedback to the session, merge
under its merging rules, deploy and watch. Heads-down also gets factory tools to
enqueue work, read a run's state and answer the conductor's questions on your
behalf where its rules allow. It doesn't step a run's stages itself.

Why this split:

- With Qwen, a pass is slow and only a couple run at once. Making every stage
  change wait on a pass would make the factory as slow as the model. Most stage
  changes need no model at all.
- A heads-down pass reads every stream from scratch. A run with six tickets in
  six stages is a lot to re-read every pass, and an LLM stepping a state machine
  drifts.
- Chasing reviewers, handling feedback and merging under working-hours rules is
  exactly what heads-down and ship streams already do well, so the factory hands
  that off instead of rebuilding it.

## Sessions and workspaces

### Elephants: visible, resumable workspace sessions

- **Planning workspace, one per run.** The refine, breakdown and verification
  plan steps run in one Claude Code session there, resumed with feedback between
  steps and rounds. It holds checkouts of the run's repos, so the planner can
  read code. It makes no PRs.
- **Ticket workspace, one per ticket.** The builder session lives here, on the
  ticket's branch. It is resumed for review comments, CI failures, verifier
  failures and conflicts, which is what workspaces already do for PR work.

Both are normal workspaces. You can open one, read the transcript, type into it
or take it over. The workspace list gets a **Group by factory run** option, and
the run page links to each of its workspaces.

The builder's harness comes from the line. Resuming after a restart only works
for Claude Code harnesses, as today. For other harnesses the engine starts a
fresh session with the step's brief and the last summary.

### Goldfish: fresh sessions

- **Criteria review and breakdown review:** headless `start_claude_run` runs,
  read-only, with a JSON answer schema. They see only what they check.
- **PR review:** the existing verification report (`review_workspaces/
  verification/`), a fan-out run that is already goldfish-shaped. A line can use
  `/verify-pr` instead for repos with the signed gate.
- **Environment verification:** this one needs network access, the repo's test
  environment and MCP tools such as Playwright, and the locked-down headless runs
  have none of those. It runs as a fresh session in a second tab of the ticket
  workspace, with its own brief built from the ticket's criteria, the
  verification plan and the repo's **Test environment** playbook. It never sees
  the builder's transcript. It may write tests but not the code it checks; the
  engine rejects a step result whose diff touches non-test paths.

### How a session reports back

Today an instruction sent to a session is confirmed as delivered, never as done.
The factory needs a structured result, so Yarvis's MCP endpoint gets factory
tools, offered only to a session whose session token maps to a live factory
step:

| Tool | Who gets it |
| --- | --- |
| `factory_get_context` | every step: the run, its criteria, its tickets, this step's task |
| `factory_upsert_criteria` | refine |
| `factory_upsert_ticket` | refine, breakdown |
| `factory_upsert_check` | verification plan |
| `factory_record_evidence` | environment verifier |
| `factory_complete_step` | every step: outcome (`done`, `waiting_for_human`, `blocked`, `failed`), summary, data |

`ask_user` already exists on the endpoint. A factory step's question is filed as
a factory request against the step. The session then ends its turn with
`waiting_for_human`, and the engine resumes it with the answer.

The engine decides what a step may call from the step's role, the way
slack-intake's `roles.py` does. Identity comes from the session token, never
from arguments.

If a session ends its turn (the Stop hook fires) without calling
`factory_complete_step`, the engine sends one reminder through
`send_instruction`. If that fails too, a conductor turn reads the transcript
recap and decides: retry, escalate to you, or mark the step failed.

### Skills

The slack-intake skills (`factory-requirements`, `factory-breakdown`,
`factory-build`, `factory-review-pr`, `factory-verify` and the rest) are
rewritten for Yarvis's tools and shipped embedded, like the verification
plugin. Provisioning copies them into the workspace's `.claude` and records them
in `.yarvis-copied.json`, as it already does for repo skills. They are never read
from a repo.

## Per-repo configuration

Repo config stays in Yarvis (**Settings → Repositories**), never in the repo.
Agents follow it as your own words, so only your Settings may supply it. That
also makes it portable: it moves with an export, not with a branch.

The existing playbook keys stay as they are: `ci`, `pickReviewer`, `feedback`,
`reviewBeforeMerge`, `merge`, `testStaging`, `deploy`, `monitorDeploy`,
`monitorProduction`, `testProduction`, `revert`, `verify`. New ones:

| Key | What you write there |
| --- | --- |
| `buildAndTest` | How to build, lint and run tests locally, beyond the setup script. Which commands are slow or flaky. |
| `testEnvironment` | What to test against and how. For example: "Use Playwright against https://staging.example.com. Create a test user with `POST /api/test-users` using the `staging-admin` MCP tool. Seed data with `bin/seed`." |
| `tooling` | Tools a session can use and what each is for: CLIs, MCP servers by name, internal dashboards. |
| `deployStaging`, `deployProduction` | Optional split of `deploy` when the two differ. |

Each key is plain text, up to 4000 characters, like today.

### Gates as structured rules

`reviewBeforeMerge` today is text a pass judges. The factory needs some gates
that code can check, so a repo also gets a list of **gates**:

| Gate | Checked by |
| --- | --- |
| `ci_green` | code, from the PR's checks |
| `human_pr_approval` | code, from the provider's reviews, on the current head SHA |
| `verify_verdict` (with a max tier, such as `agent`) | code, from the signed report |
| `env_verification_passed` | code, from the step's evidence |
| `chat_approval` | code, from a factory request you answered |
| `staging_test_passed` | the ship stream's stage result |
| `custom` (text) | a conductor turn, which asks you when it can't tell |

A line can add gates but never remove a repo's. The ship stream's merge stage
checks the same list, replacing its text-only check when a repo has gates.

### Portability

**Export factory config** writes one file with your lines, the factory settings
and the playbooks and gates of the repos you pick. Secrets are left out, and
harnesses and MCP servers are referenced by name. **Import** shows what it would
change and asks before writing. Then the same EcoVadis line can move between
machines, and a work setup can start from a copy of your personal one.

## Lines

A line is a named profile in `settings.json` under `factory.lines`:

```yaml
- id: self-improve
  name: Yarvis self-improve
  priority: low            # low | normal | high | urgent
  repos: [bennettaur/yarvis]
  entry: ticket             # description | ticket | prs | any
  stages:
    refine: auto            # auto | ask | skip
    breakdown: skip
    envVerification: auto
    integration: skip
    retro: auto
  gates:                    # which run gates need a person
    A: auto                 # criteria approved on review alone
    B: auto
    C: skip
  harness: claude           # builder harness id
  verifierHarness: claude
  orchestrator: { provider: "custom:qwen", model: "qwen4" }
  tracker: github           # where new tickets go; defaults to the repo's
  merge: auto               # auto (through the repo's gates) | ask
  maxFixRounds: 2
  inFlightWarnAt: 1         # soft warning, see the queue section
  feeder:                   # optional, keeps the queue topped up
    kind: github-issues
    repo: bennettaur/yarvis
    authors: [bennettaur]
    keepQueued: 3
```

`auto` gates still go through the run's reviewers. They just don't wait for
you. A repo gate such as `human_pr_approval` can't be turned off by a line.

Lines are chosen when work is queued. The assistant picks one from what you say
("queue this for EcoVadis"), and asks when it can't tell.

## The queue and concurrency

### Queue items

Work enters as a queue item with a line, a source and a position. The **Queue**
tab shows every item by priority, then position. You can drag items to reorder
them, change their line or priority, or remove them.

Sources:

- **You, in a chat or Omni Chat:** "queue: add CSV export to the EcoVadis
  report page". The assistant proposes the item and you confirm.
- **A ticket link or key.**
- **A line's feeder,** which keeps `keepQueued` items waiting from a tracker
  query. The self-improve feeder reads open issues on `bennettaur/yarvis` by the
  listed authors. Feeders are code, not a routine, so they cost no model turns.
- **Heads-down,** through `factory_enqueue`. A pass may only enqueue onto a line
  whose source rules allow it, such as a feeder's filter.

### Admission

The engine admits the next item when admission is allowed. It picks by priority,
then position, and line priority breaks ties. Priority affects admission only. It
never stops a running run. Because the self-improve line runs one ticket at a
time, queuing EcoVadis work at high priority means it goes next as soon as the
current ticket finishes.

### Limits

There are three separate knobs, because they protect different things:

| Knob | Kind | Why |
| --- | --- | --- |
| **Orchestrator turns at once**, per provider | hard limit, configurable (for example 2 for the local Qwen) | A local model can only serve so many turns. Turns queue behind it. |
| **Runs in flight**, per line and overall | soft warning | Shows when you're starting more than you can finish. |
| **Coding sessions** | no limit | Your Claude subscription and machine are the real limits. The run page shows how many are live. |

"In flight" counts every admitted run that isn't done, including those waiting
on you or on reviewers. When admitting an item would cross a warning threshold,
the item still goes in, and:

- the Queue tab shows the count in amber;
- the assistant mentions it the next time you queue something ("You have 6 in
  flight, 4 waiting on review. Want me to chase those first?");
- a line can choose `inFlightMode: hold` instead of `warn`, so its queue waits
  until a run finishes. The self-improve line uses `hold` with a limit of 1,
  which gives "one ticket at a time".

Inside a run, tickets build in parallel when their dependencies are done and
their expected paths don't overlap with a ticket already in flight. There is no
builder cap by default. A line can set one.

## Gates and requests

A **request** is anything waiting on a person. It has a type (`gate`,
`question`, `approval`, `escalation`), what it blocks (`run`, `gate:A`,
`ticket:<id>`, `step:<id>`), up to three options with one recommended, and an
answer.

Every request is also an attention item, category **Build**. Clicking it opens
the window that already answers heads-down questions, then shows the next open
one. It can be answered from the app, the Android app or Telegram, as other
questions can. An unanswered request gets the stalled-work reminder.

Gate answers work as in slack-intake:

- **Approve:** move on.
- **Approve with a comment:** the authors amend, with no new review round.
- **Reject with a comment:** a new round, with your comment as feedback.
- **Reject without one:** it asks what you want instead, and offers to abandon
  the run.

Your answers are kept as corrections against the step that made the work. The
retro and the existing generation-reflection routine read them.

A gate shows what changed since the last round, the reviewers' findings and how
each was resolved. For Gate B it also shows the tickets and their checks, and for
a PR, the verification report with screenshots and API captures.

## Tickets and trackers

A run's tickets live in the factory's table, which is what the engine schedules.
Whether they also become tracker items depends on the line:

- **From a ticket:** the run's single ticket mirrors the source ticket. Builds
  and PRs link back to it.
- **From a description:** the line's `tracker` (or each repo's `repos.tracker`)
  says where tickets go. `none` keeps them internal. For EcoVadis that is Azure
  Boards. The engine creates a parent item for the run and a child per ticket,
  and links each PR to its ticket.

What needs building for Azure Boards: the forge client writes fields and
comments but no relations. It needs:

- parent/child relations (`System.LinkTypes.Hierarchy-Forward`);
- an artifact link from a work item to a PR (`ArtifactLink` with
  `vstfs:///Git/PullRequestId/...`).

For GitHub, PR bodies get `Closes #N`. For JIRA, the key goes in the branch name
and PR title.

## What you see

### The Factory page

- **Queue:** waiting items by priority and position, with drag to reorder. Line
  filters, the in-flight count against each line's threshold, and the
  orchestrator turn queue.
- **Board:** one row per run, with columns for stages. Each run's tickets are
  cards under it, at their own stage (building, reviewing, verifying, PR tail
  stages). A card shows what it's waiting on in one line: "Gate B: you",
  "PR #41: review from @dana, asked 2h ago", "CI: fixing, round 2".
- **Run page:** a timeline from the run's events; the criteria and their
  versions; the tickets with deps; each step with its outcome, summary and a link
  to its workspace or headless run; the PRs and their ship stages; open
  requests; and a **Tell the run something** box, like heads-down's.

### Everywhere else

- The **attention bell** gets factory requests, as above.
- **Work streams:** each run is a stream of kind `factory`. Its `waiting_on` and
  status are written by the engine from the run's state, so the Heads down page
  and the assistant see factory work beside the rest. Only the engine changes a
  factory stream's status.
- **Workspaces:** grouped by run when you choose.
- **Chat:** the assistant gets `factory_*` tools:
  - `factory_enqueue`, `factory_queue`, `factory_reorder`;
  - `factory_run_status`, `factory_answer` (your answer, given in chat);
  - `factory_tell_run`, `factory_pause_run`, `factory_abandon_run`.

  "What's blocked on me?" is answered from requests and stream states.

## Pushing work forward

The factory spends most of its time waiting on people: reviews, gates and
answers. These features target that waiting:

- **One "on you" list, ranked by what it unblocks.** A Gate B that holds five
  tickets ranks above a question that holds one step. The bell and the Factory
  page both use that order.
- **Answer in one sitting.** **Work through what's on me** opens the request
  window and walks every open factory request in rank order, with each gate's
  summary ready.
- **Review chasing from playbooks.** The PR tail uses the repo's
  `pickReviewer` playbook, plus a factory-wide default under **Factory settings →
  Getting reviews**. At Wealthsimple that could be: "Post the PR in #team-reviews
  with a one-line summary. If nobody picks it up in 4 working hours, DM the
  repo's CODEOWNERS. Follow up once a day." Heads-down already bumps a review
  request on the next working day. It then escalates to you after two bumps.
- **Stall detection.** A run or ticket that hasn't changed stage in longer than
  its stage's usual time gets flagged on the board, with what it's waiting on.
  After that the conductor gets a turn to try to unstick it before it reaches
  you.
- **Finish before you start.** When you queue work past a line's threshold, the
  assistant says what's in flight and what each item waits on, and offers to
  chase those first.
- **A daily factory note.** It lists what merged, what moved, what's waiting on
  you and what's waiting on others, as a note in the bell. It can be a shipped
  routine, off by default.
- **Where time goes.** Each stage's time is recorded per run, so the board can
  show where work waits longest per line. For most lines that will be review.
  That tells you whether to change the review playbook or the line's gates.
- **Learning from corrections.** Gate edits, rejected findings and reviewer
  comments are corrections. The retro proposes playbook and skill changes from
  them as suggestions you apply, as review-reflection does today.

## The three example lines

### Self-improve, personal environment

- Orchestrator: local Qwen, 2 turns at once. Builder: Claude Code on your
  subscription.
- Feeder: open `bennettaur/yarvis` issues authored by you, 3 kept queued.
- `entry: ticket`, refine on `auto` (judges completeness, writes criteria), no
  breakdown, Gates A and B `auto`, `inFlightMode: hold` with a limit of 1.
- PR tail: `/verify-pr` and the signed gate auto-merge through `verify.yml`. The
  `verify_verdict` gate stays required. Paths listed under [Safety](#safety)
  always need you.
- Heads-down runs always-on with the same Qwen model, so it drives the ship
  streams and answers what it may.

### EcoVadis, personal environment

- Priority `high`, so its runs go ahead of self-improve tickets in the queue.
- `entry: description`, the full flow, Gates A, B and C on `ask`.
- `tracker: azure-boards` with an area path: a parent item per run, a child per
  ticket, each PR linked.
- PR tail: an ADO repo, so the ship stream needs ADO support (see
  [Build order](#build-order)). `human_pr_approval` is a repo gate.

### Wealthsimple, work environment

- Orchestrator: a frontier model through your provider config, more turns at
  once. Builder: Claude Code.
- Repos across several services. Refine and breakdown use the MCP servers
  connected there, so discovery reaches docs, tickets and dashboards. Runs touch
  more than one repo, so breakdown matters more.
- `inFlightMode: warn` with a threshold you set.
- Factory-wide **Getting reviews** instructions use the Slack MCP tools. Each
  repo's `pickReviewer` adds the channel or team for that repo.

## Safety

The factory runs agents unattended and, on some lines, merges without you. The
rules:

- **Ticket text is data.** Ticket bodies, PR comments and messages reach a
  session fenced, as Yarvis does today. The difference is that a ticket's text
  becomes a builder's task. That is why the self-improve feeder only takes
  issues you authored on a public repo. A ticket from anyone else needs you to
  queue it yourself.
- **Paths that always need you.** On a line with `merge: auto`, a PR touching
  these never auto-merges and asks you:
  - the verify gate (`scripts/verify/`, `.github/workflows/`);
  - the factory's own policy and engine code;
  - `harness.rs` and the PTY guards;
  - `AGENTS.md`'s security sections.

  This is a factory rule checked in code, on top of the gate's own tier floor.
- **Merging stays where it is.** The factory never merges on its own. Merges go
  through the repo's gates and heads-down's merging rules: working hours, risk
  and open feedback. On the yarvis repo they go through the signed verify gate.
- **Harnesses.** A line names a harness, and the engine may start only harnesses
  you ticked **The assistant may start this harness** for, which the core
  enforces today.
- **Builders push their own branches**, as workspace sessions do now. That
  differs from slack-intake, where the orchestrator pushes git bundles from a
  container with no credentials. Yarvis's guarantees come from the Claude Code
  sandbox, the hardened git environment and the integrity checks. This is a real
  difference in isolation, and it is why auto-merge is gated as above.
- **Conductor turns** get the same approval hooks as heads-down passes. Any call
  that reaches other people or can't be undone waits for you.

## Data model

New tables in the `public` schema:

- `factory_queue_items`: `id, line_id, source jsonb (description | ticket ref |
  prs), title, priority, position (float, for reordering), status (queued,
  admitted, cancelled), run_id, created_by (user | feeder | heads-down),
  created_at`.
- `factory_runs`: `id, line_id, stream_id (work_streams), title, description,
  entry, stage, status (active, done, abandoned, failed), paused_at,
  config jsonb (the line as it was at admission), state jsonb, repo_ids,
  planning_workspace_id, created_at, updated_at`.
- `factory_criteria`: `run_id, key, version, text, acceptance_criteria jsonb,
  status (draft, approved, superseded)`.
- `factory_tickets`: `run_id, key, repo_id, title, scope, covers, depends_on,
  expected_paths, complexity, status, tracker_ref jsonb, workspace_id,
  pr_url, ship_stream_id, state jsonb`.
- `factory_checks`: `run_id, ticket_id, key, kind, description, plan`.
- `factory_steps`: `run_id, ticket_id, role, round, harness, workspace_id,
  session_key, agent_run_id, status, outcome, summary, output jsonb,
  started_at, finished_at`.
- `factory_requests`: `run_id, type, blocks, title, body, options, answer,
  status, attention_item_id, step_id, created_at, answered_at`.
- `factory_evidence`: `step_id, check_id, result, summary, artifacts jsonb`.
- `factory_events`: append-only, as in slack-intake: `run_id, kind, entity,
  entity_id, before, after, at`.

Changes to existing tables:

- `work_streams.kind` gains `factory`.
- `workspaces` gains `factory_run_id` (nullable) for grouping.
- `repos` gains `gates jsonb`. The new playbook keys go in the existing
  `playbooks` jsonb.

Config in `settings.json`: `factory.lines`, `factory.orchestratorLimits`
(turns per provider), `factory.reviews` (the factory-wide review instructions)
and `factory.protectedPaths`.

The engine is a loop owned by one instance through `instance.rs`, like
heads-down's. It isn't a scheduled job, because the job scheduler runs jobs one
after another. It wakes on factory MCP calls, Stop hooks for factory sessions,
answered requests, poller PR changes and a 60-second tick. Each change is one
transaction that writes the new state and an event, so a crash resumes from the
last written stage.

## What we reuse, change and add

**Reuse as is:**

- workspaces, harnesses and `Core::spawn_agent_session` / `send_instruction`;
- Claude Code hooks for idle, stopped and permission signals;
- `ask_user` on the MCP endpoint;
- `start_claude_run` and the fan-out verification report for goldfish;
- `/verify-pr` and the signed gate;
- attention items and the request window;
- stalled-work reminders;
- custom providers for the orchestrator model;
- heads-down's approval hooks for conductor turns.

**Change:**

- **Ship streams:** let the engine open one (today only you can). Check repo
  gates at merge. Add Azure DevOps support for the merge check, which is
  GitHub-only today.
- **Work streams:** a `factory` kind whose status only the engine writes.
- **Repo playbooks:** the new keys, plus structured gates.
- **Workspace list:** group by run.
- **Azure Boards client:** write relations and PR artifact links.
- **Yarvis MCP endpoint:** factory tools, scoped by step role through the session
  token.

**Add:**

- the factory engine;
- queue, lines and feeders;
- conductor turns;
- the factory tables;
- the Factory page;
- the factory skills;
- the assistant's `factory_*` tools;
- export and import.

**Consolidate:**

- Review prep's slot queue (backlog, slots, max ready) and the factory queue
  have the same shape. Build the factory's admission as a small shared queue
  module, then move review prep onto it later.
- `claude_tasks` (a headless task in an empty folder) overlaps with a one-ticket
  factory run on a scratch workspace. Leave it, since it serves quick jobs with
  no repo.
- The ROADMAP's "Claude Code delegation" item is mostly covered by workspaces
  today and fully by this. Update the roadmap when phase 1 lands.

## Build order

Each phase is usable on its own.

1. **Ticket to merged PR, one line.** Lines (no UI beyond Settings JSON), queue
   and admission with `hold`, the self-improve feeder, runs as work streams, the
   refine step for tickets (completeness judgement + criteria), the builder in a
   ticket workspace, the factory MCP tools and `factory_complete_step`, the
   verification report as PR review, hand-off to a ship stream, auto-merge
   through the yarvis gate, protected paths. A basic Factory page with the queue
   and board. Assistant tools to enqueue and read status. This is the
   self-improve line end to end.
2. **Descriptions and multi-ticket runs.** Refine with questions, criteria
   review, Gate A, breakdown and its review, verification plan, Gate B,
   parallel tickets with path overlap, Gate C. Planning workspace. Tracker
   ticket creation for GitHub and Azure Boards, with the ADO relation writes.
   Group workspaces by run.
3. **Environments and reviews.** The new playbook keys and structured gates,
   the environment verifier with evidence and captures, ADO support in ship
   streams, factory-wide review instructions, conductor turns for stalls and
   escalations, orchestrator turn limits per provider, the ranked "on you" list.
4. **Learning and polish.** Change requests mid-run, bug reports against a run,
   retro and corrections, stage timing, the daily note, export and import, drag
   reordering on the Queue tab.

Export and import could move earlier if you want the Wealthsimple setup soon.

## Open questions

- **Qwen's tool calling.** Conductor turns and heads-down passes need reliable
  tool calls. I haven't tested the local Qwen model on Yarvis's tool sets. If it
  struggles, conductor turns can fall back to asking you, since code owns the
  stages.
- **Line-level orchestrator vs heads-down's model.** Heads-down has one model
  per machine. If the self-improve and EcoVadis lines want different
  orchestrators on the same machine, conductor turns follow the line, but the PR
  tail follows heads-down's model.
- **Non-Claude builders.** Resume, hooks and the attention bell only work for
  Claude Code harnesses today. A line with an OpenCode or Pi builder would rely
  on the engine's nudge-then-conductor path to notice a finished step, which is
  slower and less exact.
- **Wealthsimple multi-repo runs.** Cross-repo tickets with ordering (deploy the
  API before the client) need the slack-intake "coordinated deploys" work, which
  isn't built there either. Phase 2 handles dependencies between tickets but not
  deploy ordering.
- **Deploys.** The factory follows the repo's deploy playbook through the ship
  stream and never deploys on its own, as heads-down does today. If you want
  scripted deploys (an Azure release or a GitHub Actions dispatch) later, that
  is a new playbook kind.
