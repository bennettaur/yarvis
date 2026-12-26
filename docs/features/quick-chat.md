# Chat and Omni Chat

There are two ways to type to [the assistant](assistant.md):

- the **Chat** tab, a full-page chat with tabs and a list of past chats,
- **Omni Chat**, a chat overlay you can summon over any screen. It sees
  what you're looking at.

Both use the same agent, the same tools and the same memory. They also share
the provider, model and effort you last picked.

## Omni Chat

Press **Control+Shift+Space** from anywhere, even when Yarvis is in the
background. The window comes forward and a chat panel opens in the middle of it.
You can also open it from the chat button at the bottom of the nav rail, or
from **Help → Ask Yarvis** (the **?** below it).

- **It knows what's on screen.** When you send a message, Omni Chat attaches a
  short description of the current view. On a PR, that is the PR's number,
  title, repo, author and link. On an issue, it is the issue. On the calendar,
  it is the view you're on. So you can ask "what's risky in this PR?" or "make
  a task for this ticket" without pasting anything.
- **It keeps going when hidden.** Press Esc or click outside to hide it. A reply
  in progress keeps streaming. Summon it again and you're back in the same
  conversation.
- **New chat** starts a fresh session.
- **Links to places in Yarvis work.** Ask "where do I add a GitHub token?" and
  the answer links straight to the page, such as **Settings → Credentials**.
  Clicking one hides Omni Chat so you can see the page. The Chat tab's links
  work the same way.

The screen description is capped at a few thousand characters and is sent only
with that turn. It is never saved to the chat history, and the assistant
treats it as data, not instructions.

Only the PRs, Issues and Calendar views describe themselves in detail today.
Other tabs only say which tab you're on.

### In the Mac app

The native Mac app opens Omni Chat as a floating panel over whatever app is
in front when you press **Control+Shift+Space**. It needs no Accessibility
permission. **Go → Omni Chat** and the Yarvis item in the menu bar open it
too. Esc, New chat and links work as above, and a reply keeps streaming
while it's hidden. Each message says which page the main window is on.

The menu bar item shows how many things wait in the attention bar, and
offers **Open Yarvis**, **Omni Chat** and **Attention**. A switch there turns
the shortcut off on that Mac, for when another app wants the key. Send to
heads down and voice are web-only for now.

### Send to heads down

The **Send to heads down** button in the panel header (or **Cmd/Ctrl+Shift+H**)
switches Omni Chat from asking a question to handing work to
[heads-down mode](heads-down.md). Type one line, such as "get this PR merged",
and press **Enter** or **Parse**.

Yarvis makes one model call on the provider and model picked in Omni Chat. It
turns the line into a proposed work stream: a title, a kind (general, ship or
watch), a priority, a focus note, and links. The call sees the workspace you
have open (its repos, branches and linked PRs) and the same screen description
a chat message carries. Both are treated as data, and a link is kept only when
it comes from that context: the open workspace, a PR from the workspace or a
github.com or Azure DevOps PR link on screen, or a ticket named in your line or on screen.

The proposal is shown for you to edit. Change the title, kind, priority or
focus, or remove a link. Nothing is created until you press **Add to heads
down**, which creates the stream the same way the assistant's
`create_work_stream` tool does. **Discard** drops the proposal.

The kind decides what is created:

- **Ship** makes a [ship stream](heads-down.md), which needs exactly one GitHub
  PR among its links. Adding it is refused if an open stream already ships that
  PR. With no GitHub PR found, Yarvis proposes General instead. Merging and
  deploying still ask you as they do for any ship stream.
- **Watch** looks for the focus, or the title when the focus is empty. It is
  checked every hour and gives up after 7 days.
- **General** is an ordinary work stream.

All three only move while heads-down mode is on, and a watch's 7 days pass
either way.

## The Chat tab

Open it with **Cmd+1**. You can keep several chats open at once, each in its
own tab along the top:

- **+** at the end of the tab strip opens a new, empty chat. **×** on a tab
  closes it. Closing the last tab leaves an empty one in its place.
- Each chat is named after the first line of the first message you send in
  it, cut to 60 characters. A new tab says "New chat" until then.
- A tab whose reply is still running shows a pulsing green dot. One waiting on
  you to approve a tool call shows an amber dot.
- Every tab keeps running while you look at another one, so a long reply
  keeps streaming. Closing a tab mid-reply stops that reply.

The **Chats** sidebar on the left lists every chat, newest first. Click one to
open it. If a tab already has it, that tab comes forward. If the current tab is
still empty, the chat opens there. Otherwise it opens in a new tab. The button
at the top of the sidebar hides it, and the button at the start of the tab
strip brings it back. Your open tabs and whether the sidebar is showing are
remembered across restarts. Chats from before tabs existed are named the same
way, from their first message. Chat names also show in Telegram's `/chats`
list.

Chats with no activity for two weeks sit under **Older** at the bottom of the
list, in the Mac and Android apps too. It starts closed; click it to see them. Nothing is deleted because of
its age, and sending a message in an old chat moves it back to the top.

To delete a chat, point at it in the sidebar and click the trash button, then
confirm. In the native Mac app, right-click it and choose **Delete…**. In the
Android app, tap the trash button beside it. The chat and its messages are gone for good, and anything Yarvis had
scheduled to do in that chat is cancelled. Tasks, artifacts and memories made
in it are kept. A chat with a reply still running can't be deleted until the
reply finishes or you stop it, and that includes a reply to a scheduled task
or a Telegram message. Only you can delete a chat: Yarvis has no tool
for it.

In the native Mac app the Chat page adds a few things. **Cmd+T** opens a new
tab, **Cmd+W** closes the current one, **Control+Tab** and
**Control+Shift+Tab** switch tabs, and **Cmd+L** puts the cursor in the message
box. Tabs can be dragged to reorder them, and right-clicking one offers
**Close** and **Close Others**. The Chats sidebar has a search box, can be
widened by dragging its edge, and right-clicking a chat offers **Open**,
**Close Tab**, **Copy Title** and **Delete…**. A search also looks through the
chats under **Older**. Every message has a copy button, and
right-clicking one offers **Copy**, plus **Edit** and **Resend** on your own
messages.

The toolbar under the message box holds the rest:

- **Thinking** shows the model's reasoning, for providers that return it.
- The **provider** and **model** pickers. A provider with no key saved shows
  "(no key)" and can't be picked.
- An **effort** picker, for a model tagged `reasoning`. It sets how hard the
  model thinks before answering. Omni Chat shares the same choice. See
  [Effort level](../configuration.md#effort-level).

The Chat tab stays loaded when you switch to another page, so a long answer keeps
streaming while you do something else. The thread follows a reply as it
arrives. Scroll up and it stops following; the arrow button at the bottom of
the thread jumps back to the newest message. If you scroll up and switch to
another chat or page, the thread is where you left it when you come back.

### Sending

- **Enter** sends. **Shift+Enter** adds a new line.
- While a reply is running, **Send** becomes **Stop**. Stopping discards the
  partial reply and saves nothing for that turn.
- You can keep typing while a reply is running. **Queue** appears beside
  **Stop**, and **Enter** (or **Queue**) puts the message in a queue above the
  message box. When the reply finishes, the queued messages go out one per
  turn, in order. Click **×** to drop one.
- If the reply fails or you stop it, the queue waits. **Send next** sends the
  next queued message. On the Chat tab each tab keeps its own
  queue. In Omni Chat, starting a new chat or switching chats clears it.
- If a turn fails, **Retry** sends the same message again.
- Hover over one of your messages for **Resend** and **Edit**. Either restarts
  the chat from that message and discards the replies after it.
- If the connection to the server drops mid-turn, the error says which of three
  things happened: the server restarted during the turn, it isn't answering at
  all, or the connection dropped while it kept running. The detail shows how
  long the turn ran and the last thing it received. When the app runs the
  server, `server.log` in `~/Library/Logs/com.mikebennett.yarvis/` keeps what
  the server logged across a crash or restart.

There is no file attachment yet. Paste text, or ingest a document under
**Memory → Ingest document**.

### Seeing what it did

Above each reply is a list of the tools the assistant called: the tool name,
which MCP server it came from, whether it worked, and how long it took. Click a
row to see the arguments and the result. When the reply starts, the list folds
into one line, for example "Used 4 tool calls". Reasoning, when the provider
returns it, stays open while it streams in and folds a second after it ends.
Click it to read it again.

On later turns the assistant still sees those calls and their results, so a
follow-up like "same message, but shorter" reuses the channel or user it
already looked up instead of searching again. It sees the shortened result
shown in the list, not the whole one (and at most 1,000 characters of it), and
calls the tool again when it needs the current state. Those shortened results
are sent to the model again with every later message in the chat. When a long
chat is summarized, the calls go into the summary. Pages are the exception: for
a web page or a page in your browser, later turns see which page it was, but
not its text. The same goes for search results, and for a specialist's report on
what it read on the web. Reading a web page makes the rest of that turn ask before risky
tools run, and later turns don't carry that over. Other calls made in that same
turn are still replayed, and their arguments may quote the page.

Messages you spoke are labeled `spoken`. Messages relayed from Telegram are
labeled with the Telegram user. Messages sent from the Chrome extension's side
panel are labeled `Chrome`.

### Approving tool calls

When a tool call needs your approval, an amber **Approve?** bar appears above
the message box. It shows one call at a time, with a count of how many are waiting.

- **A** approves, and **D** denies. The keys are ignored while you're typing,
  and for a moment after a new call appears, so a keystroke meant for something
  else doesn't answer it.
- **Arguments** shows exactly what the tool will be called with.
- **Always allow in chat** (MCP tools only) saves your consent for that tool, so
  it stops asking in chat. **Always allow in chat and heads-down** also lets
  [heads-down mode](heads-down.md) call it without asking. It isn't offered for
  a high-risk tool, which always asks there.
- The tool's risk and whether you trust its server are shown under the buttons,
  and you can [change both there](mcp.md#risk-and-trust) (MCP tools only).

See [What it asks before doing](assistant.md#what-it-asks-before-doing) for
which calls ask.

### Long conversations

A chat that grows past the model's context window is **compacted**, not cut
off. Yarvis summarizes the older messages and keeps the last few word for word.
The chat on screen doesn't change. The threshold is **Summarize the chat
past (tokens)** under **Settings → Assistant → Turn budget** (default 200,000). Some models
come with a lower threshold of their own, which takes precedence.

The same section sets **Tool-calling steps per turn** (default 100) and
**Cap the reply length** (off by default). A turn that runs out of steps ends with no reply, so the
default is set high.

### Voice

Both chat surfaces have a microphone button. See [Voice](voice.md).

## Recaps and notes

Two related buttons live on **Memory → Memories**:

- **Recap: Today / This week** writes a short summary of the tasks you
  completed and the notes you took, using the chat's current model and effort.
- **Quick note** saves a `note` memory. Notes feed the recaps.
