# Factory

The factory works through a queue of tickets for you: GitHub issues, or
descriptions of work you write in Yarvis. For each one, a
planner session first writes acceptance criteria. Then a builder session in a
workspace of its own builds to them and opens a draft pull request. A PR
reviewer checks the PR against the criteria and sends what it finds back to
the builder. Once the review passes, the factory hands the PR to a ship
stream on the Work page, tells you it is ready, and starts the next ticket.

Work that isn't a ticket yet starts with [shaping](#shape-an-idea).

## Shape an idea

Shaping turns an idea into requirements you agree with. It needs no line and
no repo. You can have the factory build the result, or just keep it.

On the **Factory** page, under **Shape an idea**, pick how to start, give it a
title, say what you have in mind and press **Start**:

- **Pitch an idea** researches first, then interviews you with what it found.
- **Talk through a feature** interviews you first, then checks the plan against
  what exists.

This opens a Claude Code session in a workspace with no repos. The run's page
shows its terminal beside the requirements doc. It runs with your own Claude
Code settings, MCP servers and approvals, like a session you start yourself,
so it can look things up wherever you can. When it needs to read a repo it
clones it into its workspace, whether or not Yarvis knows the repo. If your
default agent isn't Claude Code, Yarvis starts a Claude Code one you let the
assistant use.

The session keeps the requirements in `docs/requirements.md`. The page shows
it as it grows. **Edit** changes it there, and the session is told to read it
again before each change. If the session has written a newer version while you
were editing, your save is refused and your text stays on screen. An edit you
haven't saved is still there when you leave the page and come back, until you
close Yarvis or reload it. **Copy markdown** copies the whole doc.

Yarvis checks the session's web fetches:

- A URL in the pitch or in any prompt you send goes ahead, if it matches
  exactly. Links inside text you paste count too.
- A host with a private address, such as `localhost` or a server only your
  work network can reach, is always refused.
- Any other URL asks you first, since a link can carry what the session has
  read. To check the address, Yarvis looks up the host's name before you are
  asked.

If Yarvis can't be reached to check, you are asked. This covers Claude Code's
WebFetch tool only, so another agent you start in the workspace isn't checked.
Commands like `curl` and your MCP servers go through your own approvals.
Yarvis keeps the URLs you typed, not the rest of the prompt.

### Build what you shaped

When you're happy with the requirements, ask the session to write the plan. It
keeps it in `docs/plan.json`: the repos that need a change, and the acceptance
criteria each one has to meet. Then press **Build it**.

You review everything the builds will use, and can change it:

- the title, which names the build and its PRs;
- the line. **Default** is built in and takes any repo. It builds one run at a
  time, has the criteria checked, and never merges on its own. Your own lines are
  offered when they build in every repo of the plan;
- each repo, with its criteria. You can drop one;
- for a repo that isn't in Yarvis yet, its clone URL and the notes builders
  follow as your own instructions;
- the requirements, as raw text. To change these, go back to the session or
  use **Edit**, then review again.

Your changes to the plan are kept too when you go back to the session or leave
the page. **Load the latest** replaces them with the plan as the session has it
now, which you need once the session has changed it.

The page points out what a rendered page would hide: comments, collapsed
sections, invisible characters, and links that go somewhere other than they
say.

**Accept and build** registers the new repos and queues one run for the whole
plan, with a ticket for each repo (see
[A run in several repos](#a-run-in-several-repos)). A new repo is cloned when
the run starts, from the URL you accepted. If a
folder is already where that clone would go, nothing is registered and you're
told where it is. A repo Yarvis already has keeps its settings.

If the session changed the doc or the plan while you were reviewing, accepting
is refused. **Load the latest** shows the new version.

Accepting approves the criteria, so the build doesn't ask you about them again
and its planner can't change them on its own. If the criteria checker finds a
problem, you decide. If the planner is blocked and you write back, it may
rewrite the criteria to match, and your line's gate then applies. Every build
gets the whole doc, fenced as text to read and not as instructions, and builds
only its own ticket's criteria.

The shaping page shows how each repo's part is doing, with a link to the run.
The session stays open, so you can carry on shaping. A plan has one run at a
time: accept it again once that run has ended.

A repo can be on GitHub or [Azure DevOps](#repos-in-azure-devops), and a clone
URL can't hold a password. A device needs the admin permission to accept a plan, as it does to
change repo settings. A setup script isn't part of
the plan, because it runs outside the sandbox: add it to the repo in Settings.
A build that starts before you do runs without one.

### Finish a shaping run

**Finish** ends the session and deletes its workspace, clones included. The
doc stays on the run's page. You can also archive the workspace yourself, but
then you confirm deleting the files in it as a second step. If the doc can't
be read as plain text or is too large, nothing is deleted and the page says
why.

## Lines

Every ticket is queued on a line. A line is a named profile that says:

- which registered repos it builds in;
- which agent harness its builder sessions start with. It has to be the
  built-in agent, your default harness, or one you ticked **The assistant may
  start this harness** for, since nobody watches a build;
- its priority (low, normal, high or urgent), which tickets queued on it get;
- how many of its runs build at once, and what happens at that limit
  (see [How many at once](#how-many-at-once));
- how many questions the planner may ask you per run (**Questions the planner may
  ask**, 0 to 10, 3 to start with);
- what happens to a ticket refine finds too vague (**Too vague to build**):
  **Stop** fails the run, **Ask** waits for you to fill it in;
- whether the criteria checker reviews the criteria (**Criteria checker**,
  on to start with), and how many times it may send them back to the
  planner (**Checker rounds**, 1 to 5, 2 to start with);
- how many times the PR reviewer may send a PR back to the builder before
  you decide (**PR fix rounds**, 0 to 5, 2 to start with);
- whether you approve the criteria before the build (**Criteria approval**):
  **Auto** starts the build once they are written and checked, **Ask** waits
  for you;
- when the planner splits the work into several tickets (**Split into
  tickets**): **When too big for one PR**, to start with, or **Always**;
- whether you approve those tickets before the build (**Ticket approval**).
  It follows **Criteria approval** until you set it;
- whether a checker reads the merged code of a run with several tickets
  (**Final check**), and whether you sign such a run off (**Sign-off**). See
  [the final check](#the-final-check);
- where its tickets are also filed (**File tickets in**): nowhere, to start
  with, or [a tracker](#tickets-in-a-tracker);
- how its PRs merge (**Merge**): **You merge every PR**, to start with, or
  **When its review and CI pass**. See
  [PRs the factory merges](#prs-the-factory-merges);
- how its builders are isolated from your credentials (**Builder isolation**;
  see [Builder isolation](#builder-isolation)). **Host**, **Locked** and
  **Container** all build.
- whether it feeds itself from a repo's open issues (see
  [Feeding a line from GitHub issues](#feeding-a-line-from-github-issues)).

See [Refine](#refine), [The criteria checker](#the-criteria-checker),
[Splitting work into tickets](#splitting-work-into-tickets) and
[The PR reviewer](#the-pr-reviewer) for what those settings do.

Add, edit and delete lines under **Settings → Repositories → Factory
lines**, and press **Save lines**. Settings refuses the whole list when a line
is incomplete, names a repo that isn't registered or a harness the assistant
may not start. Only you can change lines: no route or assistant tool writes
them, so neither the assistant nor a build can change what the factory runs.

### Moving your setup to another machine

Under **Move this setup** in Settings → Repositories → Factory lines:

- **Export factory config** makes one file with your saved lines, the
  factory-wide warning, the time limit, and the playbooks and protected paths
  of the repos you tick. Click **Make the file**, then **Copy**. Read it before you copy it: playbooks are in it word
  for word. It warns when something in the file looks like a key or a token.
  Nothing you saved as a secret is added. Harnesses are in it by name only.
- **Import factory config** takes that file. **See what it changes** lists every
  setting that differs and shows each new playbook in full, and nothing is saved
  until you click **Import**. Anything that lets a line do more than it does
  here without you has a box of its own to tick first: merging its own PRs, a
  gate or a checker turned off, another repo or harness, less isolation, another
  local model URL, or a wider feeder. A new line is compared with what
  **Add line** starts with.

An import only adds and replaces. Lines and playbooks the file doesn't name
stay as they are, and it never removes a protected path. A file holding
invisible characters is refused. Repos are matched by owner and name, so add
them under Repositories first: a line with none of its repos here is left out.
A harness that isn't set up here is replaced with the built-in one.

## Feeding a line from GitHub issues

A line can keep its own queue topped up. Turn on **Keep this line queued from
a repo's open issues** in the line's **Feeder** settings and pick:

- **Issues from**: one of the line's repos;
- **Keep queued**: how many fed tickets the line keeps waiting, 1 to 10;
- **Opened by**: the numeric GitHub user ids whose issues it may feed. Type a
  login under **Add a login's id** and press **Look up** to add its id. Ids,
  not logins, because a login someone gives up can be registered by anyone;
- **Only with labels**: only issues carrying every one of these labels, added
  by someone on the **Opened by** list. Empty feeds any open issue, and isn't
  allowed when the line builds fed tickets without asking.

Every 10 minutes the feeder reads the repo's open issues, oldest first, and
queues the first ones that pass its trust rules until the line has **Keep
queued** tickets waiting. A fed ticket is queued like one you queued yourself:
the run builds from a copy of the issue's title and body, never its comments.
It still waits its turn behind the line's and the factory's build limits.

It never feeds an issue that has had a run on that line before, whatever
became of the run. To build one again, queue it yourself from the Factory page
or ask the assistant.

### Feeder trust

The feeder decides what becomes a builder's task, so it is strict. Its rules
are fixed checks, with no scoring. It skips an issue:

- opened by anyone not on the **Opened by** list;
- whose body was edited, or whose title was changed, by anyone not on the
  list. An account GitHub no longer names counts as someone else;
- whose required labels (**Only with labels**, matched whatever their case)
  were added by anyone not on the list;
- moved here from another repo, or made from a project draft or note;
- with more edits, renames and label changes, or more labels, than it can
  read (50 edits, 100 timeline events, 100 labels), since it can't check the
  rest;
- opened through Yarvis's `create_repo_issue` tool, or edited through
  `update_repo_issue`, by a heads-down pass, a specialist, a scheduled task,
  or a chat turn you didn't confirm. GitHub shows those as yours, so Yarvis
  records where each issue its issue tools open came from, and every edit
  they make without you watching. A chat call counts as yours when you
  approved it, or when the turn hadn't read anything untrusted (a web page, a
  session's reply, an untrusted artifact). The issue tools always ask before
  a chat call on a repo some line feeds from, so those count as yours. On any
  other repo, a call made after the turn read something untrusted is recorded
  as an unconfirmed chat turn and the feeder skips it. Issues filed through
  `file_yarvis_issue`, which always asks you, are fine;
- opened while an issue a pass, specialist, scheduled task or unconfirmed
  chat turn was creating on that repo hadn't reported back. GitHub may have
  made that issue even though Yarvis never heard its number. When a create
  fails, Yarvis looks for an issue you opened since with that title and
  records it if it finds one. Otherwise an issue with that title is held
  until the record is cleared a week later, and any other issue for an hour.

These records cover every Yarvis registration of the repo with the same owner
and name, and GitHub's own id for the repo, so a repo registered twice or
renamed on GitHub keeps one record. A chat call on a repo that became fed after
the turn started wasn't asked about, so it counts as unconfirmed.

GitHub doesn't record when an issue was converted from a discussion, so the
feeder can't skip those; one whose author is on your list passes like any
other.

Issues opened from a chat before a line fed from the repo were never asked
about, and the feeder trusts them like the rest of your chat's issues. The
**Start** request is the check on those.

A run already queued keeps the text it copied, so a later edit doesn't change
it. **Queue it again** on a fed run whose PR was closed queues that same copy,
not a fresh read of the issue, and waits for **Start** again when the line asks.

An issue that ran on another line can still be fed to this one; only a run on
this line, or one still queued, building or shipping anywhere, holds it back.

The issues it passed over on its last look, and why, are under **Passed over
by feeders** on the Factory page. That includes issues already run on this
line and ones live on another line, so a stalled feeder shows why.

Nothing is fed, asked or rung while the factory is paused.

Those rules can't catch everything that runs with your GitHub login. An issue
a builder session opens or edits with its own `gh issue create` or `gh issue
edit` on a host-mode workspace is filed as you, and isn't one of Yarvis's
tools, so it passes. A session using your GitHub login could have written any
fed ticket. Locked and container builders, and builders on repos that use the
factory's own GitHub App, can't open issues as you, which narrows this.

That is why **Ask me before building each fed ticket** is on unless you turn
it off, and is the real control. Each fed ticket then waits on the Factory page
with a **Start fed ticket** request that shows the ticket exactly as it will be
built: the copied title and body, the issue's URL, who opened it, and when it
was opened and last edited. **Start** lets it build when the line has room,
**Cancel the run** drops it, and the feeder won't queue that issue again. Only the
Factory page can start a fed ticket, where its text is shown; the assistant
can cancel one but not start it. While the factory is paused, a fed ticket
queued again gets its request without a bell. The engine passes a waiting
ticket over, so it holds up neither its line nor the
queue. Turning the option off needs at least one label on the feeder, since the
labels are then all that picks what gets built, and Settings warns you. It
doesn't release tickets already waiting: each still needs its **Start**.

The planner and builder briefs of a fed ticket say the fenced copy is the whole
ticket and that the live issue, its comments and the issues it links to are
untrusted and not to be read. They name the issue for reference only, without
its URL.

## Queue a ticket

Open the **Factory** page, pick a line, then one of that line's repos, type
an issue number and press **Queue**. The issue has to be open. Until you have
a line, the page asks you to add one in Settings.

The factory copies the issue's title and body when you queue it, and the line
as it is then. The session
works from that copy, so editing the issue afterwards doesn't change what gets
built. To pick up an edit, cancel the run and queue the issue again. The same
goes for the line: a queued or running ticket keeps the harness and repos its
line had when you queued it. The board shows the run under the line's
name from then, even after you rename or delete the line.

An issue can only be in the queue once at a time. After its run finishes, fails
or is cancelled, you can queue it again.

### Queue a description

Work that has no issue can be queued as a description. Pick **Description**
under **Ticket**, give it a one-line title (up to 256 characters) and say what
to build in the box below (up to 65,536 characters, GitHub's limits for an
issue). It goes through the same refine, build, review and shipping as an
issue, from a copy taken when you queue it. The differences:

- Nothing is filed on GitHub. The description stays in Yarvis until the PR
  exists.
- The PR doesn't say `Closes #…`, since there is no issue to close, and the
  workspace has no linked ticket.
- The board, the run page, requests and bell items name it by repo and the
  run's short id, such as `widget description 1a2b3c4d`, never by its title.
- **Queue it again** on a description run whose PR was closed queues the same
  text again.

The same description can be queued more than once.

Before the first build, trust your workspaces folder in Claude Code once: run
`claude` in it and choose **Yes, I trust this folder**. Every build starts in a
new folder under it, and an untrusted one stops at that question with nobody
there to answer it. The run then fails when its time limit runs out.

## A run in several repos

A plan for several repos is one run with a ticket per repo, unless the planner
[splits it further](#splitting-work-into-tickets). The run is planned once,
then each ticket is built, reviewed and shipped on its own:

- One planner works in one planning workspace that holds every repo, and sees
  the criteria grouped by repo. The criteria check and gate A happen once, for
  the whole run.
- Once the plan is through every ticket's build starts, each in a workspace holding only
  its own repo. A builder works only on its own ticket's criteria, opens its
  PR, and has its own PR reviewer, fix rounds and ship stream, or
  approval and merge on a repo that builds as the GitHub App.
- The run is in progress while any ticket is. A ticket that fails, or whose
  PR is closed, stops only those that build on it. Once they have all ended, the run
  shows as failed if one failed, else as closed if one was closed, and keeps
  the others' PRs.
- **Build it again** on a failed or closed ticket builds just that ticket
  again in the same run, with the same criteria and a fresh workspace, branch
  and PR. **Queue it again** on a closed PR's request does the same thing. The
  earlier ticket stays on the run's page as "Failed, replaced" or "PR closed,
  replaced". It isn't offered when the planning failed or you cancelled the
  run. It is refused while the factory is already building 16 tickets, or when
  the same work has another run going. If **Queue it again** is refused, the ticket
  says why.
- **Fail the run**, **Stop the run**, **Leave the PR to me** and **Accept the
  close** on a request about one ticket end only that ticket. The request
  says so, and the others carry on unless they build on it. On a request about the whole run,
  such as gate A, they end the run.
- **Cancel**, **Pause this run** and **Resume this run** act on every ticket.
- **Tell the run something** reaches every builder: each reads the note once.
  The note is marked delivered once every builder at work has it, and the
  timeline names the repo of each builder that got it.

Requests and bell items name the repo they are about. These tickets don't
wait for each other. If one repo's change has to land first, set **Split into
tickets** to **Always** on the line, so the planner can say which ticket
builds on which.

## Refine

When a ticket reaches the front of the queue and there's room, the factory
opens a planning workspace for it, named "Plan: " and the ticket's title, and
starts a planner session there. The planner reads the ticket and the code and
writes acceptance criteria: 1 to 20 one-line outcomes someone could check
against the finished change. It doesn't build anything. A Claude Code planner
starts with Bash, the edit tools (Edit, Write, NotebookEdit) and the web tools
(WebFetch, WebSearch) denied in its workspace's settings, so it can only read,
search, list files and use the factory's tools. A planner on another harness
has only its brief telling it not to change files, commit, push or open a PR.
Either way, the factory never reads a PR or a commit from the planning
workspace, and archives it, discarding anything left in it, once the run ends.
A planning workspace that won't archive is tried again with growing waits,
five times in all, then left for you.

The planner also judges the ticket:

- **complete**: it could write criteria without asking anything.
- **had gaps**: something missing changed what gets built, so it asked you.
  It asks with `factory_ask_human`, one question at a time, up to the line's
  **Questions the planner may ask** across the whole run, send-backs
  included. After that, it has to write criteria from what it has.
- **too big for one PR**: once the criteria are through, the planner splits
  the work into several tickets (see
  [Splitting work into tickets](#splitting-work-into-tickets)).
- **too vague**: there isn't enough to say what to build. With **Stop**, the
  run fails ("The ticket is too vague to build") and the planner's notes show
  why. With **Ask**, the run waits on you (see
  [Waiting on you](#waiting-on-you)).

The criteria and the planner's notes show on the run's page, labelled as the
planner's words. With the criteria checker on, they go to it next. Once they
are through, with **Criteria approval** set to **Ask**, they wait for you at
gate A. With **Auto**, the run goes on by itself.

Refine has the same time limit as a build, and the same reminders when the
planner ends a turn without reporting. Press **Open workspace** beside the
refine step on a run's page to watch it.

## The criteria checker

After the planner reports its criteria, a separate Claude Code run reviews
them before gate A. It reads the ticket and the planner's checkout and says
whether the criteria are right for the ticket. It looks for something the
ticket asks for that no criterion covers, a criterion nobody could check, one
that goes against the ticket, and one that asks for more than the ticket
does. For each criterion it says whether it holds up and what in the ticket or
the code it rests on. It doesn't rewrite the criteria.

It sees the ticket the way the planner and you did, with hidden text such as
HTML comments taken out. It is told to judge the criteria against the repo's
committed code. If the planner's checkout had uncommitted changes, or commits
that aren't on the remote, when the check started, the run's page says so, the
checker is told to ignore them, and the check still runs.

The checker has only Read, Grep and Glob, kept to the checkout. It gets no
MCP servers, so no Yarvis memory or other tools, and no plugins or settings
files. Each check has 15 minutes.

- **Pass**: the criteria go on to gate A or the build, as **Criteria
  approval** says. Anything the checker noted on a pass is kept, shown on
  the run's page, and shown at gate A if the gate opens.
- **Revise**: the planner gets what the checker found, fenced and labelled as
  the checker's words, as material to weigh rather than instructions, in the
  same session. It revises the criteria, and they are checked again.
  **Checker rounds** is how many times the checker may send them back: with
  2, a third revise goes to you. Then the criteria wait for you at gate A
  even on an **Auto** line, titled "Factory criteria to approve, the checker
  still has concerns". When you send criteria back from gate A, or answer a
  ticket that was too vague, the checker gets its full rounds again.
- **Needs a person**: whatever its verdict, the checker flags criteria that
  would have the build touch CI or workflow files, secrets or credentials,
  authentication or permissions, add a dependency or a network endpoint,
  delete or weaken a test or check, or change anything outside the repo.
  Then the criteria wait for you at gate A, even on an **Auto** line and
  even on a pass, titled "Factory criteria to approve, the checker wants a
  person to look". A flagged revise goes to you, not back to the planner.

At gate A, what the checker said shows below the planner's criteria,
labelled as the checker's words. Each round shows on the run's page. A check
that crashes, times out or answers in the wrong shape runs once more. If that
fails too, the run waits on you ("Factory criteria review failed") with
**Review again** and **Fail the run**.

Set **Criteria checker** to **Skip** to go from refine straight to gate A.
With the checker skipped and **Criteria approval** on **Auto**, the build
follows whatever criteria the planner writes from the ticket, so whoever can
write the repo's tickets defines the spec. The line editor warns about that
pairing.

The build's brief says who let the criteria through: you, the line, or the
line after the checker passed them. When nobody approved them, the builder
is told to report blocked rather than satisfy a criterion that would weaken
security, touch secrets or CI, or go beyond what the ticket plausibly asks
for.

## Splitting work into tickets

Work the planner finds too big for one PR is split into several, each built,
reviewed and merged as a PR of its own. On a line with **Split into tickets**
set to **Always**, every run goes through this, though the planner may still
answer with one ticket.

It happens after the criteria are through, in the planner's own session. The
planner proposes up to 10 tickets. Each has a title, what it covers, the
approved criteria it finishes, the earlier tickets that have to merge first,
and the files it expects to change. It names your approved criteria by number,
so it can't reword them, and Yarvis refuses a split that leaves one out or
gives it to two tickets. A ticket may add criteria of its own, such as a step
toward one a later ticket finishes. The planner can also say how to check the
finished whole.

With the criteria checker on, it reviews the tickets next, the same way it
reviewed the criteria: it can send them back to the planner, with the same
number of rounds, or ask for a person. It looks for a ticket that can't merge
by itself, a missing dependency and work nobody asked for. Then, with
**Ticket approval** set to **Ask**, the tickets wait for you at gate B, where
you can:

- **Approve** them, and the builds start;
- **Send back** with a note, and the planner changes the split;
- **Fail the run**.

Until then the run's tickets are unchanged. After it, the run holds the new
ones, numbered from 1, and each builds like a ticket of
[a run in several repos](#a-run-in-several-repos). Several can build at once.
A ticket waits:

- until every ticket it builds on has merged, so merge those PRs first;
- while another ticket of the run in the same repo, whose expected files
  overlap its own, is being built, reviewed or shipped;
- while the factory is already building 16 tickets.

The board and the run's page name the tickets it builds on that haven't merged,
and otherwise say "Waiting to build". If a ticket it builds on fails, closes or
is handed to you, it fails too, and says so. Once you have dealt with that one,
press **Build it again**, which builds it without waiting for that one.

A line's limit counts runs, so a split run can build several tickets at once
on a line with a limit of 1.

A split run's PRs say "Part of" the issue instead of closing it. Yarvis closes
the issue when the run ends as merged.

### Tickets in a tracker

A run's tickets live in Yarvis. If other people follow the work somewhere else,
set the line's **File tickets in** to **GitHub issues** or **Azure Boards**, and
Yarvis files each ticket there once planning is done:

- **GitHub issues** go in the repo the ticket changes. When the work came from
  an issue in that repo, they say they are part of it.
- **Azure Boards** work items go in the project you name, with the type and area
  path you give. A run with several tickets gets an item of its own, with one
  under it per ticket. This needs Azure DevOps set up in Settings.

A run that builds one GitHub issue in one PR isn't filed, since that issue is
already there. The run's page links to each item. When a ticket's PR is open,
the item gets a link to it, and when it merges, Yarvis closes the item. A ticket
that ends any other way, such as failed, cancelled or taken over by you, keeps
its item open.

A work item holds the ticket's text and criteria, or the whole description when
the run has one ticket. So does an issue in a repo Yarvis knows is private. In
any other repo the issue holds only the title and the criteria, which the PR
shows too.

Yarvis builds from its own copy, so editing an item changes nothing in the run.
It tries to file each ticket once, and to add each link once. If filing fails,
the run carries on and its page says why. A feeder leaves the issues Yarvis files
this way alone. Building a ticket again keeps its item, but **Queue it again**
starts a new run, which files a new one.

### The final check

Each PR is reviewed by itself, so once all the tickets of a run have merged,
one more checker looks at the result. This covers a split run and a run in
several repos. The checker reads the merged code of each repo, from its base
branch on the remote, and judges the run's criteria and whatever the planner
said to check at the end. Like the other checkers it only reads: it can't run
the code, so try the feature yourself if that matters.

If it finds nothing, the run ends, unless the line's **Sign-off** is **Ask**.
If it finds problems, or fails twice, the run always waits for you at gate C
("Factory run to sign off"), where you can:

- **Build a fix**, which adds a ticket to the run for each repo with a problem.
  They are built, reviewed and merged like the others, and then the final check
  runs again. A note you add goes to their builders;
- **Check again**, when the check failed;
- **Sign off**, which ends the run as it is.

A run that is being checked or waits at gate C doesn't count toward its line's
limit. Set the line's **Final check** to **Skip** to leave it out.

## What a build does

Once the plan is through, the factory stops the planner and opens a
workspace for the build, the same way **Start work** does on an issue. The
ticket's text and the criteria reach the builder fenced, as the requirements
for the change, so neither can change how the build runs. The brief says
whether you approved the criteria or the line let them through. The repo's
**Build and test**, **Tooling** and **Test environment**
[playbook](workspaces.md#repo-playbooks) text goes in too, under headings of its own and unfenced: you wrote it in
Settings, so the session follows it as your own instructions. The session is
told to:

1. read the acceptance criteria and satisfy each one;
2. make the change, with tests;
3. run the repo's checks, then try the change in the test environment if the
   repo has that playbook, and say in its report what it did and saw for each
   criterion. A [locked](#locked-builders) or [container](#container-builders)
   builder can't reach a URL or your MCP servers, so there the playbook only helps
   with things that run on the builder's own machine;
4. commit, push and open a **draft** pull request that closes the issue (or says it
   is part of it, when the work was split) and lists each criterion with how the change meets it;
5. link the PR to the workspace with `link_pull_request`;
6. report to the factory with `factory_complete_step`.

The PR stays a draft. The session is told not to mark it ready, run
`/verify-pr` or approve it, even where the repo's own instructions say to carry
a PR further. You review every factory PR yourself.

Anyone who can file an issue on a repo can write a ticket, and the session
runs with your GitHub sign-in, so read an issue before you queue one you
didn't write.

You can watch any build: press **Open workspace** beside its step on the
run's page to open the workspace and its terminal.

## The PR reviewer

Once the builder reports its PR, a read-only Claude Code run reviews it
against the acceptance criteria. It reviews the PR's head commit as GitHub
reports it, not the build workspace's checkout. The factory fetches that
commit and the base from the remote into a repo of its own, one per repo,
kept beside `settings.json` in `factory/snapshots/`. No workspace session
can write that repo, and it shares no objects with the repo's clone, whose
object store every session on the repo writes to commit (git doesn't
re-check an object it reads, so an object rewritten there could show the
reviewer different files under the same commit). The first review of a repo
downloads its history, so it takes longer. That repo has no size limit
beyond the fetch timeout (8 minutes), and the factory never prunes it: it
drops each PR's ref once a review has read it and leaves the rest to git's
own garbage collection. The factory then copies the
head's files, without git data or links, into a folder of the reviewer's
own. The PR's `.gitattributes` are ignored throughout, so they can't hide a
diff, drop or rewrite a file in that copy, or run a filter. A clone or
checkout that shows signs of tampering stops the review. So does a PR that
targets a branch other than the one the run was built against. Beside the
files are the list of every file the PR changes and its diff against its
base, lockfiles left out. A diff over about 120 KB is cut short, and the
reviewer reads the rest from the files. A head commit whose files total
over 512 MB isn't copied, and the review fails. It reads with
Read, Grep and Glob only: no commands, no edits, no network, no MCP servers
and no settings files. The ticket and the criteria reach it fenced, and it
is told that the builder it judges wrote everything it reads, so text that
argues for the change is a finding, not evidence. It can't run the tests,
so it judges from the code.

A reviewer that has read the ticket tends to find what it expects, so the
review starts with agents that haven't. They read a copy of the changed code
with its comments and docs removed, see nothing of the ticket, the criteria or
the PR's text, and list what the code does. The reviewer then ties each item on
that list to a criterion, or quotes the words that ask for it from the ticket
(for a ticket split from a larger one, from its own part) or from what you told
the builder: an answer to its question, an option you picked, what you wrote
with **Fix again**, or a note on the run, which counts for all of its tickets.
Yarvis checks that the quote is really there: at least three words in a row, or
a whole title or option. What the builder wrote, its questions and the PR's
description included, never counts. The run's page lists each change with the
criterion, or your whole sentence, it was matched to, folded, so you can spot a
wrong match. What is left is something nobody asked for:

- it becomes an "outside the ticket" finding and turns a pass into a **fix**,
  even though the reviewer passed the PR. If you do want it, say so with **Fix
  again**, or ship the PR as is;
- one the agents called minor, such as a reworded log line, holds nothing up,
  unless the reviewer disagrees and sends it back itself. The run's page lists
  those, folded, under the review.

A pass goes to you instead, with what was left out, when those agents didn't
cover all of the change: one failed twice or didn't finish reading, its list
was still full after it was asked for the rest, a file had lines past 2,000
characters, or code the repo already had in `vendor/`, `dist/` or a minified
file changed, which they aren't given. They aren't given docs or lockfiles
either, and a PR with nothing else has only the reviewer. Where Yarvis can't
remove a file's comments, the page says so, and that holds nothing up.

All of it together runs for up to 40 minutes. The run's page shows what each
review cost.

It answers **pass** or **fix**, with its verdict on each criterion and up to
15 findings of its own. Each finding is an unmet criterion, a bug, a change outside the
ticket, a safety problem or something else, with a file and line where it
can. A pass that leaves a criterion unmet, or carries an unmet, bug or
safety finding, counts as an answer in the wrong shape. An "outside the
ticket" finding makes it a fix. A run's page shows
every review, labelled as the reviewer's words, and notes when the diff was
cut short.

- **Pass**: the factory checks GitHub once more. If the PR's head moved, or
  it was retargeted at another branch, while the review ran, it reviews the
  PR as it is now instead; that doesn't use a
  fix round. If GitHub doesn't answer, it tries again on the next check,
  and after an hour of that the attention bell says so once ("Factory PR
  review waiting on GitHub"); the bell clears once the review settles.
  Otherwise the run is shipping (see [Shipping](#shipping)).
- **Fix**: the findings go back to the builder in the same workspace and
  session, as a new build step. They reach it fenced, as the reviewer's
  words to weigh, not instructions. The builder pushes the fixes to the same
  PR and reports done again, and the reviewer reviews it again. A report
  naming a different PR is refused.
- After the line's **PR fix rounds** send-backs, a further fix waits for
  you instead ("Factory PR still has review findings").
- A PR that needs a person waits for you ("Factory PR needs a person"),
  whatever the verdict. The reviewer can flag it: CI or workflow files,
  secrets, authentication, a new dependency or endpoint, a weakened test, or
  anything outside the repo. The app flags it on its own, from the files the
  PR changes, matched whatever their case:
  - CI config (`.github/`, `.gitlab/`, `.gitea/`, `.forgejo/`,
    `.woodpecker/`, `.circleci/`, `.buildkite/`, the usual root CI files and
    `Jenkinsfile`);
  - build scripts and tool config (`build.rs`, `.cargo/config`, makefiles,
    Dockerfiles, `.npmrc`, `.yarnrc`, `.pnpmfile.cjs`, `rust-toolchain`,
    `.devcontainer/`, `.vscode/tasks.json`, `vite.config.*`,
    `vitest.config.*`, `tsconfig*.json`, `bunfig.toml`, `conftest.py`,
    `justfile`, `Taskfile.yml`, `docker-compose*.yml`, `CMakeLists.txt`,
    `*.bzl`, and Tauri's config files and `src-tauri/capabilities/`);
  - dependency manifests, lockfiles and toolchain pins (mise and
    `.tool-versions`, `.nvmrc`, `.python-version` among them);
  - deleted or renamed tests;
  - instructions agents read (`.claude/`, `.cursor/`, `.codex/`, `.yarvis/`,
    `CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`, `GEMINI.md`,
    `.cursorrules`, `.windsurfrules`, `.clinerules`, `CODEOWNERS`,
    `.mcp.json`, and prompts in `agents/definitions/` or
    `heads_down/routines/`);
  - git hooks and shell setup (`.githooks/` and `.husky/` at any depth,
    lefthook and pre-commit config, `.gitattributes`, `.gitmodules`,
    `.envrc`);
  - a submodule bump;
  - a file whose diff git shows as binary, unless it is a known binary type
    (images, fonts, archives, audio and video, compiled objects);
  - a file or folder under **Protected paths** in the repo's settings
    (Settings → Repositories, one per line, from the repo's root, with no
    wildcards; upper and lower case count as the same);
  - a diff too big for the reviewer to see whole;
  - on a run that builds as you, a credential in the PR's title, description
    or added lines, found by the same check the engine runs before it
    publishes as the app. Here it only detects: the builder pushed the PR
    itself, so the credential is on GitHub already. The request names the
    kind of secret and where it is, never the value. When the diff was too
    big for the reviewer to see whole, the check couldn't read all of it
    either, and the request says the credential scan is incomplete;
  - a pass where part of the change wasn't checked against the ticket.

  The request says which, in the app's words.

An agent that crashes or answers in the wrong shape is started again once. If
the reviewer fails again, or the review runs out of time, the whole review is
retried once. A second failure waits for you ("Factory PR review failed").

## Shipping

When the review passes, the factory opens a ship stream for the PR on the
Work page, as you would with "ship this PR", or takes over one already
shipping it. The run is **Shipping** from then on. The ship stream is where
its progress shows. The attention bell says "Factory PR ready" with a link to
the PR, unless the factory [merges it for you](#prs-the-factory-merges).

The PR stays a draft. The stream waits at its reviewer stage until you mark
the PR ready, and you merge it, unless its line
[merges its own PRs](#prs-the-factory-merges). While the PR has
commits its review didn't read, or a "changed after review" question is
open, Yarvis won't merge it or turn on auto-merge; answer the question first,
or merge on GitHub yourself. It also won't while the run is still building or
in review, and merging a factory PR from Yarvis needs a device with the
approve permission. The stream's links
are the factory's, not yours, so heads-down mode doesn't treat the PR as
work you handed it. It asks you before it marks the PR ready, requests a
review, merges it, or names it in a message (see
[Heads down](heads-down.md#what-it-does-without-asking)).

The factory follows the run's PR, as the workspace PR poller last read it,
and its stream once a minute:

- the PR merged: the run is **Merged**;
- the PR closed without merging: it asks you;
- the stream dropped, deleted or marked done while the PR isn't merged: it
  checks the PR on GitHub, since the poller stops reading a PR whose build
  workspace was archived. Merged ends the run as **Merged**, closed asks as
  a closed PR does, and open asks you. While that question waits, the
  10-minute GitHub read below goes on: a merge ends the run as **Merged**,
  and a close or a change replaces the question with that one;
- the stream's stage unchanged for 48 hours: it asks you;
- the PR's head moved past the commit its review read, or the PR was
  retargeted at another branch, as the poller sees it or GitHub reports it:
  it asks you ("Factory PR changed after review"), naming the commit and
  branch the review read and the ones the PR has now. The run's page shows the
  commit the run ships ("Reviewed at …").

Besides that, it reads each shipping run's PR from GitHub every 10 minutes
(2 on a line that merges its own PRs),
since the poller stops once the build workspace is archived and doesn't
report a retargeted base. A merge it finds there ends the run as **Merged**,
and a close or a change asks as above.

While a run ships, its ticket counts as live, so it can't be queued again
until the run ends.

### PRs the factory merges

On a line whose **Merge** is **When its review and CI pass**, Yarvis finishes
the PR for you, on repos that build with your login. It looks every couple of
minutes, and once the reviewer passed the PR it:

1. marks the PR ready for review;
2. waits for CI. At least one check has to pass and none may fail, so a repo
   with no CI never merges on its own;
3. merges the commit the reviewer read, once GitHub says every branch rule is
   met. It squashes, or uses a method the repo allows if squashing is off.

It leaves the PR to you when:

- any of its reviews was sent to you, for a safety flag, a protected path, or
  because the reviewer or the fix rounds needed a person. That holds whether
  you chose **Ship it as is** or **Fix again**;
- a reviewer on GitHub asked for changes, or the repo uses a merge queue;
- the PR changed after its review;
- you put it back to draft, or pause the run;
- you set the line back to **You merge every PR**, which also covers runs
  already under way;
- the repo builds as the GitHub App, where every merge needs your approval.

The bell says so once if a check fails, or if the PR is still waiting an hour
after it was marked ready, for a human review your branch rules ask for, say.
Yarvis keeps looking, and merges it if that clears. Make your main CI checks
required on GitHub: without that, any one passing check with none pending
counts as CI.

## Building as the GitHub App

A repo can be set to have the factory build as the yarvis GitHub App instead
of your login: edit the repo in **Settings → Repositories** and set
**Factory builds as** to **The yarvis GitHub App**. A build on such a repo
works differently:

- The builder's `gh` holds no GitHub token. It sends each command to Yarvis,
  which runs it with a read-only token for that one repo and passes back the
  output. Only reads work: `pr view`, `pr diff`, `pr checks`, `pr list`,
  `issue view`, `issue list`, `run view` (with `--log` and `--log-failed`),
  `run list`, `search code`, `search issues` and `search prs` (plain words,
  no qualifiers such as `repo:`), and `api` with `GET` on paths under the
  repo's own `repos/<owner>/<repo>/`. Yarvis checks the command itself and
  rebuilds it before running it, always against the build's repo, so the
  builder can't widen it by calling Yarvis directly. Anything else fails
  with a message listing what works. `--jq` and `--template` don't work,
  since Yarvis's `gh` would evaluate them where the token is; the builder
  pipes `--json` or `gh api` output to its own `jq` instead. A build runs at
  most two reads at once, and each read's output stops at 4 MB. If no token
  can be had, the read
  fails; it never falls back to your login. Every agent session in the build
  workspace's agent tab runs this way, with no SSH agent and unsigned
  commits, including one you start or restart yourself there. If Yarvis
  can't tell whether the workspace builds as the app, the session doesn't
  start. A plain terminal you open in the Terminal tab is still your own
  shell.
- The builder commits on its branch and reports done, without pushing or
  opening a PR. Yarvis then publishes its commits as one commit, which GitHub
  signs as the bot, and opens a draft PR as the bot. The PR's description
  says `Closes #<n>` (`Part of #<n>` when the work was split), quotes the builder's summary as its own words, and lists
  the criteria. The commit message is the builder's commit subjects, without
  trailers, CI skip markers (`[skip ci]` and the like, `skip-checks:`), and
  with closing keywords such as `Fixes #12` turned into `refs #12`.
- Before publishing, Yarvis copies the builder's branch out of the shared
  clone into a repo of its own for the run, beside `settings.json`, and
  reads only that copy. Sessions in other workspaces on the repo share the
  clone's object store, and the copy makes git hash every object again, so
  a rewritten one stops the publish. Yarvis also hashes every commit, tree
  and file it publishes again and checks it matches its id.
- Some changes can't be published that way: a file with the executable bit,
  a symlink, a submodule, anything under `.github/workflows/` (in any case),
  a file name with a `.git`, `.` or `..` segment, a backslash or a control
  character, more than 300 files, a file over 1 MiB or more than 8 MiB in
  all. The build then waits on you with **Factory couldn't publish**, with
  what went wrong quoted as coming from the build. Choose **Continue** to
  send the builder back to fix its commits (it publishes again when it
  reports done), or **Fail the run**. Pushing the change yourself doesn't
  help: the factory merges only commits it published. If Yarvis couldn't
  move the builder's branch onto the commit it published, the builder is
  told how to get back onto it and report done again.
- Before anything goes to GitHub, Yarvis checks what it would publish for
  credentials: every line the build adds to a file, the commit message, and
  the PR's title and description. It looks for token shapes with a known
  prefix (GitHub's `ghp_`, `ghs_`, `gho_` and the like, `github_pat_`, `sk-…`
  API keys, `hf_…`, `npm_…`, GitLab's `glpat-…`, AWS `AKIA…` keys and private
  key headers), and for any secret Yarvis itself holds at least 12
  characters long, such as your saved GitHub token, your provider keys and
  the app's private key, whatever it looks like. It also looks for the
  tokens the build's terminals hold, each line of a secret that spans lines
  (such as a private key), and the base64 form of each secret. A line that
  was already in
  the file before the build doesn't count, since it was public already. A
  match stops the publish and waits on you with **Factory couldn't
  publish**, naming the kind of secret, the file and the line but never the
  value. Choose **Continue** to send the builder back to remove it. The
  squash commit's message is checked the same way before the merge; a match
  holds the merge and asks you to **Fix again** or **Fail the run**.
- The PR reviewer then reviews the bot's PR as it would any factory PR (see
  [The PR reviewer](#the-pr-reviewer)). On a fix, the builder commits its
  fixes without pushing and reports done; Yarvis publishes them as another
  bot commit on the same PR, and the reviewer reviews that.
- When the review passes, or you choose **Ship it as is**, no ship stream
  is opened. The run waits for your approval instead: **Approve factory
  PR** on the Factory page and the bell. It's offered only when the commit
  the review passed is the one Yarvis published last; otherwise Yarvis asks
  you to **Review again** or **Fail the run**, since the PR has commits the
  factory didn't publish. **Approve** submits your own GitHub approval,
  through your saved GitHub token, on that commit. It's refused if the PR's
  head has moved or it targets another branch than the one its review
  read. An approval made on GitHub instead doesn't count; the request then
  asks you to approve in Yarvis. **Fail the run** ends the run and closes
  the bot's PR with a comment.
- A repo can require approvals signed with a hardware security key (a
  YubiKey or Google Titan): tick **Require a signed approval** on a repo that
  builds as the yarvis GitHub App, in **Settings → Repositories**. It's off by
  default. [Add your keys](devices.md#security-keys) first. While it is on,
  **Approve** shows the PR and commit and asks for your key, and approving
  through the assistant is refused. The signature is posted on the PR as a
  comment. Signing needs a browser, on the address the key was added on.
- After you approve, Yarvis takes the PR out of draft, and merges it through
  the app by squash at least 2 minutes later, never in the same minute, so
  CI that starts when a PR leaves draft shows up first. The merge is pinned
  to the commit you approved, and goes ahead only once your approval stands,
  the PR still targets the branch its review read, and the checks on the
  commit you approved allow it: at least one passed, none failed and none
  is still running, expected or cancelled. Those checks count whenever they ran, so CI
  that ran on the draft counts. Skipped, neutral and stale checks
  don't count as passing. GitHub must also report the PR as mergeable with
  every rule met (merge state `CLEAN`), and the base branch must have
  required status checks, through branch protection or a ruleset. Without
  them any passing check would do, including one the PR adds itself, so
  Yarvis asks you to add required checks or merge it yourself instead. The
  squash commit's title is the
  ticket's title with the PR number, and its message starts with the same line
  about the issue as the PR and lists the builder's commit subjects, cleaned as above. The PR's title is
  the ticket's title, cleaned the same way.
- If CI fails, the PR moves past the commit you approved, or GitHub refuses
  the merge (the repo must allow squash merging), Yarvis asks you: **Fix
  again** sends the builder back to fix it, after which the PR is reviewed
  and needs your approval again, and **Fail the run** closes the PR. It
  asks the same when a check stays pending, expected, queued or cancelled
  for an hour,
  when no check has passed 30 minutes after you approved, or when GitHub
  still doesn't call the merge clean by then. A branch behind its base can
  also be updated on GitHub. If your approval is dismissed, it asks you to
  approve again. A PR merged on GitHub ends the run as **Merged**. A PR
  closed without merging cancels the approval request and asks you, as for
  a shipping run. If the PR is retargeted after your approval, **Review
  again** dismisses the approval, and **Ship it as is** dismisses it and
  asks you to approve the PR again on its new branch. When your approval
  stops counting (it lapsed, the PR
  closed, or you cancel the run), Yarvis dismisses it on GitHub. A run that
  fails on its own (a time limit, its workspace archived, a review that
  couldn't run) has its bot PR closed with a comment, as **Fail the run**
  does, unless someone else pushed commits to it, when it's left open.
- Yarvis's own **Merge**, **Auto-merge** and **Merge past branch rules…**
  buttons refuse a factory PR
  while its run is building or in review, and refuse a PR the app opened
  unless you approved its published commit in Yarvis. **Merge all** stops at a
  factory PR that is still building, in review, or changed after its review.
  Merging any factory
  PR from Yarvis needs a device with the approve permission. A stack merge
  from a workspace's Stack tab holds every layer it would merge to the
  same rules.

Set up the repo's branch protection or ruleset for this: require status
checks (the factory merges on the checks for the commit you approved, and
required checks make sure the ones you care about ran there),
dismiss stale approvals when new commits are pushed, and require approval
of the most recent push. Those rules also hold for anything else that
merges.

What this protects is the merge, not the builder. Only the approval Yarvis
submitted for you, on the commit Yarvis published, lets the factory merge.
Every publish still runs the builder's code in the repo's CI, with the
secrets CI gets, before you approve anything. The builder still runs as you
on your Mac. Yarvis starts its shell with no SSH agent, an empty `gh` config
folder, no git credential helper and unsigned commits, and its Claude Code
sandbox can't read `~/.config/gh`, `~/.git-credentials`, `~/.ssh` and the
like. Those read denials hold only with Claude Code's sandbox on; a builder
on another harness, or with the sandbox off, can read them. A builder that
sets out to act as you can still get there:

- Claude Code's sandbox doesn't block the login Keychain, where `gh` and
  git's osxkeychain helper keep your GitHub login.
- A socket your own settings let the sandbox reach, such as the 1Password
  SSH agent, still reaches your keys. Turning on 1Password's **approve each
  use** setting for SSH keys makes each use of a key ask you.

A builder that can't be trusted needs to run somewhere your credentials
aren't. [Container builders](#container-builders) do that. Yarvis
doesn't run builders as another OS user.

This needs, in **Settings → Credentials**, the app's client ID (**Factory
GitHub App client ID**) and its private key (the secret **Factory GitHub App
private key**, stored as `factory_github_app_private_key`; see
[Configuration](../configuration.md#secrets)), and the app installed on the
repo with read and write access to contents and pull requests, and read
access to checks, commit statuses, actions and metadata (which reads the
branch protection and rulesets).

## Builder isolation

A line's **Builder isolation** says how far its builders are kept from your
credentials. **Host**, the default, is the builder described above: your own
Claude Code on your Mac. **Locked** runs Claude Code with its sandbox locked
down and without your user settings (see [Locked builders](#locked-builders)).
**Container** runs the builder in a Linux VM with nothing of yours inside it
([Container builders](#container-builders)).

A repo can set a floor, **Least builder isolation**, so it never builds less
isolated than that, whatever line its ticket is on. A run uses the stricter of
its line's mode and its repo's floor. **Builds on Linux** says the repo builds
and tests in a Linux container; the factory refuses container builds on a
repo without it. Locked and container builds need the
repo to build as the GitHub App, since those builders can't push.

The mode is fixed when the build starts, and the run's page shows it. A run
whose mode can't build fails before its workspace is made, saying why. So
does a run whose saved line settings this build of Yarvis can't read, rather
than building with the defaults. The build workspace records the mode too, so
every session started in it is launched the same way, including one that
Yarvis brings back after a restart or that you open from the Workspaces page.

### Locked builders

A locked builder is Claude Code, started by Yarvis with its own settings file
in place of yours. The line's harness has to be Claude Code; only its program
is used, without its flags or any `VAR=value` before it. It signs in with the Claude login on your
Mac: no API key goes into its environment.

What it loads:

- Not your user settings, hooks, MCP servers, plugins or skills, and not
  Claude Code's auto memory. Its only MCP server is Yarvis's.
- No settings file from the workspace either, since the builder can write
  them. Yarvis's own hooks and sandbox grants go in its settings file in
  `factory-locked/<workspace>/` instead.
- The workspace's skills and agents, copied at each start from its
  `.claude/skills` and `.claude/agents` into a plugin in that same folder.
  Only regular files are copied, each opened through its parent folder so a
  link anywhere (`.claude` itself included) is never followed. Hook and
  settings files are left out, and so is a skill or agent whose frontmatter
  sets `hooks`, `mcpServers`, `permissionMode` or `allowed-tools`, or that
  isn't valid YAML. Lines holding a `` !` `` command, which a skill runs as
  it loads, are dropped. The workspace's own `.claude/skills` never load
  directly, only this copy.
- The workspace root's `CLAUDE.md` and `AGENTS.md`, then the `AGENTS.md` at
  the top of each repo folder, or its `CLAUDE.md` when it has no
  `AGENTS.md`. Yarvis adds these to the system prompt at each start; Claude
  Code loads none of them itself, since it would follow an `@` import to
  any file on the Mac. Only regular files are read, up to 256 KB each, and
  they go in as written: an `@` import in one isn't followed, so a
  workspace `CLAUDE.md` that imports another file doesn't bring it in.
- Not a repo's `CLAUDE.md` when it has an `AGENTS.md`, nor any `CLAUDE.md`
  or `AGENTS.md` deeper in a repo. Claude Code loads those only along with
  a project's settings, and a locked builder loads no settings from the
  workspace. Put what a builder needs in a repo's top-level `AGENTS.md`.
- Not your instructions: Yarvis excludes `~/.claude/CLAUDE.md`,
  `~/.claude/rules/`, and every instruction file from the workspaces
  folder's parent up to `/`, links resolved.

What its sandbox allows:

- Every command runs in the sandbox. None can ask to leave it, and none is
  approved without the sandbox. It runs in Claude Code's **auto** permission
  mode.
- The network reaches only the package registries: crates.io's index and
  downloads (`index.crates.io`, `static.crates.io`, not the `crates.io` API,
  which takes uploads), `registry.npmjs.org`, PyPI
  (`pypi.org`, `files.pythonhosted.org`), `bun.sh`, `static.rust-lang.org`
  and `sh.rustup.rs`. Not GitHub, so `git push` and `git fetch` fail. The
  WebFetch and WebSearch tools are off.
- Its commands reach those registries through a proxy Yarvis runs for the
  session, not Claude Code's own. The proxy answers npm's registry itself,
  with a certificate from a CA Yarvis makes each time it starts, which can
  sign for `registry.npmjs.org` and nothing else. The builder trusts it
  through `NODE_EXTRA_CA_CERTS`, which npm, Bun, pnpm and yarn read; a
  tool that doesn't, such as `curl`, needs the file passed to it. Yarvis
  forwards only `GET` and `HEAD` requests with no body and no login, so
  `npm install` and `bun install` work and `npm publish` gets a 405. npm audit's report is refused the same
  way, which npm shrugs off. Claude Code's own SOCKS proxy, which would
  tunnel to npm unread, is pointed at Yarvis's proxy too, which refuses it.
- Its commands can't read your home folder, except the workspace, its
  repos' clones' `.git` folders (not the rest of a clone, which can hold
  untracked files such as a `.env`), the toolchains and their download caches (cargo, rustup,
  mise, npm, bun and uv) and its `gh` wrapper. Not your `~/.gitconfig`:
  its git reads a generated one instead (`GIT_CONFIG_GLOBAL`), with a
  placeholder name and signing off, since the engine publishes its commits
  as the app. The
  credential folders Yarvis denies every review run (`~/.ssh`, cloud keys,
  `~/.yarvis`, Claude Code's own login and the like) stay closed to its
  Read tool too. Its Read, Grep, Glob and LSP tools read only what its
  commands may: a hook checks each path, links resolved, against the same
  folders.
- Its Edit and Write tools work only inside the workspace: a hook checks
  each file, links resolved, before the tool runs. They never touch a `.git`
  or `.claude` folder at any depth, or a `.gitmodules`, `.mcp.json`,
  `.envrc`, `.tool-versions` or mise config file (`mise.toml`, `.mise.toml`,
  `mise.local.toml`, `.mise.local.toml`, `.rtx.toml`) at the workspace
  root or a repo's, whatever the letter case. Deny rules also keep them off `~/.claude`, your shell and git
  startup files, `~/Library/LaunchAgents` and `~/.yarvis`.
- It writes only to its worktree, what its commits need in the repo's clone,
  and the temp folder Claude Code gives every sandboxed command
  (`/private/tmp/claude-<uid>`, whatever `$TMPDIR` says). The rest of
  `/private/tmp`, `/private/var/folders` and `/Volumes` are closed to its
  commands' reads, and the last two to writes too. That one temp folder is
  shared with your other Claude Code sessions. Four kinds of folder there
  are closed to the builder's commands: each project's task output (the
  folders named `-<project path>`), the `s` scratchpads, and Claude Code's
  `bash-edit-diff` and `plugin-tool-staging`. Everything else there stays
  open, such as the caches and build folders your sessions' commands leave.
  Claude Code's own temp files for the builder (its command output and
  notes) go in a `tmp` folder of Yarvis's instead, beside its settings in
  `~/.yarvis`. Its commands can read that one folder, which they need for
  their own output; its file tools can't.
- Its package downloads go to caches of its own in the workspace's
  `.yarvis-cache` folder (cargo's registry, bun, npm and uv), never the
  shared ones in your home folder, which your own builds read. Rust
  toolchains still come from `~/.rustup`, read-only. Archiving the
  workspace removes the caches.
- Its sandbox is set when its session starts. A worktree it adds with
  `add_worktree` can be edited at once, but git can commit there only
  after the session restarts, and the tool says so.
- One Unix socket: its own, which its `gh` reads GitHub through (see below).
  No other socket, so no SSH or 1Password agent, Docker or Postgres socket.
  No loopback either, so a dev server the build starts can't be reached from
  another command. The one loopback port it can reach is its own proxy's.
- No login shell runs for it. Yarvis starts its launch script directly,
  from an empty folder of its own, and the script moves into the workspace
  and starts Claude Code. Your shell's startup files, its prompt and hooks
  such as mise's or direnv's never run there, since they act on the folder
  they open in, outside any sandbox. Closing Claude Code ends the session.
- Yarvis refuses to start it while a `.git`, `.envrc`, `.tool-versions` or
  mise config file (those above, or one in `.config/`, `.mise/` or `mise/`)
  is at the workspace root, or while a
  worktree's `.git` file names a git folder other than the one git lists
  for it. Claude Code runs git there before its sandbox applies.
- Claude Code is run from its real file, found on Yarvis's own `PATH` with
  links resolved. A version manager's shim, or a program inside the
  workspace, is refused.
- It starts with an empty environment plus a short list of variables: your
  user, home folder, terminal, temp folder, locale, where cargo, rustup and
  mise keep their toolchains, and Yarvis's own session variables, which its
  hooks and MCP server need. The harness's plain variables are passed too.
  Yarvis sets the rest itself: `PATH` (the `gh` shim, then Yarvis's own
  `PATH` minus relative folders and any in the workspace), the app
  builder's `gh` and git setup, with git's fsmonitor off (a repo's
  pre-commit hooks still run on the builder's commits, inside the sandbox),
  `CLAUDE_CODE_TMPDIR` pointing at that `tmp` folder, `NODE_EXTRA_CA_CERTS`
  naming the registry CA beside it, and
  `ZDOTDIR` pointing at an empty folder. Claude Code runs Bash in zsh, and
  zsh reads its startup files from there, so none of yours run. Nothing
  else your shell or Yarvis's own process exports reaches it. A harness
  with secret variables is refused rather than started without them.
- Claude in Chrome is off. Messages to the builder are always typed into its
  terminal, even with the experimental channel messaging setting on.
- Remote Control works as for any session, if you start it with Remote
  Control on: you can then drive the builder from claude.ai, with the same
  limits.

Its `gh` is the same read-only wrapper as any app builder's. Since the
sandbox blocks loopback, it reaches Yarvis through a Unix socket made for that
session in the `gh` folder beside `settings.json` (`~/.yarvis/gh/` by default;
only you can open it), which is removed when the session's shell exits.
Yarvis removes any a crashed server left there when it starts. The
socket takes `gh` reads from that session only and hands them to Yarvis,
which checks them as it does any builder's. The builder's settings file and
launch script are in `factory-locked/<workspace>/` in the same folder.

It still can't be trusted the way a container can. The sandbox doesn't block
the login Keychain, so a command can read what's in it, such as `gh`'s GitHub
login. With GitHub's hosts blocked it can't use a GitHub token directly, and no
registry it reaches takes an upload: npm's is read-only through Yarvis's
proxy, and the others take uploads on hosts that aren't on the list. What a
read can still carry is the address it asks for, which reaches only the
registry.
The guard on its Read, Grep, Glob and LSP tools checks a path before the tool
opens it, so a link the builder swaps in between can let it read a file
outside what it may. The canary shows this for the Read tool, winning about
one read in ten. A hook can't close it, since Claude Code opens the file
itself after the hook answers. Closing it would mean taking those tools
away (Edit then refuses, since it needs a Read first) or running the whole
builder under a sandbox of Yarvis's own, which macOS won't nest Claude
Code's Bash sandbox inside. So a locked builder is for tickets you or
people you trust wrote; use containers for anything else.

`yarvis-server`'s `tests/locked_builder_canary.rs` checks these limits
against the real Claude Code CLI, in the builder's auto mode. It is ignored by default; run it from the
repo root with
`cargo test --manifest-path server/Cargo.toml -p yarvis-server --test locked_builder_canary -- --ignored --nocapture`,
which also prints what it found of the known gaps above.

Shortly after a run ends, the factory records its numbers once, so the modes
can be compared later, and the run's page shows them under **Metrics**:

- how it ended, and why;
- how many times the PR reviewer sent it back, and on a run that builds as the
  app, how many times you sent it back after CI failed;
- the build steps' total time, the time from the build's start to the
  builder's first `git commit`, and to the merge;
- the tokens its builder's Claude Code sessions and their subagents used
  (input, output, cache reads and cache writes), read from the session
  transcripts in `~/.claude/projects`;
- how many of the builder's commands the macOS sandbox refused
  ("Operation not permitted") or couldn't find ("command not found"),
  counted from their output, so a rough figure;
- how many questions the builder raised.

A builder on another harness leaves no Claude Code transcript, and neither does
one whose transcript was deleted before the run ended. Its token and command
counts show as **not recorded** rather than zero.

## Container builders

A builder can run in a Linux VM through Apple's open-source `container` CLI,
with none of your credentials inside it. This part covers the runtime and
the images builders run from, the [bridge](#the-bridge) they reach Yarvis
through, and [how a build runs there](#running-a-build-in-a-container).

**Settings → Repositories → Container builders** shows whether this Mac can
run them:

- a Mac with Apple silicon and macOS 26 or later;
- the `container` CLI, installed from
  [github.com/apple/container](https://github.com/apple/container), and its
  service running (`container system start`, from a terminal). Yarvis never
  installs it or starts the service;
- Rosetta, which `container` uses for builds by default. Install it with
  `softwareupdate --install-rosetta`, or turn it off: set `rosetta = false`
  under `[build]` in `~/.config/container/config.toml`, then run
  `container system stop` and `container system start`. Settings says
  so when `container` is set to use it and it isn't installed;
- Claude Code on the Mac, whose version the image installs, so a builder in
  the container behaves like one on the Mac.

Builders run from two images, each with a **Rebuild** and a **Check** button.
Rebuilds are only ever started from there.

- **The base image**: Debian with git, ripgrep, Rust, Bun, Node, Python with
  `uv`, and Claude Code at your Mac's version. It also holds the
  [bridge](#the-bridge), built from Yarvis's source when the image builds. Its recipe ships with Yarvis,
  with Debian's image and the Rust, Bun and `uv` installers pinned to fixed
  versions; Debian's packages still come from its mirrors when it builds.
  A new Claude Code version or a new Yarvis recipe gives it a new tag, so
  **Check** shows it out of date.
- **A layer per repo**, for each repo with **Builds on Linux** on. It is
  built from the repo's default branch as fetched at the time: your
  **Container setup** [playbook](workspaces.md#repo-playbooks) runs as root
  (system packages, toolchain versions, a database for the tests), then
  `cargo fetch --locked` runs for each `Cargo.lock` and `bun install
  --frozen-lockfile --ignore-scripts` for each `bun.lock`, so builders start
  with their dependencies downloaded. Package install scripts don't run
  unless your setup script runs them. Links in the repo are left out. The
  repo and the setup script are mounted only for those steps, never copied
  in, so the image keeps what the script installed and the downloaded
  dependencies, not the source. Don't put secrets in the setup script:
  whatever it installs stays in the image. Settings shows the commit it was
  built from. **Check** fetches the default branch and says the layer is out
  of date when its lockfiles, manifests, Cargo, Bun or npm config
  (`.cargo/config.toml`, `bunfig.toml`, `.npmrc`) or script changed, or the
  base image did; a change to the rest of the source doesn't count.

A layer build runs your own script with the network on, inside the build
VM. Fetching dependencies can run code from your default branch too: a
`.cargo/config` credential provider, a toolchain path in `rust-toolchain`,
or what `bunfig.toml` or `.npmrc` sets up. That is your trunk, trusted as
your own work is; a PR's code never reaches an image build.

Builders never need to become root, so after the setup script the layer
clears every setuid and setgid bit and file capability, removes
`/etc/sudoers.d`'s entries, and puts the bridge back from the base image.
A setup that leaves an `/etc/ld.so.preload`, a sudoers rule for the
builder, or a device node outside `/dev`, that changes the builder's or
the bridge's account or groups, or that lets anyone but root change `/`,
`/etc`, the account files, `/opt`, `/usr`, `/usr/local` or `/usr/local/bin`
fails the build and says which. Yarvis starts the builder and the bridge
by their numeric ids, so the account files aren't read at run time.

Only one build of an image runs at a time, across every app instance on the
Mac. A build stops after 50 minutes, and one whose server stopped mid-build
is given up after 75 minutes. A failed rebuild keeps the last image it had.
**Show build output** shows the end of the last build's output, with
anything shaped like a credential removed; reading it needs a device with
the admin scope. Stopping a build also stops the work in the build VM.

### The bridge

A container builder's VM has no network. Its only way out is the bridge: a
small program in the base image (built from Yarvis's own source, at a pinned
Rust version), started inside the container with `container exec`, whose
input and output are a pipe to Yarvis. Inside, it listens on three loopback
ports and passes each connection over the pipe. Yarvis treats every byte
from it as hostile and lets through only:

- **Yarvis's hooks and MCP endpoint**, as the build's own terminal: the
  attention, permission, activity and session hooks, the Yarvis MCP tools,
  and GitHub reads. `gh` in the container is the bridge too, and reads
  GitHub through Yarvis the same way a locked builder's `gh` does. The
  container never holds a Yarvis token: it sends placeholders, and Yarvis
  drops them and adds the terminal's own. A hook that names another
  terminal, or an attention hook that names any workspace but the run's, is
  refused, and so is every other route (the browser routes, the channel).
  Request bodies are capped at 1 MB.
- **The model API**, at `ANTHROPIC_BASE_URL`: only `POST /v1/messages` and
  `/v1/messages/count_tokens`, with the credential the line picks under
  **Container model credential**, added on the way out:
  - **API key**: the `factory_anthropic_api_key` secret. Give the factory a
    key of its own, with a spend limit on its workspace.
  - **Claude subscription**: the `factory_claude_oauth_token` secret, a token
    from `claude setup-token`, sent as a bearer token. This hasn't been
    checked against the API yet; if calls fail, use an API key.
  - **A model server on this Mac**: the line's **Local model URL**, which
    must be `http` or `https` on `localhost`, `127.0.0.1` or `[::1]`. No
    credential is added.

  Request bodies are capped at 32 MB. A line set to a local server can't be
  saved without its URL, and a build whose line names a secret that isn't set
  fails to start its bridge, saying which secret to add.

  On a line with an API key or subscription, a request that would have
  Anthropic's servers reach out for the builder is refused with a 400: an
  image or document given by URL or file id, a server tool (web search and
  fetch, code execution, Anthropic's bash, editor and computer tools, MCP
  toolsets), or MCP servers, a code execution container or skills. Each
  would let a builder send your code anywhere on your key. The check is a
  list of what Claude Code sends, so a request field or source type it
  doesn't know is refused too, and the field is logged. Only the
  `anthropic-beta` values the pinned Claude Code sends go through; others
  are dropped and logged once each as `[factory] bridge dropped the
  anthropic-beta value …`, so a Claude Code update that needs a new one
  shows there. The answer comes back with only the headers Claude Code
  reads. A local server gets the body as sent. At most 8 requests upload at
  once per build (another gets a 429), and an upload that stalls for a
  minute or takes over 10 minutes is cut off. When builders run in
  containers, their Claude Code settings will also deny WebSearch and
  WebFetch.
- **The package registries**, through `HTTPS_PROXY`: crates.io's index and
  downloads (`index.crates.io`, `static.crates.io`, not the `crates.io` API
  that `cargo publish` uses), npm
  (`registry.npmjs.org`, read-only, as for a locked builder), PyPI
  (`pypi.org`, `files.pythonhosted.org`), rustup (`static.rust-lang.org`)
  and Bun (`bun.sh`), on port 443 only. Yarvis writes the CA for npm's
  registry into the container before each session.
  Each name must resolve to a public address, and the TLS server name the
  builder sends must be the host it asked for, or the tunnel is cut. GitHub
  isn't on the list: a builder reads GitHub through `gh`, and Yarvis
  publishes its commits. `api.anthropic.com` is refused here, since model
  calls go through the model channel. A tunnel with nothing moving for two
  minutes is closed.

What the bridge doesn't stop:

- **Domain fronting.** For every registry but npm's, Yarvis sees the host a
  tunnel names, not what is sent inside the TLS. A registry on a shared CDN
  may serve another site on the same edge to a request whose inner `Host`
  names it.
- **Its PR.** A builder can put anything in what it publishes through its
  PR. It holds no credential Yarvis didn't give it, but its code and its PR
  text are still its own.
- **The pipe and the VM.** The bridge runs as a user of its own in the
  container, so the builder can't read or write its pipe through `/proc`
  or signal it. The bridge's protocol, Yarvis's HTTP handling and Apple's
  VM are code that could have bugs. A builder that broke out of
  the VM would be running as you.
- **Spend.** A builder can make as many model calls as its time limit
  allows, so the API key's own spend limit is the cap.
- **Bad code.** The bridge keeps your credentials out of the container; it
  doesn't make the builder's code right. The PR review and your own review
  still decide what merges.

Each ticket built this way gets a container of its own. Once the ticket ends or
its workspace is archived, Yarvis copies the builder's Claude Code transcripts
out to `factory/transcripts/<run id>.tar` beside `settings.json` and then
removes the container. With several repos, only the run's first ticket uses the
run's id there, and every other uses its own. The archives are kept: nothing deletes them yet, so
remove old ones by hand if they take up room (each is at most 64 MB).

### Running a build in a container

A run on a **Container** line starts like any build, but nothing of it is on
your Mac but its workspace:

- **The workspace.** It records the repo, the branch and the PRs, and shows
  an **In container** badge, on the web and in the Mac app. It has no
  checkout: the files and changes column, the worktree list, the branch's
  sync and stack, and **Start workspace** for its PR don't offer its code,
  and no session of yours can start in it. The routes behind those refuse
  it too, and the builder's own Yarvis tools leave out `add_worktree`, so
  nothing it asks for is checked out on your Mac. Its folder holds only
  the brief.
  Archiving it removes the rows and the folder; there is no worktree or
  local branch to remove.
- **The container.** The repo's layer image is built first if it isn't ready.
  Each run gets a container with 4 CPUs and 8 GB of memory, which a Rust
  build needs (the runtime's own default of 1 GB runs out). It has no
  network. The builder's checkout is at `/work/<repo>`, fetched from the
  remote into Yarvis's own copy and handed in as a bundle, and the brief is
  at `/work/.yarvis/brief.md`.
- **Its home folder.** Yarvis writes the builder's
  `~/.claude/settings.json`, with Yarvis's session hooks and Claude Code's
  sandbox off (the container is the sandbox), and `~/.claude.json`, with
  `/work` trusted and Yarvis's MCP server reached through the bridge. Your
  own skills, agents and settings aren't copied in, since they can carry
  credentials and hooks.
- **The session.** The agent tab runs `container exec` straight into Claude
  Code in the container, with no shell on your Mac, in permission mode
  `auto`. Only placeholders for Yarvis's tokens and the model credential are
  in its environment; the bridge adds the real ones.

Sending the session a note or an answer is checked more loosely than on the
host. Yarvis can see only the `container exec` on your Mac, so it types when
that holds the terminal, even if Claude Code has handed the terminal to
something else inside the container. The channel is never used for these
sessions, so every send is typed.

The factory keeps the build going while its build step is at work. If the
container stopped, it is started again; if the bridge or the session ended,
what the old one left in the container is ended and a new one started, and
the session carries on its conversation. A container that's gone is made
again from the last commit the factory published (or the base branch), and
the session starts over on the brief, so work it hadn't published is lost.
So is a container left half-made, without its checkout, by a server that
stopped while making it.
After three restarts in an hour the run fails instead. Only the app instance
that started a build restarts it.

Stopping the session from its agent tab sticks: the factory leaves the build
alone, and the builder's processes in the container end too. Press **Start**
in the agent tab to carry on; the session picks up its conversation in the
container, never on your Mac. Only the app instance that started the build
can start it again, and not once the build has ended.

Killing `container exec` on your Mac leaves what it ran going in the VM, so
whenever a session or a bridge ends or is replaced, Yarvis ends that user's
processes in the container too. Each command Yarvis runs there has its own
deadline inside the container.

## Steps and reports

Each run is made of steps, each one agent session doing one job. A refine
step is the planner writing criteria. It runs again in the same planner
session when you send the criteria back or fill in a vague ticket. A build
step is the builder, and runs again for each fix round. The criteria check
and the PR review are steps too, with no session. Each run's page lists
its steps, where each one stands, and the summary its
session wrote.

A step's session reports back through three Yarvis MCP tools, offered only to
the agent terminal of a step that is running or waiting on you:

- `factory_get_context` reads the ticket, the step's task and, for a build,
  the acceptance criteria and the PRs linked so far. For refine, it also says
  how many question rounds are left.
- `factory_complete_step` reports the outcome: **done**, **waiting for
  human** (after asking a question), **blocked** or **failed**, with a short
  summary. A build has to have linked an open PR before it reports done. A
  refine step reports done with its verdict, its criteria and its notes. No
  step can report done while one of its questions is still open.
- `factory_ask_human` files a question for you and returns at once. The
  session never sits waiting on you.

Which step a call is about comes from the terminal's session token, never
from what the session says. Once a step ends, its session loses the factory
tools. While a step is running or waiting, its session can't write memories or
tasks, or use `ask_user`: it asks only through the factory, and a ticket can't steer
what later sessions recall. On a public repo it can't read your memories
or tasks either (`recall`, `list_memories`, `lookup_entity`, `list_tasks`), since anyone can write the ticket. The
factory reads whether the repo is private when you queue the ticket. If it
can't tell, it treats the repo as public.

If a session ends its turn without reporting, the factory sends it one
reminder. The second time, it pauses the step and asks you. A session that
links its PR but never reports still finishes the build: once it ends a turn
without reporting, the factory sees the PR within a minute and notes that the
builder didn't report. A PR linked while the step waits on you doesn't finish
the build.

A step waiting on you has no time limit, so a build never fails for waiting.
If its session starts working again before you answer (it ends another turn,
or uses a tool other than the factory's), the step goes back to running and
its time limit starts again from then. Its question or escalation stays open.

## Waiting on you

A session's question, a step the factory paused, criteria waiting at gate A,
or a ticket too vague to refine shows on the Factory page under **Waiting on
you** and in the attention bell's Build group, opening the run's page. The
title is always the app's. Text a session wrote, such as a question, the
reason it gave for being blocked, or the planner's criteria, is labelled as
the builder's or the planner's words. Invisible characters in a request are
written out, and the request says what a rendered page would hide, as the plan
review does.

The request holding up the most tickets comes first, then the oldest. A
request about a run counts all its unfinished tickets, and one about a ticket
also counts those that build on it. **Work through what's on me** shows them
one at a time in that order: answering one brings up the next, **Skip** leaves
one for later, and **Show all** goes back to the whole list. A request's
buttons work a moment after it comes up, so a double-click can't answer two.

- Answer a question by picking one of its options, writing your own answer, or
  both. The session gets it as its next instruction and carries on.
- A paused or blocked step offers **Continue the build**, which sends the
  session back to work with your note if you write one, and **Fail the run**,
  which ends the run as failed ("Failed by the user from an escalation") and
  stops its session.
- Gate A ("Factory criteria to approve") shows the planner's verdict,
  criteria and notes. **Approve** starts the build, or the split into tickets
  when the work needs one. **Send back** needs a
  note: the planner gets it in the same session, revises the criteria, and
  they come back to you. **Fail the run** ends it ("Failed by the user at
  criteria approval").
- Gate B ("Factory tickets to approve") shows the tickets the planner split
  the work into, with the same three choices. A criterion the planner added
  is marked, since you haven't seen it before.
- Gate C ("Factory run to sign off") shows the PRs that merged and what
  [the final check](#the-final-check) found.
- A ticket too vague to refine, on a line set to **Ask**, shows the planner's
  notes on what is missing. **Answer and refine again** needs your answer: the
  planner gets it and writes criteria. **Fail the run** ends it.
- An unresolved PR review shows the reviewer's findings, labelled as its
  words, and the app's own reason when it flagged the PR. **Fix again**
  needs your note: the builder gets it, and the reviewer gets its full fix
  rounds again. **Ship it as is** hands the PR to a ship stream. **Fail the
  run** ends it.
- A PR review that failed twice offers **Review again** and **Fail the run**.
- A closed PR offers **Accept the close**, which ends the run as **PR
  closed**, and **Queue it again**, which ends it the same way and then
  queues the ticket as a new run on its line, the same way the queue button
  does. If the line refuses the ticket, the run stays closed and its page
  says why. In a run with several tickets, both act on that ticket only,
  and **Queue it again** [stays in the same run](#a-run-in-several-repos).
- A dropped, deleted or done stream offers **Leave the PR to me**, which ends
  the run as **Handed to you**, and **Fail the run**.
- A stalled stream offers **Keep waiting**, which starts the 48 hours again,
  and **Stop the run**, which ends the run as **Handed to you** and leaves
  the PR open for you.
- A PR that changed after its review offers **Review again**, which sends
  it back to the PR reviewer (the run shows **Reviewing the PR** until the
  review settles, and keeps its ship stream), and **Ship it as is**, which
  ships the commit the question named. If the PR has moved past that
  commit by then, it asks again.

Ending a shipping run from one of these stops its sessions. A stream the
factory opened is dropped when you accept a close, queue the ticket again,
stop the run or cancel it. A stream it took over is left for you.

None of these has a time limit while it waits on you.

Answering needs the same permission as answering an agent's question, so a
device without it can read the requests but can't answer them. Cancelling a
run closes its open requests and clears their bell items.

## The board and a run's page

The Factory page's board has a lane for each line and a column for each
stage: Queued, Refine, Criteria review, Gate A, Breakdown, Gate B, Building,
PR review, Fix rounds, Shipping, Final check, Gate C, and Done or failed. A build after the PR reviewer sent the
PR back sits under Fix rounds. Each run is a card in its stage's column, with
one line saying what it waits on, such as "Builder working" or "Ship stream:
CI". A run with a request open for you has an amber outline and says so, as
in "Gate A: you". Queued cards have arrows to move a run up or down among
runs of the same priority. A run with several tickets is still one card, in the
column of its ticket that is least far along. The card lists each ticket with
its stage and its PR.

A card says **Slower than usual** when the run, or one of its tickets, has been
in its stage longer than every one that left that stage on the same line in the
last 30 days. It takes at least five to compare with. Work you paused partway
through a stage is never flagged, and doesn't count towards the times. It's a note to look, not a failure: nothing is stopped.

**Where time goes**, under the board, lists each line's stages over the last 30
days, slowest first: the time half of its work took less than, the longest, and
how many times work went through. **Shipping** runs from the last PR review to
the merge. **Waiting for your answer** counts every request, from asking to your
answer, so it overlaps the stages those came from. If it is near the top, the
line's gates may be asking more than you need.

Click a card to open the run's page. It shows:

- where the run is, with links to the issue, the PR and the ship stream
  (which opens the Heads down page);
- **Move up**, **Move down**, **Pause this run** or **Resume this run**, and
  **Cancel**, while the run can still take them;
- **Tell the run something**, a box for a note to the run (see
  [Pausing a run and leaving it a note](#pausing-a-run-and-leaving-it-a-note));
- **Report a problem**, once something has merged (see
  [Reporting a problem](#reporting-a-problem));
- the requests waiting on you, answered there as on the Factory page;
- the acceptance criteria, labelled as the planner's unless you accepted them
  with a shaped plan;
- each step with its outcome, its summary, and **Open workspace** for the
  workspace it ran in (the workspace list can also
  [group workspaces by run](workspaces.md#the-workspace-list));
- each round of the criteria checker and the PR reviewer, labelled as theirs;
- a timeline of the run's events, the requests it made, and your answers.
  A note that a builder at work, or any session at all, hasn't been given yet
  is marked "not delivered yet".

With several tickets, the page has a section for each ticket with its state, PR,
reviewed commit, builder isolation, requests, build and review steps, and PR
reviews. What is about the whole run,
such as the planner's steps and the gates, stays outside them. Criteria are
listed by ticket and numbered through from the first to the last, and requests
and bell items use the same numbers. A ticket built again moves to the end of the
list, so the numbers can change then.

### On Android

The Android app has the page under **More → Factory**, with these differences:

- The requests waiting on you come first, all at once: there is no **Work
  through what's on me**. Shaping is at the bottom.
- The board lists each line's runs under their stage, and leaves out the
  stages with no runs. It doesn't flag slow runs or show **Where time goes**.
- A run's page has no **Report a problem**.
- A shaping run's session opens full screen with **Open session**, rather than
  beside the requirements.
- The answer buttons, a run's own buttons such as **Cancel** and **Pause**, and
  **Accept and build** go grey for a moment whenever something that may have moved them changes, so a
  tap can't land on the wrong one.
- An answer isn't sent if the request changed or was answered elsewhere after
  it was shown. Approving a PR also stops if the commit on the card is no
  longer the one the factory ships.
- A repo that needs [a signed approval](#building-as-the-github-app) sends you
  to the browser to approve.
- Lines are edited in Settings on the web or in the Mac app.

## Pausing a run and leaving it a note

**Pause this run** on a queued or building run's page holds that one run.
While it is paused, the run:

- starts no step: no refine, no build, no fix round and no hand-off to a ship
  stream;
- starts no criteria check or PR review, and settles none that finishes
  meanwhile, so a checker's send-back or a reviewer's verdict waits until you
  resume;
- takes no answers to its requests: answering one says "This run is paused.
  Resume it to answer, or cancel the run.";
- publishes nothing on a repo that builds as the GitHub App: a builder that
  reports done is told to wait, and is told to report done again once you
  resume. Its turns that end meanwhile bring no reminder and no "didn't
  report" request;
- leaves any PR it already has as it is: it asks you nothing about it, doesn't
  notice that it merged or closed, and marks ready or merges nothing on a repo
  that builds as the GitHub App;
- doesn't take a build slot or hold up its line if it is queued, so the next
  run goes ahead of it.

A session already running is left alone. The step's time limit doesn't run
while the run is paused, the same as while it waits on you. Its card says
"Run paused". **Resume this run** picks it up again on the next check, with a
fresh time limit for a running step.

A run that is only shipping can't be paused, since the ship stream has it. Nor
can a GitHub App run waiting on your approval or the merge. But a run you
paused while it was building stays paused when its last build ends and only its
PRs are left, until you resume it or it ends. A ship stream that is already
open belongs to heads-down mode, which a paused run doesn't stop.

**Tell the run something** leaves the run a note in your words, such as
"use the v2 API", up to 2000 characters. If the planner or the builder is
working and hasn't asked you anything, its session gets the note now,
starting "From the user:", along with any earlier note it hasn't had. Either
way the note is kept on the run. The next step that talks to the planner's or
the builder's session reads every note it hasn't had, quoted as yours: a new
refine or build, an answer you send, a send-back, or a fix round. A criteria
check or PR review has no session, so it never gets a note.

If no such step comes, say because the PR passes review and ships, the note
is never delivered. The run's page marks a note as "not delivered yet" until
a session has it, or with several builders at work, until they all do. The note box doesn't ask you to confirm, since you typed
the note yourself.

## Reporting a problem

When work the factory merged turns out to have a bug, open its run's page and
use **Report a problem**. Say what's wrong in a line, add details if you have
them, and press **Queue a fix**. With several tickets, pick the one it is about
from those that have merged. A PR you took over isn't offered, since Yarvis
can't tell whether it merged: queue a description instead.

That queues a new run in the same repo, on the same line. Its ticket holds your
report, the earlier PR and the criteria that work had to meet, so the planner
knows what the fix must keep. The timelines of both runs mention the other. It is
refused if the run had no line, or its line was deleted or no longer builds in
that repo.

To change work that is still going, leave the run a note instead.

## Learning from corrections

What you write at a gate or in answer to a question, your notes to runs, the
problems you report, what the checkers and the PR reviewer send back, and why
runs failed all stay with their runs.
Two [heads-down routines](heads-down.md#routines), both off until you turn them
on, read them:

- **factory-retro**, weekly, looks for what those corrections have in common and
  suggests changes that would have prevented them: to a repo's playbooks, a
  line's settings, a repo's `AGENTS.md` or your Claude instructions. You get a
  report to read. Nothing is changed for you.
- **factory-note**, daily, leaves a note in the bell: what merged, what ended
  another way, and what waits on you or on someone else.

## Asking the assistant

The chat assistant has tools for the factory:

- `factory_queue` lists the lines, every live run with where it is, and the
  requests waiting on you, so "what's blocked on me?" has an answer;
- `factory_run_status` reads one run as its page shows it, ticket by ticket
  when it builds in several repos;
- `factory_enqueue` queues an issue on a line by number, or a description
  by title and text, naming the repo as `owner/name`;
- `factory_answer` records your answer to a request;
- `factory_abandon_run` cancels a run;
- `factory_tell_run` passes a run your note, as the note box does;
- `factory_pause_run` pauses or resumes a run;
- `factory_reorder` moves a queued run up or down.

Queueing, answering, cancelling, notes, pausing and resuming always ask you
to confirm first, however the message was sent. Reordering asks on a spoken
turn, like the app's other destructive tools. An answer the assistant
recorded shows as yours, "through the assistant", on the run's timeline.

A heads-down pass never gets `factory_enqueue`, `factory_answer`,
`factory_abandon_run`, `factory_tell_run` or `factory_pause_run`: queueing
work, answering a gate, ending or pausing a run are your calls, and a note
reaches a session that acts with its own permissions. A specialist never gets
`factory_answer`, `factory_abandon_run` or `factory_tell_run`, even with a
grant. What a run shows that someone else wrote, such as the ticket, a
session's summary or a reviewer's findings, reaches the assistant fenced as
quoted text.

## Run states

- **Queued**: waiting its turn. Use the arrows to reorder the queue.
- **Refining**: the planner is writing its criteria, or waiting on you.
- **Checking criteria**: the criteria checker is reviewing them, or the run
  waits on you after the check failed twice.
- **Criteria to approve**: the criteria wait for you at gate A.
- **Splitting into tickets**: the planner is splitting the work, or waiting
  on you.
- **Checking tickets**: the criteria checker is reviewing the split.
- **Tickets to approve**: the tickets wait for you at gate B.
- **Starting build**: the plan is through and the build starts on the
  next check, or once the tickets it waits for are done. This happens even while the factory is paused, since the run is
  already in flight.
- **Building**: a session is working on it in its workspace, or it is waiting
  on you (see [Waiting on you](#waiting-on-you)).
- **Reviewing the PR**: the builder reported its PR, or linked one without
  reporting, and the PR reviewer is reviewing it, or the run waits on you
  after the review.
- **Shipping**: the review passed and a ship stream carries the PR. Its card
  shows the stream's stage.
- **Final check**: every ticket of a run with several has merged, and a checker
  is reading the result.
- **Ready to sign off**: that run waits for you at gate C.
- **Merged**: the PR merged. A run with several tickets is also through its
  final check.
- **PR closed**: the PR closed without merging and you accepted it.
- **Handed to you**: you took the PR over from a dropped or stalled stream.
- On a repo that builds as the GitHub App, a run with an open PR has no ship
  stream, and its card and page say what it waits on instead: **Waiting for
  your approval**, **Approved, marking ready**, **Approved, merging once CI
  passes**, or the question it has for you (**CI failed**, **PR moved after
  your approval**, **GitHub refused the merge**, **PR has commits the
  factory didn't publish**, **PR changed after review**, **PR closed on
  GitHub**).
- **Failed**: the run's page says why. A run fails when its planning or build
  workspace couldn't be created or didn't provision, or was archived or
  deleted before refine finished or a PR was linked. It also fails when
  refine or the build ran past the time limit, when the planner or the
  builder reported that it failed, when the ticket was too vague on a line
  set to **Stop**, when the build workspace went away before its PR was
  reviewed, or when you chose **Fail the run**. A run that times out has its
  session stopped.
- **Cancelled**: you cancelled it. Cancelling stops the planner's and the
  builder's sessions and the PR reviewer, and drops a ship stream the
  factory opened for a shipping run.
  The PR stays open. The build's workspace stays, so you can look at it or
  archive it. The planning workspace is archived.

The factory checks its builds once a minute, so a run moves to **Reviewing
the PR** within about a minute of the PR being linked.

## How many at once

The queue runs highest priority first, then in queue order, across every
line. Each line has its own limit on runs at once (1 to 8) and a mode for
what happens at it. A run counts against it from the moment refine starts
until its PR passes review, gate A and fix rounds included. A shipping run
doesn't count:

- **Hold**: a ticket waits while its line already has that many building. A
  ticket on another line can still start.
- **Warn**: the ticket starts anyway. The Factory page shows the line's count
  over its limit in amber. A warn line still never has more than eight runs
  building at once, since each one is a workspace and an agent session.

A run in several repos counts once against its line, however many tickets it
has.

Across every line, the factory never builds more than 16 tickets at once, to
protect the machine. Here a run in several repos counts each ticket still
being planned, built or reviewed. A run waits until all its tickets fit,
whatever its line allows, and the runs behind it wait with it. A ticket that
already ships, or has ended, doesn't count.

Raising a held line's limit lets its waiting tickets start on the next check.
Deleting a line doesn't cancel its queue: its waiting tickets still build,
with the repos, harness and limit the line had when you queued them. Cancel
them on the Factory page if you don't want them. Tickets queued before lines
existed build one at a time.

The Factory page shows how many tickets are building on each line against its
limit, and the total. **Warn past this many building**, in the same Settings
section, sets a threshold across every line: past it, the total shows in
amber. It only warns. It never stops a ticket from starting.

**Time limit** is how long a refine, breakdown or build step may run before
it fails, two hours to start with: refine without reporting its criteria,
breakdown without reporting its tickets, a build without linking a PR. It is what frees the slot when a session stops early or
sits waiting at a prompt. Time spent waiting on your answer doesn't count:
the clock starts again when the session carries on. **Pause factory** stops
queued tickets from starting. Runs already in flight carry on.

Both are kept in the `factory` section of `settings.json`. The lines and the
warning threshold are `factoryLines` and `factoryInFlightWarning`; see
[Configuration](../configuration.md).

Only the Yarvis instance that runs background workers starts builds. See
`docs/configuration.md` for `YARVIS_BACKGROUND_WORKERS`.

## Repos in Azure DevOps

The factory also builds in Azure DevOps repos. Set up Azure DevOps in Settings
for the organization the repo is in, and make sure your git login and the
builder's tools (the `az` CLI or an MCP server) can push and open pull requests
there. Planning, the PR review, shipping and the final check then work as on
GitHub. What differs:

- you queue a description or an accepted plan, since there are no GitHub issues
  to queue or feed from;
- **File tickets in** can be **Azure Boards**, not **GitHub issues**;
- you merge every PR yourself, also on a line that merges its own;
- the build always uses your own login: the yarvis GitHub App and the isolation
  that needs it are GitHub only;
- a PR from a fork is refused.

## What it doesn't do yet

The factory is being built in steps; `docs/factory-design.md` has the full
design. Not yet built:

- feeding tickets in from a tracker other than GitHub.
