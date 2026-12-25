# Issues and tasks

Two tabs hold the work you plan to do. **Tasks** (Cmd+5) is your own to-do
list for today and this week. **Issues** (Cmd+7) shows GitHub issues, JIRA
tickets and Azure Boards work items. Both have a **Start work** button that creates a
[workspace](workspaces.md) and starts a Claude Code session on the item. The
assistant reads and writes the same tasks, so you can plan by talking to it and
see the result here.

## Set up

Tasks need only the database.

For **GitHub issues**:

1. Click **Sign in with GitHub**, or save a **GitHub token**, under
   **Settings → Credentials**. See
   [Configuration](../configuration.md#token-scopes) for the scopes.
2. Add the repo under **Settings → Repositories** and tick **Pull issues**.
   Only repos with that box ticked show up on the Issues tab.

For **JIRA** (Atlassian Cloud only):

1. Create an API token at id.atlassian.com → Security → API tokens.
2. Under **Settings → Credentials**, save it as **JIRA API token**.
3. On the same tab, set the **JIRA base URL** (`https://your-org.atlassian.net`)
   and the **account email** the token belongs to.

For **Azure Boards**:

1. Use the same **Azure DevOps token** and **organization URL** as the Azure PR
   dashboard, under **Settings → Credentials**.
2. The token needs the **Work Items (read & write)** scope.

## Tasks

### Use it

1. Type into **Add a task…**.
2. Pick **Today** or **This week**.
3. Press **Add**.

Tasks are grouped into these lists:

- **Overdue**: open tasks whose date has passed. Complete them, or ask the
  assistant to carry them over.
- **Today**.
- **Upcoming**: tasks for a later day, such as one the assistant added for
  Friday. It only appears when there's something in it.
- **This week**: tasks with no fixed day.
- **From coding agents**: tasks a coding session added over
  [MCP](mcp.md#sharing-the-task-list), whatever their date. It only appears
  when there's something in it.
- **Done**: the most recently finished, up to 30 for each owner shown, crossed
  out. Click a task's check to reopen it.

Under your tasks, **In progress** lists the rest of what you have in flight:
your open pull requests, tickets and workspaces. It is the attention bar's
[In progress list](workspaces.md#in-progress) without the tasks.

Each task has an **owner**, whose job it is, and a **reporter**, who wrote it
down. The buttons at the top choose whose tasks you see:

- **Mine** (the default): your tasks, whoever wrote them down. One the
  assistant or a coding agent added says so and shows its notes. A coding
  session can also mark one in progress or blocked and leave progress notes.
- **Yarvis**: what the [assistant](assistant.md) has taken on itself, with its
  priority, whether it is in progress or blocked, and its latest progress
  notes. You can complete or delete one it got wrong.
- **All**: both.

Each task shows a date chip: Today, Tomorrow, a weekday, a date such as Oct 14,
or "3d ago" for an overdue one.

Hover a task to see its actions. On Android, tap its check to complete it, and
the menu beside it for the rest:

| Action | What it does |
| --- | --- |
| Complete | Marks it done, which moves it to **Done** |
| Create workspace (your open tasks) | Opens the New workspace form with the task's name and link filled in. A task a coding agent added gets a plain name, such as Task 1a2b3c4d, that you can change. You pick the repos. |
| Start work (your open tasks) | The same, but the agent session starts on the task as soon as the workspace is ready |
| Delete | Deletes the task at once, with **no confirmation**. The Mac and Android apps ask first for one of Yarvis's tasks. |

A task linked to a workspace is marked complete when you archive that
workspace.

### With the assistant

The assistant manages the same list. You can say things like:

- "I need to finish the migration by Friday." It creates a weekly task with
  Friday's date.
- "What's left for today?" It lists your open tasks.
- "Move yesterday's leftovers to today." It rolls the open tasks forward.
- "Did I already finish any of these?" It looks for evidence, such as an
  archived workspace or a merged PR that matches, then asks before marking
  anything done.

Adding a task that looks like one you already have is reported as a duplicate
rather than added twice. The assistant only deletes a task when you ask it to.
Otherwise it completes tasks. See [The assistant](assistant.md).

Tickets the assistant tracks for a project aren't on this list. They are links
to work kept in JIRA or GitHub, so they stay under **Memory → Projects**.

## Issues

A toggle at the top switches between **GitHub**, **JIRA** and **Azure
Boards**.

### GitHub

| Tab | Shows |
| --- | --- |
| **Assigned to me** | Open issues assigned to you, in repos with Pull issues ticked |
| **All open** | Every open issue in those repos |
| **Filters** | Your saved searches, written in GitHub search syntax, for example `is:open is:issue label:bug` |

Star an issue to keep it close at hand. Starred issues also feed the
[In progress list](workspaces.md#in-progress) in the attention bar and on the
Tasks page. Choose what feeds that list under **Settings → Work in progress**.

### JIRA

| Tab | Shows |
| --- | --- |
| **Assigned to me** | Tickets assigned to you |
| **Created by me** | Tickets you reported |
| **Search** | A JQL search, or a bare key like `PROJ-45` |
| **Starred** | Tickets you starred |

**+ New issue** files a new JIRA ticket.

### Azure Boards

| Tab | Shows |
| --- | --- |
| **Assigned to me** | Open work items assigned to you, across every project in the organization |
| **Created by me** | Open work items you created |
| **Search** | Title text, a work item id like `1234`, or a WIQL query starting with `SELECT` |
| **Starred** | Work items you starred |

"Open" means the state is not Closed, Done, Removed, Resolved or Completed. If
your process uses other names for finished states, those items still show up.

A WIQL query runs across the whole organization, so it can't use `@project`.

Open a work item to change its state, edit its title, description or tags,
assign it to yourself or unassign it, and add comments. Assigning to someone
else is done in Azure. On a bug whose Description is empty, the detail view
shows and edits its **Repro steps** instead. Descriptions are saved as plain
text, so editing one replaces any formatting it had in Azure. Tags are
separated by `;` or `,`.

The Issues tab can't create work items yet, but the assistant and a workspace's
[New ticket](workspaces.md#linking-work) form can.

### Which tracker a repo uses

Under **Settings → Repositories**, each repo has a **Tickets go to** setting:
GitHub issues, an Azure Boards project (with an optional area path such as
`Web\Payments`), or a JIRA project key. The assistant reads it to decide where
to file and update a repo's tickets. With no setting, it asks you. A
workspace's [New ticket](workspaces.md#linking-work) form follows the same
setting. With none, it uses a GitHub repo's own issues. The Azure Boards
organization is always the one set under **Settings → Credentials**.

### With the assistant

The assistant can work with tickets on all three trackers. It can read and
search them, file new ones, edit them, move them to another status, assign
them, and comment. You can say things like:

- "File a bug in the api repo: the login page times out."
- "Move PROJ-45 to In Review and add a comment that the PR is up."
- "What's blocking work item 1234?"

On GitHub it works only in repos registered under **Settings → Repositories**.
On Azure Boards it can assign a work item to you or unassign it, but not
assign it to someone else. When you don't say which work item type to file
(Task, Bug, User Story and so on), it picks one from the types the project
offers and tells you which it used. Ticket text the assistant reads is marked as
untrusted, so it treats it as data rather than instructions. Each change it
makes asks you first when the request was spoken. See
[The assistant](assistant.md).

### Start work

Press ▶ on an issue row, or **Start work** in the issue's detail view.

**On a GitHub issue:**

1. Yarvis creates a workspace for the issue's repo and links the issue to it.
2. It assigns the issue to you and adds an `in progress` label (creating the
   label if the repo doesn't have it).
3. It switches to the Workspaces tab. Once provisioning finishes, Claude starts
   on a prompt made from the issue's title, body and link.

The assign and label steps are best effort. If one fails, the workspace is
still created, and you see a warning.

**On a JIRA ticket:**

1. A picker opens. Choose the repos the work needs, or none for a scratch
   workspace.
2. Choose the status to move the ticket to. It defaults to your workflow's "In
   Progress" status. Pick none to leave the status alone.
3. Confirm. Yarvis creates the workspace, assigns the ticket to you, moves it
   to the status you chose, and starts Claude on it.

You can also ask the assistant: "start work on PROJ-123 in the api repo". It
takes the same path. See [The assistant](assistant.md).

**On an Azure Boards work item:** the same picker opens, listing the states the
work item's type allows. It defaults to "In Progress", or "Active" in the Agile and
CMMI processes. Yarvis creates the workspace, assigns the work item to you, sets the
state you chose, and starts Claude on it. The assistant can't start work on a
work item yet.
