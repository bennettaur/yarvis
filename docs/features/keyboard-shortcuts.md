# Keyboard shortcuts

Press **Cmd+/** for a cheat sheet of the main shortcuts, grouped by where they
apply. This page lists them all.
The keyboard icon in the nav rail opens the same list. Hold **Cmd** for a moment
to label each nav-rail button with its number. The **?** button opens Help: the
setup guide, a tour of the app, and Ask Yarvis.

## In a browser

The tables below are for the desktop app. Yarvis in a browser tab leaves
Chrome's own shortcuts alone, so the chords Chrome uses move to
**Ctrl+Option** instead of Cmd:

| Desktop app | In a browser |
| --- | --- |
| Cmd+1 … Cmd+9 | Ctrl+Option+1 … Ctrl+Option+9 |
| Cmd+Shift+] / Cmd+Shift+[ | Ctrl+Option+Shift+] / Ctrl+Option+Shift+[ |
| Cmd+T, Cmd+W, Cmd+D, Cmd+Shift+D (terminal) | Ctrl+Option+T, +W, +D, +Shift+D |
| Cmd+= / Cmd+- / Cmd+0 (terminal text size) | Ctrl+Option+= / - / 0 |
| Cmd+Option+→ / ← (Review tabs) | Ctrl+Option+→ / ← |
| Cmd+W (Review tab) | Ctrl+Option+W |

Cmd+=, Cmd+- and Cmd+0 zoom the page as usual. Ctrl+Tab in Review and the
"anywhere" shortcuts aren't available in a browser. Everything else, including
Cmd+K, Cmd+/, Cmd+F and Cmd+\\, is the same in both. The cheat sheet and the nav-rail
tooltips show whichever set applies; holding Cmd still labels the rail with
each view's number.

Window managers such as Rectangle, and VoiceOver, use Ctrl+Option chords of
their own. While one of them holds a chord, it never reaches Yarvis. If that
happens to the text size chords, set the size in Settings → Appearance instead.

## Anywhere, even with Yarvis in the background

| Keys | Does |
| --- | --- |
| Control+Shift+Space | Summon [Omni Chat](quick-chat.md), the chat overlay |
| Control+Shift+V | Open the [clipboard palette](clipboard.md) |

## Anywhere in the app

| Keys | Does |
| --- | --- |
| Cmd+1 … Cmd+9 | Jump to a tab: 1 Chat, 2 Omni, 3 Terminal, 4 Workspaces, 5 Tasks, 6 PRs, 7 Issues, 8 Memory, 9 Calendar |
| Cmd+Shift+] / Cmd+Shift+[ | Next / previous tab, wrapping around |
| Cmd+K | [Quick switcher](#quick-switcher): jump to a workspace, review, PR or view |
| Cmd+/ | Shortcut cheat sheet |
| Cmd+F | Find on page |
| Cmd+G / Cmd+Shift+G | Next / previous match, while Find is open |

Review, Reflect, Alarms, Automations, Sessions, Dashboard and Settings have no number. Click them, or
cycle to them with Cmd+Shift+].

**Find on page** tints every match and picks out the current one. Enter and
Shift+Enter step through them, `Aa` toggles case, and Esc closes. It follows
the view as it changes, such as a streaming reply or new terminal output. It
only searches what is actually drawn, so collapsed diff files and terminal
scrollback that has scrolled off screen are not searched.

## Terminals

| Keys | Does |
| --- | --- |
| Cmd+T | New terminal tab |
| Cmd+W | Close the tab (asks first if something is running) |
| Cmd+D | Split the pane to the right |
| Cmd+Shift+D | Split the pane downward |
| Cmd+\ | Show the tab beside the others, or move it to the other side |
| Cmd+= / Cmd+- | Larger / smaller text in every terminal |
| Cmd+0 | Reset the terminal text size |
| Shift+Enter | New line in Claude Code, instead of submitting |

These use Cmd only, so Ctrl+D, Ctrl+T and Ctrl+W still reach the shell. See
[Terminals](terminals.md).

## PRs

| Keys | Does |
| --- | --- |
| ↑ / ↓ | In a list, pick the previous / next PR |
| Enter | Open the picked PR. In the filter box, move to the list |
| J / K | In an open PR, go to the next / previous changed file |
| N | Go to the next file you haven't viewed |
| V | Mark the picked file viewed, or unviewed |
| Esc | Back to the list |

These are plain keys, so they do nothing while you type in a field, while a
dialog or menu is open, or with Cmd, Ctrl, Option or Shift held. Esc also stays
put while a comment has text in it, so it can't throw the comment away. See
[PR review](pr-review.md). In an Omni widget they work once you click inside it.

## Review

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
| F12 or Cmd+click | Go to the definition of the name under the cursor, in a diff or file tab |
| Shift+F12 | Find references to it |

Cmd+1 … Cmd+9 and Cmd+Shift+] / [ still move between the app's views, which is
why tabs cycle on other keys here. No shortcut posts or submits anything. See
[Review workspaces](review-workspaces.md#keyboard-shortcuts).

## Chat and approvals

| Keys | Does |
| --- | --- |
| Enter | Send, or queue the message while a reply is running |
| Shift+Enter | New line |
| A / D | Approve / deny the tool call in the approval bar |
| Esc | Hide Omni Chat (the reply keeps streaming) |
| Cmd+Shift+H | In Omni Chat, switch to [Send to heads down](quick-chat.md#send-to-heads-down) |

## Editor

| Keys | Does |
| --- | --- |
| Cmd+S | Save the file back to the worktree |

## Quick switcher

Cmd+K opens a search box over the app. Type a few words and press Enter to go
to what you picked:

- a workspace, by its name, a repo name or a PR number such as `812`
- a review workspace, by its name
- a PR in a review workspace, by words from its title. It opens in its review
  workspace with that PR in front.
- a view, such as Settings or Calendar

Every word you type has to match somewhere. A match at the start of the title
ranks first.

With nothing typed, the list starts with the workspaces and review workspaces
you had open most recently. The one on screen goes after the others, so the
first row is always the one you were on before it. Press **Cmd+K** then
**Enter** to flip back to it, and again to flip forward.

| Keys | Does |
| --- | --- |
| ↑ / ↓ | Move the selection |
| Enter | Go to the selected row |
| Esc or Cmd+K | Close |

The recent list is kept in this browser or app window, not on the server, so
another device has its own. The [native Mac app](../native-macos.md) has the
same switcher, with a recent list per server.

## Clipboard palette

| Keys | Does |
| --- | --- |
| ↑ / ↓ | Move the selection |
| Enter | Copy the selected entry and close |
| Esc | Close |

## App tour and setup guide

| Keys | Does |
| --- | --- |
| → / ← | Next / previous step of the tour |
| Esc | End the tour, or close the setup guide (it won't open by itself again). When the guide opens by itself, it ignores input for about a second |
