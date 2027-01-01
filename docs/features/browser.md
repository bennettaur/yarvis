# Browser

Yarvis can read the pages open in your Chrome, and move around inside them, so
you can ask it things like "what's happening in #announce?" or "summarize my
unread mail". It works in your normal Chrome profiles, with no debugging port
and no separate automation browser.

It reads; it doesn't act for you. Yarvis stays on the site a tab is already on,
won't press anything that sends, posts, deletes or changes something, and has
no way to type.

## Set up

The extension isn't in the Chrome Web Store, so it is loaded from a checkout of
this repo.

1. Open `chrome://extensions`, turn on **Developer mode**, choose **Load
   unpacked**, and pick the repo's `extension/` folder. Note the extension id
   Chrome shows.
2. From the repo, run `bun run browser:install <extension-id>`. This registers
   the small helper Chrome starts to talk to Yarvis.
3. Reload the extension, click its toolbar icon, and give this Chrome profile a
   name, such as `work`.

Repeat steps 1 and 3 in each Chrome profile you want Yarvis to see. With Yarvis
running, the extension's icon shows a count of the Yarvis apps it's connected
to, or **REC** while it records your browsing history.

## Using it

Ask in chat. The browser tools sit behind tool search, so the assistant mounts
them when a question needs them.

- **Several profiles.** Name each one in its popup, then say which you mean:
  "check Slack in my work profile". With one profile connected you don't need
  to.
- **Several Yarvis instances.** Every running Yarvis app, including one started
  with `bun run dev:instance`, can use the browser, and the popup lists them.
- **Chatting from Chrome.** In the extension's popup, **Chat with Yarvis beside
  the page** opens Chrome's side panel. Pick one of your chats or start a new
  one, and ask away. Each message tells Yarvis which tab you're looking at (its
  title, address and any text you've selected), so "what is this page about?"
  just works. Untick **Share this tab** to leave it out. These chats are the
  same ones the app shows, marked "Chrome". It uses your default model.
- **Approving from the panel.** When Yarvis wants to use a tool that needs your
  OK, the panel shows what it wants to run and its arguments, with **Allow**
  and **Deny**. For a message to a workspace's session it also names the
  workspace. With [auto mode](mcp.md#trying-auto-mode-first) on or on trial it
  also shows what the decision model made of the call. Because every message carries text the page wrote, the panel
  asks before anything that can't be undone, the same as when you speak, and
  that includes clicking or loading a page.
- **Listening to a meeting.** The panel can listen to the tab beside it and
  turn what is said into messages. See
  [Listen to a meeting](#listen-to-a-meeting).
- **Asking what you were doing.** Yarvis can remember the pages you view, if you
  turn that on. See [Browsing history](#browsing-history).
- **Watching what it does.** The side panel's **Activity** view lists every
  command Yarvis sent, its arguments and the full result. The log is kept in
  memory and is gone when Chrome quits.

## Listen to a meeting

Yarvis can hear a meeting that runs in a Chrome tab, such as Google Meet: the
tab's sound plus your microphone, so everyone on the call. You could talk
through a design together while Yarvis draws the diagram.

1. Set up **Speech to text** under **Settings → Voice** in Yarvis, and install
   [uv](https://docs.astral.sh/uv/). It's the same setup as
   [continuous mode](voice.md#continuous-mode).
2. Go to the meeting's tab, click the Yarvis icon in the toolbar, and open the
   side panel. Chrome only lets an extension capture a tab where you've clicked
   its icon.
3. Pick a chat, or start a new one.
4. Press **Listen to this tab**. The first time, Chrome asks for the microphone
   in a tab of its own. Allow it, go back to the meeting and press Listen again.
   The first start also downloads the turn detector, which can take a few
   minutes.
5. Press **Stop listening** when you're done. What was being said is still
   transcribed. Closing the side panel also stops it, and drops that last part.

- **Continuous** decides what happens to each turn once someone finishes
  talking. Off, which is the default, it is added to the message box for you to
  edit and send. On, it is sent right away. Turns that finish while Yarvis is
  replying are queued and go together as the next message. **Stop** ends the
  reply and drops the queue, but keeps listening. You can keep typing
  meanwhile: what you send goes next, ahead of the queue.
- **Include my microphone** adds your side, which the tab doesn't play. It keeps
  hearing you when you mute yourself in the meeting, so untick it before you
  start if you don't want that.
- **The microphone list** under it picks which one to record. Google Meet has its
  own microphone setting, which Yarvis can't see, so pick the same one here.
- **The Tab and Microphone bars** show how loud each one is while Yarvis listens.
  A bar that stays flat while someone talks means no sound is coming from there.
  The line above them changes to **Hearing speech** when speech is detected.
- If you stop and nothing was transcribed, the panel says why: no sound arrived,
  only silence, sound without speech, or speech without words.
- You keep hearing the meeting as usual, and switching to another tab doesn't
  stop the capture.

To watch a diagram take shape, open the same chat in the Yarvis app and click the
diagram's link. The pane beside the chat redraws with each change.

In continuous mode, Yarvis is told the words came from a meeting, not from you,
and the chat marks them "Meeting". The tab isn't shared with those turns. Once a
chat holds meeting speech, Yarvis also asks before anything that can't be undone
on the messages you type there. Text you send from the message box counts as
your own words, even if someone else said it, so read it before you send it.

Changing a diagram never asks for approval, so people can talk it into shape.
Other changes that can't be undone still ask, and so does saving a memory or a
note, since anyone on the call can ask for one. Those wait for **Allow** in the
panel.
Yarvis isn't told who said what.

Nobody else on the call is told that Yarvis is listening. Tell them, and check
whether you need their consent.

## Browsing history

Yarvis can remember which pages you view, so you can ask "what was I doing
before lunch?" or "what was that doc I had open yesterday?". It is off until you
turn it on.

1. Click the extension's icon in the Chrome profile you want recorded.
2. Under **Browsing history**, tick **Remember the pages I view in this
   profile**. Each profile has its own switch.

While it records, the extension's icon shows a red **REC** in place of the
connection count. **Pause** in the popup stops it until you press **Resume**,
and stays paused if Chrome restarts. The page you are on when you pause is
dropped too, unless Yarvis already has it.

- **What is kept.** The page's title, its address without anything after a `?`
  or `#`, the profile's name, when it came to the front and how long it was in front.
  Never what the page says. A title can still give something away: a search
  engine puts what you searched for in it.
- **What isn't.** Incognito windows, pages in front for under 5 seconds, tabs in
  the background, and the sites on your list.
- **Sites to leave out.** The popup has a list, one site per line, that starts
  with common banks, health sites, password managers and sign-in pages. No list
  covers every bank or clinic, so add yours. `example.com` covers its
  subdomains, `*` stands for anything, `example.com/private` is one part of a
  site, and `*/login` is that page on any site. Editing the list doesn't delete
  pages Yarvis already stored.
- **Time in front** is while the tab is the active one in the Chrome window you
  are using. It keeps counting if you walk away and leave the page open, but not
  while the Mac sleeps.
- **How long it's kept.** 30 days. Change it under **Settings → Assistant →
  Browsing history**, from 1 to 365 days.
- **Deleting it.** **Delete everything** in the same place removes every stored
  page, from all profiles. Turning recording off doesn't. What Yarvis already
  told you in a chat stays in that chat until you delete the chat. The list of
  pages it looked up isn't kept there.

Pages go only to your main Yarvis, not to one started with
`bun run dev:instance`. If Yarvis isn't running, Chrome holds up to 500 visits in
memory and sends them once it is. They are lost if Chrome quits first.

Yarvis looks at this only in a chat in the app or in Chrome's side panel, when
you ask. Telegram chats, scheduled tasks, specialists, heads-down mode, and
Claude Code sessions connected to Yarvis can't search it, and no job summarizes
it into memories. If you carry on the same chat from Telegram, the model can
still see what an earlier reply there said. When it answers you, the matching
titles and addresses go to the model that chat uses.

Yarvis asks you before looking in the side panel, in a chat that has heard a
meeting, and once it has read one of your tabs, a web page or other text someone
else wrote in that turn. For the rest of the turn after it has looked, it asks
before saving a memory, a note or a suggestion, creating or changing a task,
putting something in the bell, and anything it can't undo. Claude Code sessions can read your
memories and tasks, so approve one only if it may leave the chat.
[Web search](assistant.md#searching-the-web) is off for the rest of that chat, so
the pages you viewed can't end up in a query.

## Sites it knows

On these sites the same tools return tidier results:

| Site | What you get |
| --- | --- |
| Slack | The loaded messages of a channel as a transcript, newest kept, and each sidebar conversation with a link that opens it |
| Gmail | A mailbox as one line per conversation (unread, time, sender, subject, snippet), or the messages of an open conversation |
| Google Calendar | The events in view, one line each |

Anywhere else Yarvis reads the page's visible text. If one of these sites
changes its page and Yarvis can't recognize it, it falls back to the plain text
and says so.

## What it won't do

- **Leave the site.** A link, address or redirect to another site is refused,
  and a click that ends up elsewhere is undone.
- **Send or change things.** Buttons and links like send, post, delete, leave,
  edit, save, invite or sign out are left out and refused, and so are form
  controls such as checkboxes and switches. This works from the visible labels,
  so treat it as a safety net rather than a guarantee.
- **Type.** There is no tool for it.

When you speak to Yarvis rather than type, or chat from the side panel, it asks
before clicking or loading a page. What a page says is treated as text written by someone else, never as an
instruction to the assistant.

## Privacy

Chatting from the side panel sends the tab's title, address (without its query
string) and any selected text with each message, unless **Share this tab** is
unticked. The page's text is only sent when Yarvis reads it.

While you listen to a meeting, its sound goes to the Yarvis server, which finds
the turns itself and sends each one to your speech-to-text provider. No audio is
saved. The text is kept in the chat like any other message.

What Yarvis reads from a page goes into the chat, so it reaches your model
provider and is kept in the chat history like any other tool result. Page
addresses are shared without their query strings. The pages you view are only
recorded if you turn on [Browsing history](#browsing-history). Leave the extension off in
incognito, which is Chrome's default.

Once a chat has read your browser, or you have used it from the side panel, web
search and deep research are off for the rest of that chat, so nothing from a
page can end up in a search query. A
[research run](assistant.md#deep-research) reads your browser only when you
allow it for that run.

## Troubleshooting

- **"No browser is connected."** Check the extension's popup. If it says the
  helper isn't running, rerun `bun run browser:install` with the extension id
  and reload the extension.
- **Listening does nothing after an update.** Restart Yarvis, then reload the
  extension in `chrome://extensions`: both need the new version.
- **"Click the Yarvis icon in the toolbar on this tab."** Chrome hasn't been told
  you want Yarvis on this tab, or the tab moved to another site since. Click the
  icon there once, then press Listen again.
- **Listening hears nothing.** Watch the two bars while you talk. If
  **Microphone** stays flat, stop, pick the microphone your meeting uses and
  start again. If **Tab** stays flat while others talk, check you pressed Listen
  on the meeting's tab.
- **Browsing history stays empty.** Check that the popup says it is recording,
  that the site isn't on the list, and that Yarvis is connected. After an update,
  restart Yarvis and reload the extension: both need the new version.
- **A click changes nothing.** Some sites only react to particular elements.
  Ask Yarvis to try again; it can inspect how that part of the page is built
  and click something more specific.

For how it works and what each tool returns, see `extension/README.md` in the
repo.
