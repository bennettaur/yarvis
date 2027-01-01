# Terminals

The **Terminal** tab (Cmd+3) is a full terminal inside Yarvis, with tabs and
split panes. It uses the same terminal as each workspace's tabs. Shells run in
the Rust core, not in the window, so they keep running when you switch to
another part of the app. A Claude Code run started in one of these terminals
can use Yarvis memory and can flag you in the attention bell (the bell in the
top bar that lists sessions waiting on you; see
[Workspaces](workspaces.md#the-attention-bell)).

## Use it

### Tabs

- **New tab:** press **+** or Cmd+T. New tabs are named "Terminal 1",
  "Terminal 2", and so on.
- **Reorder:** drag a tab along the strip.
- **Close:** press × or Cmd+W. If a process is still running in any of the
  tab's panes, you're asked before it is killed.
- Closing the last tab opens a fresh one.

### Split panes

- **Cmd+D** adds a pane to the right.
- **Cmd+Shift+D** adds a pane below.
- Drag a divider to resize. The sizes are saved.
- Hover a pane and press its × to close it. You're asked first if it has a
  running process. Closing a tab's last pane closes the tab.
- In a split, the focused pane has an indigo ring and the others are dimmed.

These shortcuts use Cmd only. Ctrl+D, Ctrl+T and Ctrl+W still go to the shell,
so `Ctrl+D` to exit and similar work as usual.

### Two tabs at once

With at least two tabs open, drag one over the content area to show it beside
another. An outline shows where it will land.

- **Side by side:** drop it on the left or right half.
- **Top and bottom:** hold **Option** and drop it on the top or bottom half.
- **From the keyboard:** **Cmd+\\** puts the current tab on the right, and
  pressed again moves it back. It's the same key in a browser tab.
- Each side has its own strip. Drag a tab onto the other side, or onto its
  strip, to move it. New tabs open on the side you used last, whose strip has
  an indigo underline.
- Drag the divider to resize.
- Closing or moving a side's last tab folds the split away. To switch between
  side by side and top and bottom, fold the split and split again.

Moving a tab doesn't restart its shell or lose unsaved edits. This works for any
tab, including a workspace's files, diffs and agent session.

In the native Mac app, this works on a workspace's main tabs: Terminals, and
each file, diff, setup log and run script. So a file can sit beside the
terminals, but the agent and a shell share the Terminals tab, where **Cmd+D**
splits a shell's own panes. A **Side by side** button does what Cmd+\\ does.
The Mac app doesn't reopen files when you come back to a workspace, so it
doesn't bring the split back either.

### Keys

- **Shift+Enter** inserts a newline in Claude Code instead of submitting.
- **Cmd+=** and **Cmd+-** make the text larger or smaller, and **Cmd+0**
  resets it. The size is shared by every terminal, including each
  workspace's Claude Code session, and is saved as `terminalFontSize` in
  `~/.yarvis/settings.json`. They work while a terminal is on screen, focused
  or not. You can also set a number under **Terminal text** in Settings →
  Appearance. These use Cmd only, because Ctrl+- is undo in Claude Code.
- App shortcuts like Cmd+1–9 and Cmd+/ still work while a terminal has focus.
  See [Keyboard shortcuts](keyboard-shortcuts.md).
- In a browser tab, the Cmd shortcuts above except **Cmd+\\** use **Ctrl+Option** instead
  (Ctrl+Option+T, Ctrl+Option+=, and so on), so Cmd+T, Cmd+W and Cmd+= keep
  doing what Chrome does with them.

### In the Mac app

The [native Mac app](../native-macos.md) has these on top of the above. The web
and desktop UI don't.

- **Tab names follow the shell.** A tab shows the title the program in its
  focused pane sets, or else the name of the folder the shell reports. A shell
  that reports neither keeps "Terminal N". macOS's own zsh setup reports
  neither unless your shell configuration does. A workspace's agent tab and
  other pinned tabs keep their own names.
- **Rename a tab** from its context menu or a pane's. The name stays on this
  Mac. Leave it blank to go back to the automatic name.
- **Terminal menu:** New Tab, Split Right, Split Below, Close Tab and the text
  size. Its tab and split shortcuts also work while the terminal is on screen
  without keyboard focus, except Cmd+W, which then closes the window.
- **Drop files** onto a pane to paste their paths, quoted for the shell. The
  paths are this Mac's, so they don't help if the server is on another machine.
  The quoting is for bash, zsh and fish; a name with control characters needs
  bash or zsh.

### On Android

- **Select text:** press and hold a word. Keep holding and drag to select more,
  or let go and drag either handle. Dragging past the top or bottom scrolls.
- **Copy:** while text is selected, the row of keys below the terminal has
  **Copy**, **Paste**, **Select all** and **Cancel**. Select all takes the whole
  scrollback. Tapping the terminal, typing or going Back also ends the selection.
- **Paste:** the same row always has **Paste**, which types the phone's clipboard
  into the terminal.

## What persists

- **Across tab switches:** everything. The shell keeps running in the Rust
  core. When you come back, up to 1 MiB of scrollback is replayed.
- **Across an app restart:** the layout only. Your tabs, splits, the two sides
  and the focused pane come back, but each pane gets a new, empty shell. Shells end when the
  app quits.
- New shells in the Terminal tab start in your home folder.

## Session limit

At most 60 terminal sessions can be live at once. This counts every pane in
the Terminal tab and in every workspace. Past the limit, opening another fails
with "too many PTY sessions (cap: N); close one before opening another".

Change the limit under **Settings → Repositories → Terminals → Session limit**,
up to 1000. Each session is a real shell, so the limit trades memory and
process count for how many workspaces you can keep open. Leave the field blank
for the default. A change applies to the next terminal you open, with no
restart. It is stored as `maxPtySessions` in `~/.yarvis/settings.json` (see
[Configuration](../configuration.md)).

## How it relates to workspace terminals

The Terminal tab and each workspace use the same component, each with its own
saved layout. The differences:

- A workspace's **agent tab** starts at the front of the strip, and you can drag it
  (or any tab) to another place, which is saved with the layout. It
  can't be split into panes, though it can sit beside another tab, and closing it ends the Claude Code session. See
  [Workspaces](workspaces.md#the-agent-tab).
- Workspace tabs can also hold diffs, the file editor and setup logs.
- Workspace shells start in the workspace folder. Terminal tab shells start in
  your home folder.

An [Omni view](omni-view.md) canvas can also hold a Terminal widget. Those
terminals don't raise attention items.

## Attention and Yarvis memory

Terminals in the Terminal tab and in workspaces get a few environment
variables:

| Variable | What it's for |
| --- | --- |
| `YARVIS_SESSION_KEY` | Names this exact terminal, so an attention item or an `ask_user` question jumps back to it |
| `YARVIS_WORKSPACE_ID` | The workspace it belongs to (workspace terminals only) |
| `YARVIS_ATTENTION_TOKEN` | Lets hooks in this terminal raise attention items, pass permission prompts to the app and register a Claude Code session, and nothing else |
| `YARVIS_SESSION_TOKEN` | Signs this terminal's session registrations, permission prompts and `ask_user` questions, so one terminal can't send them under another's name |
| `YARVIS_SERVER_PORT`, `YARVIS_MCP_TOKEN` | Let a Claude Code session here reach Yarvis's MCP endpoint, its memory, task and question tools and, in a workspace, its review comment tools |

What this gives you:

- **A flagged tab shows an amber ●** with the tooltip "needs you". Opening the
  attention item switches to that exact tab and pane. Looking at the pane
  clears it, except a question from `ask_user`, which stays until you answer,
  skip or dismiss it. See [Workspaces](workspaces.md#the-attention-bell).
- **Claude Code runs here share Yarvis memory** and can ask you questions
  through the bell. In a workspace, the `.mcp.json`
  Yarvis writes points at the endpoint. For the Terminal tab, or any other
  client, see [MCP](mcp.md).

## Answering permission prompts

When a Claude session in a workspace asks permission to run something, the bell
shows what it wants, for example `Bash: bun test`. Click the item to answer it
in a window over whatever page you're on. If you already have that workspace
open, the window opens by itself. It shows:

- the tool and its full input, with Claude's own description of a command, or
  the purpose it gives for calling one of Yarvis's own tools,
- the workspace and the directory the session runs in,
- what Claude said just before asking, and the last prompt you typed.

You can **Approve**, **Deny**, or type what Claude should do instead and press
**Send**, which denies the request and passes your note to Claude. **Answer in
terminal** hands the prompt back to Claude Code's own dialog, for its other
options such as "don't ask again". **Go to session** opens the terminal without
answering.

When Claude asks you a question with its own question tool, the window shows
the questions and their options the way the terminal would. Pick an option or
type an answer for each one and press **Send answers**, and Claude carries on
with them. **Skip** tells Claude you won't answer.

Some details:

- **The prompt waits in both places.** Claude Code shows its own dialog in the
  terminal while Yarvis holds the prompt, and whichever you answer first wins.
  Yarvis holds it for up to a day.
- **Looking at the session doesn't clear the item.** It clears once you answer
  it here, once Claude runs a call you approved in the terminal, when the turn
  ends or you send your next prompt, or when the session finishes. A prompt you
  deny in the terminal clears at one of the last three. Answering it here also
  clears the session's "Waiting for your input" item, which Claude Code raises
  when a prompt sits unanswered for a while.
- **Several prompts from one session queue up.** The window shows the oldest
  first with a count of the rest.
- **Only the app instance that launched the session can answer it.** Another
  instance sharing the database shows the item but not the prompt.
- **A workspace made by an older version of Yarvis** may have an older hook:
  one that only flags the prompt in the bell, one that gives up after about four
  minutes, or none of the hooks that clear a prompt answered in the terminal.
  It gets the current hooks the next time it is provisioned, or when the
  assistant starts a session in it.
- **A Claude run outside Yarvis is unaffected.** The hook needs a Yarvis
  terminal's environment and stands aside without it, so Claude Code shows its
  normal dialog.

## Known gap

When a shell exits, the pane shows "[process exited]" and has no restart
button. Close the pane (or the tab) and open a new one. The one exception is a
workspace's **Run** pane, whose **Restart** button starts a new shell and runs
the run script again.
