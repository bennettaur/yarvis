# Yarvis for macOS

A native SwiftUI client for your own `yarvis-server`. It signs in with the
server's passphrase and an authenticator code, and is laid out like the web
UI: the same pages in the same order, Settings, and the attention bell.
Nearly every page is native (see What's native and what's web; chat,
workspaces and attention are so far tested only against stubs, see Test).
The rest opens in a web view of the full web UI. The API it uses is in
[docs/client-server.md](../../docs/client-server.md), and
[docs/native-macos.md](../../docs/native-macos.md) maps it to Swift.

It's a Swift package, so it builds with the Command Line Tools alone. Xcode
isn't needed. It needs macOS 14 and Swift 6.2 or later (SwiftTerm's manifest
asks for 6.2).

## Layout

- `Sources/YarvisClient`: networking, API models and the state rules a
  client keeps, with no UI. Sign-in, the `/api/events` socket, the PTY
  attach protocol, chat and attention over the feature routes, a streaming
  chat turn (`LiveTurn`) and the bell (`AttentionInbox`). An iOS app or the
  Android client can mirror this module.
- `Sources/YarvisMac`: the app. Views, the Keychain store, notifications.
- `Tests/YarvisClientTests`: tests for the client module (swift-testing).

## Build and run

```sh
cd apps/macos
swift build
swift run YarvisMac        # opens the app window
```

Run from `swift run`, the app has no bundle identifier, so macOS
notifications are off. Use the wrapped app for those.

## Wrap it into Yarvis.app

```sh
scripts/make-app.sh        # writes build/Yarvis.app, signed ad hoc
open build/Yarvis.app
```

The script builds in release mode, writes an `Info.plist`
(`dev.yarvis.mac`), and signs the bundle with `codesign -s -`. An ad hoc
signature is enough to launch it from Finder on the Mac that built it. To
copy it to another Mac, sign it with a Developer ID instead.

## Test

```sh
scripts/test.sh            # same as `swift test`, plus the search paths the
                           # Command Line Tools need for swift-testing
```

With Xcode installed, plain `swift test` works too. HTTP is tested with
`URLProtocol` stubs. The events and PTY clients are tested against scripted
fake sockets, so no test waits on a timer.

The `LiveServer` suites run only against a real server. Start one with a
temp data dir, then pass it in:

```sh
yarvis-server device add --name e2e --scopes read,chat,terminal,approve,admin
YARVIS_E2E_URL=http://localhost:7878 YARVIS_E2E_TOKEN=<token> scripts/test.sh
```

They also take `YARVIS_E2E_READ_TOKEN` (a `read`-only token, for the scope
check), and `YARVIS_E2E_PASSPHRASE` with `YARVIS_E2E_TOTP_SECRET` (the
base32 secret setup showed) to test signing in. They cover sign-in,
`/api/devices/me`, signing out with `DELETE /api/devices/me`, the events
socket, a shell over `/api/pty/{id}` and its row in `GET /api/pty`, and the
4401 and 4403 closes. Chat, workspaces and attention need Postgres, so
they're tested only against stubs.

## Signing in

Enter the server's URL, the passphrase, and the code from your authenticator
app (or a backup code). The URL must be `https`, or `http` on loopback
(`localhost`, any `127.x.x.x`, `::1`). Requests don't follow a redirect off
the server's origin. The device token goes in the login
Keychain as a generic password, service `dev.yarvis.mac.device-token`,
account = the server URL. Sign Out (in the app menu) revokes the device on
the server (`DELETE /api/devices/me`) and deletes the token from this Mac.
The token is deleted even when the server can't be reached; the app then
says the device may still be listed under Settings → Devices in the web UI,
where you can revoke it.

A server that isn't set up yet needs the web UI first: setup (the setup
code, the passphrase, the authenticator, the backup codes) isn't built here.

When a route needs a recent code check (`403 reauth_required`), the app asks
for a code, sends it to `/api/auth/reverify`, and retries once. The prompt
ignores clicks and Return for its first second, so a key meant for what was
in front can't answer it. A `401`, or a socket closed with `4401`, signs
the app out.

## What's native and what's web

There is one main window, holding the one connection; closing it leaves
the app signed in, and Window › Yarvis or any Go menu item brings it
back. The sidebar lists the pages in the web UI's order, with Dashboard
and Settings in their own group at the bottom; arrow keys move through
all of them. Under the pages, a Keep awake switch keeps the server's Mac
from sleeping while idle, as the web nav's does. Cmd-1 to Cmd-9 open
Chat, Omni, Terminal, Workspaces, Tasks, PRs, Issues, Memory and
Calendar. Review, Reflect and Factory take no digit, as on the web,
and only the first nine pages that do get one, so
Alarms, Automations, Sessions, Heads down, Voice and Agent Field have none either; the
Go menu lists them without a shortcut. These are the web UI's digits
too. Cmd-, opens Settings, and Cmd-Shift-] / Cmd-Shift-[ step through
every page. Cmd-K (Go › Quick Switcher) opens the web's quick switcher over
the main window: type part of a workspace, review, PR or page name and press
Return, or press Return right away to go back to the previous workspace or
review. Help › Keyboard Shortcuts (Cmd-/) lists every shortcut,
worded as the web's cheat sheet. The Dock icon's badge counts what the
bell does: attention items plus ringing alarms.

Open chat tabs, the model pick, terminal layouts, the selected
workspace and the quick switcher's recent places are saved on this Mac
per server, since they hold that server's ids; signing in to another
server shows that server's own. The last page and display choices (the
Chats sidebar, Thinking, Show archived, Group by) are shared.

Native:

- **Chat.** Threads open in tabs, and each tab runs its own turn, so a reply
  keeps streaming while you work in another. On the Chat page Cmd-T opens a
  tab, Cmd-W closes one, Ctrl-Tab / Ctrl-Shift-Tab switch, and Cmd-L focuses
  the composer. Tabs drag to reorder and have Close and Close Others in
  their menu. The Chats sidebar collapses, resizes, searches titles, and has
  Open, Close Tab, Copy Title and Delete in each row's menu. Chats idle for
  two weeks sit in a closed Older section. A thread shows a
  loading state while it opens and the web's hint when it's empty.
  Return sends and Shift-Return adds a line; a message sent during a reply
  is queued, and the queue waits after a turn fails or is stopped. Stop
  (Cmd-.) ends the turn, and a model picker sits by the composer, with an
  effort picker for a model tagged `reasoning`. Thinking
  sends `reasoning` and shows the model's reasoning for the live turn. Tool
  calls are cards folded under a summary line. Every message has Copy, and
  a sent message can be edited and resent (buttons, or the message's
  menu); a failed turn can be retried. The thread follows a reply until you
  scroll away by any means, and follows again once you're back at the end.
  The approval bar answers with A
  and D, and for an MCP tool shows its risk and whether you trust its server,
  both changeable there, and offers Always allow in chat, or in chat and
  heads-down. Replies render as markdown
  with lists, tables and quotes; http(s) links open in the browser, and
  `yarvis://` links and workspace ids open the place they name. Artifacts
  open in a side pane (Excalidraw ones in the web UI). In an untrusted
  artifact, `yarvis://` links stay inert; web links still open in the
  browser. An MCP bar offers sign-in or reconnect for
  servers that aren't usable, and says so with Retry when it couldn't check.
- **Omni Chat.** Control-Shift-Space opens a floating panel over any app,
  with no Accessibility permission (Carbon's `RegisterEventHotKey`); so do
  Go → Omni Chat and the menu bar item. Esc or clicking elsewhere hides it,
  and a reply keeps streaming while it's hidden. New chat starts a fresh
  session. Each turn sends the page the main window is on as screen
  context ("Viewing the PRs tab"); the web's detailed PR, issue and
  calendar descriptions aren't built here. A link to a place in Yarvis
  hides the panel and opens the page; an artifact opens on the Chat page.
  The menu bar item shows the attention count and offers Open Yarvis, Omni
  Chat, Attention, and a switch for the shortcut, kept on this Mac. Not
  built: Send to heads down, voice, and floating an approval from the
  hidden panel; the panel's conversation lasts until the app quits.
- **Omni.** Describe a layout in the Builder and press Build; the canvas
  fills in as the model streams, and follow-ups edit it. The Builder
  shares the Chat tab's model pick, collapses to a rail, and has Clear.
  Save a layout under a name (the same name replaces it), load one from
  the dropdown (which clears the conversation), or delete it. The
  layout and conversation are kept on this Mac per server. Rows,
  columns, grids, panels, headings, text and dividers are native, as
  are the Tasks, Calendar, CalendarWeek, CalendarMonth, CalendarDay,
  Memory, PullRequests, Sessions, Alarms, Settings (the Dashboard's
  system status, as on the web), Chat (a new conversation each time a
  layout loads), WorkspaceList and Workspace widgets. Tasks, Memory,
  Sessions and Alarms share their page's state. The one-PR widgets
  (PrDescription, PrChecks, PrFileList, PrFileDiffs) and Terminal show a
  Show Web UI button instead.
  Props read the layout's state through `$state`, `$bindState`, `$cond` and
  `$template`, as on the web. Not as on the web: the divider's position
  isn't saved, an element's `visible` and `repeat` fields are ignored,
  and so are `$item` and `$index`, which only mean something inside
  `repeat`. The canvas draws at most 16 levels and 200
  elements of a layout.
- **Terminal.** Tabs with split panes, as in the web UI: Cmd-T opens a tab,
  Cmd-W closes one (asking first if something is running), Cmd-D splits
  right and Cmd-Shift-D splits below. Tabs reorder by drag. Font size
  (Cmd-=, Cmd--, Cmd-0) and the colours (the web's Default or Palenight
  theme) are the server's settings, shared with the web UI.
  Shift-Return sends a newline for Claude Code. The layout stays on this
  Mac, and each pane gets a fresh shell after a relaunch. Sessions resume
  after a dropped connection; a session the server started (`ws-claude:`,
  `review-claude:`) isn't reattached after it ends, since that would start
  a plain shell under its id. Programs in a terminal can't write the
  clipboard (OSC 52 is ignored), and only http(s) links open. A tab is
  named by what its focused pane's program sets (OSC 0 or 2), else the
  folder it reports (OSC 7), and can be renamed from its context menu; the
  name is kept on this Mac. A Terminal menu has New Tab, Split Right and
  Below, Close Tab and the text size, tabs and panes have context menus, and
  files dropped on a pane paste their paths, shell-quoted. Shell titles and
  tab rename are not on the web.
- **Workspaces.** The list grouped by repo or by factory run, whose heading
  opens the run's page, with status, PR glyphs and the
  attention dot. Right-clicking a row offers Open, Open PR, Copy path and
  Archive (there is no unarchive, as on the web). A workspace's page has
  rename, repos, linked PRs (link, unlink, detect, with their review state),
  Start session with a harness picker, Link work… (an open task, a GitHub
  issue from a repo with issues on, a JIRA key or URL, or a new ticket drafted
  from the workspace), and Archive. The header sums up each running session in
  a line that opens into its work, model, context use and subagents. The header
  wraps in a narrow window, and the chevron beside the name folds away the
  repos, PRs and linked work. A page, Changes or All files list that fails to load has
  Retry. Its
  agent runs as a pinned tab on the workspace's own terminal surface, and
  starts on its own the first time you open a workspace with none running.
  Its tab leads the strip until you drag it, or another tab, elsewhere; the
  order is saved with the layout.
  It shows the provisioning log, with retry and ignore. The side panel has
  changed files, all files, review comments with Copy for Claude followed by each PR's review threads, PR
  checks (every check, the failing ones on top with Fix with Claude), and
  the Stack (layers, View for a layer in another worktree, and Merge
  stack up to the current layer). A ready repo with a run script has a
  Run button that opens its run terminal as a tab, and one with an env
  template has Fill, Refill and Remove secrets; files open as a diff in
  the review's code view (syntax colours, wrapping, folding with Whole file,
  a Split layout and Cmd-F find; press a line's + and drag, or
  shift-click another line's, to comment on a range; a markdown file has Diff and Preview) or in an
  editor (Cmd-S saves; a markdown file has Edit and Preview) that won't overwrite
  a change made since it loaded. All files also opens
  a pasted path in one of the workspace's worktrees, markdown on its Preview. New workspaces are created with repos and
  branches. **Teammates** opens a tab with an agent team's terminals, one card
  each, in a grid or a row. tmux decides their size, so a wider card means
  bigger text. A card gets typing only while it has the keyboard, and scrolling
  over one that doesn't scrolls the tab. Files can't be dropped on one.
  Dragging a tab (Terminals, Teammates, a file, a diff, a setup log or a run)
  onto a half of the content shows two at once, side by side or, with Option
  held, top and bottom; Side by side (Cmd-\) does it from the keyboard. The
  split lasts for the visit, as the open files do, where the web remembers
  it. Lists are polled only while the page is on screen. A linked
  PR's row has Open in review workspace.
- **Tasks.** Type a task in "Add a task..." and pick Today or This
  week. Mine, Yarvis and All choose whose tasks show. Your open tasks
  show under Overdue, Today, Upcoming, This week or From coding agents
  with a date chip, and Done lists the recent ones, where the check
  reopens one. The circle completes a task. Hovering a task, or
  tabbing to its actions, shows Create workspace and Start work, which
  open the New workspace form for it (Start work also starts the agent
  on the task once the workspace is ready), and Delete, which asks
  first for one of Yarvis's tasks and deletes yours at once. Right-click a
  task for the same actions. "Today" is your own calendar day. In progress
  is the attention bar's list without the tasks, which have groups above.
- **PRs.** My PRs, Needs review, Reviewing (GitHub only) and saved
  Filters for GitHub or Azure DevOps, with a toggle when both are set up
  and a box that opens a PR link or `repo#123`. Rows group by repo (a
  folded repo stays folded), nest stacked PRs under their bottom PR, and
  show stars and, on GitHub, a CI badge ("CI unknown" when it couldn't
  be read, asked again on the next reload). The saved filter whose PRs
  are listed is highlighted, and a new one runs as soon as you add it.
  On GitHub, My PRs starts with Ready to merge: the PRs that could merge
  now, a Merge all button that asks before it merges them in order, and
  Not ready with what holds up each of the rest. A filter box narrows every
  list by title, repo, author or number; ↑ and ↓ pick a row and Return
  opens it, and a row's context menu opens it, opens it externally,
  copies its link, stars it or opens it in a review workspace. A list
  that fails to load says why with a Retry. A PR opens in place: status,
  review, merge and close actions, the PR's workspace, Open in review
  workspace, the conflict banner and a note when it moved since your
  last review, then the description and comments, reviewers, stack,
  checks and the changed files. Files have viewed boxes and comment
  counts; their diffs fold once viewed. Diffs use the review code view:
  Unified or Split (kept across launches), syntax colours, wrapped
  lines, unchanged code folded behind Show 20 more or Show all, and
  Whole file per file. A click on a line number, or the + beside it,
  comments there (drag or shift-click for a range, which is shaded); Cmd-F or a file's
  magnifying glass finds in that file. A markdown file has Diff and
  Preview, which renders it at the PR's head. A file with no text diff links
  to the provider. Keys: J and K for the next or previous file, N for
  the next unviewed one, V to mark the picked file viewed, Esc or ⌘[
  to go back. While the app is in front the open PR is read again every
  minute, so checks and reviews update. After a push the diff, and what
  you approve or merge, stays on the commit you are reading; a line under
  the header says so and Load new commits (or the refresh button) brings
  the rest in, though not over a comment you are writing. An Azure vote
  covers the whole PR, and the line says so. When the diff's commit isn't
  known, Approve and comments wait for Reload the diff. A failed read has
  a Retry, and a view that couldn't be recorded in Activity says so. The
  provider, list and open PR come back after a relaunch.
  - Approve with key, here and on the Review page's PR bar, shows the PR
    and commit and opens the web UI in your browser, at an address one of
    your keys was added on, to sign there. The web UI has no address for
    one PR, so you paste the PR's link into its PRs page. The browser
    opens only if the PR is still at that commit. The sheet
    stays open so you can compare the commit, and the PR is read again each
    time you come back to the app, until you press Done. The button shows once a key that
    works from this Mac is registered, on a device with the `admin` scope.
  - Not as on the web: no "?" questions about lines, and no guided
    review or flow diagram. Those are in a review workspace (Open in
    review workspace).
- **Review.** Review workspaces, as on the web's Review page. The list
  takes a PR link or `repo#12` to start one. A workspace has a nav
  (sections, changed files with viewed boxes and must-read stars, all
  files, commits, stack layers to add), a PR bar (approve, request
  changes, merge, merge past branch rules and auto-merge, close with an optional comment, start or open the PR's workspace,
  update the checkout, remove a PR, conflict and new-commits banners)
  and one or two tab groups you can drag tabs between. A changed file's
  context menu has Copy path, Mark viewed and Open on GitHub (or Azure
  DevOps).
  - Tabs: Description, Reviewers, Checks, Comments, Since last review
    with the agent's re-review summary, Guided review with its flow
    graph, Story, Verification with the decision panel, decision checks and Copy as
    Markdown, Flow diagram, Mutation testing, Ask Claude (one read-only
    session per workspace), the connected workspace's own agent session
    (Workspace session in the PR bar), and per-file diffs, files and
    commits.
  - Verification is one page laid out as on the web: the verdict and why it
    isn't ready, what needs an answer (worst first), what to read, what isn't
    covered, then folds for the rest, with the checks and scores last. Items
    can be posted to the PR or added to the connected workspace, asked
    about, and answered with "Was this right?". Approve and Request changes
    stay at the bottom of the tab. The tests that could prove a claim run from
    a panel above the folds, once you start them; the panel moves in with the
    claims when they have all run. A finding that keeps coming back can carry a
    suggestion for a check that would stop it, to dismiss or send to a session.
    A result kept from an older commit says so, with Run anyway.
  - Diffs and files are native views, split or unified, with syntax
    highlighting. Lines wrap at the window's width, and unchanged
    stretches fold (Show 20 more, Show all, or Whole file). Hover a line
    number for + (comment) or ? (ask about the lines); drag or
    shift-click line numbers, or drag from the +, to cover a range. Cmd-F finds in the file.
    Copying is by whole line. Draft comments from the verification report
    sit under their lines in a diff as one closed row, which opens to
    Accept, Edit and Drop (Undo once accepted); the Draft comments bar
    above posts the accepted ones. A draft shows the raw text it posts
    with, where the web renders its markdown. A markdown file's diff has Diff and Preview,
    which renders the head version.
  - Cmd-click or F12 goes to a definition and Shift-F12 finds
    references, using the checkout's text search. There are no
    TypeScript-aware answers, hover info or peek previews.
  - Ctrl-Tab and Cmd-Option-Left/Right step through tabs, Cmd-W closes
    the review tab rather than the window, Cmd-\ moves a tab to the
    other side, and Option-J/K step through changed files. Option-N/P
    step through draft comments, or the report's items on the Verification
    tab, and outline the one they reach. Option-A, X and R accept, drop
    and reword an outlined draft, or agree with, reject and rerate a
    finding, Option-V marks a file viewed and opens the next, and Option-O
    goes to the Decision. The tab layout is saved per workspace and
    server.
  - The verification Flow diagram is drawn natively. One from an older
    report is drawn by Mermaid in a web view that loads nothing remote,
    holds no token, runs only its own two scripts and opens no links.
    Mermaid is there in a `make-app.sh` build made after `bun install` at
    the repo root; otherwise the tab shows the Mermaid source.
  - Not as on the web: images in descriptions and comments show as their
    alt text, not the picture, and the guided review's graph and the
    verification Flow diagram have no image export. Merge and Enable
    auto-merge ask first, naming the commit they're pinned to (merging
    past branch rules also names each rule, as on the web), and while the
    provider is still working out mergeability the PR is read again for a
    few minutes, less often each time, rather than once.
- **Reflect.** The reports on how the verification checks are doing, newest
  first, with a dot on one not opened yet. The gear sets when they are made
  and has Make one now. A report has the checks table (click a check for its
  problems), your answers, comments and reasons, what reviewers found on
  your own PRs, and the suggestions, which can be dismissed or handed to a session. PRs open natively. Its link to the
  reflection routines goes to Automations.
  Reading a PR's Verification or Diagram tab counts as opening its report.
- **Issues.** GitHub issues, JIRA tickets and Azure Boards work items,
  behind the same provider toggle as the web UI, with the same tabs:
  Assigned to me, All open and Filters on GitHub; Assigned to me,
  Created by me, Search (JQL or a key, or WIQL, title text or an id) and
  Starred on the other two. Rows star, open, and Start work (▶), and
  right-clicking one also offers opening it externally and Copy link. A
  detail view edits the title, description, labels and assignees, and
  closes or reopens a GitHub issue; changes a JIRA ticket's status,
  assignee and labels; and changes a work item's state and tags,
  assigns it to you or unassigns it. All three take comments. GitHub
  and JIRA issues can be created (+ New issue). Start work on a JIRA
  ticket or work item opens the repo and status picker, which
  remembers the last repos per project on this Mac. Not here: the
  Omni chat context the web page reports.
- **Memory.** The web's four tabs. Memories has the Today and This week
  recaps (summarized with the chat's last model pick), quick notes,
  ingesting a URL or pasted text, and the list with a kind filter,
  search, paging and delete (which asks first). Activity pages through the event log with
  a domain filter, search and a From and To date range (with Today,
  Yesterday and Last 7 days), and marks events not yet summarized.
  Artifacts can be read, deleted one at a time or several at once (each
  with a confirm), and opened beside the chat, and Projects shows each project's tickets and open
  tasks, with its status and Done on a ticket. An event's payload line
  lists its keys in sorted order, not the server's.
- **Calendar.** Agenda, week, month and day views of the connected
  Google calendar, with overlapping meetings side by side. Each meeting
  has an alarm button, which knows the alarms the agent already set.
  Clicking a meeting shows its time, place, Join link and a link to it
  in Google Calendar. A month day's "+N more" opens that day. Disconnect
  asks first. Connecting Google has to happen in a browser on the server's machine,
  since Google sends you back to a loopback address there.
- **Alarms.** Set, test, snooze, dismiss and cancel alarms. A ringing
  alarm covers every screen, over other apps and full-screen spaces,
  one at a time. Only
  an alarm that fired while the app was running does that. One left
  ringing from before shows under Alarms and in the bell. Sheets wait
  until the alarm is answered. While the vault is locked, a banner over
  the unlock screen shows it instead. The alarm sound plays whether the
  app is in front or not, and gets louder and faster after a minute.
  In the background the app also posts a notification and bounces its
  Dock icon until you come back. The takeover takes keyboard focus
  without bringing Yarvis forward, so what you were typing goes nowhere
  rather than into a window you can't see. Its buttons work only after
  a second and none answers Return, so a stray click or key can't answer
  it. Answering here, or on another device, stops the sound and releases
  the screens, even if the server couldn't be reached to record it; the
  alarm then stays under Ringing. Right-click a ringing alarm to snooze
  or dismiss it, or an upcoming one to cancel it. When the list can't
  be read and none is on screen, Upcoming says so instead of "No alarms
  set."
- **Automations.** Everything Yarvis runs for you, in one list by next run:
  scheduled jobs, heads-down routines, watches and the tasks a chat
  scheduled, with what each last found and what holds it back. Turn one on
  or off, remove it (which asks first), open it for its details, or search
  the list. A job opens in the editor: a cron schedule or preset, a
  prompt, and the agent that runs it (Yarvis with an optional specialist,
  or a headless Claude Code session with a directory, model and permission
  mode), with Run now and a run history whose runs open in place. The editor
  warns beside the permission modes that ask for nothing. Opening something
  else with unsaved edits asks before dropping them. A routine shows its
  cadence, tools, settings and instructions, and you can add your own or
  reload the files. A watch shows what it waits for and its last check, takes
  a comment, and can be marked Done; New adds one. Built-in jobs are below
  the list, each with Run now.
- **Sessions.** Live lists the sessions running in the workspaces and what
  each is doing; clicking one opens its terminal. The rest is Claude
  Code's sessions on the server's machine, by project, with each one's transcript, and its saved plans. Read-only.
  A search box filters a project's sessions by title, prompt, branch or
  directory.
- **Heads down.** Start a run with a focus and an optional stop time,
  then wake it for a pass now, pause, resume, stop, change the stop time or clear old work. The
  header says when it looks next (or that today's pass limit is reached),
  counts today's passes against the limit with the tokens and cost they
  used, and names the model passes run on. Needs you lists the pass's
  questions (answer from the options or in your own words) and approvals
  (approve, deny, or always allow an MCP tool in heads-down mode or there and in
  chat), above
  four tabs, as on the web:
  - Overview: what was approved on its own, the work streams (pause,
    done, drop, comment on one; a stream shipping a PR also shows its
    stages, its review gate and Mark safe to ship), the live pass and the
    latest three passes (Show N earlier passes opens History), messages to
    the agent, and the review stream: the PRs review prep holds a slot
    for, with their state and risk, and the backlog behind them.
  - Conversation: what you and Yarvis said across the run's passes, its
    questions and your answers, tool calls folded to a count, and a box
    to reply.
  - History: every pass, with its usage and transcript, and Show week by
    week, the last weeks' scorecard.
  - Settings: the heads-down settings, always on, night shift, the
    daily pass limit and ship watching included. Always on is sent only
    when you change it, so saving after Stop doesn't turn it back on.

  The live pass reconnects on its own, backing off up to 30 seconds,
  and keeps what it showed across a drop unless the pass finished
  meanwhile. A held merge, a merge it made, and a heads-down question
  from the bell pop up as a sheet over whatever page is open. The merge
  sheets ignore clicks and Escape for a moment, and again when what they
  show changes, and Return answers neither. The page's question and work
  stream buttons wait a moment after a change too.
- **Factory.** The factory's Pause and time limit, how many runs are
  building on each line, the form that queues a GitHub issue or a
  description, the requests waiting on you, the board of runs by line and
  stage, and the issues feeders passed over. Work through what's on me shows
  the requests one at a time, with Skip and Show all. A card says when its run
  is slower than usual, and Where time goes lists how long each line's stages
  take. A run opens its page: its
  status, criteria, steps, reviews, metrics and timeline, a section per
  ticket for a run with several, Move up / Move down, Pause / Resume, Cancel,
  Build it again, a note for the run, and Report a problem once something has
  merged. The board's runs and requests, and
  a run's page, are read again every 10 seconds. Request buttons ignore clicks for a moment after anything the
  cards show or sit under changes. A repo that needs a security key signature to approve its
  PR says so here, with Open in Browser, since the key works only in the web UI.
  Shape an idea starts a shaping run and lists them. Its page has the
  session's terminal beside the requirements doc (Copy markdown, Edit),
  and Finish, which ends the session and deletes its workspace but keeps
  the doc. An unsaved edit of the doc or the plan is still there after you
  leave the page and come back, until the app quits or you sign out. Its builds link to their runs. Build it opens the plan to edit
  before Accept and build: its title, its line, each repo's criteria, Drop
  to leave a repo out, and for a repo new to Yarvis its clone URL and how to
  build and test it. The review shows the plan and the doc as raw text, with
  a warning for invisible characters, HTML comments, collapsed sections and
  links whose text names another site than the one they open. Accept and build ignores clicks for a moment after
  anything it depends on or sits under changes.
- **Voice.** The web's Voice page. Local speech server: Start, Stop, the
  port, Start automatically with its notice, Use for voice, the models with Download, and the server output,
    read again every 2 seconds while it starts, a model downloads, or it
  runs with automatic start on. When
  a status check fails, the server's state shows as Unknown with the
  error, not the last state read. The voices and studio show a spinner
  while the voice settings load, and the error with Retry if they
  can't. Voices:
  add, activate, test and delete saved voices, and give one a clip to
  clone. Record clip records up to 15 seconds from the microphone with
  `AVAudioEngine` (the wrapped app asks for the microphone; a silent
  recording, or one the cap ends with no speech in it, is dropped and says
  so). Play clip and Test turn into Stop while they play. Upload clip takes any
  audio file the system can decode. Both are converted to 16 kHz mono WAV
  here before upload, as the web does. Studio: Generate takes in several
  voices, with translation, and play, save or show each take. Show in
  Finder works only with a server on this Mac, since the saved file is on
  the server's machine; otherwise a saved take says Saved. Playback is
  `AVAudioPlayer`, one clip at a time, with a Play/Stop button in place
  of the web's audio controls.
- **Agent Field.** The 8-bit visualizer of what your agents are doing,
  with its chiptune soundtrack, as on the web. Click the field or press
  any key to start the audio. The same keys work: S mutes, D toggles demo
  traffic, A shows the intensity slider, 1 to 8 fire test events, H hides
  the HUD and F makes the window full screen. Leaving the page stops the
  field and the music. macOS's Reduce motion drops the flashes, glitches
  and inverted frames. Questions, permission prompts, heads-down questions
  and approvals, and tool calls waiting in the Chat page's tabs show as
  prompts over the field, as on the web, instead of as pop-ups in
  the window; macOS notifications still appear. Tab
  reaches a prompt's buttons only with Keyboard navigation on in System
  Settings; otherwise it reaches its text fields. A tool call waiting in the
  Omni Chat panel isn't shown there.
- **Dashboard.** The server's health, whether the database is reachable,
  and which provider keys are set, read every 5 seconds while it shows,
  with a spinner until the first read answers.
- **Settings.** Connection (this device, Sign Out), then the web's tabs
  in its order and with its labels, with approvals and the account
  before Devices:
  - Credentials: the secret store (Keychain or 1Password, or the one
    server.toml pins), the built-in secrets with Sign in with GitHub, the
    database URL (read-only), and the Azure DevOps, JIRA, Google and
    factory GitHub App settings.
  - LLM Providers: the model catalogue (capability tags, the per-model
    summarize threshold, reset to the built-in list) and custom
    providers with their API key and header values, Test connection, and a
    Test for each chat, decision or speech-to-text model.
  - Tools & MCP: the decision model, its features, what it decided beside what
    happened, its playground, and the test of its approvals; MCP
    servers (HTTP or stdio, OAuth sign-in in the browser, header and env
    secrets, Connect); Yarvis's own MCP endpoint, with its token masked
    until shown; and the tool manager, with each
    tool's risk rating, whether it needs approval, and which servers you
    trust. A tool that changed since you allowed it says so.
  - Repositories: repos (scripts, env template, issues, tracker,
    protected paths, playbooks, verification checks, decision checks, who the factory builds
    as and how isolated its builders are, and Require a signed approval on a
    repo that builds as the yarvis GitHub App), the workspace agent with its
    harnesses and their secrets, allowed slash commands, channel messaging,
    the factory's lines with their feeders and warning threshold, container
    builders, the terminal session limit, and disk space (free space per volume, the
    warning and pause thresholds, the shared Cargo build folder, and
    cleaning the build folders of archived or merged workspaces). Lines are
    saved as a whole list, so the app refuses to save them while it can't
    read one or when they changed elsewhere. Move this setup exports and
    imports the factory's settings as a file, under the web's rules.
  - PR review: the "Needs review" search and its presets, the
    "Reviewing" lookback, the review models (guided review, line
    questions, the verification report's budget, harness, per-tier
    OpenCode or Pi models and per-check model and effort, the second
    opinion, and the "What's changed" summary), how many PRs review prep
    keeps ready, and mutation testing.
  - Voice: the microphone, kept on this Mac, with Test microphone; the
    speech-to-text and text-to-speech backends, models,
    language and voice, the reference clip, extra request fields, the
    defaults, and Test voice.
  - Embeddings: the endpoint, model, dimension and extra headers, the
    API key and header values, Disable, and Re-embed all.
  - Telegram: the bot token, the chat-id allowlist and OTP enrollment.
  - Work in progress: the sources and the GitHub issue labels.
  - Assistant: the turn budget, code mode, complexity tiers, Yarvis's
    suggestions (accept or dismiss), delegation specialists and the session
    digest's consent, by project or for every Yarvis workspace.
  - Approvals, Account (passphrase, a new authenticator, backup codes,
    sign out other devices) and Devices (revoke, pair a device with a
    token, and list and revoke security keys or copy their public halves).
    A security key signs only for the web address it was added on, so Add
    key in browser opens the web UI, where you add it under Settings →
    Devices.
  - Appearance: the colour theme and the attention animation, shared
    with the web UI. Here the theme colours the terminals only, since the
    rest of the app follows macOS's appearance, and the animation bounces
    the toolbar bell every few seconds rather than drawing the web's
    amber band.
  - Diagnostics: the server's log tail with its filters, Follow, and Copy.

  Secret fields are write-only, as on the web: the server reports only
  whether a value is set. The server uses a changed secret from its next
  call, and chat, workspaces and the bell reload. While the server's
  vault is locked or not set up, an unlock screen replaces the app.
- **Attention.** The toolbar bell (Shift-Cmd-A) opens and collapses the
  attention bar beside the page. The bar stays open or collapsed as you left
  it, also between launches. It lists pending
  attention items and server approvals (such as git signatures), live from
  the attention stream, reloaded every 30 seconds in case it missed
  something. The bell counts rows, as on the web. Needs you now
  filters to All, Review, Build, Slack or General with a count each,
  groups by category unless Group is off (review sorted high risk first),
  and shows each row's age, a PR's risk badge, and Mark read on a lone note.
  A failed read shows Retry. Below it, In progress is the server's
  work-in-progress roll-up, read when the bar opens and every 5 minutes while
  it stays open. One piece of work is one row, with its ticket, task and
  workspace under it, and each opens natively. It names what couldn't be
  read, and Refresh asks again at once. The sidebar shows an orange dot on
  Heads down and Reflect while something waiting opens that page. A git signature can also be approved for 1, 4 or 8 hours, or
  a custom number of minutes up to 480, as on the web. Items from the same workspace, or the same
  terminal session, are grouped under their most urgent one. Opening a
  workspace marks its items read, except questions and permission prompts,
  which stay until answered. Answer an `ask_user` question, approve or deny a
  Claude Code permission prompt (AskUserQuestion prompts get a question
  form), dismiss an item or a whole group, or open it. Opening goes to the chat thread,
  workspace or terminal pane it names, a PR, an issue, a factory run, a Reflect report, or the web UI. New
  items and approvals post a macOS notification from the wrapped app, one
  thread per workspace, except items the decision model kept quiet. Clicking one opens its item, waiting for the list
  when the click launched the app; an approval's has Approve (which needs
  the Mac unlocked) and Deny, which answer only while it's still pending.
  While the bar is collapsed, a new item or approval also shows
  over the page's bottom right corner for 10 seconds, at most three at once.
  The web does this for items but not for server approvals. Clicking an
  approval's opens the bar to answer it.
  Sign-out takes them all back; a notification is taken back once its item is answered
  anywhere, and a reconnect doesn't repeat one. Telegram unlocks, failed
  codes, lockouts and `/tailscale` requests post one too, as on the web.
- **Answer sheet.** As on the web, it scrolls when a question is long, walks
  a session's waiting question sets one at a time ("N waiting"), enables
  Send answers only once every question is answered, warns against typing
  secrets, has Go to session, and ignores clicks and keys for a second after
  it shows a prompt.

A factory PR on a repo that requires a signed approval can't be approved in
the app or its web view. Use Open in Browser and approve it on the Factory
page there.

Not built natively yet: on Workspaces, PR checks' Fix with Claude, the
Stack tab, Link work, the Run pane and the inline repo creator; voice in
chat.

Web (Show Web UI, Shift-Cmd-U, or the globe button):

- First-run setup, and what a native page doesn't build yet (listed under
  each page above), such as Omni's one-PR and Terminal widgets.
- The web view signs in on its own, with the same passphrase and a code. The
  app doesn't hand its token to the page, since the page's localStorage would
  then hold a second copy of it. Links off the server's origin open in your
  browser.

Open in Browser (app menu) opens the server URL in your default browser.
