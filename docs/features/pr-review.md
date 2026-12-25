# PR review

The **PRs** tab is where you find the pull requests waiting on you and review
them without leaving the app. It works with GitHub and Azure DevOps. On top of
a normal diff view it adds two things: a **guided review** where an agent lays
out the order to read the change in, and **line questions** where you ask about
a piece of code and keep the answer as a private note. The assistant can search
those notes later.

For a faster, editor-like review of one or several PRs checked out locally,
with tabs and a side-by-side view, see [Review workspaces](review-workspaces.md).
A PR's header here has **Open in review workspace** to move it there.

## Set up

1. Sign in with GitHub, or save a **GitHub token** or an **Azure DevOps token**,
   in **Settings → Credentials**. For Azure DevOps, also set the organization URL
   (`https://dev.azure.com/your-org`) on the same screen. See
   [Token scopes](../configuration.md#token-scopes) for what each token needs.
2. Guided reviews and line questions are agent runs, so they also need an LLM
   provider key. See [Getting started](../getting-started.md#5-first-configuration).
   Both use the default chat model unless you pick one for each under
   **Settings → PR review → Review models**. A model tagged `reasoning` also
   gets an effort level there. The same section sets the
   Claude Code, OpenCode or Pi harness the verification report runs with
   (and, for an OpenCode or Pi one, its model for each tier), the
   Claude model and effort for each of its checks, and an optional
   budget: with one set, the assistant asks before starting a report estimated
   over it. Each check starts on a model
   matched to its job: Opus at high effort for risk and malicious intent,
   which feed the merge gate, and for the optional
   [second opinion](review-workspaces.md#second-opinion); Haiku at low effort for comment quality and
   observability; Sonnet at high effort for security and bugs; Sonnet at
   medium effort for the rest.
3. To start a workspace from a PR, register its repo under **Settings →
   Repositories**. See [Workspaces](workspaces.md).

When both providers are set up, a toggle in the PRs tab picks which one backs
the list. If an Azure DevOps token is saved but Azure rejects it, or the
organization URL is missing or wrong, the PRs tab says which one to fix instead
of showing Azure DevOps on the toggle.

## Use it

### Find a PR

The PRs tab has four lists:

- **My PRs**: pull requests you opened.
- **Needs review**: pull requests where your review is requested.
- **Reviewing**: pull requests you have actually engaged with (see below).
- **Filters**: your saved searches. Click one to list the PRs it finds; the
  open one is highlighted, and a new filter runs as soon as you add it.

Each list is grouped under a header per repo. A repo you collapse stays
collapsed across tabs and restarts.

The filter box above a list narrows it to the PRs whose title, repo, author or
`#number` hold every word you type. It stays as you switch lists. ↑ and ↓ pick
a PR and Enter opens it; going back lands on the PR you left. Right-click a PR
to open it, open it externally, copy its link, star it or open it in a review
workspace.

On GitHub each row shows its CI state. **CI unknown** means the checks couldn't
be read; hover it for why. They are read again when you come back to the list.

The box at the top of the page jumps straight to a PR you can already name. It
accepts:

- a link, such as `https://github.com/owner/repo/pull/123` or
  `https://dev.azure.com/org/project/_git/repo/pullrequest/123`. An Azure DevOps
  link has to be in the organization set up in Settings,
- `owner/repo#123`. On Azure DevOps that is `project/repo#123`, and it works
  only for a repo registered under **Settings → Repositories**, since the
  organization comes from its clone URL,
- `repo#123`, which is matched against your registered repos, GitHub or Azure
  DevOps. If the name matches several repos, you are asked which one.

**Recently viewed**, above the lists, holds the last 10 PRs you opened, newest
first. It comes from the activity log, so PRs opened on your other devices show
too. PRs from a provider that isn't set up are left out. Click the heading to
fold it.

Leaving the PRs tab and coming back puts you where you were: the same
provider, the same list, and the same PR if you had one open. That also
survives a restart.

On GitHub, **My PRs**, **Needs review** and **Filters** nest a stack under its
bottom PR, marked **stack of N**, with the layers indented under it. A PR
counts as stacked on another when it targets that PR's head branch. Only PRs in
the same list are linked, so a stack whose middle layer isn't in the list shows
as two. If the branch lookup fails or is slow, the list loads without nesting.

### Merge what's ready

On GitHub, **My PRs** starts with a **Ready to merge** section: your open PRs
that could merge right now, and a **Merge all** button that merges them one at
a time, oldest first. A PR counts as ready when it isn't a draft, has no merge
conflicts, its checks have passed (or it has none), it has no unresolved review
threads, no review is still owed or asking for changes, and GitHub itself says
it can merge.

- Each merge uses the repo's merge method: your default on that repo when the
  repo allows it, otherwise the first one it allows. It is pinned to the commit
  the section showed, so a PR pushed to since doesn't merge.
- Before merging, the server checks every PR again, and asks GitHub again
  before each one after the first, since landing one PR can leave the next
  behind its base. It stops at the first that is no longer ready, or that
  GitHub refuses. The section says what merged
  and where it stopped. This holds even where your account could merge past the
  repo's rules.
- A [factory](factory.md) PR is held to the same rules as when you merge it
  alone: the run stops at one that is still being built or reviewed, or that
  changed after its review. Merging one needs a device with the approve scope.
- **Not ready** lists the rest with what holds each one up: a draft, conflicts,
  failing or running checks, unresolved threads, changes requested, a review
  still owed (or a code owner's, where the branch requires one), unsigned
  commits on a branch that requires signed commits, a PR it is stacked on that
  hasn't merged, a branch that is behind, or a branch rule GitHub doesn't name.
- Yarvis can't sign commits for you. Sign them and push again, and the PR joins
  the queue.
- A stacked PR waits for the PR below it. Once that one merges and GitHub
  retargets the PR onto the default branch, it can join the queue. A PR that
  targets any branch other than the default is held, since merging it would
  land it on that branch rather than the default.
- The section reads your 50 newest open PRs, and says so when you have more.
  Azure DevOps PRs aren't covered.

### Approve with a security key

On a GitHub repo with the yarvis GitHub App installed, you can approve a PR,
your own included, by signing it with a hardware key. Add the key in
[Settings → Devices](devices.md#security-keys) first. An open GitHub PR's
header then has an **Approve with key** button, on the address the key was
added on and on a device with the `admin` scope.

- The dialog shows the PR, the commit and the branch it merges into. Check
  them, click **Sign and approve**, enter the key's PIN and touch it. If the PR
  has moved past the commit on your screen, the dialog refuses.
- Yarvis posts the signature on the PR as a comment. The app's bot then takes
  the PR out of draft, approves it and turns on squash auto-merge. Afterwards
  the header says whether the PR merged, will merge once its checks pass, or
  wasn't set to merge (hover for why).
- Auto-merge stays off unless a ruleset on the base branch requires a review
  and dismisses it on a new push. Without one, a later push could merge on
  your signature.
- A PR the factory's app opened is approved from its request on the Factory
  page instead. One the factory opened as you can't be approved while its run
  is still building or in review, or once it changed after its review.
- In the native Mac app, **Approve with key** opens Yarvis in your browser,
  since a key signs only for a web address. Paste the PR's link into the PRs
  page there and approve it the same way.

### Keep an open PR current

An open PR is read again every minute while the page is visible, so its checks,
reviews and stack stay up to date. While you are writing a comment this waits,
so the text isn't lost; it catches up within a minute of you finishing. The
header's refresh button works then too, but leaves the diff as it is. When you
aren't writing, it reloads the diff as well, new commits included.

When someone pushes, the diff stays on the commit you are reading, and so does
anything you approve or merge. A question about a line has to wait until the new
commits are loaded. A line under the header says new commits were
pushed; **Load new commits** brings in the diff, checks and viewed files. If the
checks on screen are already for the new commits, that line says so. If a
force-push removed the commit you are reading, GitHub refuses the review and
Yarvis asks you to reload. An Azure DevOps vote covers the whole PR, new commits
included, and the line says that instead.

If a push lands while the diff itself is loading, Yarvis can't tell which commit
it shows. Approving, requesting changes and commenting are refused until you
press **Reload the diff**. On Azure DevOps they are also refused when Yarvis
connects to a server too old to name the commit; update the server then.

### Read a diff

- **J** and **K** go to the next and previous file, **N** to the next one you
  haven't viewed, and **V** marks the picked file viewed. **Esc** goes back to
  the list. See [Keyboard shortcuts](keyboard-shortcuts.md#prs).
- Files open as you scroll toward them. **Collapse all** and **Expand all**
  fold the whole set.
- **Unified** and **Split** switch between one column and old-beside-new. The
  choice sticks across PRs.
- Each `⋯ N lines` marker between hunks reveals the code the patch left out:
  twenty lines from either end, or the whole stretch if you click the count.
- **Whole file** shows the complete file with its changes still highlighted,
  plus a strip down the edge marking where the changes fall. The full text is
  fetched only when you ask for it.
- A markdown file (`.md` or `.markdown`) has **Diff** and **Preview** in its
  header. **Preview** renders the file as it is at the PR's head, fetched when
  you pick it. Raw HTML in the file isn't rendered, and images aren't loaded.
  A removed file has no preview.
- Two copy buttons sit beside each filename: the repo-relative path, and the
  provider's link to the file at the commit the PR points at. They are always
  in the diff header, and appear in the file list when you hover a row. See
  [Clipboard](clipboard.md).
- Clicking a row in the file list opens that diff, even one marked viewed or
  folded away. It jumps to the file and flashes its header. The view stays on
  that file while the files above it load, until you scroll.
- A file with review comments shows a speech bubble with the count. That count
  includes replies and resolved threads.

On GitHub, **Merge** and auto-merge in the PR's header are pinned to the
commit the diff on screen was loaded at. If someone has pushed since, GitHub
refuses the merge; reload the PR and look again. While the diff is still
loading, or a push landed as it loaded, merging is refused until it reloads.
GitHub lists at most 3,000 changed files. A bigger PR shows those and says
the rest aren't shown, and you merge it on GitHub instead.

#### Merge past branch rules

When branch rules block a GitHub PR and GitHub says your account may bypass
them, the header shows **Merge past branch rules…** in place of **Merge**.
It opens a confirmation that names the PR and each rule the merge would skip:
a missing review, changes a reviewer asked for, each required check that is
failing, still running or hasn't reported, unresolved threads, unsigned
commits, or a branch that is behind. Some rules, such as code scanning, are in
force without GitHub saying whether the PR meets them. Those are listed as ones
that may not be met, and anything Yarvis couldn't read is listed too. Nothing merges
until you press **Skip these rules and merge**.

- The merge is pinned to the commit on screen, like any other. The server reads
  the PR again first, and refuses if it was pushed to, if it now merges into
  another branch, or if the merge would skip something the confirmation didn't list.
- It isn't offered on a draft, on a PR with conflicts, while GitHub is still
  working out whether the PR can merge, or on a branch with a merge queue.
- Only you can do this, and from a device with the approve scope. The
  assistant and heads-down mode have no tool for it.
- **Merge** and **Merge all** refuse a PR its branch rules block, one GitHub
  is still working out, and one whose branch has a merge queue. Auto-merge
  waits for the rules.
- Azure DevOps PRs don't have it, since Yarvis doesn't merge those.

**Close** in the header closes an open GitHub PR without merging it. It
opens a box for an optional comment, and nothing happens until you press
**Close pull request**. The comment is posted first, so if GitHub refuses
it the PR stays open. If the comment posts but the close fails, the comment
stays on the PR, and pressing Close again posts it a second time. Azure
DevOps PRs don't offer it yet.

Yarvis's own assistant and agent runs see the whole file list too, and are
told when a provider cut it short.

### Comment on a PR

Review comments are posted to the PR straight away, on GitHub and Azure DevOps
alike. There is no pending review to submit.

1. Hover a line and press the **+** beside it. In **Split**, the left gutter's
   **+** comments on the old file and the right one on the new file. In
   **Unified**, a deleted line takes its comment on the old file and every
   other line on the new file.
2. To comment on a range, press the **+** and drag over the lines you want,
   or shift-click the **+** on a second line on the same side. The selected
   lines are shaded and the composer says which lines it covers. A range stays
   on one side: shift-clicking a **+** on the other side starts a new comment
   there. On the Mac app's PRs page you can press the line number as well as
   the **+**.
3. On GitHub, **Suggest change** in the composer inserts the selected lines of
   the new file as a `suggestion` block. Edit them, and the author can apply
   the change from GitHub. It isn't offered on the old file or on Azure DevOps. The Mac app adds the block at the end of the comment.
4. Type the comment and press **Comment**.

GitHub only takes a line comment on a line inside the diff. A comment on a
line you expanded into view goes on the whole file instead, opening with the
lines it is about, and a note under the line says so.

Existing threads appear under the line they belong to, including threads on
the old file. Each thread has two controls:

- **Reply** adds a comment to the thread.
- **Resolve** marks the thread resolved, and **Unresolve** opens it again.

A comment, reply or resolve shows at once and stays shown while the provider
catches up. If the provider refuses, the error appears beside the control you
used, your text is kept, and nothing changes. A control is hidden when GitHub says you may not use it.

Some differences between the providers:

- **Azure DevOps**: a comment is tied to the push you were reading, and Azure
  follows its line through later ones. If Azure has no push at that commit, or
  doesn't list the file as changed there, the comment isn't posted and Yarvis
  asks you to reload.
- **Azure DevOps**: resolving sets the thread to *Fixed*, and unresolving sets
  it back to *Active*. A thread marked *Won't fix*, *By design* or *Closed*
  counts as resolved too.
- **GitHub** tags a thread **outdated** when a push moves the code out from
  under it. An outdated thread can't be placed on a line any more, so it is
  listed under **Comments** in the PR's description instead, along with any
  reply you were writing to it. A range someone
  made on github.com can start in the old file and end in the new one; its
  label names both.
- A PR with more than 50 threads loads the rest in further pages, up to 550 in
  all. Each thread shows its first 100 comments. When some threads couldn't be
  loaded, a note under **Comments** says so.

Each thread has an **open on GitHub** (or **Azure DevOps**) link to the same
thread on the provider's site.

### Take a guided review

A guided review has an agent read the change and give you an order to review
it in. It works from the outside in: the request that arrives, then what
handles it, down to what it finally writes.

1. Open a PR and press **Guided review**, beside the Files heading.
2. Wait for the agent to finish. A box docks at the bottom of the review with
   the first step. Each step names a file and lines, with a sentence on why it
   comes at that point.
3. Click a location in the step to jump to that code. Its file header flashes.
   A long path keeps the file name and line numbers and drops directories from
   the front. Hover it to see the whole path.
4. Read the step's notes. Steps also carry what the agent thinks is **wrong**,
   such as an unhandled failure path, a comment that no longer matches its
   code, or a misleading name. Each is a click away from its line.
5. Press **Next**. That marks every file the step covered as viewed. This is
   the same per-file state the **Viewed** pill sets, and it syncs to
   github.com.
6. On the last step, press **Finish**. It marks that step's files viewed and
   ends the tour.

**Back** is for re-reading and unmarks nothing. Jumping straight to a step
marks nothing either.

Not every file gets its own step:

- Data files, schemas, models and fixtures fold into one **data sanity check**
  step. The agent reports that it checked the models are sensible, the names
  mean what they say, and the human-facing descriptions are accurate.
- Test files fold into a **test sanity check**. The agent reads them against
  the code they cover, looking for untested paths, tests that only exercise
  their own mocks, and tests written differently from the rest of the repo.
- A file that mixes data with logic still gets a walkthrough step for the
  logic.

A step only covers files this PR changed, and never a file another step walks
you through.

A guide is made once per PR. It is kept until you approve, request changes, or
merge. Pushing new commits marks it out of date rather than deleting it. A
guide nobody has touched for 30 days is deleted.

### Start a review or report from the assistant

You can ask the assistant for a guided review or a verification report
instead of pressing the button, from chat, voice or Telegram ("walk me
through bennettaur/yarvis#612", "verify bennettaur/yarvis#612"). Both run in
the background, and the attention bell tells you when they're done.

- **Guided review**: the agent writes the guide as if you had pressed
  **Guided review**, with the model set for guided reviews under **Settings →
  PR review**. Open the bell item to read it in the PRs tab. The bell item
  clears when you move to another step. Until you reach the last step, the
  review also shows under **In progress** in the attention bar. If the PR already
  has a guide, the assistant tells you how far you got and whether the PR has
  moved on since. It writes a new one only if you ask, and asks you to approve
  that, because a new guide replaces the old one and your place in it.
- **Verification report**: the report needs a local checkout, so the assistant
  uses the [review workspace](review-workspaces.md) already holding the PR,
  or creates one named after it. It waits for the clone, then starts the
  report's checks, the repo's default checks (see
  [Repo and playbook verification](review-workspaces.md#repo-and-playbook-verification))
  unless you name others, each as its own run.
  The setup script never runs: that still needs your answer in the review
  workspace. If you ticked repo verification for a repo with no setup script,
  its tests, linters and builds do run, in a sandbox. A check that already has a result for the PR's current commit,
  or is already running, isn't started again unless you ask for a fresh one.
  The bell rings once every check it started has finished. Name a model or
  effort ("verify #612 on Haiku") and every check it starts runs on that
  instead of its own setting. The second opinion is the exception: it keeps
  its own. The cost it quotes is for the model you named;
  effort isn't priced.

- **Several PRs, or a stack**: ask the assistant to verify a list of PRs
  ("verify #610, #611 and #612") or a whole stack ("verify the stack #612 is
  in"; GitHub only), up to ten at a time. It queues them and verifies one PR
  after another, starting the next only when the last one's checks have
  ended, so a dozen agent runs per PR don't all start at once. You can name a
  preset: **quick** (summary, change map and risk), **security** (claims,
  risk, malicious intent, security and tests), **standard** (the default: every check
  but the flow diagram, the second opinion and the repo's own checks) or
  **full** (every check but the second opinion, which needs the others
  finished first; the repo's own checks are included where the repo's settings
  allow them), and a model or effort that
  every check in the queue runs on. The bell rings once when the
  queue finishes, naming each PR and how it went, and you can ask the
  assistant how the queue is going, or to stop it, in the meantime. One queue
  runs at a time, and the assistant asks you to approve each one, since it
  spends money on every PR in it. A PR that would need your
  go-ahead (below) is skipped and named at the end, since agreeing to a queue
  isn't agreeing to any one PR's cost; ask for that PR on its own to start
  it. The queue lives in the running app, so restarting it drops the rest of
  the queue.

The assistant asks before it starts a report in four cases: the PR is large,
its estimate is over a budget you set, its size couldn't be worked out, or its repo
isn't one you registered under **Settings → Repositories** (the name may have
come from text someone else wrote). It tells you why, and when you agree, an
approval prompt confirms it. Agreeing to an unregistered repo doesn't cover
the cost, which nobody has seen until the clone finishes: if the clone
finishes after the assistant has replied, the bell asks for the go-ahead
instead. The bell item opens the
report's tab in the review workspace.

Each one is a paid agent run, so a spoken request asks you to approve it
first. Nothing is posted to the PR: the guide and the report stay on your
machine. To post the verification report the repo's CI reads, use the
`/verify-pr` skill in a workspace session.

### See the flow diagram

While it builds a guide, the agent writes down how the code fits together:
which handler calls which function, which function writes which table. That
record is kept with the guide and drawn as a **Flow diagram** section above
**Files**, and below the current step in a review workspace's guided review
tab. A review workspace's verification checklist can draw a different one, of
the whole flow, in its own tab (see
[Flow diagram](review-workspaces.md#flow-diagram)).

1. Generate a guided review, as above. The section appears once the guide is
   ready. It costs nothing extra: the diagram comes from the same agent run.
2. Open the section. The diagram loads in [Excalidraw](https://excalidraw.com),
   reading left to right from the outermost entry point inward.
3. Pan and zoom to read it, or save it as an image from the menu. The diagram
   is read-only: you can't move boxes, add text, or paste or drop anything onto it.

Solid blue boxes are code this PR changes. Dashed grey boxes are the code
around it that the agent followed, such as the caller of a changed function or
the table it writes to. So the diagram shows where the change sits in the
flow, not only the files it touches.

Some limits:

- The diagram shows at most 60 pieces of code, the changed ones first.
- A box counts as changed only when the file and lines it names overlap lines
  the PR adds or removes. Naming a changed file is not enough, so a box with no
  file or no line is always shown as surrounding code. The lines are still the
  agent's reading, so a highlighted box sits on a real change but its name may
  not describe it. Each box shows its file and lines under the name, so you
  can check one against the other.
- The agent draws the diagram from the PR's own code, which its author wrote.
  Treat the box names and labels as the agent's reading, not as fact.
- If the agent recorded no connections, there is no diagram. Regenerating the
  guide may give one.
- The diagram goes out of date with its guide when new commits are pushed.

### Ask about a line

1. Hover a line in the diff and press the **?** beside it.
2. To ask about a range, shift-click a second line. The range runs from the
   line you picked in step 1 to the one you shift-click.
3. Type your question. The answer appears inline, under those lines.
4. To share an answer with the author, press **Post**. That turns it into a
   real line comment on the PR: your question quoted, then the answer. Any
   `@mention` in the quoted question is broken, so it notifies nobody. On
   GitHub, an answer about a line outside the diff goes on the whole file
   instead, opening with the line it is about, and the answer says so until its
   list next reloads. An answer can't be posted once a force-push has removed
   the commit it was asked on.

Until you press **Post**, answers are your own notes. Nothing reaches the
author. They are stored against those lines and kept indefinitely.

The assistant can search them, so you can ask it things like "what did I work
out about that file?" or "where did I leave off?" in chat. See
[The assistant](assistant.md).

### What they cost

Both are agent runs against your configured LLM provider, and neither is
cheap. A guided review gives the agent up to 60 tool-calling steps to explore
the change. If it never hands in a guide, it is asked for one up to twice
more; if the guide it hands in is malformed, it is asked once to fix it. Each
ask resends the whole exploration, and a change whose exploration is too large
for the model's context window is reported as such instead. A line question
gets up to 16 steps. Each step carries diffs and file contents.

A guide that runs long is trimmed rather than refused: past 15 steps, and past
a length limit on each explanation, note and background, the extra is cut off.

On Azure DevOps, the agent's code search needs the **Code Search** extension
installed in your organization. Without it, guided reviews and line questions
still work, but the agent can't search the repo and says so.

### Work on the PR

The PR's floating header carries one workspace control:

- If the PR already has a workspace, it jumps back to it.
- If it doesn't (someone else's PR, your own raised outside the app, or one
  whose workspace you archived), **Start workspace** creates one checked out on
  the PR's own branch and opens it.

That workspace starts nothing: no ticket and no prompt. You get an agent
session at a blank prompt, ready to ask about the change or push a fix. This
works on GitHub and Azure DevOps.

**Treat Start workspace like checking the branch out and running its setup
script yourself.** The branch may be someone else's. The repo's setup script
runs against their code, and the agent session runs in that worktree.

Some rules that follow from how it works:

- The clone comes from the repo *you* registered under Settings →
  Repositories, so the branch has to live in that repo. PRs from forks are
  refused, so this works only for PRs whose branch is in that repo.
- Provisioning runs in the server, so it finishes whether or not you stay on
  the screen. The workspace shows its log while it runs.
- Pressing **Start workspace** twice reuses the first workspace instead of
  creating a second worktree on the branch.
- Once the workspace is created, the button changes to a link back to it,
  because the workspace is linked to the PR as it is created. For a workspace
  created some other way, the link appears after the next PR poll (within a
  minute), or as soon as you link the PR there yourself. See
  [Linking a pull request](workspaces.md#linking-a-pull-request).

### Resolve merge conflicts

When a PR conflicts with its base branch, a red **Conflicts with <base>** banner
appears under the header. GitHub's `CONFLICTING` and `DIRTY` and Azure
DevOps's `conflicts` all count; an Azure merge a branch policy rejected does
not, since there is nothing to resolve. GitHub works mergeability out lazily,
so when it hasn't decided yet the page asks once more after a few seconds and
shows nothing in the meantime.

**Resolve conflicts** in the banner hands the job to a coding agent:

- **The PR's workspace has an agent running:** the instructions are typed at
  its prompt. If the agent looks busy (its transcript moved on since it last
  finished a turn), you're asked first: "The agent is working on something.
  Send anyway?" If it is waiting on a permission prompt, nothing is sent: answer
  the prompt in the workspace, then try again.
- **The workspace has no agent running:** the instructions are written to
  `.yarvis/resolve-conflicts.md` (the workspace's `.yarvis/brief.md` is left
  alone) and an agent is started on them.
- **The PR has no workspace:** one is created on the PR's branch, as
  **Start workspace** does, and its first session starts on the instructions.
  The app switches to it.
- **The PR comes from a fork:** the button is disabled, for the same reason
  Start workspace is.
- **Something other than the agent holds the workspace's agent tab:** nothing
  is sent. If it's an agent Yarvis doesn't recognise, restart it there.

After a send, **Open workspace** jumps to it, and **Send again** asks before
sending a second time. A second click while a send is running does nothing.
Progress and errors show in the banner.

The busy check is a guess, not a guard. It can't see the other dialogs an agent
shows (approving a plan, answering a question, a menu), so if one is open the
typed instructions answer it instead. It can also say "busy" for an agent that
was killed mid-turn, or when another Claude session ran at the workspace root.

Branch names are quoted into the instructions, so a branch with characters
other than letters, digits, `.`, `_`, `/` and `-` is refused rather than
handed over.

The agent is told to merge `origin/<base>` into the PR's branch (a merge, not
a rebase, so nothing needs a force-push), using a `merge-default-branch` skill
if one is available. For a stacked PR it merges the PR's actual base, not the
default branch. It resolves each conflict by working out what both sides
meant, runs the repo's checks and tests, commits a normal merge commit, pushes
to the PR's branch, and reports what it resolved and anything it's unsure of.
The PR's title and branch names are quoted to it as data, not instructions. As with any send,
Yarvis confirms delivery, not that the work is done.

### See what changed since your review

Yarvis remembers where you last reviewed each PR: the commit you were looking
at when you approved, requested changes or posted a comment here, or when you
reviewed it on GitHub (or voted on it in Azure DevOps). When the PR has moved
on since, a note under the header says so — **3 new commits since your
review**, or that it was force-pushed — with **See what changed in a review
workspace**. That opens the PR in a [review workspace](review-workspaces.md) on
its **Since last review** tab, which shows what the author changed since,
leaving out what came in from the base branch.

### Read why a check failed

A failed GitHub Actions check in **Checks** has a **View log** button. It
shows the output of the step that failed, read through Yarvis with your GitHub
token, so you don't have to open GitHub to see why it broke:

- Only the failing step's last 200 lines are shown, without GitHub's
  timestamps. **last lines only** says when earlier ones were left out. When
  no step is marked failed, it is the end of the whole job's log.
- Credentials the log printed are redacted the same way the server's own log
  is. GitHub already masks the repo's secrets.
- A check another app posted (Codecov, say), or a commit status, has no log
  here; open it on GitHub. A log GitHub no longer keeps says so.
- Azure DevOps pipelines aren't covered yet.

The same log is in the workspace's **PR checks** tab, and a workspace's coding
agent can read it with the `get_failed_ci_log` [MCP](mcp.md#reading-a-failed-ci-log)
tool, since its sandbox can't reach the host GitHub keeps logs on.

### See where a PR sits in its stack

A PR that is part of a stack gets a **Stack** section above **Checks**. It
lists every layer with its state and marks where you are. Click a layer to open
it.

- It is worked out from base and head branch names through the API, not from
  `gh stack`. That means it works for anyone's PR, and finds stacks built by
  hand as well as by the CLI.
- Only PRs from branches in the same repo count as layers. A fork's PR whose
  branch happens to share a layer's name is left out.
- A layer whose branch no longer contains the tip of the one below it is
  flagged **needs restack**.
- The walk stops after ten layers in each direction. A `+` on the count says
  it stopped.
- A PR that isn't stacked gets no section. Azure DevOps has no stacks.

Merging a stack needs the `gh stack` CLI, so it lives in the workspace's Stack
tab. See [Workspaces](workspaces.md).

### Let the merge reviewer decide

In a repo that uses Yarvis's verification layer, a PR's verification report
can say it needs an agent's review rather than a person's. Ask the assistant
to have the merge reviewer look at it ("have the merge reviewer check
bennettaur/yarvis#123"). The reviewer reads the PR, the report and the code
the report points at, then posts its decision on the PR: approve, which lets
the repo's CI merge it, or reject, which leaves it for you.

- It only decides PRs whose latest report, posted from your GitHub account,
  is for the current commit and asked for an agent. Anything else it reports
  back without posting.
- Its decision is signed with the **Merge reviewer signing key** in Settings →
  Credentials, so the repo can tell it from a comment anyone with your token
  could post. Make the key with `bun run verify:agent-key` in the Yarvis repo,
  which writes it to a file for you to paste in, and add the line it prints
  to the repo's `VERIFY_ALLOWED_SIGNERS` variable.
- The repo's CI still decides: it won't merge a high-risk change on the
  reviewer's word, or a PR with a blocking finding.
- A review works on one PR. Once it has read a PR it can't read or post on
  any other, so text in one PR can't send it off to read another repo, and
  it posts once.
- As the specialist, it posts without asking first, like `project-manager`
  filing a ticket: that grant is on the `merge-reviewer` definition. Anywhere
  else, such as the chat itself, posting a merge review asks you first.

## Reference

### Settings → PR review

- **"Needs review" search.** The GitHub issue search behind the Needs review
  list, run exactly as written. You decide what counts, for example dropping
  drafts, narrowing to one org, or leaving out PRs you already reviewed. The
  default is `is:open is:pr review-requested:@me`. A few presets are one click
  away.
- **"Reviewing" history.** How many days back the Reviewing list looks. The
  default is 30.

Both are stored in the `githubPrConfig` section of `~/.yarvis/settings.json`.
See [Configuration](../configuration.md).

### How Reviewing decides what to show

Reviewing lists PRs you have engaged with, using two signals:

- PRs you opened in Yarvis, recorded as `pr.viewed` in the local activity log.
- GitHub's record of your comments and submitted reviews.

The list splits into **In progress** and **Complete**. Complete means merged,
closed, or approved by you, and it starts collapsed. An approval that a later
change request supersedes counts as in progress again.

Reviewing is GitHub only. Azure DevOps exposes neither signal.
