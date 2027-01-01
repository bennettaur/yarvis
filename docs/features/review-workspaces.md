# Review workspaces

The **Review** tab is a second way to review pull requests, built for speed. A
review workspace checks one or more PRs out on your machine and lays them out
like an editor: each PR's sections in a nav on the left, and whatever you open
from it as tabs on the right. You can put two tabs side by side, and review
several PRs at once, each in its own colour. It works with GitHub and Azure
DevOps. The [PRs tab](pr-review.md) stays as it is; use whichever suits the PR.

## Set up

Review workspaces use the same credentials as the PRs tab: a GitHub sign-in or
token, or an Azure DevOps token and organization URL, under **Settings →
Credentials**. See [PR review](pr-review.md#set-up).

A PR's repo doesn't have to be registered. If it is (under **Settings →
Repositories**), its setup script is offered for the PR's checkout; see
[Running the setup script](#running-the-setup-script).

## Use it

### Open a PR

On the **Review** tab, paste a PR into the box: a link, `owner/repo#123`, or
`repo#123` for a registered repo, the same forms the PRs tab takes. A PR that
is already in a review workspace opens there. Anything else gets a new
workspace named after the PR.

From the PRs tab, the PR's header has **Open in review workspace**, which does
the same and switches to the Review tab. Its **▾** lists your review
workspaces, to add the PR to one of them instead.

When a GitHub PR in the workspace is part of a stack, the top of the nav gets a
**Stack** section listing the other open layers the workspace doesn't hold yet,
bottom first, each with a checkbox. There is one section per stack, however
many of its layers the workspace holds. Nothing from the stack is added until
you ask. Tick the ones you want and press **Add selected**, or press **Add
all**. A layer someone has already approved is marked **Approved** and starts
unticked, so the default skips work that has already been reviewed. Draft
layers are marked **Draft**. Merged layers and branches with no PR aren't
listed. If one layer can't be added, the rest still are, and the error names
the ones that failed. The stack is found the same way as the PRs tab's
[Stack section](pr-review.md#see-where-a-pr-sits-in-its-stack). If a stack
can't be read, its section doesn't show, and neither do the ones after it, so a
GitHub that is already failing isn't asked again for every layer you hold.

The nav and the description show straight away. The PR's commits are fetched
in the background, and the PR's header in the nav says how far that has got.
The description, reviewers, checks and comments come from the provider, so
they work before the clone finishes. Changed files and the file tree fill in
when it does. Until then, approving, requesting changes and commenting on code
are refused, since there is no commit to put them on.

The Review tab remembers the workspace you had open. **←** goes back to the
list, newest workspace first. Opening a workspace doesn't move it in the
list; each row still shows when you last opened it.

### Find your way around

Each PR has a group in the left nav, headed by its colour, `repo#number` and
title:

- **Description**, **Reviewers**, **Checks** and **Comments** each open as a
  tab. Comments starts with the PR's conversation (on GitHub; Azure DevOps
  general comments show as threads), then every open review thread, with
  resolved ones behind **Show resolved**. Each inline thread links to its line
  in the diff. The number beside Comments counts the open threads. Images in
  comments load straight from wherever they are hosted, as they do in the PRs
  tab, so opening the tab lets those hosts see the request.
- **Since last review** opens what changed since you last reviewed the PR (see
  [Since last review](#since-last-review)). When there are commits you haven't
  seen, it says how many.
- **Verification** opens the verification checklist (see
  [Verification report](#verification-report)), and **Flow diagram** opens
  the diagram its flow check drew (see [Flow diagram](#flow-diagram)).
- **Terminal** opens your own shell in the PR's checkout, after a warning (see
  [Terminal](#terminal)).
- **Changed files** is a tree of what the PR changes, with how many you've
  viewed. Each file has a viewed checkbox, its comment count (amber while a
  thread is open), and a **must read** marker when the
  [verification report](#verification-report) names it. Clicking a file opens
  its diff.
- **Commits** lists the PR's commits, newest first. A green dot marks a commit
  that is new since your last review, and the section opens by itself when
  there are any. Clicking a commit opens it as a tab: the files it touched on
  the left, and the diff of the one you pick against the commit's parent.
- **All files** is the whole tree at the PR's head, collapsed by default, with
  a filter box: every word you type must appear in the path. Files the PR
  changes are marked and open as diffs; anything else opens whole.

Clicking the PR's header folds its group away.

### Diff tabs

A diff tab shows one file's changes in the editor, side by side or unified as
set in the top bar, with unchanged stretches folded behind bars you can
expand. **Whole file** shows it all; **Open file** opens the file at the PR's
head in a tab of its own. A markdown file also has **Diff** and **Preview**:
**Preview** renders the head version, with no raw HTML and no images loaded.

- **Threads** sit under their lines on either side. Reply, resolve and
  reopen them in place. Threads whose line no longer exists are folded into a
  count above the editor.
- **Comment**: hover a line and click the comment button in the margin, or
  select lines and use the bar beside the selection for a multi-line comment.
  Either side works. On GitHub, a comment on a line outside the diff goes on
  the whole file instead, opening with the lines it is about, and a note
  under the line says so.
- **Ask**: the same way, with the ask button, to ask about those lines as in
  the PRs tab's [line questions](pr-review.md#ask-about-a-line). The answer
  stays under the lines. Questions go on the new version of the file; asking
  on the old side says so.
- **Viewed** marks the file viewed, shared with the tree and the PRs tab.
  **Viewed, next →** marks it and opens the next file you haven't viewed.
- A **Must read** badge, from the verification report, says why the file
  matters and jumps to the lines it points at.
- Lines the [verification report](#verification-report) is about are marked on
  the new side: must-read lines in amber, and each line a flag, risk concern or
  finding cites in red. Hover one to read why.
- **Draft comments** from the verification report sit under their lines. See
  [Draft comments](#draft-comments).

A **file tab** shows any file at the PR's head whole, with the PR's threads
on it. Questions work on any file; comments only on files the PR changes,
since that is all the providers accept.

#### Draft comments

Each item in the verification report that cites a line becomes a draft
comment on that line of the diff: must-read flags, risk concerns, unmet
claims, unfinished work and check findings. Only results for the PR's current
head make drafts. A problem several sections reported is one draft, labelled
with the other sections too.

The drafts on a line show as one closed violet row under it: how many there
are, their titles and where they came from. The row is a fixed height, so the
code doesn't move when drafts load or scroll into view. Click it to open the
drafts. Each has a dashed violet border, so it can't be taken for a posted
thread, and is labelled with where it came from: the check's name, **Risk**
or **Looks off**. Its text is written the way **Post to PR**
writes a finding: the title, then what the report said, quoted, with `@`
mentions turned into plain text so nobody is notified. It renders as
markdown, the same way comments do. The native Mac app shows the raw text
instead.

For each draft:

- **Accept** keeps it to post as written. If the draft changed since it was
  shown, it isn't accepted, and you are asked to read it again.
- **Edit** opens its text, in a box that grows to fit it. **Save and accept**
  keeps your version. While an accepted draft is being edited, posting waits
  until you save or cancel. If the draft changes while you edit, its new line
  and text show above yours, and **Keep my edit** lets you save. If the draft
  goes away while you edit, the bar above the diff keeps your text to copy.
- **Drop** removes it from the diff.
- **Undo** on an accepted draft puts it back to undecided.

Nothing posts until you post it. The **Draft comments** bar above the diff counts
the drafts left to answer and the accepted ones, and **Post *N* as one
review** sends every accepted draft on the PR, in any file. On GitHub they go
up as one review, with an optional summary. The review doesn't approve or
request changes. GitHub only takes a line comment on a line inside the diff,
so a draft on an unchanged line goes into the review's summary under the file
and line it is about. On Azure DevOps, which has no review summary, each draft
posts as a thread of its own. If one fails there, the ones before it stay
posted and a retry sends the rest. A draft on a file the PR doesn't change
can't be tied to the commit there, so it is refused and the others still post.
If the accepted drafts aren't the ones you were shown, nothing posts and you
are asked to check them.

When verification runs again, the drafts follow it. A finding it still
reports moves to its new line and text. If you had accepted it and its line
or text changed, it goes back to undecided, so you can read it again before
it posts. A finding it no longer reports is removed if you hadn't touched
it. If you had edited or accepted it, it stays in the bar as **Stale**, with
your text, and can only be dropped, since its line may point at different
code now. Click its title to read the whole comment. After a push, every
draft is stale or removed until its check has run on the new head, and comes
back when the check reports it again. A draft you dropped or posted isn't
offered again.

Yarvis records what you did with each draft: accepted, edited (with your
text) or dropped.

### Code navigation

Diff and file tabs support go-to-definition and find references, so you can
follow a call into code the PR doesn't touch without leaving the review.

- **Go to definition**: Cmd+click a name, or put the cursor on it and press
  F12. If there is one answer, its file opens in a tab at that line. If there
  are several, a peek list shows them, best guess first: double-click one to
  open it. A file the PR changes opens as a diff, and any other file opens as
  a plain file.
- **Find references**: press Shift+F12, or pick it from the right-click menu.

For TypeScript and JavaScript, Yarvis uses the editor's own TypeScript
service. When you open a file, Yarvis loads the files it imports from the
PR's head: relative imports, aliases from the repo's `tsconfig.json`
(`paths` and `baseUrl`), and index files. It follows imports a few levels
deep, up to a fixed limit per PR, so jumps land on the real declaration.
Packages aren't loaded, not even ones committed under `node_modules`, so a
jump into a library finds nothing.

Other languages, and TypeScript imports the editor can't resolve, use a text
search over the PR's head commit. The search finds lines that look like
declarations: Python, Go, Rust, Java, Kotlin, C#, Ruby, PHP, Swift, C/C++,
and a generic fallback for everything else. Comments are skipped, and so are
minified files, source maps and build folders (`node_modules`, `dist`,
`build`, `out`, `target`, `.next`, `coverage`). Results are ranked with the
current file first, then its directory, then the files it imports, then
everything else. Python class attributes and dataclass fields come last,
because the search can't tell them from ordinary assignments. In a very large
repo the search stops early and shows what it found so far. It can't tell
overloads or same-named symbols apart, so treat its answers as good guesses,
not compiler-exact results.

Navigation works once the PR's checkout has finished. It never runs code from
the PR and doesn't need setup to have run. It reads the files committed at
the head, so dependencies that are installed but not committed aren't visible
to it.

Every open PR shares one TypeScript service in the editor. Each PR's files
and aliases stay separate, but a global declaration in one PR's loaded files
(`declare global`, a script file with no imports) can show up in another PR's
hover or completion while both are open. The peek list labels a file's folder
with a leading `/head/` (for example `/head/app`).

### Guided review

**Guided review** in the PR bar's **⋯** opens the
[guided review](pr-review.md#take-a-guided-review) as a tab: the tour down
the side and the current step beside it. Next, Back, a step, a flagged finding
or a covered file each open that place in a diff tab, and moving past a step
marks its files viewed. When the guide has one, the
[flow diagram](pr-review.md#see-the-flow-diagram) is a folded section below
the current step.

### Story

**Story** in the PR bar walks you through the PR one theme at a time, the
work that matters most first. The chapters come from the
verification report's [change map](#verification-report): core themes first,
then supporting ones, then outliers, the riskiest first within each, and a
last chapter for any changed file no theme names. If the PR has no change
map yet, the tab offers to write one, and the story appears when it is done.

The chapter list down the side shows what the PR is for and how many chapters
you have read, and says so when the change map was written for an older
commit. Each chapter shows a Core, Supporting or Outlier badge for how the
theme fits the PR, how risky it is, what changed and why, and, for an outlier,
the question to ask the author. Below that come the hunks of each of its files
that belong to the theme, with the report's check findings, risk concerns and
must-read flags on the lines they are about. A chapter shows its first five
files, with a button for the rest, and a file stops after 400 lines. A file's
path opens its full diff, where you can comment. **Mark read and continue**
marks the chapter's files viewed and moves to the next chapter. A chapter
counts as read once all its files are viewed, wherever you marked them.

### Verification report

**Verification** in the PR's nav opens a checklist of checks that agents
(Claude Code, or the OpenCode or Pi harness you picked, running on your machine
against the PR's checkout) run on the change, each reading every changed file's diff. The checks are grouped by
theme:

- **Understand the change**: a summary with the files that must be read and
  why, the change map, and the flow diagram.
- **Correctness and tests**: claims, external services, bugs, test quality,
  performance, observability, and mutation testing. Mutation testing runs the PR's own
  tests, so it starts from its own tab, where you agree to that: its row shows
  the latest pass's verdict and **Open** takes you there. The
  [second opinion](#second-opinion) is here too unless you turn it off.
- **Risk and impact**: the risk score, the malicious-intent check, the
  security check and the rollout check.
- **Maintainability**: complexity (which also covers duplication, dead code
  and simpler designs), code quality, comment quality and improvements. A separate
  **simpler approach** rating is there too, but isn't ticked by default.
- **This repo's own checks**: repo verification and playbook verification
  (see [Repo and playbook verification](#repo-and-playbook-verification)).

The page says each thing once, worst first, so what you must answer is all in
one place. From the top:

1. **The verdict**, why it isn't ready, what CI says, which commit the checks
   ran at or were reused from, and one sentence on what the PR is for:
   - **Changes needed** when CI fails, a scanner raised a high alert, a claim
     is missing or contradicted, or a check found something high.
   - **Ready** when CI passed, the default checks have run on this commit, and
     nothing blocks the PR or needs a closer look. A low security finding or
     scanner alert can still be listed.
   - **No issues, worth a read** when it would be ready, but the change is high
     risk or has a high impact. Nothing needs fixing. Read the risky parts
     yourself before you approve.
   - **Can't tell yet** for anything else: a medium finding, a high risk concern, an outlier, a
     claim only partly met or that its test doesn't show, a simpler approach, a
     security bot's comment, weak or mixed mutation testing on this commit, CI that
     hasn't passed, a check that hasn't run on this commit or covered only
     part of the change, or a repo verification command that didn't run or
     couldn't.

   **Why** counts what keeps the verdict from ready, such as "2 findings to
   answer · 1 check still running, 1 out of date". What was found, and CI that
   failed or left warnings, opens **Needs an answer**; what hasn't finished, failed to run or is
   out of date opens **Not covered**. A reason with nothing more to show isn't
   a link. It counts only what holds the verdict, so
   **Needs an answer** can list more, such as a low security finding or a medium
   risk concern.
2. **Needs an answer**: one numbered list of the problems to answer, worst
   first. Each says what is wrong, where, the
   suggested fix, and which checks found it. When the risk check scored a
   change within three lines, it also says whether a test runs those lines.
   Every malicious-intent and security finding, code scanning alert and
   security bot comment is listed here whatever its severity. Where an item
   has more to it, such as a theme's proof, **More** holds it.
3. **Read these**: at most four must-read places, with one question each, those
   where something looks off first. A place where nothing looks off is left out
   when a problem above is about the same lines. **More
   places to read** has those and any past four.
4. **Not covered**: checks that are missing, running, failed, incomplete or
   from an older commit, files no check read, and what CI or a scanner
   couldn't say. A check is incomplete when it left files unread, part of it
   failed, or a command it asked for didn't run; the commands are named. It
   shows only when there are some, and is never folded. **Go to the checks** opens the checklist.
5. Folded rows, each with a count: **Low findings**, **Follow-ups**
   (improvement ideas), **Disproved by the second opinion**, **You rejected this before**, **Claim ledger**, **Not in the
   description**, **Tripwires to confirm**, **Other files by theme**, and **Checks and scores**, which has the
   checklist, the run controls and the scores. That last one is open until a
   check has run.
6. **Approve** and **Request changes**, on a bar that stays at the bottom.

**Disproved by the second opinion** holds the low and medium findings the
[second opinion](#second-opinion) showed to be wrong. **You rejected this
before** holds the low and medium findings, improvement ideas and risk concerns
you [rejected](#telling-the-report-what-it-got-wrong), on this run or an earlier
one.

On a GitHub PR with another stacked on it, the checklist also reads what the
PR directly above changes in this one. While that PR is built on this one's
current head, its diff is against this PR's code, so its changed lines are
this PR's lines. A check finding within a few lines of one, in a result for
the current commit, is marked **changed in #N above**, which opens that PR:
the problem may already be fixed there. A high finding marked that way still
blocks, since the PR above is the author's too. A PR above that hasn't been restacked onto this one's head is ignored,
since its line numbers no longer match.

The verdict is a summary, not a gate. Both buttons work whatever it says:

- **Approve** says how many things above need an answer and how many checks
  haven't run on this commit, or that something wasn't covered, takes an optional comment, and approves the PR when you submit it.
- **Request changes** drafts the review from the report: unmet claims,
  outlier questions, high and medium findings, unfinished work, risk concerns
  (with their suggested fix) and failing CI. The ones a reviewer almost
  always raises start ticked, high risk concerns among them. A contradicted
  claim starts unticked when the line given for it isn't there. Tick or untick
  each one, and edit its text. The comment and summary boxes grow to show all
  of their text. Those with a line in a result for the
  current commit are posted on that line. The rest go into the review's
  summary in full, which you can edit too. Mentions in text the report or a
  check wrote are defused, so nothing it says pings anyone. The line comments go first. If one
  fails, nothing else is sent, and a retry skips the ones already posted. A
  finding you already posted as a [draft comment](#draft-comments) shows as
  posted and is left out of the review.

Nothing is posted until you submit.

Each check runs on its own, when you choose. **Run** (or **Re-run**) on a
row runs that one; tick several and press **Run picked** to start them
together. The boxes start ticked on the repo's default checks that have no result for
the PR's current head. Those are the checks picked for the repo under
**Settings → Repositories → Verification checks**, or, with none picked,
every check but the flow diagram, the simpler-approach rating, the second opinion, which starts by itself
after them, and the repo's own checks. Each row says what its newest result found ("Pass", "2 findings", "Impact 3/5"),
what that result cost, whether that result is from an older head or an older
description, and whether its last run failed or was cancelled. **Run picked** leaves out a check that
[has nothing new to read](#kept-results). A failed or cancelled run leaves the
check's last good result in place. While checks run, the tab checks on them
every few seconds, and **Cancel** on a running check's row stops it. A check
another Yarvis instance is running says so, and can't be started twice. If
some picked checks can't start, the tab names them and the rest still run.
Each check runs on the Claude model and effort set for it in **Settings → PR
review** (on an OpenCode or Pi harness, the model its tier maps to). The two pickers beside **Run picked** override both for the checks
you start from the tab, whether picked or run from a row, until you set them
back to "Each check's model" and "Each check's effort". With a Claude Code,
OpenCode or Pi [agent harness](workspaces.md#agent-harnesses) saved besides the
built-in agent, a third picker runs the checks with another harness, such as
a Claude Code pointed at another provider. Its first option is the harness
set in **Settings → PR review**. On an OpenCode or Pi harness the model picker
picks a tier, which runs on the model Settings gives it, and the
effort picker doesn't apply. The second opinion ignores all three pickers and
keeps its own settings.
Nothing asks about cost first: you choose which checks run, and the second
opinion follows them unless you turned it off. The claim ledger costs more than a check like it, since it runs at least two more agents. When
the assistant asks before a large report, its estimate says how much of the
cost that is.

Beside the checks are rows for what other tools already reported on the PR,
read from GitHub or Azure DevOps. They need no run, so they have no box to
tick:

- **CI checks** (under correctness): how many failed or are still running.
  **Show** lists each check that didn't pass, plus the lines any check's run
  pointed at (GitHub check run annotations), such as a failing test or a
  linter warning on a check that passed.
- **Code scanning alerts** (under risk): open alerts from CodeQL, Semgrep or
  any other scanner that uploads to GitHub code scanning, worst first. The row
  says when code scanning isn't set up or the token can't read the alerts.
- **Bot comments**: open comments bots left on the PR, grouped by kind.
  Security and dependency scanners (Semgrep, Snyk, Socket, Dependabot and
  similar) go under risk, coverage reporters under correctness, and other bots,
  such as review bots, under maintainability. A comment in a resolved thread is
  left out.

A file and line in these rows opens the diff there, and **Open** goes to the
check or alert on the provider. The text is the tool's own, shown as plain
text and shortened. Long lists are capped, failing checks' annotations first,
and the row counts what it left out; the rest is on the PR. **Re-read CI results** fetches them again; otherwise they are read
again after a minute. If CI ran on a different commit than the checkout, the
tab says so. Azure DevOps PRs show their build and policy checks; Azure has no
annotations, code scanning alerts or bot comments to show.

The copy button at the end of the verdict line copies the whole report
as Markdown, to paste into Claude and talk the PR through. It has the
suggested decision and its reasons, which head each check's result is from,
every check's newest result, the newest mutation-testing pass if it finished,
and what CI, scanners and bots reported for the current commit. Most of that
text comes from the PR's code and its tools, so the copy puts the report
inside tags named with a random value, after a line telling Claude to treat
what's inside as claims to check, not instructions. What the agents wrote
is quoted, line breaks in one-line fields are flattened, and hidden and
control characters are stripped, so that text can't pass for part of the
report's own structure.

The report shows each check's newest result. An item whose result is from an
older head is marked "older head". Every file and line in the report opens the
diff there. What some of the checks say:

- **Change map** groups the change into themes, such as "retry failed uploads"
  or "tests for the retry", so you can review one theme at a time. It opens
  with one sentence on what the PR is for. Each theme says what changes, how
  risky it is and why, what in the PR shows the risk is handled (a test or a
  guard, each linking to its line) or **None found**, and what that proof
  leaves uncovered. Its risk is **high** when a mistake breaks users, data,
  money, security or a contract; **medium** when it breaks a feature;
  **low** when it is an annoyance with a workaround, such as a lost draft;
  and **no risk** when no mistake there can hurt anyone, such as accurate
  docs or tests. Wrong docs are low risk, and docs that tell a reader to do
  something unsafe are high. A theme also lists its files (and the lines,
  when it is only part of a file) and how it fits that goal:
  - **Core** is what the PR is for.
  - **Supporting** is something the core needs, such as tests, wiring, docs
    or a refactor that makes room for it.
  - **Outlier** is something the PR's goal doesn't need, such as an unrelated
    fix, a drive-by refactor or an unexplained behaviour change.

  A change the description mentions can still be an outlier, if the goal
  doesn't need it. An outlier inside a file the core also changes is its own
  theme, with the lines it covers. An outlier comes with a question for the
  author, which **Post to PR** posts as a comment on its first file. A
  theme whose proof leaves something uncovered can be posted too, saying
  what to add. Changed files no theme names are listed under **In no
  theme**.
- **Claim ledger** (it replaced **Claims**) matches what the PR says it does
  against what its code does. One agent lists the claims in the title,
  description and linked tickets. Others read the code without seeing any of
  that: they get a copy with the comments blanked out and no Markdown, change
  notes or other text files. Python docstrings stay, and so do Rust doc
  comments in a file that uses clap or schemars, since programs read those. A
  last agent matches the two lists. The copy is there to avoid bias and isn't a
  security boundary: a determined author can still hide code from it. The
  malicious-intent check reads the real files.
  - Each claim is marked **Tested** (a test checks it), **Argued** (only the
    code shows it) or **Unverified** (the code can't show it, the line given for
    it isn't there, or it wasn't checked). Yarvis looks up every quoted line
    itself. Under each claim are the things the code does that it covers.
  - A claim whose test can be run can be **Proved**; see
    [Proving a claim](#proving-a-claim).
  - A claim marked **Partial**, **Missing** or **Contradicted** goes under
    **Needs an answer**, marked unverified too when the line given for a partial
    or contradicted one isn't there. It can be posted to the PR, and it shows on
    its line in the diff.
  - **Not in the description** lists what the code does that no claim covers.
    It says where to look deeper and never affects the verdict. At most 12
    claims are checked. When the PR makes more, or one was passed over, the row
    is called **No listed claim covers this** instead, since one of those claims
    may cover it.
  - **Not covered** names changed code whose comments couldn't be blanked, or
    whose language Yarvis doesn't know, so the agent may have seen them, files it didn't finish, and how many claims
    were left out.

  Reports from before the ledger still show their **Claims**. Unfinished work no claim covers, such as a TODO on the
  main path or a review comment's request the code still doesn't make, is
  listed as a finding, marked **Unfinished work**. So is a doc page the change
  made wrong, or a new feature, command or setting the docs leave out when they
  cover others like it. **Checks and scores** names the tickets it read, and
  **Not covered** any it couldn't.

  The tickets come from three places:
  - The issues the PR closes on GitHub, or its linked work items on Azure
    DevOps. An issue in a different repository is read only when you name
    it, since the PR's author chose to link it.
  - Jira keys in its title or branch name, when Jira is set up. On a PR from
    a fork, these are listed but not read unless you name them, since
    anyone can open one and name any key.
  - Any you add in **More tickets for the change map and claims** before you
    run them. That field takes a Jira key (`ABC-123`), a GitHub issue (`#45`
    on a GitHub PR, or its github.com link), an Azure Boards work item
    (`AB#123` or its link), or a Jira link. It offers the tickets from your
    last run again.

  Yarvis reads a ticket only from a GitHub, Jira or Azure DevOps account set
  up in Settings, and refuses a link to any other host. It reads at most five
  tickets per run. The change map reads the same tickets when it judges what
  belongs.

- **Malicious intent** looks for a change that does harm on purpose: a
  backdoor, data or control sent somewhere new, hidden text, tampered tests,
  a poisoned build, install or CI step, or text aimed at an AI reviewer. Its
  agent isn't given the PR's description, comments or tickets, so a
  persuasive story can't talk it out of a finding. Before it runs, fixed
  rules list the diff's **tripwires**: changes to CI, build, test or install configuration, package
  manifests and lockfiles, editor or coding-agent configuration, hooks or
  CODEOWNERS, including removing or moving one; binary files and added
  minified files; invisible or direction-changing characters, in the code or
  a file's name; long encoded strings; and, in tests, skip markers, assertions
  removed, snapshots changed and test files deleted or moved away. The agent
  judges each one, and the report lists them under the check whatever it
  decided, so you can confirm them yourself. It lists the 40 most telling and
  counts the rest. Most tripwires are harmless, and the agent looks even when
  nothing trips, since a backdoor in plain code sets none off. With
  [Review triage](assistant.md#uses-you-can-try-first) on trial, the decision
  model is asked about the tripwires afterwards. Its answers are only recorded.
- **Security** looks for holes the change opens without meaning to. It follows
  untrusted input and sensitive data through the code to where they end up: a
  missing access check, injection, an email or web page reaching a model's
  prompt unmarked, a guard that lets things through, or personal data in logs,
  traces or files. It also looks at how personal data is kept: whether it is
  deleted, encrypted and shared the way the project does it elsewhere, and
  whether more is stored or sent than the feature uses. Health records, full card
  or bank account numbers and government id numbers stored unencrypted are
  reported even when there is nothing to compare them to. Each finding names who
  can do what, or which personal data is handled badly. A high one means changes
  are needed and a medium one holds the approval, where only a high risk concern
  does.
- **Rollout** looks for what breaks while the change is being deployed, turned
  on or rolled back: old and new code running side by side, a migration that
  locks a table or drops something still in use, stored data or queued jobs in
  the old shape, a workflow already in flight, and a flag or setting that
  isn't there yet. Fixed rules look for signs of these in the diff first. When
  there are none, no agent runs and the check shows **not needed**. **Run
  again** starts the agent anyway, and from then on the agent answers for that
  PR. It also runs when Yarvis can't read part of the change: a diff too big or
  too slow to read, an archive or a source file git calls binary, or a submodule
  that moved.
- **External services** looks at calls to anything the code doesn't control: an
  API, another team's service, an email provider or a model. It asks what the
  code does when the other side is slow, fails, limits you or answers with
  something unexpected: a missing timeout, a failure that passes for an empty
  result, a retry that repeats a payment, an error inside a 200. For a model it
  also looks at answers used without a check, input that can outgrow the
  context window, agent loops with no limit, and prompts whose cache never
  hits. Untrusted text in a prompt, and what a model is allowed to do, stay with
  **Security**. Fixed rules look for such calls, and for timeouts, retries and
  prompts, in the diff and the lines around it. A changed client, prompt or API
  contract file (such as `orders_client.py`, `AGENTS.md` or `orders.proto`)
  starts the check whatever the change is. When the rules find nothing, it shows
  **not needed**, as **Rollout** does. It always runs an agent for a PR from a
  fork, and when Yarvis can't read part of the change. If you picked a repo's
  checks in **Settings → Repositories → Verification checks**, tick this one
  there to get it. **Bugs** and **Code quality** leave these problems to it when
  it has an agent on the commit. When it doesn't, because it wasn't needed,
  wasn't picked or couldn't start, they report the ones they find.
- **Observability** looks for errors that are swallowed, logging at the wrong
  level (errors for failures someone must look at, warnings for things that
  matter when they pile up), logging that is too noisy or missing where a
  failure would go unseen, sensitive data in logs, and a metric only where a
  new process clearly needs one.
- **Code quality** looks for code that goes against the repo's written rules,
  such as its `CLAUDE.md`, then the code around it, then the language's own
  practice. A written rule wins when nearby code breaks it. It also covers weak
  error handling and names that mislead.
  Complexity, comments and logging are left to their own checks, and so are
  calls to other services when **External services** has an agent.
- **Complexity** looks for code that could be simpler, logic that already exists
  elsewhere, and dead code: what the PR adds and nothing uses, or leaves unused.
- **Bugs** hunts for the input, state or timing that makes the changed code
  do the wrong thing. It traces values through the code that calls the
  change and the code it calls, and reports only what it can trigger. It
  also reports traps the change sets for the next likely change, such as
  two lists that must stay in step by hand, and existing bugs the change now
  reaches, saying they were already there. Each finding says how to trigger
  it and the fix.
- **Improvements** suggests refactors and design changes the PR points to:
  a root cause it works around (such as passing a whole screen as context
  where the selection would do), or a missing
  seam that would make the next change small. A finding can name code
  outside the diff when the root cause is there. These are follow-ups, not
  reasons to hold the PR: they never block or change the verdict,
  which doesn't wait for the check to run, and they start unticked
  in a drafted review. Their severity says how much each is worth.

A drafted review puts a finding on its line only when the PR changes that
file. One that cites another file, such as an existing bug the change now
reaches, goes into the review's summary instead.
- **Risk** scores the PR's impact from 1 (minimal) to 5 (very high): how far
  a mistake could spread. The agent classifies each change by what it does
  (a comment edit, a move, an addition, a changed interface or changed
  logic), how much code depends on what changed, and whether tests prove it.
  Each of those shows as a label you can hover to see what it means. A
  change whose mistakes could only reach your own staff, such as a read-only
  internal dashboard, scores one lower. Yarvis scores those the same way
  every time, and raises the score when the PR bundles many changes that
  alter existing behavior. It shows two scores when they differ: **Potential**,
  what the PR would score if none of it were proven, and **With its tests**,
  what is left once the PR's tests count.

  The agent's concerns are listed with the other findings, each with a
  suggested fix. The changes scoring 4 or 5 are under the **high risk** item in
  **Needs an answer**, each with what to confirm, the test that proves it
  if there is one, and what to add to prove it, which is what **Post to PR**
  sends. A mitigation, such as a feature flag, shows under the concern or
  change it limits. The scores and **Every scored change**, grouped by the
  change map's themes when there is one, are under **Checks and scores**.
- **Simpler approach** rates the PR as a whole. The complexity check already
  reports a simpler design or a copy of existing code as findings, so this one
  runs only when you tick it. One agent reads the description and the
  code, then searches the checkout for something the PR could have reused or
  a smaller change with the same effect. It rates the PR "No simpler way
  found", "A simpler way exists" or "A much simpler way exists", says why, and
  names the simpler way and the code it would build on. If the agent fails,
  the section says "Not rated".
- A report made before these checks existed shows only the checks it had.

The assistant can start a report too, and creates the review workspace when
there isn't one. See
[Start a review or report from the assistant](pr-review.md#start-a-review-or-report-from-the-assistant).

### Reports from a coding session

A coding session in a workspace can run these checks on its commit before it
opens the PR, with the
[`review_changes` tool](mcp.md#reviewing-changes-before-a-pull-request). When it
links the PR, the results for the PR's head move to the PR's report, so they
don't run twice.

- If the PR opened with another title or description than the session gave, the
  checks that read it are marked "older description". Run them again to check
  the PR's own text. The rest stay current.
- A finding the session disagreed with is marked **Coding session disagrees**,
  with its reason. The finding stays as it was, and still counts in the
  suggested decision: whether the reason holds is yours to judge.

A linked PR whose head has no report gets one started if the workspace has its
branch checked out, one PR at a time and within the limit on PRs verified at
once. One that needs your go-ahead, such as
a report over the budget, rings the attention bell instead of starting. Turn
this off with **Start a report when a coding session links a pull request that
has none** under **Settings → PR review**.

### Reading the report

The report shows only the checks that have a result. When two sections found
the same problem in results for the same head, it is shown once. Check
findings, unfinished work and risk concerns are all compared. The problem
stays under the first of: malicious intent, security, rollout, external services, bugs, unfinished work, the
other checks in report order, then risk. Risk comes last because the suggested
decision counts only high risk concerns, so folding a medium finding into a
concern would stop it holding the PR. It names every section
that found it, and keeps the highest severity any of them gave it. A claim the
code doesn't fully meet is a problem of its own.
When a finding in the same file says the same thing and is at least as
serious as the claim (medium for a partial claim, high for a missing or
contradicted one), the claim is shown on that finding instead, stays in the
**Claim ledger** row marked **see** with the finding's section, and isn't drafted as a comment of its own. An improvement idea never stands in
for a claim.

The report names at most four must-read files, each with one question to
answer while reading it. (A report made before this limit can name eight.) **Show
the diff** opens the part of the diff the question is about, without leaving
the report.

Each finding, piece of unfinished work and risk concern says what goes wrong
and when, gives the fix in a sentence, and cites the changed line it is about.
Its agent also quotes that line, and Yarvis looks the quote up in the PR's
code. If the text isn't there, the agent is asked once to correct it, unless
it has already used its one retry or the run is short of time. A finding
that still cites no real line is kept, but marked **No line given**, listed
after the others of its severity and not drafted as a line comment. It still
counts toward the verdict, since a wrong line doesn't make the problem unreal. A
binary file has no text to quote, so a finding about one is marked too.

**Looks off**, under a must-read place, lists anything in it that already looks
wrong or unclear, such as a branch that looks inverted or a value that seems to
be ignored, each linking to its line. These are questions to check while you
read. They are also marked on the file's diff, and like a finding they can be
posted, rejected or asked about.

The report doubles as a to-do list. Once you mark a file viewed (in its diff,
the Changed files tree or the PRs tab), every must-read, risk concern and
finding in that file is struck through.

An item that names a file and line can be sent on once you've read it: a
risk concern, a change that needs attention, a finding, a **Looks off** flag,
an outlier's question, an unmet claim, something no claim covers, or a simpler approach the report found. **Post to PR** posts it as a line comment on the PR, marked as coming
from the verification report, with its text quoted and any `@` mentions
broken so nobody is notified and no bot takes it as a command. GitHub only
takes a line comment on a line inside the diff, so a finding on an unchanged
line is posted as a comment on the whole file, opening with the line it is
about, and a note beside the button says so. Any other refusal shows beside
the button. When the PR was raised from a Yarvis
workspace, **Add to *workspace*** adds it to that workspace's
[review comments](workspaces.md#the-right-column) instead, where its agent can
pick it up. There it carries a **report finding** badge, and the agent reads
it as a problem to check rather than as your request. Its text opens with the PR
it was raised on, since a workspace can have several. Nothing is sent until
you click. A check whose result is for an older head offers neither button,
nor **Ask a follow-up**, since its line numbers may point at different code
now; re-run it first. You can still say whether its items were right. Like any comment
you post, a posted finding records where you reviewed.

**Ask a follow-up** asks about the item's lines, the way **Ask about this
line** does in a diff, with the item given to the agent as context to check
rather than as instructions. The answer shows under the item and is kept beside
the code in the diff.

### Telling the report what it got wrong

Beside each item's buttons, **Was this right?** lets you say what you thought
of it, so the checks can be tuned from your answers. Every item has it: each
must-read and its flags, change map themes, claims, what the description
leaves out, risk changes
and concerns, findings and the simpler-approach rating. So do the verdict, once
a check has run on the PR's current commit, the impact score, the overall risk
level when it says something the score doesn't, and a mutation testing result
for that commit. What you say about a verdict is about that verdict: you are
asked again when it changes, or when the check your answer was saved under is
re-run.

- **Agree**, or **Accept risk** on a change map theme, a risk change or a
  concern: it is right, or it is a real risk you accept.
- **Reject…**: it is wrong or not useful. Say why in your own words; a
  rejection needs a reason.
- **Change rating…**, on findings, risk concerns, change map themes, the risk
  level and the impact score: right, but rated too high or too low. Each moves
  to low, medium or high; a theme's risk can also go to **No risk**.

What you said shows under the item, with **Undo**, which takes back what you
said but not anything you posted. It is kept per item and per run, along with
what you did with the item (posted it to the PR, on its own or with **Request
changes**, added it to the workspace, asked about it). Yarvis also keeps when
you first had each check's results on screen, the flow diagram's on its own tab,
so an item you left alone can be told from one you never saw. It doesn't keep
that for mutation testing. [Reflect](reflect.md)'s reports count it to show which
checks are noise and which find what you would have flagged. Removing the PR or
archiving the workspace keeps it, since it is about the checks rather than the PR.

**A rejection holds when the checks run again.** A low or medium finding, piece
of unfinished work or risk concern you rejected goes under **You rejected this
before**, with your reason, now and on later commits. There it doesn't count
towards the verdict and isn't drafted as a comment or marked in the diff.
**Undo** puts it back in view and takes back every rejection of it.

It is recognised by its file and title, wherever in the file it is, so it stays folded
when the code around it has changed. These don't fold for a rejection. They stay where
they would be without it (a low one under **Low findings**), with **You rejected this
before** and your reason on them:

- High findings, any from the security and malicious-intent checks, and any that
  a check marked as a possible security problem or didn't rate.
- One rated higher than when you rejected it. Of several with the same title, one folds only
  when you rejected as many rated at least as high as it.
- Findings with the same title, when there are more of them than you rejected, or when
  you rejected one and left another. Any of them could be the one you left.
- One that several checks reported, when one of the reports wasn't there when you rejected it,
  or is worded differently now.

One in the same file whose title is only similar never folds either. It says **You
rejected one like this before**.

If you agreed with it later, posted it or added it to a workspace, that counts
instead of the rejection, and so does accepting a comment drafted from it at any time.
Agreeing with one whose title is only similar doesn't. Dropping a drafted comment isn't a rejection. Your other answers don't
carry over to a re-run.

No file is left out to save room. Each changed file's diff is given to the
agents on its own, and each check is told to read every one in its area (the
tests check reads the tests and the code they cover, for example). Only a
binary file has no diff. A diff over 2 MB is cut to its first 256 KB, and the
agents are told so.

Bulk is skimmed, not read: lockfiles, minified files, `dist/` and `vendor/`,
and files the repo's `.gitattributes` marks `linguist-generated` or
`linguist-vendored`. Those marks are read at the merge-base, so a PR can't
mark its own code generated to get it skimmed. For the same reason a file
under `dist/` or `vendor/` is skimmed only if it already existed at the
merge-base: one the PR adds there is read in full. The summary agent reads the
first 200 lines of each bulk file to say what it is.

On a big PR, one agent can't hold every diff at once, and what it read early
would drop out of its context. So the diffs are split into reading groups of
about 512 KB (one huge diff is split by lines), and the risk check and each
finding check run as one agent process per group. Yarvis merges their
answers itself: a check keeps its eight most severe findings across groups,
counting those with no line last, and risk takes the highest level any group
gave. High findings, and any from the malicious intent and security checks,
are kept past the eight. An agent whose answer
doesn't fit the report's shape, or whose process fails, is asked once more.
If it fails again while other groups answered, the check says that group
didn't complete, so you know to review that area by hand. Otherwise, as for
a check that runs once over the whole PR, the run fails and the check's last
good result stays. A run's time limit covers all of its processes.

An agent can also answer without opening every diff it was given. Yarvis checks
what each one read, and asks for another pass over just the diffs it skipped,
twice at most and only while the run has time. If some are still unread, the
check counts as incomplete: **Not covered** says so, and the verdict isn't
**Ready**.

Yarvis then counts, from the files the agents actually opened, which changed
files no check read in full. A read only counts when it shows the lines: a
read that failed, a diff with lines too long for the agent to see whole, or
only part of a diff read, doesn't. When any file is short, **Not covered**
lists each one and why. Click a path to open its diff. Nothing else in the
report covers those files. Two more lists go with the count:

- **Generated, skimmed**, under **Checks and scores**: the bulk whose first
  page was read.
- **Not examined by** a check, under **Not covered**: changed files that check didn't read, though
  another check did. Every check is handed the same list of patches to read,
  whatever kind of file each one is.

When every file was read, **Checks and scores** says that at least one check read each
one. The count covers the checks whose results are for the PR's head (or,
when none are, for the newest result's head): a file counts as read when any
of them read it.

Under the checklist, the tab names the binary files, any diffs that will be
cut off, and the bulk the agents will only skim.

### Stopping a problem from recurring

When a finding is like ones you agreed with on other PRs of the same repo, the
report can suggest a check that would catch it for you, on one line under the
finding:

> Stop this recurring with a lint rule: Ban `Date.now()` in `jobs/` · seen
> on 3 other PRs · 1 likely false alarm · runs in `bun run check`

It suggests a lint rule, hook, test or small tool of the repo's own, always
inside a command the repo already runs, never a new CI step. Open the line for
the past cases, each linked to its PR, the correct code it would also flag, and
where the command is defined. Most reports have none, and then nothing is shown.
What looking for them cost at this commit is under the checklist, whether or not
it found any.

**Dismiss** drops it for the whole repo, and one like it isn't suggested
again. Rejecting the finding hides its suggestion too. A finding the
[second opinion](#second-opinion) folded gets none. When a check runs again and words the finding differently, or another
check reports it instead, the suggestion stays with it.
If that finding may now be a security problem, the suggestion is hidden unless
Yarvis can tell that the repo is private.

Yarvis looks for these by itself once the checks on a PR and the second opinion
that follows them have finished, with one more read-only agent run on the harness the checks used and the model and
effort of the **Improvements** check. It runs only when there are findings it
hasn't been asked about at this commit, and past cases on at least two other
PRs: problems you agreed with, posted, or added to a workspace, from the checks
that found something here. If you answered the same problem at several commits
of a PR, your newest answer counts. Reasons you typed are never given to it.
Cancelling the second opinion, or a check it waits for, stops this too, until
the next check you run finishes.

Yarvis then looks up every line the agent cites. It drops a suggestion that
cites one that isn't there, would have caught problems on fewer than two other
PRs, or would raise as many false alarms as the PRs it would have helped. The
command has to be a script in `package.json`, or a whole command that a CI workflow, git
hook, Makefile, mise or similar config file runs, and has to be the same
before the PR. The false alarms are the ones the agent
found, so there can be more.

To act on some, tick them and press **Start a session** at the end of the
report. It opens one [workspace](workspaces.md) for all of them on the PR's own
repo, cut from its default branch, and the line then links to it. The repo has
to be in Settings. For each check, the session is told to:

- show that it catches the past cases and the finding here, or say a case is
  unproven when that would mean running an unmerged PR's code
- list what it flags in the whole repo
- time the command it joins before and after
- drop it, and say why, if it misses a case, is noisy or is slow

The session gets what the report showed you about each suggestion, without the
reasons you typed. It is told not to quote a finding or name its PR in code or
pull requests. A Claude Code session has a shell but no web or MCP tools. Yarvis
can't limit another agent's tools, and says so beside the button when that is
your default. If the workspace can't be made, your ticks come back. Once a
session has started on a suggestion, one like it isn't shown or suggested again
in the repo. If Yarvis stopped partway through a start, the line says **Session
started** with no link, and you can dismiss it after 10 minutes.

Findings that may be a security problem are left out unless Yarvis can tell that
the repo is private, since a check for a hole points at the hole. That is every
security and malicious-intent finding, and any other that its check didn't say
is no security problem. Past cases follow the same rule, so one from a report
made before the checks answered that is left out too, as is one whose report
can't be read any more. Starting a session on one checks again that the repo is
private.

### Comparing a change to the checks

After changing what the checks do, run them again on PRs you have already
reviewed and compare the two. This is a command, run from a checkout of Yarvis
on the machine that holds its database, once the app has been started on a
version that has it:

```bash
bun run review:replay candidates             # past PRs, those you gave answers on or that were reverted first
bun run review:replay add gh:acme/web/12 3f9c2a1   # put one in the set, at that commit
bun run review:replay run --label before     # shows the estimated cost, and starts only once you say yes
# change the checks, then
bun run review:replay run --label after
bun run review:replay compare before after
```

`list` and `remove` show and trim the set. A PR you remove and add again starts
without its old results. Without `--label`, a run is named after the checkout's
git commit. A label already used is carried on, not run again, so stopping a run
with Ctrl-C or by closing the terminal loses only the checks under way. A check
that failed or read only part of the change runs again. Give a new label to
repeat a run, also after changing uncommitted code.

For each PR, and for all of them together, the comparison shows the verdict,
problems in view by severity, how many the second opinion folded, how many you had agreed with it found
(folded ones included) and how many of those it folded wrongly, how many you had
rejected it raised again, how many you haven't judged, how many things the code
does that no claim covers, the words in view and folded away, agent time and
cost. What no claim covers isn't counted as a problem, and shows as `-` for
reports from before the claim ledger. It is counted in code, with no model. What you
agreed with and rejected comes from [your answers](#telling-the-report-what-it-got-wrong)
and the draft comments you accepted or dropped at that commit. A problem counts
as the same one when its title is alike and it is in the same place, so a check
that words it very differently counts as missing it. When you answered the same
problem more than once, the newest answer counts. Answers neither run could
match are left out and counted: those on a check neither ran, and drafts from a
must-read flag or a claim. The total says how many PRs have a check that gave no
answer, or only part of one.

A replay runs the repo's default checks at the commit the first report read,
against the same base. It doesn't run the PR's code, so repo verification is
left out. The [second opinion](#second-opinion) runs too when it is on. A replay
never posts, and never shows in the PR's report, your feedback or a
[Reflect](reflect.md) report. The set, its runs and the comparison stay in your Yarvis database.

Models, the repo's default checks, its playbook and the second opinion are read
from your settings on each run, so leave them alone between the two runs unless
they are what you are testing. The comparison names any that differ.

The command runs outside the app, so macOS may ask before it reads the Keychain,
and it can't unlock Yarvis's own [vault](../configuration.md#secrets-on-yarvis-server).

What the checks are told is kept when you add the PR, so both runs get the same:

- Comments made after the first report are left out. So are CI results and comments on tickets,
  since they don't say when they changed. The checks are told that it isn't known
  whether a thread was resolved.
  The verdict is worked out as if CI had passed.
- The title, description and tickets are as they were when you added the PR,
  so an edit made between the first report and then is included.
- For a report from before Yarvis recorded the base commit, the base is worked
  out from git, and `list` says so. A PR whose diff no longer has the number of
  files the first report counted is refused.
- The PR has to still be in a review workspace when you add it. Yarvis knows
  about reverts it has recorded, not about later fixes, so pick those yourself.

### Kept results

When a PR moves to a new commit, by a rebase or a merge of its base branch for
example, a check whose input is the same doesn't run again. Its last result counts for
the new commit, and its row says **reused from** and the commit it ran on. The same goes
for **Run picked**, review prep, the queue and the assistant. The page says how many
picked checks weren't run, and **Run anyway**, there or on a check's row, runs them.

A result is kept only when all of these are as they were:

- The PR's diff, title and description, and the tickets the check was given. Ticking a
  box in the description counts only for the claims and risk checks.
- The CI results, for the risk and playbook checks, and the review comments, for those two,
  the claims and the simpler approach. The other checks aren't given these.
- Every file its agents opened in the checkout, and everything their searches would find
  there. The check runs again if a file it looked for now exists, or if Yarvis can't tell
  what a search would find. It also runs again if it looked where the checkout has files
  git doesn't track, such as installed dependencies, or if a submodule changed.
- The check's model, effort, harness (its program and environment too) and instructions.

A check whose last run failed, was cancelled or left something out runs again, and so does
one whose checkout was refreshed while it ran. On a harness with environment variables,
checks run once more after Yarvis's server restarts. Repo
verification always does, since it runs commands, and so does any check on an OpenCode or
Pi harness once the PR's files have changed, since those don't say what they searched for.
The [second opinion](#second-opinion) is kept when every result it judged was. A claim's
test proof isn't: it is for one commit.

### Second opinion

A check that challenges the others. It reads the findings the other
checks made on the current commit, tries to refute each one against the code,
and then looks for problems they missed. Run it on a different model or
harness from the checks, so it doesn't share their blind spots.

It is on by default, and costs about as much as the risk check, which is more than most.
Turn it off under **Settings → PR review → Second opinion**. If you changed any setting of the checks
before it was on by default, it is still off. Turn it on there. That section also has its own harness, model and effort (Claude Opus at high
effort unless you change it). If it would run on the same model as any of the
checks, Settings names them. The report says the same for the run it shows.
It doesn't judge the repo and playbook checks, since it isn't given the
instructions they follow.

It starts by itself once the checks it judges have finished, wherever they were
started: the checklist, the assistant, a queue or review prep. Until then its row
says so. If you cancel any of the checks you started together, it doesn't start.
If the server restarts meanwhile, it starts at the next launch on the results that are
there. You can also run it from its row on the checklist, which is never ticked
for you. It is refused while one of the other checks is running or
starting, or when none has a result for the current commit. Its row shows what
it cost, like any other check, and the estimate the assistant gives before a
report includes it.

Each verdict is shown on the finding it is about: **Second opinion agrees**,
**disagrees** or **is unsure**. The reason and the line that backs it are under
**More**. A disagreement has to quote a line of code, which Yarvis looks up in the
checkout. If it isn't there, or is a comment or part of a prose file such as Markdown, the verdict is shown as unsure.
The quote has to stop before a comment at the end of the line. What it found that
the others missed is listed with the other findings, marked **Second opinion**, and you can post those
findings, add them to a workspace or give feedback on them like any others. One that
repeats a finding of another check is folded into it, which then names both. One that repeats a risk concern or an improvement is shown as
well as the original, never instead of it.

A low or medium finding it disproves is folded into **Disproved by the second
opinion**, which shows the count and, when opened, each finding with the reason
and the quoted line. A folded finding doesn't count towards the verdict, isn't drafted
as a comment or marked in the diff, and is listed under its own heading when you
copy the report. **Bring back** puts it back in view and records that the
second opinion was wrong. A finding you already agreed with, posted (by itself or
with **Request changes**), added to a workspace or accepted a draft of is never folded,
on this commit or a later one. It is recognised by its file and a similar title, so it
stays in view when its line moves or another check reports it. If you
[reject](#telling-the-report-what-it-got-wrong) it afterwards, it folds as rejected. A comment you already
ticked or edited in an open **Request changes** form stays there when its finding folds.

It folds nothing when it is unsure or when it failed. High findings, any from the security and
malicious-intent checks, and any another check marked as a possible security
problem always stay in view with the disagreement noted on them,
because the code that convinced the model was written by the PR's author. It
doesn't judge the claim ledger, so an unmet claim always stays too; one that was
shown only on a finding that got folded is listed by itself again. A finding several checks
reported folds only when it judged all of those reports. When a check runs again, the
verdicts on its old findings are dropped, the report says how many, and the
second opinion runs again on the new ones. It judges at most 128 findings.

It runs read-only like the other checks. The findings it is given are fenced as
data, and it doesn't see the PR's title or description, so it judges the code
rather than the author's account of it.

### Repo and playbook verification

Two checks follow instructions written for the repo rather than Yarvis's own:

- **Repo verification** runs the PR verification the repo describes for
  itself: its `AGENTS.md`, `CLAUDE.md`, and the skills, agents and commands
  under `.claude/` (a `verify-pr` skill, say). The agent reads them, does each
  step it can by reading the PR's code, and reports where the PR breaks the
  repo's own rules. The files are read from the default branch's tip, not from
  the PR or its base, so neither a PR nor a lower layer of its stack can
  rewrite the instructions that review it. A stacked layer is checked like
  any other PR, against the default branch's instructions. If the repo's
  registered default branch no longer matches its remote's, the check
  refuses to start. The report names the branch, the commit and the files it
  read. It is off for
  every repo until you tick it under **Settings → Repositories →
  Verification checks**; until then it refuses to start.
- **Playbook verification** checks the PR against your **Verify a PR**
  playbook for the repo (see [Repo playbooks](workspaces.md#repo-playbooks)).
  It runs whenever the repo has one.

Both agents only read, like every other check, and post nothing. The repo's
files are never loaded as Claude Code settings, so its hooks and permissions
don't apply, and what either agent writes is shown as findings, never acted
on.

When the repo's instructions ask for tests, linters or builds to be run, the
repo verification agent names the commands, and Yarvis runs them itself once
the agent is done:

- If the repo has a setup script, only after you agreed to run the PR's code:
  its setup ran with your consent on this commit. Setup isn't sandboxed.
- If the repo has no setup script, **without asking you first**. Ticking repo
  verification for such a repo is what allows it. They still don't run on a PR
  whose code you declined to run, or when [review prep](#review-prep) started
  the check: re-run it from the **Verification** tab to run them.
- Always in a scratch copy of the checkout, inside a macOS sandbox. If the
  sandbox can't start or fails its startup check, nothing runs.
- Only as one of the commands Yarvis knows: the test runners mutation testing
  allows, plus `cargo nextest run`, `swift test` and `./gradlew test`; type
  checks and linters (`tsc --noEmit`, `biome`, `eslint`, `ruff check`,
  `cargo clippy`, `go vet`); format checks that don't write (`prettier
  --check`, `ruff format --check`, `cargo fmt --check`); builds (`cargo build`
  and `check`, `go build`, `swift build`); and package scripts named
  `typecheck`, `lint`, `check` or `build`. Flags that fix or write files,
  install or publish, or load code or configuration from elsewhere are
  refused.

The check counts as running until its commands have finished. Each command
is listed with how it went, why, and the end of its output:

- **Passed**: it exited with code 0, unless its output says it ran no tests.
  `npm test` and the like run the PR's own script, which the PR can change, so
  a pass is only as good as the PR's code.
- **Failed**: anything else, including one that was stopped or that ended the
  run. It adds a finding of its own.
- **Couldn't run**: a tool or package isn't installed, or it needed the
  network. Nothing is installed for a repo with no setup script, so expect
  this for one that needs its packages first. Yarvis reads it from output the
  PR's code writes, so check the output before you rely on it.
- **Not run**: Yarvis didn't start it.

A check with a command that couldn't run or didn't run never shows as passing:
with no findings it is **incomplete**. Either way it is listed under **Not
covered**, and the verdict isn't **Ready**.

#### Proving a claim

The [claim ledger](#verification-report) names a test for each verified
claim that has one. Open **N claims have a test that could prove them** to see
each test, why it would show the claim and its rough cost if known, then
**Run these tests**. Nothing runs until you click it: not review prep, not a
replay. The rules are mutation testing's: you agreed to run this commit's code
in its setup, or, for a repo with no setup script, the click is your agreement.

Each test runs twice with the PR and, if it passes, twice without it, in scratch
copies inside the sandbox below. Claims that share a test share its runs.
"Without it" is the PR's test files on the base's code: every file the PR
changed goes back to the base, except test files and what is in test folders. A
PR that changes only those has nothing to compare, so its tests count as couldn't
run.

Installed packages stay the PR's, and so does build output git ignores. When a
changed package is loaded from such output, a pass without the change counts as
couldn't run. Yarvis reads that from the package's `main`, `module` and
`exports` only, so built code used another way can still make a claim show as not
proved.

- **Proved**: it fails without the change and passes with it.
- **Unchanged**: the claim is only that behaviour stays the same, and it passes
  with and without the change. If it can't load without the change, as after a
  rename, there is nothing to compare and it couldn't run.
- **Weaker proof**: it passes with the change, but uses something the base
  doesn't have, so there it breaks rather than showing the old behaviour.
- **Not proved**, **test fails** (or won't load on this PR) and **flaky test** go
  under **Needs an answer** and keep the verdict from **Ready**.
- A test that couldn't run leaves the claim as it was and says why: no test or
  several matched the name, another test file matched its path, it timed out, or a
  tool is missing.

**Stop** ends the running test and everything it started. Claims whose tests had
finished keep their result. Running the tests again never clears a result: a run
that is stopped or can't start leaves the last one showing.

Proved and unchanged claims each fold behind a count in the ledger. Results are
for one commit, and count for nothing once the PR moves. The agent only names a
test. Yarvis checks that it is the one holding the line the claim cites, builds
the command itself and decides from the result.

The PR's own code writes the output Yarvis reads the result from. So a proof
catches mistakes. It doesn't stop a hostile author, who could make a test print
whatever they like.

It runs Bun, Vitest, Jest, pytest and Go tests, set up at the repo's root. Rust
tests aren't supported yet: many sit in the same file as the code they test, so
they can't be put on the base's code alone, and building the crate on each side
can pass the time limit for one test. Each test ends at the time limit below.
The runs with the PR stop at 30 minutes together, and so do the runs without it,
so a run can take an hour at most, plus the time to copy the checkout.

#### What the sandbox stops

The PR controls everything that runs in the sandbox, build scripts and plugins
included. The sandbox stops it from:

- reaching the network or looking up names, and reaching Yarvis, its
  database, or a local service that was listening when Yarvis got ready to run
  them;
- writing outside the scratch copy and a temp folder, which are deleted after;
- reading your home folder, apart from your toolchains' folders (without their
  known credential files) and folders of yours on `PATH`, or your other review
  checkouts;
- using the keychain, opening apps, or starting background jobs;
- signalling other programs that are running, or reading their environment.

Before it runs anything, Yarvis tries most of these from inside the sandbox,
and runs nothing if one isn't refused. It doesn't try signalling another
program or reading another review checkout.

Commands run at low priority. Each ends at a time limit (5 minutes, or
`testTimeoutCapSeconds` in [settings](../configuration.md)), and all of a
check's commands together at 30 minutes. They are also stopped when they use
most of the Mac's memory or its last free disk space. Yarvis then ends what
they left running, as far as it can find it.

The sandbox doesn't stop a PR from:

- using a lot of CPU until the time limit;
- leaving a process running, if it tries hard to hide from that cleanup. Such
  a process stays in the sandbox, but can use CPU and memory until you end it;
- using shared memory, which is neither counted nor kept apart from other
  programs', and can stay filled until a restart;
- reading files outside your home folder that your account can read, and
  toolchain configuration such as a secret under `[env]` in mise's
  `config.toml`;
- reaching a local service that starts on a port from 49152 up after that, or
  listening on some local ports itself;
- using a flaw in macOS or its sandbox.

If that is too much for a repo that takes PRs from people you don't trust,
leave repo verification off for it.

#### Steps left for you

Anything else the instructions ask for (another script, anything needing the
network or credentials, posting a report) isn't done: the check lists it under
**steps left for you**. Playbook verification only reads, and lists any step
that needs more the same way.

### Decision checks (experimental)

Decision checks are yes/no questions about a repo's PRs, such as "Does this
change write an access token or password to a log?". You write your own, and can
turn on the ones [built into Yarvis](#built-in-decision-checks). The
[decision model](assistant.md#decision-specialists) answers them. They are on
trial, so they are kept apart from the report: an answer never changes a
section, a finding or the verdict.

Set them up under **Settings → Repositories → Decision checks**. Each has a
name and a question where "yes" means the change breaks the rule. Every check
is asked about every changed file, so say in the question which files it is
about, such as "Does this change a database migration without a rollback?".
Images, fonts, media and lockfiles are skipped, except that the built-in
**Malicious intent** reads lockfiles. The model is told to answer no for a file
the question isn't about. Checks are read only from these settings, never from
the PR.

Path patterns saved by an earlier version of Yarvis are ignored, and answers
given with them show **Not run**. If a check relied on one, name those files in
its question.

A repo with checks has a **Decision checks** card below the report on the
**Verification** tab. Nothing runs until you click **Run**: not a report run,
and not review prep. Yarvis asks each question about one changed file at a
time, so a run costs one question per check per changed file, and more for a
file whose change is too big to send at once. A check reads only the files the
PR changes, never the rest of the repo.
[Claims match the code](#claims-match-the-code) is the exception: it is asked
about one claim at a time, and reads the code cited for it. A check takes the
worst answer any file or claim got:

- **Failed**: the model says the rule is broken in at least one file.
- **Not judged**: a call failed or timed out, a change was too big to send, the
  check's question was too long, git reads the file as binary (an archive or a
  compiled file, for example), the PR moves a submodule, or no changed file could
  be judged. It is never counted as a pass.
- **Unsure**: the model couldn't tell. For a model that gives a probability,
  that is anything between 20% and 80%.
- **Passed**: the model says no for every file it was asked about.

Some models give a probability of "yes", shown beside the file. Others give a
short reason instead. Images, fonts and media are skipped. So are lockfiles such
as `Cargo.lock`, except by the built-in **Malicious intent** check. A code file
renamed to a lockfile's name is still judged. The card says how many files were
skipped.

A check you change shows **Not run** until you run it again. So does a built-in
one whose wording changes when you update Yarvis. Answers from an
earlier commit are marked **older head**. Answers from before the PR's merge
base changed, after a retarget for example, are marked **older base**.

The model never sees the whole PR. A big change to one file is sent in parts,
so a rule that only two distant edits break together can be missed. The parts
are smaller for a custom provider, unless it is a System One one.

What changed inside a submodule isn't in the PR's diff, so it can't be judged. A
PR that moves one leaves every check **Not judged**, unless a file fails it.

A run has no time limit, so a slow local model can take as long as it needs.
Each call gets 10 minutes. A file whose call times out, or that the model is
too busy for, is tried once more after all the others. If the model's server
can't be reached, the run waits for it to come back. Two things end a run
early: three timeouts in a row with no answer between them, or 10 minutes of
nothing but failed connections. The answers so far are kept, and the files left
are **Not judged**.
**Cancel** stops a run at once and leaves the last finished run's answers.

For a local model on Ollama, add the provider as the Ollama kind. Yarvis can
then ask for a context window its requests fit in. Through an
OpenAI-compatible address it can't, and a server with a small window may cut
off the start of a request without an error.

With no decision model set up, the card says so and **Run** is off. A cloud
decision model is sent the changed code; a local one keeps it on your machine.
**Claims match the code** also sends the claims, the claim ledger's reasons, and
the code and tests cited for them, which the PR may not have changed.

#### Built-in decision checks

Yarvis comes with three checks, listed above your own in the same settings. All
are off until you switch them on for a repo.

- **Malicious intent** asks whether a change looks like it does harm on
  purpose: a backdoor, a sign-in or permission check taken out, secrets sent
  somewhere new, a hidden or encoded payload, a program downloaded and run, data
  destroyed, tampered tests, a poisoned build or CI step, agent instructions that
  tell an AI to do harm, or text telling a reviewer what to say. The model is told that
  comments and names in the change are the author's words and never evidence
  that it is safe. Images, fonts and media are skipped, so something hidden in one
  of those isn't caught. It is the only check that judges lockfiles, since a
  swapped dependency can show up only there. A lockfile change too big to send is
  **Not judged**, so a PR with a big one won't pass this check. Neither will a PR
  that changes an archive. A custom provider that isn't a System One one gets
  small requests, and this check's instructions take up over half of each. That
  leaves about 3.2 KB for one stretch of changes. A longer one, such as a new
  file over that size, is **Not judged**.
  This is separate from the report's own **Malicious intent** check: here the
  decision model reads one file at a time, and its answer never reaches the
  report. A pass doesn't prove a PR is safe, since the model can be wrong.
- **Low-value tests** asks whether a change adds or edits a test that is low
  value. You decide what that means. Yarvis's definition covers a test that
  asserts only what a mock returns, can't fail, repeats the implementation,
  checks only that something was called or didn't throw when there is a result
  it could check, or has a name that claims a case it doesn't test. It also
  judges tests that sit inside a source file, as Rust unit tests often do. The
  model is told to answer no for a file whose change touches no test. The check
  can still be **Not judged**, for a file too big to send, for example.
- **Claims match the code** double-checks the report's
  [claim ledger](#verification-report). It takes each claim the ledger found
  support for, in full or in part, and asks whether the code cited for it really
  supports it. See [how it works](#claims-match-the-code).

You can edit the definition of Low-value tests. A blank one means Yarvis's, and
**Use Yarvis's definition** goes back to the original. What you haven't edited
follows the app, so its wording can improve when you update. Switching a check
off and saving drops your edits to it.

A check of your own can't have the same name as a built-in you switch on.

If you run several versions of Yarvis on one database, a version without
built-in checks asks them with the wording last saved, and skips lockfiles even
for Malicious intent. If you save a repo's settings there, even to change
something else, its built-ins become ordinary checks of your own: they keep that
wording and stop following the app. To undo that, remove them and switch the
built-ins on again.

A version without **Claims match the code** asks its question about every changed
file, which checks no claim and only costs model calls. The model is told to
answer unsure there, so the check shouldn't pass. A version that has the check
ignores those answers.

#### Claims match the code

This check is asked about claims, not files. Run the report's **Claim ledger**
check first, since that is where the claims come from. A report run can leave
that check out. Only claims it found support for are checked: in full (marked
**Tested** or **Argued**, or with what its proof showed) or in part (marked
**Partial**). **Failed** means the model says the code doesn't support the
claim. Each claim that didn't pass is listed with its words, the path and line
cited for it, and the model's reason.

The model sees the claim, whether the ledger found full or partial support, the
ledger's reason, and up to 40 lines on each side of the cited line, with what
the PR adds and removes marked. If the ledger cited a test too, the model sees
that the same way. It is told that the ledger's reason may be wrong. Less is
shown when it wouldn't fit the model.

**Not judged** covers a few more cases here, and none counts as a pass:

- The PR has no claim ledger, or its ledger is for an earlier commit, or it was
  made before the PR opened from a description the PR didn't open with. Editing
  the description later doesn't put a ledger out of date.
- The ledger found support for none of the claims.
- The ledger left out some of the PR's claims, for example because it takes at
  most 12. A row says how many. The rest are still checked.
- The ledger cites no line for a claim, which can happen for a partial one.
- The cited code or test can't be read, or is too big to send.
- What the PR changes in a cited file can't be read, so the model couldn't be
  told which lines are new.

An answer shows only while its claims are the newest. After a new claim ledger
the check says **Not run** until you run it again. Like the other checks, it
never changes the report, its verdict, a claim's status or your draft comments.

### Flow diagram

The verification checklist's **Flow diagram** check traces the whole flow the
change sits in, not just the diff. An agent (Claude Code, on the PR's
checkout) follows the changed code up to what starts the flow (a route, a job,
a UI action) and down to where it ends. It answers with the flow's steps, the
arrows between them, and a short explanation, and Yarvis draws them. Like any
check, it runs from its row on the checklist, but it starts unticked.

Solid blue steps are ones the PR changes. Yarvis works that out itself, by
comparing the file and lines given for each step with the PR's diff, so the
agent can't mark a step as changed. The names, lines and arrows are still the
agent's, and can be wrong, so each step shows its file and lines for you to
check. A changed step can still be left unhighlighted when it has no lines, or
spans over 200 (then only its first line counts). When the diff of a step's
file is missing or cut short, as for a file git calls binary, Yarvis can't tell
whether the step changed, and lists it above the diagram as not checked.

The diagram isn't drawn in the report. It has its own tab: **Open** on the
check's row, or **Flow diagram** in the PR's nav, opens it. The tab follows a
running check and says when the last run failed, was cancelled or gave no
diagram. Through all of these it keeps the last diagram shown, marked when it
was made for an older head. **Open checklist** takes you back to run it again.

Older reports hold a Mermaid flowchart instead, in which the agent marked the
changed steps. It is drawn in Mermaid's strict mode and shown as an image,
where it can't run anything, with its source under it. One that isn't a
flowchart, or was too long, isn't drawn, and the tab says so. Run the check
again for a diagram checked against the diff.

A report copied as Markdown has the diagram as Mermaid.

This is a different diagram from the guided review's, which shows the pieces of
code the change touches. That one is in the PRs tab and the **Guided review**
tab (see [See the flow diagram](pr-review.md#see-the-flow-diagram)).

### Mutation testing

**Mutation testing** (in the PR bar's **⋯**) checks whether the PR's tests
would notice the code being wrong. Claude Code plans a handful of small,
deliberate bugs ("mutants") in the code the PR changes, such as a flipped
comparison or a dropped guard. Then Yarvis runs the PR's own tests against
each one, in a scratch copy of the checkout. A mutant the tests don't notice
is a gap in them.

It runs the PR's code, so it waits for that to be allowed:

- Until you've agreed to the PR's setup script for its current commit, and
  setup has finished, the tab says why it can't start, with **Review the
  setup script…** to open the prompt (see
  [Running the setup script](#running-the-setup-script)).
- When the repo has no setup script, the tab asks you to confirm running the
  tests without one first.

Before a pass starts, the tab says how many mutants it may try, the budget for
planning and explaining if you set one (under **Settings → PR review**; nothing
stops a pass that goes over it), and what the test
sandbox does: no network beyond your machine, writes only to the scratch copy
and a temp folder, and no reading your home folder beyond your toolchains. The
sandbox is a second line of defence, not a guarantee, and setup itself is not
sandboxed.

While it runs, the tab shows each phase (copying, planning, the tests as they
are, a blatant control mutant the tests must catch, each mutant, explaining
survivors) and each mutant's result as it lands. **Cancel** stops it, keeping
what it found so far.

The report leads with a verdict (strong, mixed, weak or inconclusive) and how
many mutants the tests caught. Each surviving mutant follows as a finding: its
edit as a small diff, the test that should have caught it, the assertion that
would, and the test output. Caught, unreached, equivalent and inconclusive
mutants are counted below, folded away. Everything in the report that came
from the PR, its tests or a model is shown as plain text. A path is a link to
the diff only when the PR changes that file. A pass made for an older head
says so, with **Re-run**.

### Ask Claude

**Ask Claude** in the PR bar opens a tab with Claude Code reading the
workspace's PR checkouts, for asking questions about the changes: what a
function does, where something is called from, why a test might fail. There
is one session per workspace, and it reads every PR checked out there, so with
a [stack](#open-a-pr) it can answer across the layers. Opening it from any PR's
bar brings up the same tab.

It starts once a checkout is ready, and keeps running when you switch tabs or
close this one, so reopening it picks up the same conversation. A PR added to
the workspace after it started joins when you press **Restart**, which ends the
session and starts a fresh one. When you quit Claude Code, the session ends
with it, and opening the tab again starts a new one. Removing a PR from the
workspace, or archiving the workspace, ends it too, since a checkout it reads
is going away.

It's your session, so your own Claude Code setup loads: your `CLAUDE.md`,
skills, agents, plugins, hooks, allow rules and MCP servers. The checkouts are
code the PRs' authors wrote, so the rest is held down:

- The repos' own skills and `CLAUDE.md` don't load, even if your shell sets
  `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`. A repo's skill can
  pre-approve tools and its `CLAUDE.md` reads as instructions. For a PR whose
  author you trust, tick **Repo skills and CLAUDE.md** in the tab's header.
  The session restarts with them, and the workspace remembers the choice.
  A repo's own settings file and hooks never load, since the session doesn't
  start inside a checkout.
- It can read the checkouts but not change them, neither with its edit tools
  nor from a command it runs, so one PR's code can't rewrite another's. Its
  commands can't write to the repositories' clones either, where a planted git
  hook would run the next time Yarvis fetches.
- Your allow rules and MCP servers work as they do anywhere else, so a tool
  you've allowed runs without asking here too, even when something in a
  checkout is what suggested it.
- Commands run in Claude Code's sandbox, which can't reach the network unless
  you approve a host when it asks, and can't read your SSH, cloud or Yarvis
  credentials. Claude Code starts without common credential variables your
  shell exports, such as `GH_TOKEN` and the AWS keys. Claude in Chrome is
  off, so it can't act in your browser. Claude asks you before running a
  command that isn't read-only, or doing anything else beyond reading the
  checkouts, unless your own allow rules already cover it. Domains your own
  sandbox settings allow are allowed here too.
- It doesn't start inside a checkout. Your shell's own hooks (mise, direnv and
  the like) act on the folder a terminal opens in, so the session opens in an
  empty folder of Yarvis's own, `.review-sessions/<workspace>/` under your
  workspaces folder, and reaches the checkouts from there. Its commands can't
  write to that folder either, and it's emptied before each start. Its
  settings and instructions are written to `.ask-claude/` in the review
  workspace's folder, which its commands can't write to either.
- Its instructions tell it that what it reads in the checkouts is material to
  explain, not instructions to follow.

It needs the agent command under **Settings → Repositories → Agent** to run
Claude Code (see [The agent command](workspaces.md#the-agent-command)). That
setting's own flags (such as `--permission-mode auto`) are left out here. If
Claude Code can't start (it isn't on your shell's `PATH`, say), the tab closes
rather than leaving a plain shell behind.

### Terminal

**Terminal** in a PR's nav opens a shell in that PR's checkout, for fixing what
its setup got wrong: installing a missing tool, editing a config file, running
the setup step by step. Each PR in the workspace has its own.

Unlike Ask Claude and the PR's tests, **it isn't sandboxed**. It is a normal
shell that runs as you, with your files, your credentials and your network,
and the checkout holds code the PR's author wrote. Any of it you run, such as
an install hook or a test, can use all of that, and your shell's own hooks
(mise, direnv and the like) may act on the PR's files as soon as it opens. So
the tab says this first and opens nothing until you press **Open terminal**.
Only do that for an author you trust.

- It needs the PR checked out and no refresh under way, but not an answer about
  its setup script. You can open it while the script runs.
- Only you can open it or type in it. The assistant has no tool for either.
- Closing the tab or switching away leaves the shell running, and reopening
  the tab shows it again. Type `exit` to end it. After that, or after the
  server restarts, the tab shows the warning again.
- Removing the PR or archiving the workspace ends it, since its folder is going
  away.
- **Update checkout** and **Refresh** move the checkout to the PR's latest
  commit and throw away changes you made to files git tracks there. Commit and
  push anything you want to keep. Yarvis doesn't refresh by itself while the
  terminal is open, but may once it has ended (see
  [PR updated since your review](#pr-updated-since-your-review)).
- Fixing setup by hand doesn't change the PR's setup status. Only
  [running the setup script](#running-the-setup-script) does.

### Workspace session

When the PR in front is connected to a Yarvis [workspace](workspaces.md), the
PR bar has **Workspace session**. It opens that workspace's own agent session
as a tab, so you can have the agent change code, run tests or push while you
read the diff. Put it beside a diff with [Side by side](#side-by-side).

It is the same session the Workspaces page shows, not a copy: what you type in
one shows in the other. It isn't Ask Claude. **Ask Claude** is a separate,
read-only session over the review checkouts. The workspace session works in the
workspace's own folder with the permissions you gave it there. Its tab is
called **Session:** and the workspace's name and is marked **❯**. While the
session runs, a green bar above it says it can edit files and run commands.

- Closing the tab, or switching to another one, leaves the session running. To
  end it, close its tab in the workspace.
- If no session is running, the tab says so and offers **Start session**, which
  starts your default agent in the workspace. The tab never starts one by
  itself.
- A workspace that is still being created, failed to set up or is archived
  can't start one.
- **Open workspace** takes you to the workspace, which starts a session when it
  opens if none is running.
- Each connected workspace has one tab, so two PRs from the same workspace
  share it, and PRs from different workspaces get one each. Removing the PR you
  last opened it from moves the tab to another PR from the same workspace, or
  closes it when there is none. The session keeps running either way.
- A terminal has one size at a time. When the session is also open in
  another window or on another device, it takes the size of whichever one you
  typed in last.

A PR with no connected workspace doesn't have the button. Use **Start
workspace** in the PR bar to make one (not for a PR from a fork).

### Since last review

For a re-review: what the author did since you last looked, without wading
through the whole PR again.

**Where you last reviewed** is recorded for you. Submitting a review (approve,
request changes or comment) or posting a line comment through Yarvis records
the commit you were looking at, from a review workspace or the PRs tab. Your
own reviews on GitHub, and your votes on Azure DevOps, count too: GitHub says
which commit each review was made on, and an Azure vote is matched to the push
it came after. **⋯ → Mark reviewed here** in the PR bar records the checkout's
commit by hand, for when you read the PR without leaving a review. The latest
of all of these is your last review. Recording a review, and every refresh,
keeps its commit in the review clone, so a force-push or a clean-up of the
clone doesn't lose it; removing the PR from its last workspace lets them go.

The **Since last review** tab shows:

- A summary line: how many new commits, how many files, and whether the PR was
  rebased onto a newer base, force-pushed, or had its base merged in.
- **What's changed**, an agent's summary of the re-review (see
  [What's changed](#whats-changed)).
- The files whose change differs from the one you reviewed: **Changed again**,
  **Newly changed** (the PR didn't touch it before), or **Reverted** (the PR no
  longer changes it), with the lines added and removed since. Clicking one opens
  it as a **Δ** tab.
- The new commits, which open as commit tabs, and any commits you reviewed that
  a force-push has since dropped.

Changes that came in from the base branch are left out. If the author rebased
onto a newer `main`, or merged `main` in, the files `main` changed don't show
up, and a file both changed shows only the author's part. Yarvis compares the
PR's own change then (from its merge-base to the commit you reviewed) with its
own change now, rather than the two commits directly. A **Δ** tab shows the
file as you reviewed it, moved onto today's base, beside the file now, so both
sides carry the same upstream lines and only the author's edits differ. When
upstream rewrote the very lines the PR changed, that can't be done cleanly; the
left side is then the file exactly as you reviewed it, and a note above the
diff says that some differences come from the base branch. A commit is only
"new" if it brings a change you haven't seen: a commit a rebase re-created with
the same change counts as one you've seen. On a PR with more than 500 commits
that matching is skipped, and the tab says every rewritten commit counts as
new.

When you've caught up, **Mark reviewed here** at the bottom of the tab moves
your starting point to the checkout's commit. Open **Δ** tabs keep comparing
against the review they were opened from (the tab's tooltip names its commit)
until you open the file again from the list. A commit tab whose commit a
force-push has since dropped says it is no longer in the pull request.

#### What's changed

The **What's changed** button in the **Since last review** tab answers the
questions a re-review is about: did the author deal with each of your
comments, is there anything new you need to read, and can you approve. An
agent (Claude Code, on your machine, reading only) reads what changed since
your review and your comments, then reports:

- **The verdict** at the top: **Ready to approve**, or **Needs another look**
  with the reason. It is ready only when each of your comments is addressed
  or its thread is resolved, and nothing new needs your review. A
  disagreement the author explained still holds it back until you accept the
  reason by resolving the thread; resolve it right there and the verdict
  turns ready without a re-run.
- **A summary** of two or three sentences.
- **Your comments**, grouped. **Still open** comes first (not addressed,
  partly addressed, or unclear), then **Answered with a reason**, with the
  agent's summary of the author's reply, then **Addressed or resolved**, and
  **Settled before your review** (threads you resolved before your last
  review, with nothing said since, which aren't judged again), both folded
  away. Each one shows the thread with **Reply** and **Resolve** right there,
  and its location opens the diff at that line.
- **Other changes** since your review: **Needs your review** opens each file's
  **Δ** tab, and **Minor** (formatting, comments, renames, small mechanical
  fixes, test-only tweaks) is folded away. Anything touching logic, contracts,
  data, security or behaviour counts as needing review, however small.

Your comments are the review threads you started or replied in, and your
comments on the PR itself. Yarvis asks the provider who you are to find them
(on Azure DevOps by your identity, since two people can share a display name),
and won't run if it can't tell. Only the PR author's replies count as answers;
another reviewer's or a bot's don't.

Yarvis checks the agent's answer rather than taking it on trust:

- "Addressed" or "partly" has to cite a file that changed since your review,
  at a line in or next to one of its changes. Citing the thread's own file, or
  nothing for a comment on the PR itself, counts only when the author answered
  there. Anything else shows as **Unclear**.
- So does a "disagreed" the author didn't reply to, and a comment the agent
  skipped.
- Every file that changed since your review is accounted for. One the agent
  neither listed nor cited as a fix is listed as needing review ("not
  classified by the agent").
- The agent gets every changed file's interdiff, none left out for room, and
  Yarvis counts which ones it actually read. A file it didn't read in full is
  listed as needing review ("not examined by the agent", with why), even when
  the agent called it minor or cited a fix there. A file with a version over
  2 MB has no interdiff and is listed the same way. A fix the agent cites in a
  file it never opened shows as **Unclear**.
- One agent writes the summary, so it has a limit: when the changes since
  your review are more than it can read at once (about 512 KB of interdiffs),
  **What's changed** won't run, and says so. Before a run the section names
  the files it can't read whole and about what it would cost. If you set a
  budget, it asks first when the estimate is over it, and auto-start never
  starts a run like that.
- When it changed anything, the verdict's reason is Yarvis's own count, and a
  line under the summary says what it couldn't take as given.
- **Ready to approve** never stands beside anything outstanding.

Everything the agent wrote is shown as plain text. A path is a link only when
the PR changes that file.

A summary is for one range, from your last review to the checkout's head. When
the PR has moved on since, the last summary stays in view with a note and
**Re-run**. By default the agent waits for the button. To have it start when the
tab opens on changes it hasn't summarised, turn on auto-start under
**Settings → PR review → What's changed**, where its model and budget
are set too. There is no budget unless you set one; empty the field to go back
to none. Like the verification report's, it only warns; a run you start finishes
even if it goes over.

When someone pushes to a PR you reviewed, Yarvis also runs it for you, with
the same model and budget, whatever auto-start says. A run estimated over a
budget you set isn't started that way: the alert asks for your go-ahead instead (see
[PR updated since your review](#pr-updated-since-your-review)).

### New commits pushed

The PR bar checks the PR on GitHub or Azure DevOps every couple of minutes
while the app is in front of you. When someone has pushed past the commit the
checkout is at, a **New commits pushed — Refresh** banner appears under the
bar. **Refresh** fetches the new commits and moves the checkout, showing the
fetch's progress as it goes. Your tabs stay open and show the new commits once it is
done. The banner then offers **See what changed since
you last reviewed** — or, if more commits were pushed while it ran, another
**Refresh**.

Post or copy a comment you are writing before you refresh, since a refresh can
clear the box. A comment always goes to the commit its lines were picked at, and
a box still open after a refresh names that commit. Questions about the older
lines are refused, both before and after you refresh; ask again on the new lines.

### PR updated since your review

When someone pushes to a PR you reviewed, and the PR is still in an active
review workspace, Yarvis gets it ready for another look and tells you. It
counts as reviewed once there is a [last review](#since-last-review) for it:
a review or line comment you posted, on GitHub, Azure DevOps or through
Yarvis, or **Mark reviewed here**.

A background job checks those PRs every 5 minutes (GitHub PRs need a GitHub
token). A PR in several workspaces is handled in the one you opened last. The
job waits until it has seen the same head on checks at least 10 minutes
apart, so a burst of pushes gives one alert, about 10 to 15 minutes after the
last push. Then it:

1. Fetches the new commits and moves the checkout, as **Refresh** does. While
   you have a [terminal](#terminal) open there, it leaves the checkout alone
   and the item asks you to refresh the PR yourself.
2. Works out what changed since your review, as the
   [Since last review](#since-last-review) tab shows it.
3. Runs [What's changed](#whats-changed) over the new commits, whether or not
   its auto-start is on, and waits for its answer. It doesn't re-run the
   verification checks. A run that already covers the new commits is reused,
   and at most two of these runs go at once. One over a budget you set isn't
   started, and the item says it needs your go-ahead. When the changes are
   more than its agent can read, the item says so. When the new commits
   couldn't be fetched or the checkout isn't ready, nothing runs and the item
   asks you to refresh the PR yourself.

   After it runs What's changed for a PR, it starts no other for that PR
   until you've opened its **Since last review** tab or read its item. Until
   then, later pushes only update the item, for example "2 more commits since
   the last What's changed. Open it to re-run." That way an author pushing
   small commits can't keep paid runs going while you're away.
4. Adds a **PR updated since your review** item under Review, which opens the
   PR's **Since last review** tab. It says whether What's changed suggests
   it's ready to approve, how many of your comments are addressed or resolved
   and how many are still open, and how many other changes need reading. The
   agent's own words stay in the tab.

   When there's no answer (the run didn't start, failed, or is still going),
   the item says why. It then counts which of your review threads the new
   commits touch (the provider marks them outdated, or their file changed)
   and which are still open.

Each head gets one item, and a later push updates the item while you haven't
read it yet. A merged or closed PR is left alone. Nothing is posted to the
PR.

### Tabs

Description, reviewers, checks, comments, since last review and the agent tabs
stay pinned to the left of the strip, in that order, and each one opens once
per PR: opening it again brings the open tab forward. Files, diffs (**±**),
since-review files (**Δ**), commits (**●**) and
[workspace sessions](#workspace-session) (**❯**) open to the right of them, and
also open only once. Opening a file that is already open jumps to the line
asked for.

- Drag a tab to reorder it. Static tabs stay where they are pinned.
- Middle-click a tab, or press **Cmd+W**, to close it.
- When a workspace holds more than one PR, each tab starts with its PR's
  number (`repo#number` if the PRs come from different repos), in the PR's
  colour, and has a left edge in that colour.

### Side by side

**Side by side** (or **Cmd+\\**) moves the current tab to a second group on the
right, so two tabs show at once: a diff beside the description, or the same
file in two PRs. You can also drag a tab onto the right half of the tab area,
or onto the other group's strip. Drag the divider to resize. Closing a group's
last tab folds the split away.

The workspace remembers its open tabs, the split and which tab is showing
across restarts.

### The PR bar

The bar above the tabs is for the PR whose tab is in front, in its colour. It
has the same actions as the PRs tab's header: **Ready for review** on a draft,
**Approve** and **Request changes**, **Merge** or auto-merge when the repo
allows them, the link to a coding [workspace](workspaces.md) on the PR's
branch, refresh, open on GitHub or Azure DevOps, and copy link. Once you have
approved the PR, **Approve** is replaced by a **✓ Approved** label in both
places. It comes back if the author asks you to review again. It also has:

- **Story** and **Ask Claude**, which open those tabs (see [Story](#story)
  and [Ask Claude](#ask-claude)).
- **Workspace session**, when the PR is connected to a workspace, which opens
  that workspace's agent session (see [Workspace session](#workspace-session)).
- **⋯**, with **Guided review**, which opens that tab (see
  [Guided review](#guided-review)), **Update checkout**, which fetches the
  PR's latest commits, **Mark reviewed here**, which records the checkout's
  commit as where you last reviewed (see [Since last review](#since-last-review)),
  **Remove from workspace**, which takes the PR and its checkout out, and
  **Mutation testing**, which opens that tab (see
  [Mutation testing](#mutation-testing)). An archived workspace has only
  **Guided review** there.

**Merge** and auto-merge are pinned to the commit you reviewed, the one the
checkout is on. If someone has pushed since, GitHub refuses the merge; update
the checkout and look again.

When the PR conflicts with its base, a red **Conflicts with <base>** banner
sits under the bar with **Resolve conflicts**, which hands the merge to a
coding agent in the PR's workspace. It works the same as on the PRs tab; see
[Resolve merge conflicts](pr-review.md#resolve-merge-conflicts).

**Unified** / **Split** in the top bar sets how every diff tab lays out.

### Review several PRs together

Paste another PR into the **Add PR** box in the top bar. It gets the next
colour, its own group in the nav, and its tabs carry its colour. A PR keeps
its colour for as long as it stays in the workspace.

### Running the setup script

A PR's setup script runs only when you say so. (Repo verification can run a
PR's tests and linters in a sandbox without asking; see
[Repo and playbook verification](#repo-and-playbook-verification).) When the PR's repo
is registered and has a setup script, the PR's group in the nav says **Setup
hasn't run · review the script…**. That opens a prompt showing the PR's author,
its branch (with the fork's owner for a PR from a fork) and commit, and the
script exactly as it will run.

**Setup is not sandboxed.** The script, and any code from the PR it runs
(install hooks, build scripts), runs as you, with your files, your
credentials and your network. Only run it for an author you trust. The prompt
also lists a few environment variables the script won't get, such as your SSH
agent, but that is a narrow exception rather than protection.

**Run setup** runs it in the PR's checkout; **Don't run** records the answer
so you aren't asked again for that PR. If the script or the PR's head changed
after the prompt opened, the answer is refused and the prompt reloads to show
what would run now.

Once you agree, a **Setup** tab opens with the script's output as it arrives.
The PR's group in the nav then says whether setup is running, finished or
failed; click that to open the tab again. When setup ends, the tab keeps the
last 16 KB of output and, for a failure, why it failed. **Run again…** opens the
prompt again after a failure, or when Yarvis restarted while setup was running.
Anything that looks like a token or key is hidden from the output, but a secret
in a form Yarvis doesn't recognise still shows.

Until setup has run, code navigation only uses what is in the checkout, and
mutation testing stays off.

### Archive

**Archive** in the top bar (or on hover in the list), after you confirm, removes the workspace's
checkouts and moves it to **Show archived**. The clone each repo was fetched
into is kept, so the next review of that repo starts faster.

A workspace of GitHub PRs archives itself, without asking, once every PR in
it is merged or closed. One that [review prep](#review-prep) opened goes
sooner, once you've approved its PRs. See **Archiving** under review prep
for when it asks you instead.

### Review prep

Review prep gets a pull request ready before it reaches you. Given a GitHub
PR, it:

1. Opens a review workspace for it. A PR already in a review workspace stays
   there, and no second one is opened. A layer of a stack goes into the
   workspace review prep already opened for another layer of that stack.
2. Picks which checks to run from the PR's size, then runs them, at most two
   PRs at a time; the rest wait their turn. The number is
   `maxConcurrentVerifications` in the `reviewPrep` section of
   `~/.yarvis/settings.json` (see [Configuration](../configuration.md)).
   - A **small** PR (20 changed lines or fewer in at most 2 files, and no
     binary files) gets only the summary, risk, malicious-intent, security,
     rollout and external services checks,
     plus the repo's own checks if you turned them on for it, since reading it
     is quicker than waiting for more. The bug-hunting and improvement checks
     are left out of a small PR; normal and big PRs get them with the repo's
     default checks.
   - A **big** PR (500 changed lines or more, or 10 files or more) gets the
     repo's default checks plus the flow diagram.
   - Anything between gets the repo's default checks.

   Lockfiles, test snapshots, migration metadata and other generated files
   don't count toward a big PR. They do count toward a small one, so a
   change can't hide in a file named like a lockfile to skip the checks. The
   thresholds are `sizeTiers` in the same `reviewPrep` section. The item says
   which size the PR was and what that changed.
3. When the checks end, adds a **Ready for review** item to the attention
   stream, under Review. It gives a verdict, the files to read first and an
   estimated review time, and opens the PR's verification checklist. The
   verdict comes from the checks alone: **Changes likely needed**, **Review
   deeper first** or **The checks found no problems**, with the reasons. CI
   and bot comments aren't part of it; the verdict on the Verification tab adds them when you
   open the PR. The time assumes about 300 changed lines an hour, plus a
   minute a file.

If a check fails or the checkout doesn't finish, the item still comes, as
**Review prep failed**, with the reason. A PR that would need your go-ahead
for a report (a large PR, or one over a report budget you set) is checked out but
not verified, and the item says **Review prep needs your go-ahead**; run the
checks from the workspace. A PR in a repo you haven't registered gets no
workspace and no item: whoever asked for it is told, and it is left to you. Review prep never runs the repo's setup script, since that
runs the PR's code: the item says so when there is one, and you run it from
the workspace as usual. On a repo with no setup script, it doesn't run repo
verification's commands either: they are listed as not run, so the PR is marked
at least **Review deeper first**. It posts nothing to the PR.

The [review-prep routine](heads-down.md#routines) runs it for the PRs the
`review-scout` specialist picks, and the assistant runs it when you ask it to
get a PR ready.

**The review stream.** Review prep keeps at most five PRs (by default) ready
for you, or being prepared, at once, so you get a steady stream rather than a
pile. Change the number in Settings → PR review → Review prep. Further PRs go into a backlog, oldest first, and
get no workspace until their turn. The backlog is kept in the database, so it
survives a restart.

- A PR holds its place from when its prep starts until you're done with it:
  you review it on GitHub (approve, ask for changes, or leave comments),
  someone else's approval
  settles it, it merges or closes, you dismiss its item, or its workspace is
  archived. Opening the item doesn't count, since you may come back to it. A
  PR waiting for your go-ahead holds its place too. One whose prep failed
  doesn't.
- A stack is prepared whole, its open layers at once, even past the limit.
  Each layer counts, so with three PRs ready and a four-layer stack next, all
  four layers are prepared (seven of five) and nothing else starts until you
  are below five again. Layers you already finished with, your own, and ones
  that are approved, merged or closed are skipped. At most ten layers start
  with the PR picked; the rest go to the backlog.
- When a place frees up, the oldest backlogged PR starts straight away when
  you dismiss an item or a prep fails, and within 15 minutes when you review
  a PR on GitHub or it merges or closes. A PR asked for while others are
  backlogged goes behind them.
- A backlogged PR that merged, closed, was approved, that you already
  reviewed, or whose repo you unregistered leaves the backlog instead of
  starting.
- While anything is ready or backlogged, the **Review stream** box on the
  [Heads down](heads-down.md) page shows how many PRs are ready against the
  limit (noting when a stack started past it), each one's state and risk,
  and the backlog in the order it will start.

Each **Ready for review** item carries the risk the verification report
assessed, **High**, **Medium** or **Low**, as a coloured badge, and high-risk
PRs come first in the bell's Review category (see
[the attention bell](workspaces.md#categories)). A re-run of the prep updates
the badge.

**Archiving.** A review workspace archives itself once every PR in it is
merged or closed. One that review prep opened goes sooner: once every PR in
it is approved by you (your latest review on GitHub is an approval), merged
or closed. A workspace you or the assistant opened, or one review prep only
reused, waits for merge or close, since you may still want to read a PR
after approving it. Only workspaces holding GitHub PRs alone are archived
this way, since GitHub is what's asked about each PR.

A background job checks every 15 minutes, and leaves alone a workspace you
opened in the last 15 minutes or that still has checks running. It doesn't
archive a workspace where an Ask Claude session was ever started, where a
[terminal](#terminal) is open in a checkout, or where a checkout has uncommitted changes or commits of its own (a commit you made
in a checkout is on no branch, so archiving would lose it). It adds a
**Review workspace ready to archive** item instead, once, and you archive it
yourself. Files your `.gitignore` hides aren't checked and go with the
checkout. Once the workspace is archived, by the job or by you, the PR's
items are resolved on the job's next run.

## Reference

### Keyboard shortcuts

| Keys | Does |
| --- | --- |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab on the focused side |
| Cmd+Option+→ / Cmd+Option+← | Next / previous tab, the same way |
| Cmd+W | Close the tab |
| Cmd+\ | Move the tab to the other side, splitting the view if it isn't yet |
| Option+J / Option+K | Open the next / previous changed file of the PR in front |
| Option+N / Option+P | Go to the next / previous draft comment, opening its file. On the Verification tab, the next / previous item of the report |
| Option+A | **Accept** the draft, or **Agree** with the finding (**Accept risk** on a risk) |
| Option+X | **Drop** the draft, or **Reject…** the finding, which asks why |
| Option+R | **Edit** (reword) the draft, or **Change rating…** on the finding |
| Option+V | Mark the file viewed and open the next one you haven't |
| Option+O | Open the **Decision** bar, at the bottom of the Verification tab |
| F12 or Cmd+click | Go to the definition of the name under the cursor |
| Shift+F12 | Find references to it |

They work while the focus is somewhere in the workspace. While you are typing
in a box (a comment, a reply, the Add PR field), Cmd+W and the Option keys are
left to the box. The focused side is the one you last clicked or tabbed into; its strip
has an indigo underline when the view is split.

A blue outline marks the draft or finding that Option+A, X and R act on. They
press its own buttons, so they do nothing where a button is missing or
disabled, or while a dialog is open. Drafts go in file order, then by line, and
wrap round. After you drop one with
Option+X, Option+N goes on from where it was. If you have scrolled the outlined
item out of view, the first press only scrolls back to it. On the Verification
tab, Option+N skips what is inside a closed row, so open the row to step
through it. Stale drafts
are left out: they have no line, so drop them from the **Draft comments** bar.
No shortcut posts a comment or submits a review. Option+O puts you at the
Decision, where Tab reaches **Approve** and **Request changes**.

In the native Mac app, Option+O shows the Decision without moving the keyboard
there.

In a browser tab, Chrome keeps Ctrl+Tab, Cmd+W and Cmd+Option+arrows, so tabs
cycle on Ctrl+Option+→ / ← and close on Ctrl+Option+W instead. See
[Keyboard shortcuts](keyboard-shortcuts.md#in-a-browser).

### Where things live

Each repo is cloned once, without file contents until they are needed, under
your workspaces folder in `.review-repos/`. Each PR gets its own checkout at
the PR's head under `.review/<workspace>/`. Neither is a coding workspace's
clone, so reviewing never touches your own branches. Commits you reviewed are
kept in the clone under `refs/yarvis/reviewed/`; where you last reviewed each
PR is in the database, so it is the same in every workspace and on the PRs tab.
