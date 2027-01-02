# Yarvis for Android

A small native client for a Yarvis server. The bottom bar has Chat, Workspaces,
Heads down, Attention and More, and More lists Terminal, Tasks, Artifacts,
Automations and Factory. It does nine things:

- **Chat** with the assistant: the thread list (chats idle for two weeks fold
  under Older, and each can be deleted after a confirmation), a thread's
  history, sending a message with the reply streamed in as markdown, the tools
  the turn ran, stopping a turn, and answering the turn's tool approvals. An
  approval, here or for heads-down mode, shows the tool's risk and whether you
  trust its server, and lets you change both or always allow the tool. A
  reply's link to an artifact opens it over the messages, with the composer and
  approvals still below it. So does **Open artifact** under a tool call's
  result. You can also talk to it, as on the web: the microphone,
  **Speak replies**, **Auto-stop** and **Continuous** sit below the composer.
  **Hands-free** swaps the messages for large controls and reads replies
  aloud. See [Voice](../../docs/features/voice.md#on-android).
- **Attention**: what the web UI's attention bell shows. That is Claude Code
  permission prompts, `ask_user` questions from the assistant and from coding
  agents, heads-down questions and merge alerts, items the assistant or the app
  surfaced, and server approvals such as git signatures. As on the web, items
  are grouped into one row per workspace (or per terminal session, for one
  outside a workspace), led by the most urgent with a count of the rest, and
  the rows are sorted into Review, Build, Slack and General sections, with
  review PRs ordered by risk. Dismissing a row clears every item in its
  workspace or session in one request. Tapping a row answers it in place when
  it is a permission prompt or a question. A heads-down question or merge alert
  opens the Heads down tab, and stays in the list until you deal with it there.
  Otherwise the app marks it read and goes where it points: a workspace, a
  workspace's agent or shell (opened over the workspace, so Back returns to
  it), a Terminal-page session, a chat thread, an artifact, or a factory run.
  Targets only the web opens, such as a PR or an issue, open in a
  sheet. You can approve or deny, answer a question (choices, several choices,
  or free text), or dismiss an item. New items raise a local notification,
  except ones the decision model kept quiet or while the Attention tab is on screen, and the list scrolls to one
  that arrives above what's on screen. A git signature can also be approved for 1, 4 or
  8 hours, or a custom number of minutes, as on the web. On every other tab,
  the oldest waiting server approval shows in a banner above the page, with
  the same answers.
- **Workspaces**: the list with each PR's state and checks, grouped by repo or
  by the factory run that made them, a workspace's
  repos, branches, PRs, tasks and issues, creating one (repos, a
  picked or typed existing branch per repo, a linked task) with its
  provisioning log streamed in, and archiving. From a workspace you start,
  open or stop its agent session, open its shells, and open the terminals of its
  agent team's teammates, one at a time. **Files** on a repo browses its worktree a
  folder at a time, with a path at the top to go back up and a search over every
  file. Ignored files such as `.env` are included (for one in a folder that is
  ignored as a whole, type its path). A full path works too, if it's in the
  repo's own worktree. A file opens in a plain text editor, which has the web
  editor's rules: a save is refused if the file changed since you opened it, and
  you then reload or overwrite. It can't create files, and unsaved text is lost
  if Android closes the app. A markdown file also has a **Preview** button.
- **Heads down**: the web's Heads down page. Start, pause, resume, wake and stop
  a run, set when it stops, and clear old work. Questions, approvals and held
  merges wait under **Needs you**, above the tabs, with merge alerts after them.
  The tabs are the web's: Overview (what it approved on its own, work streams
  with their comments, the pass in flight and recent ones with the tokens they
  used, messages and the review stream), Conversation, History, with a
  week-by-week scorecard, and Settings. The web pops up
  questions, held merges and merge alerts over any page; here they show only on
  this tab.
- **Terminals**: every PTY session on the server, the agent sessions and
  shells, opened full screen. New shells open on the Terminal page's surface
  or the workspace's, with ids in the web's shape, so the other clients see
  them in the right place.
- **Tasks**: the shared task list, as on the web. **Mine**, **Yarvis** and
  **All** choose whose tasks show, in the same sections. Add a task for Today
  or This week, and tap a task's check to complete or reopen it. Its menu has
  **Create workspace** and **Start work**, which open the New workspace form
  for that task, and **Delete task**, which asks first for one of Yarvis's
  tasks.
- **Artifacts**: the documents and diagrams the assistant wrote, as in the web's
  Memory → Artifacts. Open one to read it, delete one, or tick several and
  delete them together. Deleting always asks first. An open artifact follows the
  assistant's changes, and **Open beside chat** shows it over a chat instead.
  Diagrams can be panned and zoomed, but not saved as an image, and are drawn
  without Excalidraw's sketchy lines and hatching. The web cuts off what sticks
  out of a frame, and the app shows it. A diagram with an extreme number of
  dashes has some lines drawn solid.
- **Automations**: everything that runs without you, soonest first, as on the
  web: scheduled jobs, heads-down routines, watches, and what the assistant
  scheduled in a chat. Turn one off, open it for its details, or remove it,
  which asks first. **New** adds a job, a routine or a watch. A job's page has
  its history and **Run now**, and Yarvis's own jobs are folded at the bottom.
  A watch's comments are under its work stream on the Heads down tab.
- **Factory**: the software factory, with the web's labels and rules. Queue a
  GitHub issue or a description, answer what it's waiting on you for, pause it,
  and see the board, with each line's runs listed under their stage, which ones
  are slower than usual, and where the time goes. **Work through what's on me**
  shows what waits on you one at a time. A run's
  page has its criteria, tickets, steps, reviews and timeline, and can pause,
  move, cancel or leave the run a note, or report a problem with its PR. Shaping runs start here too: open the
  session in a terminal, edit the requirements, and review and accept the plan.
  A PR that needs a security key's signature is approved in a browser.
  [Factory](../../docs/features/factory.md#on-android) lists what only the web has.

- **App lock**: the app asks for your fingerprint, face or screen lock when it
  opens, and again after a minute in the background. It's on by default
  whenever the phone has a screen lock, and **Require unlock** in the top
  bar's menu turns it off. With it on, the recents screen shows a blank card
  (Android 13 and later). The lock doesn't cover notifications: on an
  unlocked phone the shade still shows their full text.

Changed files, diffs, settings other than heads-down mode's
(setting up voice included), devices and first-time setup stay in the web UI.

## Build

The toolchain is pinned in this folder: `mise.toml` pins JDK 21, the Gradle
wrapper pins Gradle (with its checksum), and `gradle/libs.versions.toml`
holds the library versions. You also need the Android SDK command-line
tools, with `ANDROID_HOME` pointing at them.

```bash
cd apps/android
mise install
# Once: the SDK platform and build tools the app compiles against.
sdkmanager "platforms;android-37.2" "build-tools;37.0.0" "platform-tools"
mise exec -- ./gradlew testDebugUnitTest assembleDebug lint
```

The debug APK lands in `app/build/outputs/apk/debug/app-debug.apk`. CI runs the
same command (the `android` job in `.github/workflows/ci.yml`) on pull requests
and pushes to main that change this folder, and every night. The nightly
release workflow runs it too and attaches the APK to the `nightly` release as `yarvis-android-debug.apk`.

## Install on a phone

1. On the phone, turn on Developer options, then USB debugging (or Wireless
   debugging).
2. Connect it and check that `adb devices` lists it.
3. Run `adb install -r app/build/outputs/apk/debug/app-debug.apk`.

The app needs Android 8.0 (API 26) or later.

## Connect to a server

The app only talks HTTPS, since the device token goes with every request, and
it trusts only the certificate authorities that ship with Android. Two setups
give a server that:

- [`tailscale serve`](https://tailscale.com/kb/1312/serve) on the server's
  Mac, which gives it a name like `https://my-mac.tail1234.ts.net`.
- A Caddy reverse proxy on your home network, with a Let's Encrypt
  certificate for a domain you own.

[Running the server](../../docs/server.md) has the steps for both, including
the `auth.origins` entry the server needs and setting up the account the app
signs in to. In the app, enter the server's name (such as
`my-mac.tail1234.ts.net`), your passphrase, and a code from your
authenticator app (or a backup code).

Each sign-in creates a device on the server, named after the phone unless you
change it. Sign out revokes that device on the server, with no code needed.
If the revoke fails (for example, the server can't be reached), the app
forgets the token anyway and says that the device is still on the server's
devices list, so you can revoke it there.

## How it works

- `api/` is the HTTP layer: OkHttp, kotlinx.serialization and coroutines,
  with no Android dependencies, so its tests run on the JVM against
  MockWebServer. `Models.kt` mirrors the server's Rust structs and rows.
- Chat goes through the server's feature routes (`/api/sidecar/api/chat/...`).
  A turn is a `POST /api/chat` whose response is a server-sent event stream.
  Stopping a turn closes that stream, which the server takes as the user's
  stop. Tool approvals are separate `POST`s while the stream stays open.
- Voice wraps the thread the chat screen already has: `ui/voice/VoiceSession.kt`
  sends through it, marking the turn `"source":"voice"`, and speaks the reply
  text it gathers. It is plain Kotlin behind small interfaces for the
  microphone, speaker and audio focus, which `PhoneAudio.kt` implements. Speech
  goes through the server's `/api/voice` routes, never the phone's own speech
  services, and continuous mode and auto-stop stream 16 kHz PCM to the server's turn
  detector over `/api/voice/turn-detector/socket`. The microphone is open only
  while the chat is on screen, and audio is never written to storage.
- Attention is live from two places. The bell's items come from the
  SSE stream at `/api/sidecar/api/attention/stream`, not from server
  events, and the app reloads the pending list on every reconnect. Server
  approvals come from `/api/approvals`, reloaded on the `/api/events`
  WebSocket's `approval.requested` and `approval.answered`. That socket sends
  the token as its first message, resumes with `since`, reloads on `lagged`,
  signs out on close code 4401 and stops on 4403 or 4400.
- The device token is encrypted with an AES-GCM key kept in the Android
  Keystore and stored in DataStore. A 401 from any request signs the app out.
  When an answer gets `403 reauth_required`, the app asks for a code, calls
  `/api/auth/reverify`, and retries once.
- Pages send the user's changes and answers in the sign-in's own scope
  (`SignedInSession.writes`), so one that has started finishes after its page is
  left. If it fails by then, nothing on screen says so. Tapping Sign out ends
  that scope, so nothing is sent after it, even an answer waiting for a code.
- Workspaces go through the server's `/api/workspaces` routes. The agent
  starts with the core's `pty_start_claude`, as on the web. The app doesn't
  start an agent just because a workspace was opened, so looking at one on a
  phone launches nothing.
- Tasks go through the server's `/api/tasks` routes. The list reloads when the
  page comes on screen, after each change, and on a pull to refresh. "Today" is
  the UTC day, as on the web, so every client groups a task the same way.
- The factory goes through the server's `/api/factory` routes, and reads its
  lines with the core's `get_settings`. Runs, requests, stage times and the list of shaping
  runs are polled every 10 seconds while a page is on screen, and an open,
  unfinished shaping run every 4. The rest loads when the page opens and on a pull to refresh. A plan under review
  reloads only when the user asks. An answer names only its request, so the app reads the request again first and sends nothing
  if it changed or is gone. Approving a PR also needs the commit on the card to
  still be the one the factory ships. Accepting a plan sends the hash of the
  plan on screen, and the server refuses it if the session has changed the plan.
- Heads-down mode goes through `/api/heads-down` and `/api/work-streams`. The
  page's SSE stream at `/api/heads-down/stream` carries the pass in flight and
  says when to reload the lists. It doesn't replay what was missed, so the app
  reloads on every connect, and follows it only while the tab is on screen. An
  answer goes to the question on the card that was tapped, and the cards and
  work streams ignore taps for a moment after they change, so a tap can't land
  on one that just moved. The rules are in `ui/headsdown/HeadsDownRules.kt`, and
  what a card shows is in `ui/headsdown/QuestionCards.kt`.
- Automations reads scheduled jobs, routines, work streams, chat tasks and
  built-in jobs from their own routes, each on its own, so one that fails says
  so beside the rest. While the page is on screen it reads them every 30
  seconds, or every 5 while a job runs. **Run now** answers only when the run
  ends, so it goes through the client with no time limit. The rules are in
  `ui/automations/AutomationRules.kt`.
- Artifacts go through the server's `/api/artifacts` routes. An open one is
  read again on each change its stream reports, and the stream closes when it leaves the
  screen. Its content is model-written and may quote the web, so it never
  reaches a WebView: markdown renders as a reply does, and
  `ui/artifacts/Diagram.kt` keeps only the properties the web keeps, which
  `DiagramView.kt` draws on a Compose canvas. Web links open in the browser, and
  one from an untrusted artifact or a previewed markdown file shows its full
  address and asks first. `yarvis://artifact/` links open the artifact and
  `yarvis://tab/` links open the page, if the app has it. Those in an untrusted
  artifact or a previewed file do nothing.
- Terminals attach over `/api/pty/{id}` with OkHttp (`api/PtyConnection.kt`).
  The token goes in the first message, a reconnect resumes from the last byte
  received, and an agent session's id is checked with `pty_exists` before each
  attach, since attaching to a dead id would spawn a plain shell there. The
  screen is xterm.js in a WebView (`ui/terminal/TerminalWebView.kt`) that
  loads only the bundled page in `assets/terminal/`, can't reach the network,
  and only ever sees terminal bytes: the socket and the token stay in Kotlin.
  A row of extra keys gives Esc, Tab, Shift-Tab, Ctrl, Paste, the arrows and Ctrl-C.
  Pressing and holding text selects it, and the row then offers Copy, Paste,
  Select all and Cancel. The page draws the selection and its handles; Kotlin reads and
  writes the clipboard. `e2e/android-terminal.e2e.ts` tests the page's gestures
  in Chromium, as part of `bun run e2e`.
  Opening, tapping or typing in a terminal takes over the PTY's size, so the
  shell draws for the phone rather than for another client's window.
  A teammate's terminal (`ws-teammate:`) is the exception: tmux decides its size,
  so the page scales its text to the size the server sends, and the app never
  resizes it, or sends any input until the terminal is tapped.
  `assets/terminal/README.md` says how to update the vendored xterm.js.
- Markdown is rendered with
  [multiplatform-markdown-renderer](https://github.com/mikepenz/multiplatform-markdown-renderer).
  No image loader is installed, so a reply can't make the phone fetch a
  remote image.

## Notifications and background delivery

The app keeps its streams open while it's on screen and for 10 minutes after
you leave it. In that window, a new item posts a local notification, unless the decision model kept it quiet. After
that, the streams close, and Android may freeze the app anyway.

Real background delivery needs push. That would take:

- A Firebase project, with `google-services.json` in the app and the FCM SDK.
- A route on the server for a device to register its FCM token, stored per
  device and dropped when the device is revoked.
- The server sending a push (through the FCM HTTP v1 API, with a service
  account key in its secret store) when an attention item or approval
  arrives. The bell's items would have to become server events first.
- Keeping the push payload to a title and an id, with the app fetching the
  details itself, so prompt contents don't pass through Google.
