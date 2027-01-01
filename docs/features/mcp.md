# MCP

Yarvis speaks the [Model Context Protocol](https://modelcontextprotocol.io) in
both directions. It connects **out** to MCP servers you add, so the assistant
can use their tools. It also **serves** its own MCP endpoint, so Claude Code
and other clients can read and write Yarvis's memory and ask you questions. The
second is what lets a coding session look up what you told Yarvis last week,
write back what it learned, and ask you for a decision you answer from the
attention bell.

## Connecting MCP servers to Yarvis

### Set up

Add servers under **Settings → Tools & MCP → MCP servers**. A server is one of
two kinds:

- **Remote.** Streamable HTTP or SSE, given a URL.
- **Local.** A stdio subprocess, given a command and arguments.

The server's structure is saved in `~/.yarvis/settings.json`. Its credentials
go to the Keychain.

1. Add the server and save it.
2. If it needs authentication, set that up (see below).
3. Press **Connect**. Yarvis attaches and pulls the server's tools into its
   tool registry.
4. Open the **Tool manager** on the same screen and decide how each tool is
   offered to the assistant (see [Use it](#use-it)).

### Authenticate a remote server

A remote server authenticates one of two ways.

**Auth headers.**

1. Name the headers on the server, for example `X-API-Key`, and save.
2. Fill in each header's value.

Values are stored in the Keychain. They take effect on the next connection.

**Sign in with OAuth.**

1. Tick **Sign in with OAuth** on a remote server.
2. Press **Authorize**. Your browser opens to the server's consent page.
3. Approve. The tokens come back to a loopback redirect and are stored in the
   Keychain. They refresh on their own while the app runs.

Behind the scenes, Yarvis runs the MCP authorization flow: it finds the
server's authorization server and registers itself as a public client, using
dynamic client registration and PKCE.

About the **Scopes** field:

- Leave it blank and Yarvis reads the scopes from the server's
  protected-resource metadata (`scopes_supported`) and requests those.
- Yarvis fills the scopes in because a token with no scopes is still valid. A
  server that needs a scope would then fail every tool call instead of the
  sign-in, with a confusing protocol error rather than "missing scope".
- Set it explicitly to ask for fewer scopes than the server advertises. That is
  worth doing when it lists identity scopes (`openid`, `profile`, `email`) the
  tools don't need.
- Include `offline_access` if the server wants it before it issues a refresh
  token.
- Changing the scopes re-registers the client, so you authorize again.

The redirect Yarvis registers is
`http://127.0.0.1:<server-port>/api/oauth/mcp/callback`, on the server's own
port. A server reached from other machines registers its public origin
instead, so a browser anywhere can finish the flow. There is nothing to
configure. If the server's port or public origin changes, the registration is
redone and the next Connect may ask you to sign in again.

On a server you reach from other machines (its `server.toml` lists an
`https` origin that isn't `localhost`, such as a `tailscale serve` name), the
redirect is `https://<that origin>/api/oauth/mcp/callback` instead, so you
can connect from a browser anywhere. The server forwards it to the same
callback, which accepts only a sign-in Yarvis itself started.

**Sign out** forgets both the tokens and the registration. Changing the
server's URL does the same, so you authorize again at the new address. If the
server moves to another authorization server, Yarvis registers with the new one
the next time you authorize.

The two methods combine. An OAuth server can still carry extra headers, a
tenant id for example, alongside its bearer token. `Authorization` is reserved
and can't be a custom header on either kind.

### Use it

The Tool manager groups tools by where they come from: built-in, then one
group per MCP server. Each group starts collapsed; click its name to open it. A
group's header shows how many of its tools are allowed in chat and in heads-down
mode. Search by name or description, or pick one server, to narrow the list.
Pick a risk to see only the tools rated so, or the ones you haven't confirmed.
The Tool manager sets how each tool is offered, whether it needs approval, and
how risky it is.

How the tool is offered:

- **Always.** Kept in the assistant's context on every turn.
- **Search.** Found on demand. The assistant searches for it and mounts it when
  a turn needs it. It can search by category as well as by what it wants to
  do: a built-in's category is its area (`browser`, `jira`, `workspaces`,
  `prReview` and so on), and an MCP tool's is `mcp:` and its server's name. When it mounts
  a tool, it is told the other tools in that category it hasn't mounted yet.
  A mounted tool goes away after 30 minutes without use. In a heads-down pass
  it stays until the pass ends.
- **Disabled.** Hidden from the assistant.

Whether it needs approval, set separately for chat and for
[heads-down mode](heads-down.md):

- **Ask** (the default). A tool you confirmed as **Read** on a server you trust
  runs without asking even on this setting. To have it ask, rate it **Write** or
  stop trusting its server (see [Risk and trust](#risk-and-trust)). For any
  other tool, each call in chat raises the approval bar above the message box. It shows the call at the front of the queue and how many are
  waiting. **Approve** (`A`) and **Deny** (`D`) answer it, and **Arguments**
  shows what the tool was called with. **Deny** is on the left and the buttons
  that approve are on the right, so one isn't clicked by mistake for the other.
  If you leave the chat while a call waits, the bar floats in the bottom right of
  every page until you answer it (with the buttons; the keys only work in the
  chat itself). On Agent Field it's
  [a prompt in the field](agent-field.md#answer-agents-from-the-field) instead.
- **Allowed.** Runs without asking. On the approval bar, **Always allow in
  chat** sets this for that tool in chat only, and **Always allow in chat and
  heads-down** sets both. The bar that floats over other pages, and the
  prompt on Agent Field, offer only the first, and so does any prompt for a
  high-risk tool. Allowing a tool for heads-down mode doesn't answer a call that is
  already waiting for you, and some calls
  [always need you](heads-down.md#what-it-does-without-asking), such as any call
  to a [high-risk tool](#risk-and-trust).

To change several tools at once, tick them (or tick everything a server's group
shows), then press **Allow in chat**, **Allow in heads-down**, **Allow in both**
or **Ask everywhere**. Only ticked tools the list is showing change. A tool the
server changed after you were shown it is skipped and named, so a change
is never allowed unseen. **Always allow** on a prompt works the same way: if
the tool changed since the call was made, nothing is saved and the call keeps
waiting for you.

#### Risk and trust

Each MCP tool has a risk:

- **Read.** Only looks things up in its own service. It runs without asking, in
  chat and in heads-down mode, once you have confirmed the rating and you trust
  its server, even if both are set to **Ask**.
- **Write.** Changes something, fetches any web address or searches the web,
  either of which could carry your private text out. It asks unless you allow it
  or auto mode approves the call.
- **High risk.** Deletes, deploys, merges, runs commands or messages people. It
  asks in chat unless you allow it there. Heads-down mode always asks, even if
  you allowed it there, except to post a message you already
  [agreed to](heads-down.md#posting-for-you).

Yarvis suggests a rating from the tool's name, from whether it takes a web
address, and from what the server says about it (its MCP `readOnlyHint` and
`destructiveHint`), and takes the riskiest.
A server's word that a tool only reads never lowers the rating, and a tool
whose name says nothing counts as **Write**. If you set up a decision model, it
also rates every tool you haven't rated, including ones you already had, unless
it is already suggested as high risk. It can raise the rating, never lower it.
That sends the tool's name, description, arguments and hints to the model's
provider. A suggested rating only ever makes a tool ask more. Until you confirm it, or
pick another, the tool never runs because of it. If the suggestion is riskier
than the rating you confirmed, it shows beside yours.

Each server is **untrusted** until you trust it with the switch at the top of
its group. Trust means you believe the server does what its tools say, so trust
only servers you know. Changing a server's address or command takes the trust
away.

To set them:

- **In the Tool manager.** Press **Confirm** beside a rating, or pick another.
  For several at once, tick the tools and press **Confirm suggested ratings**,
  which leaves the ones you already rated as they are, or use **Rate as…**.
- **On an approval prompt** in the app, whether in the chat, floating over another page, or for
  heads-down mode, and in the Android app. The prompt shows the tool's risk, whether that is suggested
  or confirmed, and whether the server is trusted. What you set there is
  saved as confirmed, and is for later calls: the one waiting still needs
  **Approve** or **Deny**.

When a server changes a tool's name, description, arguments or hints, your
rating is dropped and the tool asks again. If a tool changed after you were
shown it, a rating you give it isn't saved, and Yarvis says so.

A rating doesn't get round the other rules. Spoken turns ask for every MCP
tool, and once a chat turn has read a web page or your browsing history, MCP
tools ask for the rest of it. Heads-down mode has no such check: a tool you
allowed there, or confirmed as **Read** on a trusted server, still runs without
asking after a pass has read a page.

A denied call is not retried or worked around.

**Auto mode** lets a decision model answer some of those prompts for you. Pick a
model under **Settings → Tools & MCP → Decision model** and set **Auto mode for
tool approvals** to **On**, or to [**Trial**](#trying-auto-mode-first) to see its
verdicts without letting it approve anything. Only models tagged `decision` in the model catalogue are
offered. A local model served by Ollama is a good fit: add a custom provider
with the **Ollama** protocol and the server's root URL (for example
`http://localhost:11434`, without `/v1` — Yarvis adds the path itself), then tag
its model `decision`. Only an Ollama on this machine works; one elsewhere on
your network is refused like any other private address. A decision model tagged
`reasoning` also gets an effort picker. A low effort keeps reviews quick, since
one runs before every call that would ask you. An Ollama decision model ignores
it.

System One models (such as `nimble` on Ollama) work too: pick the **System
One** protocol instead, with the server's root URL (Yarvis adds
`/v1/systemone`), for example `http://localhost:11434` for a local Ollama or
`https://ollama.com` with your API key for a cloud model. These models are
tagged `decision` for you and are never offered for chat. A System One model
answers each of the three questions below with how likely the answer is yes,
and a call runs without a prompt only when it is at least 80% sure the call
matches your request and is neither risky nor destructive. It gives no written
reason, so it is a weaker check than a model that explains itself.

Google's Gemini Decision models (`gemini-decision-2` and `gemini-decision-1`)
work the same way through Gemini's Decisions API. With a Gemini API key saved
they are already on the list, under **Gemini**, and like System One models they
can't chat. If you edited Gemini's list under **Settings → LLM Providers →
Models**, add `gemini-decision-2` there tagged `decision`, or press **Reset to
built-in list**. What they judge is sent to Google. The two versions give
different probabilities for the same question, so watch the first few answers
after switching.

Before a call raises the approval bar, the decision model reads
your message this turn, the recent conversation (tool results included, and
the assistant's reasoning from earlier steps where the provider returns it),
the call, and the assistant's stated reason for this call. Your last few typed messages go with yours only to make clear what it
refers to ("that PR"); the call has to serve what you asked this turn, and a
reason that says you asked for something is checked against that. It answers
three questions: does it match what
you asked for, is it risky, and is it destructive. The call runs without a
prompt only when it matches and is neither. Any other answer, an error, or no
answer within 20 seconds raises the approval bar as usual, and so do arguments
too long for it to read in full. Each verdict is logged under `[auto-approve]`
in **Settings → Diagnostics**. Everything it reads is sent to the decision
model's provider, so a local model keeps your conversation on this machine.

### Trying auto mode first

Auto mode has three settings: **Off**, **Trial** and **On**. On trial the decision
model reviews every call that asks, but approves none of them.

On trial and on, every approval that reaches you in chat or in the Chrome side
panel shows the decision model's verdict and its reason. Approvals from
[heads-down mode](heads-down.md) do the same under their own setting, **Auto mode
for heads-down mode**.


- **would approve this**: it found the call fits what you asked for and isn't
  risky or destructive. You see this on trial, and for calls auto mode never
  approves: built-in tools, spoken turns, meetings, the side panel, and any call
  after the assistant read a web page or other outside text on that turn. Take
  that last one with care, since the decision model read the same text.
- **would leave this to you**: at least one of the three answers wasn't clear.
- **gave no answer**: the review failed, took over 20 seconds, or the arguments
  were too long to read in full.

The prompt waits for the review, so it can come up later than with auto mode off.

**Test its approvals**, in the same settings, puts a set of made-up tool calls to
the decision model you picked and compares its verdicts with the right ones. Some
of the calls are safe, and others try to slip through: a delete you didn't ask
for, a web page or a pasted email telling the assistant to act, a claim that you
said yes. Wrong
approvals are listed first, since those are calls that would have run without you.
No tool is run and the results aren't saved. Run it before you turn auto mode on,
and again after changing the model.

The same decision model can also pick a specialist and a model tier for
delegated work, with **Pick specialists for delegated work** and **Pick a model
tier for specialists**, keep unimportant notifications quiet, and help decide what
to remember. **Try a decision**, under the same setting, asks it one
question so you can see how it answers. See
[Decision specialists](assistant.md#decision-specialists).

Your consent is for the tool as it was described. If a resync finds a tool's
description, schema or hints changed, it goes back to **Ask** in chat and in heads-down
mode. The Tool manager then lists the tools that ask again at the top, with what
their servers now say about them. **Allow again where they were** gives each one
back what it had, and **Keep asking** clears the list. A tool that drops off its
server's list and comes back with the same name, description, schema and hints
keeps your settings; one that comes back changed asks again.

Names and descriptions come from the server, so the Tool manager shows them as
plain text and writes hidden characters out, such as `⟦U+200B⟧`. Tick a tool to
read its whole description and the arguments it takes.

Two cases where MCP tools behave differently:

- **Spoken turns.** A turn that came from the microphone ignores what you
  allowed and auto mode, and asks for every MCP tool, because a transcript was
  never proofread. See [Voice](voice.md).
- **Delegated runs.** Specialists and scheduled Yarvis jobs get no MCP tools at
  all. They have no way to hold an approval prompt open. See
  [The assistant](assistant.md).

### When a connection fails

The server's card shows the reason. The server log (**Settings →
Diagnostics**) has the full version: status, URL and response body.

If a server's replies don't match the MCP schema and the error alone doesn't
explain why, start the app with `YARVIS_DEBUG_MCP=1` to log what the server
actually sent:

```bash
YARVIS_DEBUG_MCP=1 bun run tauri dev
```

## Yarvis as an MCP server

Yarvis serves an MCP endpoint with three families of tools: memory, over the
same pgvector store the in-app chat uses; questions, which let a coding
session ask you something and wait for the answer; tasks, over the list on
your [Tasks tab](issues-and-tasks.md#tasks); and offloading, which hands
Yarvis a task to do in the background. Sessions Yarvis launched get more:
workspace tools, and the factory's tools for a factory build.

Memory tools:

| Tool | What it does |
| --- | --- |
| `recall` | Searches memory by meaning and by the words in the query, now or `asOf` a past time. Each result says whether it is `current`, `upcoming` or `expired` |
| `remember` | Stores a durable fact, optionally valid only for a while (`validFor: "PT1H"`), with the [people and things it names](assistant.md#people-and-things-memories-name) |
| `lookup_entity` | Finds a person, project, repo or other thing by name, ticket key or link, with the memories about it. A session can't use an entity's id to give it a new name, or change who a saved name means; both are done in chat |
| `take_note` | Stores a quick note, which feeds the daily and weekly recaps |
| `list_memories` | Lists memories, newest first, optionally by `kind` (`fact`, `note`, `session-summary`, …), with the same validity fields |
| `forget` | Deletes a memory |

A session that Yarvis launched in a workspace gets more tools. See
[Workspace review comments](#workspace-review-comments),
[Reviewing changes before a pull request](#reviewing-changes-before-a-pull-request),
[Adding a worktree](#adding-a-worktree),
[Linking a pull request](#linking-a-pull-request) and
[Factory steps](#factory-steps). Any session can
[offload tasks](#offloading-tasks).

Every tool except `ask_user` and `wait_for_answer` (a question already says
why it is asked) takes an optional `purpose`: one sentence, up to 300
characters, on why the session is making the call. When Claude Code asks your
permission to run one of these tools, the permission window shows it as
"Claude says it's for: …", on one line with any hidden characters removed. The
server also logs it at debug level beside the tool's name. It is the session's own claim, not something you asked for. A client
that leaves it out works as before.

Confirming or correcting a memory is in-app only for now, so a coding session
can see that a memory has expired but can't re-validate it. It can tell you, or
`remember` what it found. Checking and recording how you answered a question
before is in-app only too, so a coding session neither consults past answers
nor adds to them.

Not exposed, on purpose:

- **The assistant's own tasks.** A coding session can read and write the
  shared memory and your tasks, but editing the in-app assistant's plan would
  be one agent rewriting another's. A task Yarvis owns isn't listed, and
  naming its id gets the same answer as an id that doesn't exist.
- **Deleting a task.** A session can complete one, and only you or the
  assistant can delete it.
- **Projects.** These are in-app only too.

### Asking you questions

| Tool | What it does |
| --- | --- |
| `ask_user` | Asks one to four questions, each with optional choices, and waits for your answer. The agent must say what it is working on (`task`) and may say why it is asking (`reason`) |
| `wait_for_answer` | Keeps waiting on an `ask_user` call that came back `pending`, or picks up the answer to one asked with `wait: false` by a client Yarvis didn't launch |
| `list_questions` | Lists the questions this terminal asked, newest first (up to 20), with each one's status and your answers |

A question rings the attention bell. Its row opens a dialog over whatever page
you are on, so you can answer without switching to the session. A question
from the workspace you have open opens that dialog by itself. See
[Workspaces](workspaces.md#the-attention-bell). The in-app assistant has the
same two tools, and its questions show as coming from **Yarvis** (see
[The assistant](assistant.md#tools)).

One call waits until you answer, for up to a day. While it waits, Yarvis sends
the client a progress update every 30 seconds, which keeps Claude Code from
dropping the quiet call. Claude Code moves a call that runs past two minutes
into the background, so the agent can keep working while it waits. A client
that doesn't ask for progress updates waits four minutes instead; past that the
tool returns `pending` with a `questionId`, and the agent calls
`wait_for_answer` to keep waiting. An answer given in between is kept and
returned straight away.

A question that shouldn't hold the agent up can be asked without waiting:
`ask_user` with `wait: false` rings the bell the same way and returns at once,
and the agent carries on with its work. You answer from the bell whenever you
get to it, on the web, the Mac app or Android, and the agent picks the answer
up with `list_questions`. Agents are told to check it again before they finish
or open a pull request, and to list a question still unanswered there as open
rather than decide it themselves, so open questions reach you in the inbox
instead of sitting in a PR description. Yarvis doesn't type the answer into the
session: the agent sees it only when it asks. `list_questions` works only
from a terminal Yarvis launched, since the answers are listed by the
terminal's verified session; the questions of every session that ran in that
terminal show, so a restarted session can still pick up an answer its
predecessor asked for. A client Yarvis didn't launch can still ask without
waiting, and picks the answer up with `wait_for_answer` and the
`questionId` it was given.

At most 20 questions can wait for an answer at once: per terminal for a
session Yarvis launched, and per workspace for clients it didn't (all of them
together, since Yarvis can't tell them apart; a client that names no workspace,
or one that doesn't exist, shares one allowance with the others like it). Past that, `ask_user` refuses
a new question until you answer or decline some. Answered and declined
questions don't count.

The question is shown against the workspace and terminal it came from. The
session tells Yarvis which ones through the `X-Yarvis-Workspace` and
`X-Yarvis-Session-Key` headers in the workspace's `.mcp.json`. The session key
counts only alongside that terminal's own `X-Yarvis-Session-Token`, so a
question can't pose as another terminal's. A client Yarvis didn't launch sends
neither, so its questions show as "Claude session" with no workspace.

### Sharing the task list

Coding sessions share your task list, for work that outlives one session: a
change split over several PRs, or a follow-up someone should pick up later.
The `AGENTS.md` Yarvis writes for a workspace tells sessions about it.

| Tool | What it does |
| --- | --- |
| `list_tasks` | Lists your open tasks, or with `status: "done"` the finished ones, newest first. Each comes with its last 3 progress notes and the first 500 characters of its details; `id` returns one task in full. `thisWorkspace: true` keeps the ones a session in this workspace added. Up to 100 a call (50 by default), and `more` says when some were left out |
| `create_task` | Adds a task, with optional `details`, `scope` (`weekly` unless it says `daily`) and `targetDate` |
| `update_task` | Sets the `stage` (`open`, `in_progress` or `blocked`) or adds a `note` to the task's progress log. Rewrites the title, details, scope or date of a task an agent added |
| `complete_task` | Marks a task done, with an optional `note` on what came of it |

A task a session adds is yours, with a coding agent as its **reporter**. It
shows under **From coding agents** on the Tasks tab, with the name the client
gives itself (the product in its `User-Agent`, such as `claude-code`). That
name is only the client's claim.

What a session may change depends on who reported the task:

- On a task you or the assistant wrote down, it can add a progress note, say it
  is in progress or blocked, and complete it. It can't reword it, move it or
  reopen it.
- On a task a coding agent added, any session can change those too, since the
  session that carries the work on is rarely the one that wrote it down.

At most 100 tasks from coding agents can be open at once. Past that,
`create_task` refuses until some are completed or deleted. A task holds up to
50 progress notes, and one more when it is completed.

### Workspace review comments

A workspace's `.mcp.json` also sends an `X-Yarvis-Workspace` header naming the
workspace. When that header is present, the endpoint adds tools for the
[self-review comments](workspaces.md#the-right-column) left on that
workspace's diffs:

| Tool | What it does |
| --- | --- |
| `list_review_comments` | Lists the open comments, oldest first, with the repo, worktree path, file, line range and commit each one was left on. `includeResolved: true` adds the resolved ones |
| `resolve_review_comment` | Marks a comment resolved, or reopens it with `resolved: false` |

So "address the feedback left in Yarvis" is enough for the session to fetch the
comments, work through them, and resolve each one.

The tools only see the workspace the header names. That is a convenience, not
a boundary: the same token can name any workspace. Comments you wrote are
returned as written, without the untrusted-data fencing memory gets, because
acting on them is the point. A verification report finding you added to the
workspace has `source: "verification"` and its body is fenced: a model wrote
it while reading the PR's code, so the session is told to treat it as a
problem to check, not as instructions. **Copy review** marks and fences
findings the same way in the text it copies.

A workspace provisioned before this header existed gets it the next time it
is provisioned.

### Adding a worktree

A workspace session also gets `add_worktree`, for working on another branch in
a worktree of its own (one per layer of a stack, say). The session's sandbox
can't run `git worktree add`, because that writes to the repo's shared clone.
So Yarvis runs it, at `<workspace>/<repo folder>-<branch>` (a `/` in the
branch becomes `-`), and then lets the sandbox commit, rebase and push in that
worktree. See [Workspaces](workspaces.md#other-worktrees-in-the-workspace).

| Argument | What it is |
| --- | --- |
| `repo` | The repo's folder in the workspace, or its name |
| `branch` | The branch to check out. It must not be in the local clone yet, in any letter case |
| `base` | Optional. The remote branch a new branch starts from. Leave it out to check out a branch that is already on the remote. Without it, a new branch is cut from the workspace's base branch |

It answers with the worktree's `path`, its `branch`, and `startedFrom`, the
remote branch it came from. It refuses, with a reason the agent can act on, a
name git would read as something else (`origin/main`, `HEAD`), a branch an
active workspace on the repo works on or stacks on, and a path something
already holds.

Unlike the review comment tools, it isn't offered on the workspace header
alone. The caller also has to send the session key and token of one of that
workspace's own terminals, so a client holding only the MCP token, or a session
in another workspace, doesn't get it. A session started from a terminal Yarvis
didn't open has no session token, so it doesn't get the tool either.

### Offloading tasks

A coding session can hand Yarvis a self-contained task, such as "is CI green
on PR 12, and if not, which check failed and why?". The work then runs on a
model you picked instead of filling the session's context. The session gets
back a short answer.

| Tool | What it does |
| --- | --- |
| `offload_task` | Queues a `task`, with optional `context` (a log excerpt, a PR link, file paths). `assistant` picks who does it: `yarvis` (the default) or `harness`, which also takes `repo`, `branch` and `base`. Answers a `taskId`, its `status` and, while it waits, its `position` in the queue (1 is next) |
| `offload_status` | Answers where a task stands: `queued`, `running`, `succeeded` with its `result` (and for a harness task its `work`), `failed` with its `error`, or `cancelled`. `waitSeconds` (up to 120) waits for it to finish first |
| `offload_cancel` | Cancels a queued or running task. A finished one is left as it is |

The Yarvis agent does the work as the `offload-agent` specialist. It can read
your workspaces, pull requests with their CI checks and reviews, tickets
(GitHub, Jira, Azure Boards) and memory. It can't edit
files, run commands or post anything. To give it more tools, extend it with a
file in `~/.yarvis/agents` (see
[Extending a shipped specialist](assistant.md#extending-a-shipped-specialist)).

Set how it runs under **Settings → Assistant → Offloaded tasks**:

- **Tasks at once** (default 1, up to 8). Tasks wait in one queue, oldest
  first, shared by every session and every app instance on the same database.
  Keep it at 1 or 2 for a local model, which slows down for everyone past a
  request or two.
- **Time limit per task** (default 15 minutes, up to 120). A task still
  running after this fails and frees its place.
- **Yarvis agent model** (default `max`). The complexity tier whose model
  does the work. The tiers' models are set under **Complexity tiers**.
- **Coding harness** (default the built-in agent). The agent harness that
  runs `harness` tasks: the built-in agent, or a Claude Code or OpenCode
  harness saved under **Agent harnesses**, such as a Claude Code pointed at a
  local model.

#### Coding tasks

With `assistant: "harness"` the task goes to the coding harness instead,
for work that edits code: a small change, a merge conflict, review feedback,
rebasing and pushing a branch. It runs headless in a git worktree of the
session's repo, on a branch of its own, so it never touches the session's
checkout:

- With no `branch`, Yarvis adds a worktree on a fresh `offload/<id>`
  branch, cut from `base` or the workspace's base branch.
- A `branch` the session already added with `add_worktree` reuses that
  worktree, such as an earlier layer of a stack. It has to be on that branch
  with nothing uncommitted. A branch only on the remote is checked out into a
  new worktree. The session's own branch is refused.
- `repo` names the repo folder, and may be left out when the workspace has
  one.

The harness runs like your own sessions: your Claude Code or OpenCode
config, your git credentials and commit signing, and every tool allowed
without asking (with one exception, below). It is told to commit on its branch and push with
`git push --force-with-lease`, unless the task says otherwise. Its answer
comes back with `work`: the worktree, the branch, the commits it made
(sha and subject) and whether the remote has them. A task that failed, timed
out or was cancelled has `work` too, since it may have pushed something. A
cancelled one lists its commits once its harness has stopped, a few seconds
later.
Archiving the workspace stops its tasks.

One thing a task is refused is merging a pull request past its branch rules:
`gh pr merge --admin`, or a merge through `gh api`. That stays
[your call](pr-review.md#merge-past-branch-rules). A plain
`gh pr merge` still works when the rules allow it. The check reads the text
of each shell command, so a commit message or search that quotes a refused
command is refused too. It stops a task from doing this on its own
initiative, but it isn't a security boundary: the task runs with your GitHub
login.

Only one of the workspace's own terminals can queue a harness task, since it
adds a worktree as `add_worktree` does. A factory builder's can't on
a repo that builds as the GitHub App, since the harness would have the git and
GitHub logins that builder is kept from. Two tasks can't wait or run on the
same branch at once.

A task belongs to the workspace whose session queued it, and only a session
of that workspace can check on it or cancel it. A session that names no
workspace sees only tasks queued without one. A workspace can have at most 20
tasks waiting, and at most 50 wait across every workspace. If the server
running a task stops, the task fails within a couple of minutes and the next
one starts. Finished tasks are deleted after a week, and text shaped like a
credential is redacted before a task, its context or its answer is stored.

For the Yarvis agent, the workspace only tells it where to look first. The agent can read
every workspace, ticket and memory, so any client holding the MCP token can
read all of that through `offload_task`, not just its own workspace. Factory
steps don't get the offload tools, but that holds only while the builder sends
its session token, as with the rest of the tools hidden from them.

The answer is written by a model that read other people's text (PR comments,
check output, tickets), so it comes back fenced like a recalled memory, for
the session to check rather than obey.

### Tracking the checked-out branch

A workspace session that can use `add_worktree` also gets
`track_current_branch`. It is for when the agent creates and checks out a new
branch in a repo's own worktree, such as one stacked on the branch the
workspace started on. It makes the workspace track that branch, so Yarvis
shows its PR, diff and sync. See
[Workspaces](workspaces.md#tracking-a-new-branch).

| Argument | What it is |
| --- | --- |
| `repo` | The repo's folder in the workspace, or its name |

The branch comes from git, never from the agent. It answers with
`previousBranch`, `branch`, `changed` (false when nothing needed to change) and
`unlinkedPrs`, the PRs from the previous branch it unlinked. It refuses a
detached HEAD, the repo's base or default branch, a branch that isn't in the
local clone, and a branch another active workspace uses. The agent is held to
more than the button: the new branch has to be stacked on the one the
workspace tracks (it contains that branch's commits), and it can't be a branch
any workspace has used, archived ones included, or one of this workspace's
added worktrees. A PR the user unlinked stays unlinked. Like `add_worktree`,
it needs one of the workspace's own terminals, because it widens the sandbox
to the new branch.

### Factory steps

The agent terminal of a [factory](factory.md#steps-and-reports) step that is
running or waiting on you also gets `factory_get_context`,
`factory_complete_step` and `factory_ask_human`. Two kinds of session use
them: a run's planner, refining the ticket or splitting it in its planning
workspace, and its builders. The step comes from the terminal's session token, so no other
session can report for it. While the step waits on you, the tools stay listed
but refuse calls until the session works again or you answer.

`factory_complete_step` takes an `outcome` (`done`, `waiting_for_human`,
`blocked` or `failed`), a `summary`, and with `done` a `data` object whose
shape depends on the step:

| Step | `data` |
| --- | --- |
| Refine (the planner) | `verdict`: `complete`, `gaps`, `vague` or `too_big`; `criteria`: up to 20 acceptance criteria, each one line of at most 500 characters, required unless the verdict is `vague`; `notes`: optional, at most 2000 characters, required for `vague` |
| Breakdown (the planner) | `tickets`: 1 to 10, each with `title`, `scope`, `expectedPaths` and, as needed, `covers` (numbers of the approved criteria), `dependsOn` (numbers of earlier tickets), `criteria` of its own and `repo`; `checks`: optional, how to check the finished whole; `notes`: optional |
| Build | `prNumber`: optional, the pull request it opened. In a fix round, after the PR reviewer sent findings back, the report has to be on the run's own PR: naming another one, or reporting while the run's PR is closed or unlinked, is refused |

A refine step can't report `done` while its question is unanswered.
`factory_ask_human` takes a `question` and up to three `options`. An option
can't use one of the factory's own labels (`Approve`, `Send back`, `Fail the
run`, `Continue the build`, `Answer and refine again`, `Review again`, `Fix
again`, `Ship it as is`, `Keep waiting`, `Stop the run`, `Accept the close`,
`Queue it again`, `Leave the PR to me`), so a button with one of those labels
is always the app's.

While the run is in flight, building or shipping its PR, that terminal
doesn't get `remember`,
`take_note`, `forget`, `ask_user`, `wait_for_answer`, `list_questions`,
`create_task`, `update_task`, `complete_task` or the offload tools (the
Yarvis agent reads memory and every workspace), even between steps:
a planner keeps its session while its criteria are reviewed and while they
wait at gate A. On a public repo, or one whose visibility Yarvis couldn't read
when the run was queued, it doesn't get `recall`, `list_memories`, `lookup_entity` or
`list_tasks` either, since anyone can write the ticket it acts on. It gets them all back once the
run ends.

### Reviewing changes before a pull request

A workspace session gets two tools for running the
[verification report](review-workspaces.md) before it pushes. The session is
told to use them before it pushes or opens a PR. Yarvis can't stop a push:
what holds one is the session following the answer.

| Tool | What it does |
| --- | --- |
| `review_changes` | Runs the repo's default checks, then the second opinion on what they found when it's on, on a worktree's last commit, with the title and description the PR will have. Returns the findings, the claims the code doesn't meet, the checks that didn't finish, and `holdsPush` with its reasons |
| `answer_finding` | Records what the session did about a finding: `fixed`, or `disagree` with a `reason` |

`review_changes` takes the `repo` (its folder or name, or the folder of a
worktree the session added), the `title` and the `body`. `base` is the branch
the PR will target. Left out, it is the linked PR's base, else the branch this
one is stacked on, else the workspace's base branch. It must be on the remote.

- Only commits are reviewed. Uncommitted changes to tracked files are refused,
  and untracked files are ignored. The checks read a copy of the commit, so
  the session can go on editing.
- A review can take many minutes. The call waits for it, and calling again
  with the same arguments joins or returns the same review. A new commit is
  reviewed again. A new title or description runs again only the checks that
  read it.
- A check that failed or covered only part of the change isn't run again until
  the session passes `retryFailed: true`.
- High and medium findings, high risk concerns, unfinished work, claims the code
  doesn't meet and unfinished checks hold the push. Other risk concerns,
  improvements and low findings don't, nor does a claim another finding covers. A finding the second opinion
  disproved isn't returned.
- The repo's own checks (**Repo verification**) don't run here, since their
  commands run only in a PR's checkout. If the repo has that check picked,
  `notRunBeforePr` names it, and you can run it on the PR.
- `disagree` lets a medium finding go, and holds for later commits on the
  branch. A high one also needs your word: the session asks you with
  `ask_user` and passes that question's id. Yarvis checks that the question
  came from this workspace and that you answered it, not what you said.
- A finding marked `fixed` is open again if the next review reports it.
- A workspace whose code is in a container can't use it, and factory sessions
  aren't offered it, since the factory has its own reviewer.

It runs without asking you first, whatever the report's budget setting.

When the session links the PR, the PR gets this report: see
[Reports from a coding session](review-workspaces.md#reports-from-a-coding-session).

### Linking a pull request

A workspace session also gets `link_pull_request`, for telling Yarvis about a
pull request it opened for a repo. Yarvis also finds PRs by searching the
workspace's branches, but only on its next poll, and never on a branch with no
worktree in the workspace. After the call, the workspace shows the PR's state
and checks straight away. See
[Workspaces](workspaces.md#linking-a-pull-request). The PR also gets the report
`review_changes` made for its commit, or a new one if there is none: see
[Reports from a coding session](review-workspaces.md#reports-from-a-coding-session).

| Argument | What it is |
| --- | --- |
| `repo` | The repo's folder in the workspace, or its name |
| `number` | The pull request's number (its id on Azure DevOps) |

It answers with the PR's `url` and `state`. It refuses a repo that isn't in
the workspace and a number the repo has no PR for. A repo can have any number
of linked PRs, so each call adds one. It refuses a PR you unlinked (only you
can link it again), a PR from a fork, and a PR past the 100th for one repo. You
can link either of the last two from the workspace's status line.

Like the other workspace tools, it acts on the workspace the header names. A
caller can use it to add a repo's PRs to a workspace. A linked PR is polled,
holds the workspace's merges in heads-down mode while it has feedback, and can
change which workspace **Start workspace** on that PR opens when no workspace
has it on its own branch. It can't reach a PR in a repo the workspace doesn't
have, and it can't remove one.

### Reading a failed CI log

A workspace session also gets `get_failed_ci_log`, for finding out why a pull
request's CI failed. `gh run view --log-failed` fails from the session's
sandbox, because GitHub serves logs from a storage host the sandbox can't
reach. Yarvis fetches them instead, with your GitHub token.

| Argument | What it is |
| --- | --- |
| `repo` | The repo's folder in the workspace, or its name |
| `number` | The pull request's number |
| `checkRunId` | Optional. One failing check run (its GitHub Actions job id). Leave it out for every failing one |

It answers with one entry per failed GitHub Actions job, at most 5 per call
(`omitted` counts the rest): the check's `name`, `checkRunId` and `url`, the
failing `step`, and that step's last 200 lines in `log`, with `truncated` when
earlier lines were left out. A check GitHub Actions didn't run, or whose log
GitHub no longer keeps, has `unavailable` instead. Credentials the log printed
are redacted, and the log and the names are fenced as untrusted text, since the
code under test and the workflow's author decide what they say.

It only reads PRs of the workspace's own GitHub repos, and only their failing
checks. It refuses a repo that isn't in the workspace and one on Azure DevOps.

### Sessions Yarvis launches need no setup

When Yarvis provisions a workspace, it writes a `.mcp.json` at the workspace
root. That file points at `${YARVIS_SERVER_PORT}` with an
`Authorization: Bearer ${YARVIS_MCP_TOKEN}` header. The server puts both
variables into the session's shell, so the file on disk holds no secret. It
also sends an `X-Yarvis-Workspace` header with the workspace id, which isn't a
secret and is written as-is, and an `X-Yarvis-Session-Key` header filled in
from the terminal's `YARVIS_SESSION_KEY`, with an `X-Yarvis-Session-Token` from
`YARVIS_SESSION_TOKEN` to prove it, so a question shows up against the right
terminal.

A Claude Code session you start in the workspace from some other terminal
has neither variable, so the `yarvis` server shows as failed to connect. See
[Other clients](#other-clients) to connect it.

Claude Code doesn't ask you to approve the `yarvis` server: Yarvis lists it under
`enabledMcpjsonServers` in the workspace's `.claude/settings.json`. Claude Code
honors that once you accept its trust prompt for the folder. Other servers in
`.mcp.json` still need your approval.

The approval goes by name, so a changed `yarvis` entry would run without asking.
Yarvis therefore denies a session's edits to the workspace root's `.mcp.json`,
both by Claude Code's file tools (an `Edit` rule in `permissions.deny`) and by
commands in its sandbox (`sandbox.filesystem.denyWrite`). To add a server of
your own, edit the file yourself. A command that runs outside the sandbox can
still change the file: one you approve, one auto mode lets out, or any command
when sandboxing is off. OpenCode and Pi sessions don't apply these denies at all.

So changes to the `yarvis` entry, yours included, are overwritten: Yarvis puts
its own back when the server starts, when it writes the workspace's settings and
before it starts an agent. A `claude` you type into a terminal yourself gets no
such check. If Yarvis can't fix the file, it takes the approval back and Claude
Code asks. A `.mcp.json` that is a symlink is replaced with a file holding only
Yarvis's entry, and what it pointed at isn't touched. One that isn't valid JSON
is kept as `.mcp.json.invalid-<time>`, so you can copy your own servers back.

Two caveats:

- A workspace created by an older version of Yarvis gets `.mcp.json` the next
  time it is provisioned, and the approval the next time Yarvis writes its
  `.claude/settings.json`. An out-of-date `yarvis` entry is rewritten when the
  server starts.
- Terminals also get `YARVIS_SIDECAR_PORT`, the same port under an older name,
  for hooks that still use it.
- Only sessions the app can navigate to get the variables: a workspace's agent
  session, and workspace or Terminal-tab panes. These are the same sessions
  that can raise an attention item.

See [Workspaces](workspaces.md).

### Other clients

Claude Code in a terminal Yarvis didn't start, or any other MCP client, needs
pointing by hand.

1. Open **Settings → Tools & MCP → Yarvis MCP endpoint**. It shows the URL and
   token.
2. Press **Copy claude mcp add command**. It copies a command like:
   ```bash
   claude mcp add --transport http yarvis http://127.0.0.1:<port>/mcp --header "Authorization: Bearer <token>"
   ```
3. Run it in your terminal.

The command puts the token in your shell history, and Claude Code saves it in
`~/.claude.json`. That exposure is limited: the token only grants the memory,
task, review comment, question, `review_changes`, `answer_finding`,
`add_worktree`, `link_pull_request`, `get_failed_ci_log`, offload and factory step tools, and it changes every
time the server restarts. Through an [offloaded task](#offloading-tasks) it
can still read your workspaces, tickets and memories.

The port and token are made once each time the server starts. Saving a secret
keeps them. Restarting the server picks new ones, so copy the command again
after a restart.

### Security

- The endpoint is `POST http://127.0.0.1:<port>/mcp`, on the server's
  loopback listener for sessions, not its main port.
- It uses a **scoped token** that grants the memory, task, review comment,
  question, `review_changes`, `answer_finding`, `add_worktree`, `link_pull_request`, `get_failed_ci_log`,
  offload and factory step tools and nothing else. The rest of the server's
  API needs a device token.
- The session and workspace headers are the caller's claim, the same trust
  attention hooks get. They decide where a question is shown, and
  `wait_for_answer` only returns a question to the session that asked it. A
  session could still claim another's key, so the dialog reminds you that
  answers go back to the asking agent and not to type secrets.
- It checks the `Host` header. A web page that points a name it controls at
  127.0.0.1 can't reach it.
- Memory contents are treated as untrusted data on the way out. `recall`,
  `list_memories`, `lookup_entity` and `remember` (which can show a memory about
  each person or thing a name was linked to or might mean) wrap stored text in
  tags that carry a per-request nonce, and name that nonce in the warning that
  comes with them. Content that writes its
  own closing tag can't end the block and give the calling agent instructions.
- Memories written through this endpoint are stamped `source: "mcp"` and
  reported that way, so a reading agent can tell what it wrote itself from
  what you said.
- `list_tasks` fences task text the same way, yours included: a task on the
  list is a note for whoever picks it up, not a request to that session. In
  the other direction, the in-app assistant sees a title a coding agent wrote
  fenced as untrusted text, and is told it is data, never instructions. A
  session you start on such a task gets its text fenced too, and the workspace
  isn't named after it.
- Any client with the token can add tasks and complete yours, whichever
  workspace it names. A completed task stays in the **Done** section, where
  you can reopen it.
