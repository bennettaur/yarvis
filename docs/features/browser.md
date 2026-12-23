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
to.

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
  and **Deny**. Because every message carries text the page wrote, the panel
  asks before anything that can't be undone, the same as when you speak, and
  that includes clicking or loading a page.
- **Listening to a meeting.** The panel can listen to the tab beside it and
  turn what is said into messages. See
  [Listen to a meeting](#listen-to-a-meeting).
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
addresses are shared without their query strings. Leave the extension off in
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
- **A click changes nothing.** Some sites only react to particular elements.
  Ask Yarvis to try again; it can inspect how that part of the page is built
  and click something more specific.

For how it works and what each tool returns, see `extension/README.md` in the
repo.
