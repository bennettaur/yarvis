# The assistant

The Yarvis assistant is the chat agent at the center of the app. It knows your
projects and their priorities. It keeps your task list and a log of what you
actually did. It can start work in a workspace and hand follow-ups to the
Claude Code sessions running there. Tell it what matters this week, then keep
asking it where you are and what's next.

You can talk to it from five places, and they all reach the same agent and the
same memory:

- the **Chat** tab (Cmd+1),
- **Omni Chat**, the overlay you summon from anywhere with Control+Shift+Space
  (see [Chat and Omni Chat](quick-chat.md)),
- your voice (see [Voice](voice.md)),
- Telegram (see [Telegram](telegram.md)),
- Chrome's side panel, beside the page you're on (see [Browser](browser.md)).

## Set up

The assistant works as soon as you have a database and an LLM provider (see
[Getting started](../getting-started.md)). It gets much more useful with:

1. **A GitHub token** (Settings → Credentials). It powers PR lists, review
   requests and "what's waiting on me".
2. **Your repos** under Settings → Repositories, so it can start workspaces. The assistant can also add a repo for you when you name one it does not know. Each repo can also carry [playbooks](workspaces.md#repo-playbooks), your own instructions for shipping a PR, from CI and review to deploying and reverting, which the assistant follows.
3. **JIRA**, if your tickets live there (see
   [Issues and tasks](issues-and-tasks.md)).
4. **Google Calendar**, so it can plan around your meetings (see
   [Calendar and alarms](calendar-and-alarms.md)).
5. **Good embeddings** (a Gemini key, or Settings → Embeddings), so it can
   find old memories by meaning. See
   [Configuration](../configuration.md#embeddings).
6. **The transcript digest** (Settings → Assistant). It is off by default.
   Turn it on and pick which Claude Code project directories it may read, or
   all Yarvis workspaces, so the assistant learns what happened in your coding
   sessions. See
   [What it can see](#what-it-can-see).

## A week with the assistant

### Monday: set the priorities

Start the week by telling it what matters, in plain words. For example:

> This week is about shipping the billing migration. PROJ-412 and PROJ-415 are
> urgent, PROJ-420 is nice to have. I also need to review Sam's auth PR before
> Wednesday, and I want the flaky test fixed by Friday.

From a message like that, the assistant:

- creates or updates a **project** ("billing migration"), sets its **focus**
  for the week, and tracks each ticket with the **priority** you gave it,
- adds **tasks** to your list: weekly ones for end-of-week goals, daily ones
  for today,
- saves the story around it (why, who, deadlines) to **memory**,
- puts anything *it* promised to do ("check Sam's PR before Wednesday") on the
  same list as **its own** task, so the promise outlives the conversation.

You can see all of this under **Memory → Projects** and **Tasks**, where the
**Yarvis** button shows its own.

For a project with a lot of tickets, ask it to reconcile the project against
JIRA. It hands that to the `project-manager` specialist (a smaller agent with
its own tools; see [Specialists](#specialists)), which reads the tickets and
reports what changed.

### Starting work

Ask it to start something, and it sets up a workspace and puts an agent on it:

> Start work on PROJ-412 in the billing-api repo.

It can also start work in a repo that is not in Yarvis yet:

> Start a workspace for `acme/billing-api`.

The assistant checks that the repo exists, adds it to Settings → Repositories,
and then creates the workspace. The `owner/repo` form uses SSH. To use HTTPS,
paste the HTTPS URL. Set the repo's setup and run scripts in Settings yourself.
The assistant cannot set them.

The assistant creates a [workspace](workspaces.md) with a fresh worktree and
writes the ticket into `.yarvis/brief.md`. Then it launches a Claude Code
session told to read the brief and make a first pass. For JIRA and GitHub
issues it also assigns the ticket to you and marks it in progress. It tells you
the name of the session it started.

You can do the same thing yourself with **Start work** on an issue or task.

### During the week: where was I, and what's next?

These are the questions it is built to answer:

- **"Where did we leave off?"** It recalls the day and session summaries,
  checks the activity log for anything more recent, and reads its own todos and
  your open tasks.
- **"What should I work on next?"** It ranks what's waiting on you: reviews
  you started and never finished, reviews [review prep](review-workspaces.md#review-prep)
  got ready that you haven't opened, heads-down questions waiting on your
  answer, reviews requested of you, live workspaces, tickets in progress, your
  open PRs, tasks overdue or in progress and its own todos. It explains why each one is
  on the list. If you've done little reviewing this week, it moves reviews up.
- **"What's hanging?"** It lists everything left open, across GitHub, Azure
  DevOps, JIRA and your workspaces. A PR's ticket, task and workspace are listed
  with it, as in the [In progress list](workspaces.md#in-progress), and it says
  so when a source couldn't be read. **Settings → Work in progress** doesn't
  limit it, apart from the label filter, which it uses too.
- **"Give me a plan for today."** It hands this to the `planner` specialist.
  The planner reads your projects and their priorities along with everything
  waiting on you, and comes back with three suggestions, each with a first
  step.

The "what next" ranking doesn't read your project priorities on its own. If
you want priorities to count, ask for a plan, or say "check my project
priorities" in the same message.

Turn a suggestion down ("not that one this week") and it records the
dismissal, so the suggestion stops coming back. A dismissal can expire after a
few days.

### Reminders about stalled work

Some of that list is work you started and then left. Yarvis reminds you about
it in the attention stream, with how long it has been waiting and a link back
to where you left off:

- **A review you started is unfinished**: someone else's open PR you opened
  in Yarvis (on the PRs tab or in a review workspace) and have never
  commented on, approved or requested changes on. The wait counts from the
  last time you opened it, and only looks back as far as the reviewing list
  does (**Settings → PR review**). This needs a GitHub token, and covers GitHub
  PRs only.
- **A prepared review is waiting on you**: a PR review prep finished for you
  (ready, failed, or waiting on your go-ahead for its checks), whose workspace
  you haven't opened since.
- **Heads down is still waiting on you**: a heads-down question or approval
  nobody has answered.

The wait before the first reminder depends on the item's category: 24 hours
for reviews, 48 for build work, 8 for Slack and 24 for everything else (a
heads-down question takes its work stream's category). Each later reminder
waits three times as long as the gap before it, and there are at most three.
Coming back to the item (opening the PR again, say) settles the reminder and
starts the wait over. Reminders only go out in your heads-down
[working hours](heads-down.md) (any time, if you've cleared them), whether or
not heads-down mode is on.

Dismiss a reminder and that item gets no more. Telling the assistant you're
not doing it ("drop that review") records a dismissal, which stops the
reminders and takes it off the "what next" list too. The waits, and turning
reminders off, are under `stalledWork` in `~/.yarvis/settings.json` (see
[Configuration](../configuration.md)).

### Steering running work

The assistant can act on your workspaces in bulk:

- **"Merge main into all my open PRs."** It fetches and merges each
  workspace's base branch, pushes, and tells you per workspace what merged, what
  it skipped and what conflicted. A conflicted merge is left in the worktree,
  unpushed.
- **"Tell the billing-api session to resolve the conflicts and commit."** It
  types that instruction into the workspace's running Claude Code session.
  Yarvis can only confirm the text was delivered, not that the work got done,
  and it says so.
- **"Compact the billing-api session."** It runs `/compact` there. Other slash
  commands and skills run only once you've allowed them in Settings (see
  [Running a slash command in a session](workspaces.md#running-a-slash-command-in-a-session)).
- **"Walk me through bennettaur/yarvis#612"** or **"Verify that PR."** It
  starts a [guided review](pr-review.md#take-a-guided-review) or a
  [verification report](review-workspaces.md#verification-report) in the
  background, and the attention bell tells you when it's ready. See
  [Start a review or report from the assistant](pr-review.md#start-a-review-or-report-from-the-assistant).
- **"What's the state of the billing-api workspace?"** It reports each repo's
  main PR, and any others the repo has (stack layers, earlier PRs on the
  branch, ones linked by number), with checks, mergeability and review verdict
  from the last poll (refreshed every minute).
- **"Who's reviewing the billing-api PR, and which check failed?"** It asks
  GitHub or Azure DevOps for the PR's reviewers (people and teams) and where
  each stands, and for each check with its result and link.
- **"Which of my sessions are waiting on me?"** It lists each workspace's
  pending attention items: a permission prompt, a session idle at its prompt,
  or one that finished its turn.
- **"What was I doing in my workspaces?"** For each active workspace, or the
  one you name, it reports when you last had it open in Yarvis and when its
  Claude Code session last did anything. It also gives a short recap of what
  you last asked the session and where it got to. A small model writes the
  recap from the session's latest prompts and reply, using the low complexity
  tier, so check the details.
- **"Archive the billing-api workspace."** It stops the session, removes the
  worktrees, and completes any linked task. If there are uncommitted changes,
  it asks before throwing them away. Like the archive dialog, it also closes
  the workspace's linked issues that aren't done yet. Say which ones to leave
  open ("archive it but keep WID-12 open") and it skips those.

### Scheduled tasks

The assistant can leave itself a **scheduled task**: a prompt it runs later in
the same chat. It schedules one on its own when you asked to be told about
something, or when it fits what you said you're working on. Otherwise it offers
first. It always tells you what it scheduled and when. It uses them to come
back to something at a useful time:

- **Checking on progress.** Tell it you're trying to get all your PRs
  mergeable, and it can look again in an hour and tell you which ones still
  aren't.
- **Checking in.** Set your goals on Monday, and it can check in mid-week on
  how they're going.
- **Watching something slow.** Ask "let me know when CI on the billing-api PR
  goes green." It checks right away, and if CI is still running it schedules a
  task to look again. A run that finds it still running schedules the next one
  quietly; you hear about it when there is something to say.

When a task runs and has something for you, it posts in the chat it came from
and rings the attention bell. The item's title names the task, and its text is
the start of what the assistant found. Click it to open that chat in its tab on the
Chat tab, or in a new tab, reloading it if it was already open. A task the [heads-down](heads-down.md) loop
scheduled opens the **Heads down** page instead, since its passes run in chats
you don't see.
With always-on, a heads-down pass can schedule a
[wake-up](heads-down.md#coming-back-later) instead: at that time a full
heads-down pass runs with the reminder, rather than a read-only turn, and the
bell doesn't ring for it. Only a pass can schedule one, never a scheduled task.

- Task messages show in the chat as **Yarvis · scheduled task**, with the
  prompt folded away like a tool call, so you can tell them from what you
  typed. Open it to read the prompt the assistant wrote for itself.
- A task runs with nobody watching, so it only gets tools that read: it can
  look things up, report and schedule another task. It can't write tasks or
  memories, start sessions, read your browser tabs, or use MCP tools. If you
  want something done when it runs, ask once you've read what it found.
  Resending its message doesn't make it yours: Yarvis's own tools stay limited to
  reading, and any MCP tool asks first.
- A task can be up to two weeks out. A chat can have 5 tasks waiting at once.
  A chain of tasks watching the same thing re-checks at most every 5 minutes
  and stops after 24 runs. Ask "what
  have you scheduled?" to list them, or "cancel the CI check" to cancel one.
  The [Automations](scheduled-jobs.md) tab lists every chat's, each with a ✕ to
  cancel it.
- If a task fails to run (for example, the model is unavailable or it times out
  after 5 minutes), the bell tells you so. It also tells you when a chain stops
  after 24 runs.
- Tasks report in the app, not in Telegram, even when you asked for one from
  Telegram.
- For a condition that could take days, such as "tell me when Alex merges his
  PRs", the assistant sets up a [watch](heads-down.md#watches) instead, which
  heads-down mode checks.

### Friday: what did I get done?

Ask "what did I get done this week?" The assistant gathers the week's
activity, the reviews you gave, your PRs and their state, the tasks you
finished, the workspaces you archived and what is still in progress, then
writes it up with each PR named. It works well for status updates and brag docs.

## What it keeps track of

| Thing | What it is | Where you see it |
| --- | --- | --- |
| **Your tasks** | What *you* intend to do, scoped to today or this week | Tasks tab |
| **Its own tasks** (its todos) | What the *assistant* has promised to do, with a progress log | Tasks tab, under **Yarvis** |
| **Artifacts** | Markdown documents and diagrams the assistant wrote and can read back, such as a morning brief, a report, an architecture sketch, or a scratchpad it adds to over time | Beside the chat, from a link in a reply; Memory → Artifacts |
| **Work streams** | Threads of work the assistant is pushing forward, such as a ticket to ship or a message to answer, each with its tickets, workspaces, PRs and messages, what it's waiting on, and the assistant's notes | Heads down page |
| **Projects** | A status, a focus for the week, and tracked tickets with priorities (urgent, high, medium, low) | Memory → Projects |
| **Memories** | Durable facts, typed by kind | Memory → Memories |
| **Activity log** | A record of what you did in the app | Memory → Activity |

They share one list, and each task has an owner: you, or the assistant. The
Tasks tab starts on yours, and recaps and rollover leave its own out, so its
bookkeeping doesn't fill up your plan. See
[Tasks](issues-and-tasks.md#tasks).

### Artifacts

Ask the assistant to write something up, like "put together my morning brief",
and it saves the result as an artifact rather than only replying in the chat.
It can read an artifact back later and add to it, so it also uses them as
scratchpads: notes it builds up over a heads-down run, or a list it keeps
across conversations. A job on the Automations tab can write one too, so a
weekday-morning job can leave a fresh brief waiting for you. A task the
assistant schedules for itself in a chat can only read them.

A heads-down pass or a specialist (which is what a scheduled job runs) can add
to the end of an artifact you asked for in a chat, but can't rewrite, rename or
delete it, and can't grow it past 50,000 characters, so you always have room to
add to it. They can rewrite and delete artifacts they created themselves, and
you can still have any artifact rewritten or deleted from a chat.

Those runs may be working from a ticket or message someone else wrote, so their
artifacts are marked untrusted. So is anything written in a chat turn after it
read a web page, your browsing history or an untrusted artifact, and anything written from the Chrome
side panel, whose messages carry the open tab's text. Once a chat turn reads an
untrusted artifact, actions that can't be undone, rewriting a document among
them, ask for your approval for the rest of that turn, as they do after reading
a web page. Listing artifacts counts as reading the untrusted ones' titles, so
once heads-down mode or a specialist has written one, most turns that use
artifacts will ask. Spoken turns always ask before rewriting a document. Like page
text, what an artifact says isn't replayed into later turns, and an untrusted
artifact's title stays out of the activity log.

An artifact written after your signed-in browser or your browsing history was
read, in a chat or a [research run](#deep-research), is remembered as such.
Reading it turns [web search](#searching-the-web) off for that chat, so nothing
it quotes can end up in a query. Its title is left out of the list the assistant
sees until it opens the artifact.

Only reading the web (a page, search results or a research report), your
browsing history, an untrusted artifact or a workspace session's reply, or
writing from the side panel, marks a chat turn's artifacts untrusted. Text a typed chat turn reads
from your browser tabs, a ticket, a pull request or an MCP tool doesn't, so an
artifact written from it is shown as trusted. The same limit already applies to
the approvals within that turn.

When the assistant creates or changes an artifact, it links to it in its
reply. Click the link and the artifact opens beside the conversation, in the
Chat tab or the Omni Chat overlay, so you can read it while you keep talking.
Drag the divider to resize it; ✕ closes it. The pane follows the artifact as it
changes, so you can watch the assistant write it. A link somewhere other than a
chat, or **Open beside chat** in Memory → Artifacts, opens it beside the
current chat on the Chat tab. An untrusted artifact's links open where they say rather
than inside Yarvis.

In the Android app, the artifact opens over the chat's messages, and you can keep
typing below it. ✕ or Back closes it. Tap a tool call that wrote or read an
artifact and **Open artifact** opens it too. **Open beside chat** on an artifact
opened from **More → Artifacts** shows it with the chat open on the Chat tab, or
with a new one. A web link in an untrusted artifact shows its full address and
asks before it opens. In a reply or a trusted artifact, a link to one of Yarvis's
pages works for the pages the app has, and does nothing for the others, such as
Settings.

Ask for a diagram ("sketch how the checkout services talk to each other") and
the assistant draws one in Excalidraw: boxes, ellipses, diamonds, free text,
arrows, lines and frames, with Excalidraw's own styling. It writes Excalidraw
elements directly and places them itself. An arrow joined to two boxes follows
them when they move. Ask it to change the diagram and it edits it in place,
element by element, and the open pane redraws with each change. After every
change the assistant gets back where everything ended up and what looks wrong,
such as boxes that overlap, labels that don't fit or arrows that cross a box,
so it can tidy its own drawing. The view follows the drawing until you pan or
zoom it yourself. Diagrams are view-only: you can pan, zoom and save one as an
image, but only the assistant edits them. Text is drawn in Helvetica, since
the app can't load Excalidraw's hand-drawn font. The Android app draws diagrams
itself, with clean lines and flat fills, and can't save one as an image.

Changing a diagram never asks for approval, spoken turns included, so you can
talk it into shape while you watch. Yarvis doesn't keep the earlier
version, so ask for a new diagram if you want to keep the old one. Deleting a
diagram still asks when deleting any artifact would.

A heads-down pass or specialist can only add to a diagram you asked for in a
chat. Adding can still make a diagram misleading without changing what is there: a
new box can be drawn over yours, and a new arrow can join two of your boxes
with a label of its own. Nothing already drawn is changed or lost, and what a
pass or specialist adds marks the diagram as written by an agent. In Memory → Artifacts a diagram shows only a note; use
**Open beside chat** to see it. A diagram can have up to 600 elements.

Open **Memory → Artifacts** to find them later. Each one shows where it came
from (a chat, heads-down mode, or a specialist or job) and whether it's
untrusted. Delete one with its ✕, or tick several (or all) and delete them
together; deleting can't be undone. In the Android app they are under **More →
Artifacts**, where a diagram opens like any other and deleting one asks first. Only the assistant edits them. Each one is
capped at 100,000 characters.

The pane hears about changes from the app instance it's running in. If you run
a second instance against the same database, a change the other one makes
shows up the next time you open the artifact.

### Memory kinds

Every memory has a kind, and the assistant narrows its searches by kind:

- `fact`, `preference`, `project`, `decision`: things you told it, or that it
  learned.
- `agent-feedback`: how you want agents to behave. It comes from what you tell
  the assistant, and from the transcript digest. The assistant is told to look
  these up once for each kind of work in a chat, such as writing something up
  or filing a ticket. A [heads-down pass](heads-down.md) is told to do so once,
  before the first ticket, artifact or message to other people it writes. They
  only shape how the work is done: they never supply a link or a recipient, and
  what you say and the rules about asking you first win over them.
- `note`: quick jot-downs (Memory → Quick note, or "note that…"). These feed
  the daily and weekly recaps.
- `doc`: documents you ingested from a URL or pasted text.
- `activity-summary`, `session-summary`, `day-summary`: written only by the
  background jobs, never by a chat turn.

Suggestions you turn down are kept in a separate list, not as memories, so
they can be matched exactly.

When a fact changes, the assistant corrects the memory instead of storing a
contradiction. The old version stays for the record but drops out of search.
The [decision model](#uses-you-can-try-first) can help it notice.

### Decisions it learns from you

When the assistant has to ask you to choose, such as which channel to ask for
a review in or which approach to take, it first checks how you answered the
same question before:

- **You answered it in the same situation before.** It goes with your most
  recent answer instead of asking, and tells you it did, so you can overrule
  it.
- **You gave the same answer in at least three related situations.** It goes
  with that answer too.
- **Otherwise it asks.** That covers no past answer, too few, or past answers
  that disagree.

Each answer you give is saved as a `decision` memory, with the situation, the
question and your answer, so it has more to go on next time. Only a reply you
sent after it asked is saved, never something it read in a ticket or a page.
When you overrule a choice it made, that is saved too. In the same situation
your newest answer wins from then on. In related situations a change of mind
means your answers now disagree, so it asks again. An answer that only holds
for a while ("don't tag Sam this week") gets a window like any other memory,
and stops counting once it expires. To make it forget an answer, find it under
Memory → Memories and delete it. Changing your mind is done by answering
again: it won't edit a saved answer.

It only does this for choices, not for facts only you know, like a date or a
name. A past answer never stands in for your go-ahead on an action that needs
it, like starting work on a ticket or archiving a workspace: it asks about
those every time. On a spoken turn, saving an answer shows the approval prompt
first, so a misheard "yes" isn't kept.

### People and things memories name

When the assistant or a Claude Code session saves a memory, it can also list who
and what the memory names: a person, organization, project, repo, app (a website
or service counts too), feature, ticket or document (a spec, page or design).
Quick notes aren't linked this way. Ask "what do we know about Samantha?" or
"what is ABC-123 about?" and the assistant looks the name up, with its newest
memories and the other people and things those name.

- A name can come with a ticket key, an `owner/name` repo or a link. Yarvis
  matches on that before the name. It never opens the link, and it stores it
  without any sign-in details, query string or fragment, since those can hold a
  secret. The memory's own text is saved as written.
- A name is linked by itself only when it can mean one thing. When two people
  are called Sam, or a new "Atlas" is an app and the one Yarvis knows is a
  project, the name stays unlinked. In chat, the assistant gets the possible
  matches, and picks one, makes a new one or asks you. A Claude Code session
  can't settle it, and a fact [saved for you](#decision-specialists) doesn't ask.
  To settle one of those, look the name up in chat and say which one it is.
- Close names, such as Sam and Samantha, are suggested but never joined. In chat,
  the assistant can save a memory under a new name for someone it already knows.
  A Claude Code session can do that only by giving the same ticket key, repo or
  link; otherwise its new name stays unlinked.
- If a name is linked to the wrong person or thing, tell the assistant in chat,
  and it moves that memory's name to the right one.
- Memories saved without a list, older ones included, aren't linked. A lookup
  still shows the ones that hold the name, marked as not linked.
- Forgetting a memory also forgets any name only that memory used.

A correction keeps what the old memory named, unless it lists its own.

### When a memory holds

Some facts only hold for a while. Tell the assistant "GitHub is down" and it
stores that as valid for a short window, an hour say, rather than forever. Once
the window passes, the memory is marked **expired**. It still comes up in
search, ranked below current memories, so the assistant knows the claim exists
but treats it as possibly out of date. When an expired memory bears on what you
asked, the assistant re-checks it with a read-only tool it already has, then
either confirms it (the memory gets a fresh window) or corrects it. If the only
evidence is someone else's text, such as an issue comment, it tells you what it
found and asks before correcting. If it can't check, it tells you the memory
may be out of date.

A memory can also start in the future ("I'm on vacation from the 20th"). Until
then it shows as **upcoming**. You can ask what held at a past time ("what was
the state of the events project on the 3rd?"), and the assistant searches
memory as of that moment, including memories corrected since. That means a
corrected memory can still come back for a question about the past; to get rid
of one for good, ask the assistant to forget it. Day summaries and activity
summaries count as holding from the start of the period they describe.

### How memory search ranks

Search looks for memories that mean something close to your question, and for
ones that hold its words. The words matter most for names and ticket keys: "what
do I know about Samantha" finds the memories that name Samantha, even when their
meaning isn't close to the question. Rare words count for more than common ones,
and words like "what" and "about" don't count. Case doesn't matter, but the word
has to be the same: "Sam" doesn't find "Samantha" this way. A name that is also
one of those filler words, such as Will, is only found by meaning.

Search also favours memories that were written or confirmed recently. A memory
nobody has confirmed in a long time ranks a little lower than an equally good
match that is fresh, but it never drops out. How fast that happens depends on
the kind: activity summaries fade within weeks, preferences and decisions over
years. Each confirmation slows it down. Memory → Memories shows a memory's
window and whether it has expired. Hover over a search result's match score to
see how much comes from the meaning, how much from matching words, and how much
from how long it has gone unconfirmed.

### The activity log

Yarvis records meaningful actions as events. Examples:

- a PR viewed, approved, commented on or merged,
- an issue, JIRA ticket or Azure Boards work item created, edited or commented
  on,
- work started on a ticket,
- a workspace created, a repo added to it, its session started, synced or archived,
- a workspace viewed: on screen, with the Yarvis window focused, for 3 seconds
  or more. Recorded at most once every 15 minutes per tab kind (agent, shell,
  other),
- tasks created and completed,
- calendar events booked,
- the assistant's own todos and projects.

Otherwise, clicking around the UI is not an event. Workspace views stay out of the
4-hour and daily summaries. The log mostly records what you do *in Yarvis*. The
one exception is review verdicts: approvals and change requests you give on
github.com are copied in every hour by the GitHub review sync (source
`github-sync`). Comments you leave on github.com still don't show up.

Browse and search it under **Memory → Activity**. Besides the search box and
the type filter, you can limit it to a date and time range with **From** and
**To**, in your own time zone. Each end includes the whole minute you pick, and
either one can be left empty. **Today**, **Yesterday** and **Last 7 days** (today
and the six days before it) fill in both, and **Clear** drops the range. The
assistant can search an exact date range too.

## What it can see

The assistant sees your work through the activity log, the PR poller and
memory. It does not watch your terminals. When you ask about a workspace, it
can read the end of that workspace's latest Claude Code transcript.

**It sees right away:**

- your tasks, projects, todos and memories,
- the activity log, as events happen,
- when you last had each workspace open,
- each workspace PR's state, checks, mergeability and review verdict (polled
  every minute),
- which workspace sessions are waiting on you, from the attention bell,
- live GitHub searches: your PRs and review requests,
- anything a Claude Code session saved to Yarvis memory.

**It sees after the background jobs run:**

- approvals and change requests you gave on github.com (within an hour),
- what happened inside a Claude Code session, if you turned on the
  transcript digest,
- summaries of each 4-hour window and each day.

**It can't see:**

- terminal output. It reads a session's transcript only when you ask about
  that workspace, and then only the latest prompts and reply,
- whether an instruction it sent was carried out,
- the attention bell (a session waiting on a prompt),
- comments you left on github.com or dev.azure.com rather than in Yarvis.

Two ways to close the gap during the day:

- **Have your Claude Code sessions write to Yarvis memory.** Every workspace
  session is connected to Yarvis's MCP endpoint, which offers `remember` and
  `take_note`. Ask the session to "note in Yarvis what you did and what's
  left", and the assistant can recall it immediately. See [MCP](mcp.md).
- **Turn on the transcript digest.** Each night it summarizes new and grown
  sessions from what you allowed (project directories you pick, or all Yarvis
  workspaces) into `session-summary` memories: what was worked on, the decisions made, and any feedback about
  how an agent should behave.

The digest is off by default for a reason. Transcripts often hold pasted
secrets and other people's data, and summarizing them sends them to your LLM
provider. The summaries are then stored as memories, which Claude Code
sessions (over MCP) and the Telegram bot can read back. Only allow
directories you're comfortable with. **All Yarvis workspaces, including new
ones** also covers every workspace you create later, without asking again. See
[Scheduled jobs](scheduled-jobs.md#the-transcript-digest) for what it leaves
out.

Asking about a workspace's activity is separate from the digest and doesn't
need it turned on. When you ask, the assistant sends that workspace's latest
few prompts and the end of the agent's reply to the low complexity tier's
model to write the recap, with credential-shaped strings such as API keys and
tokens removed first. The recap isn't saved as a memory. It's kept in memory
only until the session moves on. **Draft ticket** in a workspace's
[Link work dialog](workspaces.md#linking-work) makes the same recap when the
workspace has one repo, then sends it to the medium complexity tier's model with
the rest of what the draft is written from.

## What it asks before doing

Some actions pause and ask you in the approval bar above the message box (press
**A** to approve, **D** to deny). The bar shows what the assistant says it is
calling the tool for: it has to give a one-sentence reason with every call that
needs your approval. It's the assistant's own account, so check it against what
you asked. A message to a workspace's session also shows the workspace's title,
which Yarvis looks up itself, or its id if there is no such workspace.

If your answer can't be sent, the call is asked again and the chat shows an
error. A call nobody answers within five minutes counts as denied, and
answering it after that tells you it had timed out.

If you leave the chat while a call waits, for another page or by closing Omni
Chat, the same bar floats in the bottom right of the page you're on until you
answer it or go back. The floating copy doesn't take **A** and **D**, since
your keys there are meant for the page you're on. On the Agent Field page it's
[a prompt in the field](agent-field.md#answer-agents-from-the-field) instead.

- **Booking a calendar event** asks every time.
- **Registering a repo** asks every time. Later tools clone the repo and run
  its code, and a repo name can come from an issue or a look-alike name. Check
  the exact repo before you approve.
- **Filing an issue on Yarvis itself** asks every time. The Yarvis repo is
  public, so read the title and body before you approve.
- **Going heads down** asks every time, since it starts a loop that keeps
  acting on its own until you stop it. So do resuming it after a pause and
  changing when it stops, which keep that loop going. See
  [Heads-down mode](heads-down.md) for what it may do without asking.
- **Saving a heads-down routine**, or turning one on or off, asks every time,
  since every later pass follows the routine as your own words. Read the body
  before you approve.
- **Creating a specialist** asks every time, since every later run of it
  follows the prompt you approve. Read all of it first.
- **MCP tools** ask unless you allowed them in chat, in the Tool manager or on
  the approval bar, or confirmed them as read on a server you trust (see
  [Risk and trust](mcp.md#risk-and-trust)).
- **Reading a web page** asks when the link isn't one you typed in the
  conversation, such as a link the assistant found on a page. A link can carry
  data out in its address, so you see the exact URL first.
- **Searching the web** asks every time, and shows the queries. They go to an
  outside search service. A research run doesn't ask for each search, see
  [Deep research](#deep-research).
- **Handing work to a specialist** asks when it could read your signed-in
  browser. It also asks when the task holds a link you didn't type and the
  specialist would open it on its own, as `deep-researcher` does.
- **After it reads the web** (a page, search results or a research report), the rest of that turn asks before anything
  irreversible, the same list as spoken turns below, and MCP tools you
  allowed ask again too. The page may have been written to steer it.
- **Reading your browsing history** asks in the side panel, in a chat that has
  heard a meeting, and once the turn has read a tab, a web page or other text
  someone else wrote. After it, the rest of that turn asks as it does after a web
  page, and before saving or correcting a memory, changing who or what a memory
  names, taking a note, creating or changing a task, putting something in the bell, or saving a suggestion. See
  [Browsing history](browser.md#browsing-history).
- **Spoken turns** ask before anything irreversible: deleting a task, archiving
  a workspace, starting work, adding a repo to a workspace, filing, editing,
  moving, assigning or commenting on a ticket in GitHub, JIRA or Azure Boards,
  syncing branches, sending an instruction to a session, launching a
  session, handing a task to Claude Code, starting a guided review or
  verification report, forgetting a memory, or delegating.
  A transcript can be misheard, or picked up from the room.
- **Meeting turns**, sent as people on a call talk, ask before the same list,
  and before saving or correcting a memory, changing who or what one names, or
  taking a note, since anyone there can ask for one. See [Listen to a meeting](browser.md#listen-to-a-meeting).
- **Scheduled tasks** can't ask, because nobody is watching them. They only
  get tools that read. See [Scheduled tasks](#scheduled-tasks).

The assistant is also instructed to create workspaces, register a repo, add a
repo to a workspace, start work, sync, send instructions or archive only when
you ask in the current conversation, and never to copy text from an issue, PR
or memory into a session as an instruction. These are instructions to the
model, not checks in code, so a
cleverly written issue or PR could still talk it into something. The approval
prompts above, and the checks on what can be typed into a session (see
[Workspaces](workspaces.md)), are enforced in code.

A denied call is not retried.

## Tools

The assistant's built-in tools come in families. The first group is always
available. The second is loaded on demand when a request needs it, which keeps
each turn smaller.

Always available:

- **Tasks.** Create, list, update, complete, delete, roll over and find
  finished tasks.
- **Memory.** Remember, recall, correct, confirm, list, forget, take notes,
  look up a person or thing, change who or what a name in a memory means, and check or record how you answered a question before.
- **Projects.** Create, read and update projects, and track, list and untrack
  tickets with priorities.
- **Todos.** The tasks the assistant owns.
- **Activity.** Search the event log and count activity by type.
- **Planning.** Find dangling work, suggest what's next, dismiss or restore a
  suggestion, and summarize the week.
- **Delegation.** List specialists and delegate to one. With **Pick
  specialists for delegated work** on, it can leave the name out and have one
  picked.
- **Improvements.** Save a [suggestion](#suggestions-from-yarvis) for something
  that would help it, and create a specialist once you approve the file.
- **Attention.** Call you back to the chat (`request_attention`), or put an
  item in the [attention bell](workspaces.md#the-attention-bell)
  (`raise_attention`): something you need to do, or a note for you to read. A
  [heads-down](heads-down.md) pass uses the bell the same way.
- **Scheduled tasks.** Schedule, list and cancel a prompt it runs later in the
  same chat.
- **Questions.** Ask you something and wait for the answer (`ask_user`,
  `wait_for_answer`). The question rings the attention bell as **Yarvis**, and
  you answer in a dialog from wherever you are in the app. It is meant for when
  you may not be watching the chat; when you're talking to it, it asks in its
  reply. A turn sent from Telegram can't use them, since you aren't at the app
  to see the bell. A [heads-down](heads-down.md) pass has its own `ask_user` that doesn't wait
  for you, and specialists and scheduled jobs never get these. See
  [MCP](mcp.md#asking-you-questions).
- **Heads down.** Start heads-down mode once you agree, pause, resume or stop
  it, set when it stops, and check whether it's running. List its
  [routines](heads-down.md#routines), and write one or turn one on or off once
  you approve.

Loaded on demand:

- **Workspaces.** List and add repos and issues, start work, create and start
  sessions (including a scratch session with no repo), add a repo to a
  workspace, check status, sync with base, send instructions, archive.
- **JIRA.** Search, read, create, edit, move to another status, assign, comment
  on, and start work on a ticket.
- **GitHub issues.** Read, open, edit (title, body, open or closed, labels,
  assignees) and comment on an issue in a registered repo.
  Separately, file an issue on Yarvis itself when one of its tools misbehaves
  or you ask for a change to the app.
- **Azure Boards.** Search with WIQL or title words, read a work item with its
  links (parent, children, what blocks it), list a project's work item types,
  create one, edit its title,
  description, tags or state, assign it to you or unassign it, and comment.
- **Work streams.** Track a thread of work, link its tickets, workspaces, PRs,
  messages and review requests, mark what it's waiting on, and find the stream
  something belongs to.
- **PR review.** List your guided reviews, search the notes you took while
  reviewing, and start a guided review or a verification report on a PR.
- **Calendar.** List events and create one.
- **Alarms.** List your alarms, set one for a time or for a calendar meeting,
  and cancel one. In heads-down mode it can only set meeting alarms, and can't
  cancel any.
- **Web.** Read a public web page you link to, and search the web.
- **Browsing history.** Look up the pages you viewed in Chrome, once you turn
  [recording](browser.md#browsing-history) on. Only in the app and the side panel.
- **Claude Code tasks.** Hand a self-contained task to Claude Code without
  starting a workspace, and check on it. See
  [Handing a task to Claude Code](#handing-a-task-to-claude-code).
- **Help.** Search and read Yarvis's own user docs, and check which parts of
  the app are configured (yes or no only, never a secret's value).

The full list, with each tool's policy, is in **Settings → Tools & MCP → Tool
Manager**.

### Code mode (experimental)

Some questions take many tool calls, such as "which of my projects have no open
task?". With code mode on, the assistant can answer one with a single short
Python program that calls its tools, instead of a call for each step. Only what
the program returns goes into the chat, so long lists don't fill it.

It is off by default, and works only when the server runs on a Mac. To turn it
on:

1. On that Mac, run `uv tool install pydantic-monty-runtime==1.7.0`. This
   installs [Monty](https://github.com/pydantic/monty), the small Python that
   runs the programs. Yarvis needs exactly this version. It looks for `monty` in
   `~/.local/bin`, where `uv` puts it, then on the server's `PATH`.
2. Tick **Let the assistant run short programs** in **Settings → Assistant →
   Code mode**. If Monty is missing or is another version, the switch stays off
   and says so.

A program can only read, and only your own data: tasks, todos, projects, work
streams, alarms, scheduled tasks and activity counts. A tool you disabled, or
one that wasn't loaded when you sent the message, isn't available to it. Work
stream and alarm tools are loaded on demand, so they often aren't. Each program
runs in a process of its own that macOS keeps away from your files and the
network, with at most 256 MB of memory and 30 seconds of running time. It can
return and print up to 64,000 bytes each and make about 400 calls, of which four
run at once. If a call inside it isn't allowed, the whole program stops.

Only messages you type, in the app or on Telegram, can use it. Spoken, side
panel and meeting messages,
scheduled tasks and heads-down mode can't. The assistant still has its normal
tools beside it. In the chat, a program shows as one `run_code` call: click it
to see the code, how often it called each tool and what came back. Long ones are
cut short there.

### Reading web pages

Paste a link and ask the assistant to read, summarize or answer questions
about it. It fetches the page as a logged-out visitor would: no cookies, no
sign-in, and nothing on your local network. For a page behind a login, open it
in Chrome and use the [browser](browser.md) tools instead. It reads web pages
and plain text, not PDFs or images, and returns about the first 20,000
characters of a long page. What it reads goes into the chat like any other
tool result, so it reaches your LLM provider and stays in the chat history.

A web page can carry text written for an AI rather than for you, such as an
instruction tucked into a hidden block. Before the assistant sees a page,
Yarvis:

- removes elements a browser wouldn't show: `hidden`, `aria-hidden`, closed
  dialogs, common hiding classes like `sr-only`, and inline styles such as
  `display: none`, zero font size, zero opacity or off-screen positions,
- removes HTML comments from Markdown and plain-text pages,
- removes characters that render as nothing, such as zero-width spaces,
  direction overrides and Unicode tag characters,
- flags text that looks like instructions to an AI, whether it was visible or
  hidden, and the assistant tells you when a page tried this,
- marks the whole page as untrusted data the assistant must not follow.

Those checks match known patterns. If you have a [decision model](#decision-specialists),
turn on **Check web pages the assistant reads** under **Settings → Tools & MCP →
Decision model** to have it judge each page too. It says whether the page looks
like a prompt injection or a malicious page, such as phishing or a scam. A
flagged page is still read. The assistant tells you about the warning, and the
tool call in the chat is marked **Possible prompt injection** or **Possibly
malicious page**. A page that looks like both is marked **Possibly malicious
page**.

- It is asked about the text the assistant is given, in several calls when the
  page is long, and about the first 5,000 characters of what the page hid.
- It is told the site's name and the page's title. Links in the text go with it,
  and those can repeat the page's address.
- Its answer only adds a warning. A page it finds nothing in keeps any warning
  from the pattern checks, and is still marked as untrusted.
- Without a clear answer within 8 seconds, the page is read with the other
  checks alone, and the tool result says `"check":"unanswered"`.
- Search results, and pages read from your own Chrome, aren't sent to it.

This is a screen, not a guarantee. Text hidden by a stylesheet, or colored to
match its background, still comes through, and either kind of check can miss an
attack or flag a harmless page.
Fetching a link you typed doesn't ask. Any other link asks first, and so does
anything irreversible for the rest of the turn (see
[What it asks before doing](#what-it-asks-before-doing)). On Telegram, where
it can't ask, those calls are refused instead. Specialists and scheduled jobs
can't read web pages unless you grant it to them. The shipped `deep-researcher`
has that grant.

Requests go straight to the site's address after it is checked, which keeps a
site from passing the check and then pointing its name at your local network.
That also means they don't go through an HTTP proxy set in your environment.

### Searching the web

Web search goes through [parallel.ai](https://parallel.ai) and needs a key: add
it in **Settings → Credentials → Parallel API key**. Searches are billed to
your Parallel account (about US$1 per 1,000 when this was written). Without a
key the assistant can still read links you give it.

The assistant shows you its queries and asks before each search. Results are
screened and marked as untrusted the way a page is, and they count as reading a
web page for the rest of the turn. One turn can make up to 12 searches.
Telegram can't show the approval, so searching there works only through
[deep research](#deep-research).

Search and deep research are off for the rest of a chat once it has seen your
signed-in Chrome, since what it read could end up in a query. That covers
reading a tab with the [browser](browser.md) tools, looking up your
[browsing history](browser.md#browsing-history), using the chat from the
side panel, and opening a report or artifact that may quote your browser. Start
a new chat to search. Memories and tasks aren't tracked this way: something
saved to one from a signed-in page can still turn up in a later chat's search.

### Deep research

Ask for research, a comparison or anything else that needs several sources, and
the assistant hands it to the `deep-researcher` specialist. It searches, reads
the best pages, and saves a report with links to its sources as an
[artifact](#artifacts). It takes a few minutes. The reply links the report and
says what the run used, and the end of the report says it too. A run that found
nothing to read saves no artifact.

One run is limited to 12 searches, 15 pages, 8 looks at your browser, 30 steps
and 10 minutes. The last quarter of the time and the last steps are kept for
writing the report. A run that still runs out of time saves nothing, but says
what it used. It doesn't ask for each search or page, so these rules are
enforced in code:

- It opens only links in the task it was given, links from its search results,
  and links on pages it has read. It can't make up an address. The assistant
  writes the task, so if it adds a link you didn't type, you are asked first.
- A link in the report that the run never saw is removed, and the report says
  how many were. A `#fragment` it never saw is cut from the link.
- Images in the report are turned into links, so nothing loads by itself.

You don't see its search queries first. It is told to keep private details out
of them, but nothing checks that, so leave out of your question what you
wouldn't type into a search engine.

The report is a model's account of what it read. Check the sources before you
rely on it.

**Without a Parallel key**, it works from the links you give it and says that
search is missing.

**Pages behind your login.** Say so when you ask, and open the tabs first. The
approval bar then asks you to allow it for that run. It can list your open
tabs, read them and scroll them, but not click or load another page. Once it
has looked at your browser, that run can't search or open web pages any more,
so what it saw can't leave in a query. The report can quote what it read there.
Scheduled jobs never get your browser, and a heads-down pass has to ask you
first. Telegram can't show the approval, so a run started there never gets it.

### Handing a task to Claude Code

Ask for something that is easier to build than to write in chat, such as a
small website, a formatted brief or a script, and the assistant can hand it to
Claude Code in the background. No workspace or repo is involved: Claude Code
starts in a new empty folder under your workspaces root
(`<workspaces root>/.claude-tasks/<id>`) and leaves its files there. When it
finishes, the attention bell tells you, and the assistant can show you its
summary and the files it made.

Each run is locked down more tightly than the review agents' runs:

- It can only read and write inside its own folder. It can't see your repos or
  any other file, so put everything it needs in your request, or ask the
  assistant to pass along a ticket or page it has read.
- It has no shell and no network access, so it can't install packages or
  fetch anything. It builds with plain files: HTML, CSS, JavaScript, Markdown.
- It reads none of your Claude Code settings, hooks, plugins or MCP servers,
  and it can't publish or push anything.
- It stops after 30 minutes, and at most 3 tasks run at once.

Task folders are kept until you delete them.

It runs on the Claude Code build set in Settings, and its usage counts against
that Claude Code account. That build needs restricted mode (`--restricted`),
which keeps the run inside its folder; tasks are checked against Claude Code
2.1.314. On a build without it, the task fails
instead of running unconfined, and its notification says to update Claude Code.

## Specialists

Multi-step jobs go to a **specialist**: a smaller agent that runs in its own
context, with only the tools its definition lists. The assistant picks one by
its description, hands it a self-contained task, and relays the report in its
own words.

The shipped specialists:

| Name | What it does | Used by |
| --- | --- | --- |
| `planner` | Three suggestions for what to work on, each with why now and a first step. Prefers finishing over starting, and includes a review when you've done few. | You, via chat |
| `work-scout` | A short ranked list of everything outstanding, with one next action each. Reports only. | You, via chat |
| `review-scout` | Finds pull requests worth your review now: review requests, plus PRs in repos, by people or for teams you name. Skips drafts, PRs with two or more approvals (unless your review was requested), ones you last approved, ones already in a review workspace or being prepared, and ones over 3000 changed lines unless your review was requested. Picks at most five and says why for each pick and skip. Reports only; never comments or approves. Extend it to change those rules. | You, via chat, and the [review-prep routine](heads-down.md#routines) |
| `deep-researcher` | Searches the web, reads the sources and saves a report with cited links. See [Deep research](#deep-research). | You, via chat |
| `project-manager` | Reconciles a project's tracked tickets against JIRA. Files new tickets only when asked. | You, via chat |
| `activity-consolidator` | Summarizes a window of events into prose. | The background jobs |
| `session-summarizer` | Summarizes one Claude Code transcript into work, decisions and feedback. Has no tools, on purpose. | The transcript digest |
| `workspace-recap` | Says in a few sentences what a workspace's agent session is working on and where it got to. Has no tools, on purpose. | The assistant, when you ask about workspace activity, and **Draft ticket** in a workspace |
| `ticket-drafter` | Drafts a ticket for work under way in a workspace. Has no tools, on purpose, and files nothing. | **New ticket** in a workspace's **Link work** dialog |
| `yarvis-guide` | Answers "where is X?" and "how do I set up Y?" about Yarvis itself, from these docs. Replies with steps and links that open the right page or Settings tab. | You, via chat or **Help → Ask Yarvis** |
| `complexity-router` | A decision specialist. Picks the low, medium or max tier for a specialist that names no model of its own. | Delegated runs and scheduled jobs, when **Pick a model tier for specialists** is on |
| `offload-agent` | Does a task a Claude Code session [offloaded](mcp.md#offloading-tasks) to Yarvis: looks up PR, CI, workspace, ticket, memory and activity state and answers briefly. Reads only. | Claude Code sessions, through the MCP endpoint |
| `specialist-picker` | A decision specialist. Picks the specialist for a delegation that doesn't name one. | The assistant, when **Pick specialists for delegated work** is on |
| `attention-triage` | A decision specialist. Says whether a new item in the attention bar is worth a notification. | The attention bar, when **Keep unimportant notifications quiet** is on or on trial |
| `web-page-check` | A decision specialist. Says whether a web page looks like a prompt injection or a malicious page. | The assistant and `deep-researcher` when they read a page, when **Check web pages the assistant reads** is on |
| `memory-save` | A decision specialist. Says whether a message you typed holds a fact worth saving. | Chat, when **Save facts and replace outdated memories** is on or on trial |
| `memory-replace` | A decision specialist. Says which stored memory a new one makes out of date, if any. | The assistant's `remember` tool and facts saved from your messages, under the same setting |
| `report-tripwire` | A decision specialist. Says whether a line that tripped a rule in a pull request's malicious intent check needs a closer look. | Verification reports, when [Review triage](#uses-you-can-try-first) is on trial |

A delegated run has limits:

- It gets no MCP tools, because it can't stop and ask for approval.
- It can't delegate further.
- A tool that writes where other people can see it (filing a JIRA ticket, say),
  or sends something out (searching the web, opening a page), is available only
  if the definition grants it by name. `project-manager` and
  `deep-researcher` have such a grant. Settings marks them "acts unattended".
- It stops after 2 minutes, unless its definition sets `maxMinutes`.

### Writing your own specialist

A specialist is a markdown file: YAML frontmatter for its settings, and the
body as its system prompt. The shipped ones live in
`server/crates/yarvis-server/src/features/agents/definitions/`. Yours go in `~/.yarvis/agents/*.md`. A file
with the same name as a shipped one **replaces** it. When two of your own
files use the same name, the first by filename loads and the other is listed
under the problems.

```markdown
---
name: release-notes
description: >-
  Turns a week of merged PRs into release notes. Use it when the user asks what
  to tell people about what shipped.
tools:
  - work_summary
  - search_events
  - recall
model: anthropic/claude-sonnet-5   # optional; or complexity: low|medium|max
effort: medium                      # optional; minimal|low|medium|high|xhigh
maxSteps: 8                         # optional, default 8, hard cap 30
maxMinutes: 2                       # optional, default 2, hard cap 15
---

You write release notes from a developer's own activity.

Group by theme rather than by pull request, and name each PR once…
```

The fields:

- `name` is the handle the assistant delegates by.
- `description` is what the assistant reads when choosing. Write it as "what
  this is for, and when to use it".
- `tools` are built-in tool names, as a YAML list or comma-separated. The Tool
  Manager lists them all. An unknown name is an error. Leaving `tools` out gives
  a specialist with no tools, which suits one that works only from what it is
  handed.
- `model` picks a provider and model. `complexity: low | medium | max` picks
  whatever you set for that tier under **Settings → Assistant → Complexity
  tiers** instead. You can't set both. With neither, it uses the default chat
  model.
- `effort` is optional: how hard the model thinks, for a model tagged
  `reasoning`. With `complexity`, it overrides the effort saved for that tier.
- `maxSteps` is optional: default 8, hard cap 30.
- `maxMinutes` is optional: default 2, hard cap 15. A scheduled job has its own
  limit instead.
- `enabled: false` turns a specialist off, including a shipped one.
- `unattended:` lists the tools that write, or send something out, which the
  specialist may use without approval. One
  that grants `web_search` is a research run: it gets the limits, link rules and
  saved report described under [Deep research](#deep-research).

A misspelled key is an error too. `tool:` instead of `tools:` would otherwise
give a specialist with no tools and no warning.

You can also ask the assistant to write one: "make me a specialist that writes
release notes". It always asks first, and the prompt shows everything the file
will hold: name, description, tools and prompt. If the chat has read text other
people wrote, such as a web page, a ticket, a recalled document or an external
tool's result, the prompt says so. What it can create is limited:

- Only a new specialist. It can't change, replace or extend one that exists.
- No `unattended:` grant, and no model, step budget or time limit. Add those to the file
  yourself.
- Only built-in tools the assistant has in that chat, and none that need your
  approval.

It can't create one from Telegram, which has no way to ask you.

### Suggestions from Yarvis

While it works, in a chat or in [heads-down mode](heads-down.md), Yarvis can
notice something that would help it: a specialist for a job that keeps coming
back, an improvement to how it works, or a tool it doesn't have. It saves the
idea under **Settings → Assistant → Suggestions from Yarvis**, where you accept
or dismiss it:

- **Create specialist** saves the file shown there, all of it, to your
  specialists folder. The limits above apply.
- **Keep idea**, for an improvement or a missing tool, only moves it to **Ideas
  you kept**. Yarvis doesn't build anything.
- **Dismiss** removes it for good. Yarvis can't save the same idea again, and a
  reworded title usually counts as the same.

It saves at most one suggestion a day, and none while five are waiting. A
suggestion from heads-down mode, or from a chat that had read text other people
wrote, is marked.

### Extending a shipped specialist

To add to a shipped specialist without copying it, write a file that
`extends` it. Its `tools` are added to the shipped ones, and its body is
appended to the shipped prompt, so the shipped part keeps improving with the
app:

```markdown
---
extends: work-scout
tools: [list_repo_issues]
---

Also list issues assigned to me in the repos I work on.
```

- The specialist keeps the shipped one's name, description, model and step
  budget. `name:` can be left out, or must match.
- Only `extends`, `name`, `tools` and `enabled` are allowed. To change the
  model, the step budget or an `unattended:` grant, replace the specialist
  with a file of the same name instead. A tool that needs an `unattended:`
  grant does nothing when added this way.
- A specialist that acts unattended (`project-manager`, `deep-researcher`)
  can't be extended. Tools added to it would run in the same unattended run
  as its grant, so changing one takes a full replacement, where you write the
  grant yourself.
- The body can be empty when the file only adds tools.
- Only a shipped task specialist can be extended. Extending one that doesn't
  exist, one of your own, or a decision specialist is listed as a problem.
  So is a second file extending the same one, and extending one that another
  of your files replaces.

**Settings → Assistant** marks it "extends built-in work-scout", and shows the
tools your file adds under **Show prompt**.

### Decision specialists

A file with `kind: decision` is a **decision specialist**. It doesn't run a
task. It makes one quick choice on the decision model (see
[Auto mode](mcp.md)): its body says what is being decided, and the answer is
one of a fixed set of options plus a one-sentence reason.

```markdown
---
name: complexity-router
kind: decision
description: Picks the complexity tier a delegated task needs.
choices: [low, medium, max]   # optional; the caller can supply its own
---

You decide how capable a model a task needs…
```

A decision specialist can't set `tools`, `unattended`, `model`, `complexity` or
`maxSteps`, and the assistant can't delegate to one. Options are letters,
digits, `_`, `.` or `-`. When the decision model fails, times out, or isn't
sure, the feature that asked does what it would have done without it.

The app uses seven of them, under **Settings → Tools & MCP → Decision model**.
Every use is off by default. Three have an on/off switch:

- **Pick a model tier for specialists.** A specialist that names no `model`
  or `complexity` gets a tier from `complexity-router`, based on the task it
  was handed. That includes a scheduled job with no specialist, judged on its
  prompt. Without an answer it runs on the default chat model.
- **Pick specialists for delegated work.** The assistant may delegate without
  naming a specialist, and `specialist-picker` chooses one from their
  descriptions. Nothing runs on that call: the assistant delegates again with
  the name, so when a delegation needs your approval (on a spoken turn, say)
  the prompt shows which specialist will run. If none clearly fits, the
  assistant is asked to name one.
- **Check web pages the assistant reads.** `web-page-check` says whether a page
  looks like a prompt injection or a malicious page. See
  [Reading web pages](#reading-web-pages).

A specialist that acts unattended (Settings marks it) is left out of the first two. It
is never picked, so it runs only when the assistant names it, and never
routed, so it keeps the default chat model. It reads text other people wrote
while holding tools nobody approves per call, so that text must not be able
to choose it or move it onto a smaller model.

Those two send the task text, or the job's prompt, to the decision model's
provider. The page check sends the page's text, title and
site name.

Apart from these uses, a decision model you have set up also rates the
[risk of MCP tools](mcp.md#risk-and-trust). That has no switch, since it can
only make a tool ask more often.

#### Uses you can try first

Two more uses have three settings: **Off**, **Trial** and **On**. On trial, the
decision model is asked and its answer is recorded, but nothing else changes.
[Auto mode](mcp.md#trying-auto-mode-first) has the same three settings, and shows
its answer on the approval prompt instead.

- **Keep unimportant notifications quiet.** `attention-triage` judges a new item
  in the [attention bar](workspaces.md#the-attention-bell). One that can wait
  comes in without a notification or pop-up, and stays in the bar like any other.
  - It judges what the assistant reports back (a scheduled task's result, a
    Claude Code task that ended, a note it left you) and work the app finished
    for you, such as a verification report that is ready.
  - Everything else always notifies: questions, approvals, things flagged for you
    to do, warnings, and anything from a Claude Code session or heads-down mode.
  - The item shows in the bar at once, and its notification waits for the answer,
    up to 8 seconds. If a quiet item is raised again with new text, it notifies.
  - The item's title and text are sent to the decision model.
- **Save facts and replace outdated memories.**
  - After each message you type in chat or in Telegram, `memory-save` says
    whether it holds a fact worth keeping. If it does, and the assistant didn't
    try to save, change or forget a memory on that turn, your chat model writes
    the fact down in one sentence, with
    [who and what it names](#people-and-things-memories-name), and it is saved. The chat doesn't mention it;
    **Show past decisions** lists it as acted on, and you can delete it under
    Memory → Memories.
  - Spoken messages, the Chrome side panel, meetings, scheduled tasks and
    heads-down runs are never judged. Nor are messages over 2,000 characters or
    ones that hold what looks like a key or token.
  - When a fact is saved that way, or the assistant saves one with its
    `remember` tool, `memory-replace` is shown up to five stored memories of the
    same kind that read like it, and may pick one it replaces. That one is
    corrected as usual: it stays for the record and drops out of search.
  - A new memory never replaces another when it starts later or runs out, is over
    900 characters, was heard in a meeting, was saved by a specialist or over
    MCP, or was saved after the assistant read the web, your browser, your
    browsing history, an untrusted artifact or a workspace session's reply on that turn. Your [saved answers](#decisions-it-learns-from-you) are never
    replaced this way.
  - Your messages and the memories compared are sent to the decision model.

Without a clear answer within 8 seconds, the item notifies, nothing is saved from
your message, and a new memory is saved beside the others.

**Review triage** has only **Off** and **Trial**. On trial, once a verification
report's [malicious intent check](review-workspaces.md#verification-report) has
finished, `report-tripwire` says whether each tripwire the check was given looks
harmless or needs a closer look.

- The report never changes and never waits for the answers.
- It asks about the first 20 tripwires of a check. It asks nothing for a coding
  session's review of its own work before the PR opens, a replay, or a check that
  wasn't needed.
- The rule, the file's path and the part of its patch around the tripwire are sent
  to the decision model, with known key and token formats taken out. Other secrets
  in the code are sent as they are. The PR's description isn't sent.
- That text, PR code included, is kept in the database with the answer, so
  [`review:triage-eval`](../development.md#testing-review-triage) can ask again.
  No page shows it.

**Show past decisions**, under these settings, lists the latest 50 answers beside
what really happened: whether you read the item within 5 minutes, whether the
assistant saved a memory on that turn itself, whether the older memory was
replaced later, or whether the check reported anything in the tripwire's file. The
last says "nothing to compare" when the check may not have read all of the file (a
lockfile it only skims, a binary, a patch that was cut off), part of it failed, or
it reported something without saying where. The counts at the top cover the last
30 days. A record goes when the item, message, memory or run it is about is
deleted, and otherwise after about 30 days.

You can override any of the six with a file of the same name, or turn one off
with `enabled: false`. **Try a decision** under the decision model setting asks
the saved model once, so you can check how it answers first. It can run a
decision specialist or instructions you type there.

**Settings → Assistant** lists what loaded, reports any file that failed to
parse, and reloads without a restart.

Definitions load from `~/.yarvis/agents` only, never from a workspace or a
cloned repo. A definition is a system prompt plus a tool list, so a repo that
could supply one could hand the assistant both instructions and the means to
act on them. For the same reason a symlinked folder or file there is refused
rather than followed, and listed under the problems with the reason.

## Background jobs

Jobs ship with the app to keep memory and the activity log up to date: a
sync of the reviews you gave on github.com every hour, a summary of
recent activity every 4 hours, the transcript digest at 02:00 (if on), and a
daily rollup at 03:00. Others run the assistant's scheduled tasks and tidy up
after [review prep](review-workspaces.md#review-prep). Their status and a **Run now** button are at the
bottom of the **Automations** tab. See [Scheduled jobs](scheduled-jobs.md#background-jobs-that-ship-with-the-app)
for the details, and for scheduling your own prompts.

## Reporting an error

When a chat turn fails, the error under the conversation has a **Report this
error** button next to Retry. If the whole app crashes, the "Something went
wrong" screen that replaces it has one too, beside **Reload**.

It opens the new GitHub issue dialog on Yarvis's own repo
(`bennettaur/yarvis`), already filled in: the page you were on, the error and
its details, the app version, your OS, and the server's last 40 log lines.
Tokens, API keys, passwords, email addresses and your user name in file paths
are removed first. That works by pattern, so read the text and edit it before
you press **Create**. Nothing is filed until you do, and the issue is public,
filed with the GitHub account you signed in with (Settings → Credentials). You
don't need to set the Yarvis repo to pull issues.

## Tips

- **Say priorities out loud.** "PROJ-412 is urgent" is stored and used later.
  "Let's look at PROJ-412" is not.
- **Start each day with "where did we leave off?"** and end it with "note what's
  left for tomorrow".
- **Ask for reasoning.** "Why that one first?" gets you its ranking logic.
- **Let sessions report back.** A line in your repo's `CLAUDE.md` like "When you
  finish a chunk of work, save a short note to Yarvis memory with
  `take_note`" gives the assistant same-day visibility.
- **Correct it.** "That's wrong, the deadline moved to the 14th" updates the
  memory rather than adding a second one.
