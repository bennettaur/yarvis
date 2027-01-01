# A native macOS client

A first version lives in `apps/macos/` (build and run steps are in its
[README](../apps/macos/README.md)). This page maps each part of the server's
API ([client-server.md](client-server.md)) to Swift, says what the app builds
natively, and lists what in the API gets in its way.

## What's built

`apps/macos` is a Swift package with two targets:

- `YarvisClient`: the networking, with `Codable` models named after the
  server's and the web client's types, and no UI. It's the module an iOS app,
  or the Android client's authors, would mirror.
- `YarvisMac`: the SwiftUI app.

The app is laid out like the web UI: a sidebar with every page in the
web's order (Chat, Omni, Terminal, Workspaces, Tasks, PRs, Review,
Reflect, Issues, Memory, Calendar, Alarms, Automations, Sessions, Heads down,
Factory, Voice and Agent Field), Dashboard and Settings at the bottom, and the
attention bar on the right, opened from the toolbar bell.
`AppModel.restore()` signs back in once, at launch: `savedSignInToRestore`
returns nothing while a client exists, and `connect` stops the old
connection's sockets and tasks before replacing its models. The shortcut
list behind Help › Keyboard Shortcuts is `macShortcutGroups`, beside the
Cmd-digit rule in `PageShortcuts.swift`. The Cmd-K quick switcher's
matching and ranking are the web's `quickSwitch.ts` in `QuickSwitch.swift`,
and its recent list is `RecentPlaces.swift`, saved per server. It reads
`GET /api/workspaces` and `GET /api/review-workspaces` each time it opens.
`AppModel` routes between pages as the web's `App.tsx` does: an
attention item, a `yarvis://` link or a workspace mention opens the
chat thread, workspace, review workspace or terminal pane it names
(`openReview` is the web's `handleOpenReview`), and a PTY id is
routed by the surface that owns it (`tab:terminal/…` to Terminal,
`ws-claude:<id>` and `ws:<id>/…` to Workspaces).

Native:

- Sign-in and sign-out, the code prompt for `reauth_required`, the
  events socket and the vault unlock screen.
- Chat: tabs with concurrent turns, queued messages, reasoning, effort, tool
  cards, edit and resend, the approval bar, artifacts, the MCP
  connection bar and **Report this error** on a failed turn
  (`ErrorReport.swift` builds the same redacted report as the web's
  `errorReport.ts`, from `GET /api/logs`, and files it with the create-issue
  route).
- Omni Chat: a floating `NSPanel` (`QuickChatPanel.swift`) on a thread
  from `ChatModel.detachedThread()`, summoned by Control-Shift-Space
  through Carbon's `RegisterEventHotKey` (`GlobalHotKey.swift`;
  `parseHotKey` in `HotKey.swift` reads the Tauri app's accelerator),
  and a `MenuBarExtra` (`MenuBarItem.swift`) with the attention count.
  Turns carry `context` in the web's `[tab] Viewing the … tab` form
  (`OmniChatContext.swift`).
- Omni: the canvas, the Builder and saved layouts. The model's prose and
  spec patches are split, patched and prompted as `@json-render/core`
  0.24, the web's version, does (`OmniSpec.swift`). Props resolve
  `$state`, `$bindState`, `$cond` and `$template` against the spec's state;
  `visible` and `repeat` aren't supported, and `$item`,
  `$index`, `$bindItem` and `$computed` resolve to nothing, as they do
  on the web outside `repeat`. The layout widgets, the four calendar
  views, Tasks, Memory, PullRequests, Sessions, Alarms, Settings (the
  Dashboard view), Chat, WorkspaceList and Workspace are native, the
  page-backed ones reusing the page's view; the one-PR widgets and
  Terminal point at the web UI.
- Terminals: tabs and split panes in SwiftTerm, with a layout kept per
  surface in the web's shape.
- Workspaces: the list, by repo or by factory run
  (`groupWorkspacesByRun`), the detail page with its agent and terminals,
  provisioning, new workspaces, archiving, changed and all files, diffs
  with review comments, the editor, and each repo's Pull, Merge base and
  Push buttons (`POST …/repos/{id}/pull`, `/merge-base`, `/push`) and its
  env file filled in from 1Password (`POST` and `DELETE …/repos/{id}/env`). A diff tab reads the file
  (`GET .../file`) beside its patch (`GET .../diff`) and rebuilds the old
  version by applying the patch in reverse (`reverseApplyPatch`), so it
  shows in the review's `ReviewCodeView`. When the file can't be read as
  text or the patch doesn't match it, the tab draws the patch as rows. The
  web's `ReviewDiffBody` draws the patch rows in every case. The PR checks
  tab reads the PR's live detail and hands failing checks to the agent
  (`POST /api/pr/fix-checks`, the same `AgentHandOff` as conflicts); the
  Stack tab reads and merges through
  `/api/workspaces/{id}/repos/{repoId}/stack` (`WorkspaceStack`,
  `stackMergePlan`). A repo's Run button attaches `ws-run:<repoId>` and
  types its run script only when `pty_exists` says the attach will spawn
  the shell, as the web's `initialCommand` does. Link work posts to
  `/api/workspaces/{id}/tasks` and `/issues` (`LinkIssueInput`,
  `parseJiraKey`), and its New ticket tab uses `/ticket-targets`,
  `/ticket-draft` and `/ticket` (`TicketTarget`, `FiledTicket`). The agent's
  liveness reads are numbered (`WorkspaceAgentState.beginProbe`) so only the newest answer, never a
  failed or overtaken one, can auto-start the agent. The agent activity
  indicator reads `/api/workspaces/agent-activity` every 5 seconds while the
  page is visible, as the web does, and the header's session details
  (`WorkspaceSessions`) read `/api/workspaces/live-sessions` beside it.
  Teammates reads `/api/workspaces/{id}/teammates` every 3 seconds while its
  tab shows, and attaches each id over `/api/pty/{id}`. `PtyConnection` never
  sends `resize` or `focus` for one (`isTeammateSession`) and reports the
  size from `attached`, `resync` and `size`; `ServerSizedTerminalView` keeps
  those columns and rows, with the text scaled by `terminalFontSizeToFit`.
  `TerminalController` drops all input while the view isn't its key window's
  first responder. A `4400` shows its reason and ends the connection.
- Tasks: the open and recently done tasks of the user, Yarvis or both
  (`/api/tasks`, one read per owner and status), grouped as
  `TasksPanel.tsx`'s `groupTasks` does (`TaskGroups`), with its date
  chips (`describeTaskDate`), adding, completing, reopening, deleting, and
  opening the New workspace form for a task. Deleting one of Yarvis's tasks
  asks first; the web deletes it on the first click. Today is the local day, as
  the web's `localDay` takes it.
- PRs: the web's PRs page, read from the provider with no checkout.
  `GET /api/github/viewer` and `/api/azure/viewer` decide which
  providers show; a refusal is read from the server's `{ error, reason }`
  body (`githubProbe`, `azureProbe`), and a rate limit, an upstream
  error or an unreachable server throws rather than hiding the provider.
  The lists are `/api/github/search` (My PRs, and Needs review with the
  query from `/api/github/config`), `/api/github/reviewing` and
  `/api/azure/search`, with saved filters, stars and the per-row
  `GET {PR}` status (GitHub only). My PRs' Ready to merge section reads
  `GET /api/github/merge-queue` and merges through
  `POST /api/github/merge-queue/merge`, sending each ready PR's
  `headSha` in the order shown (`mergeQueue`, `mergeQueued`). A PR's detail shares the Review page's
  action bar, conflict banner, thread views and line-comment blocks
  through `PrProviderSource`, which both a review workspace's
  `ReviewPrModel` and the PRs page's `PrsDetailModel` implement. Its
  diffs are the provider's patches (`{PR}/files`, and `{PR}/file` per
  file on Azure), drawn in the Review page's code view sized to its rows
  (`fitsContent`) so the page scrolls through every file. `patchDiff`
  turns a patch into rows, and with the file's text at the head
  (`{PR}/content?path=&ref=`) rebuilds the old file so the code between
  hunks can be unfolded; without it only the patch's lines show. A
  markdown file's Preview renders that same head text. The
  place (provider, list, open PR) is kept per server. A failed GitHub
  check's **View log**, there and on the Review page's Checks tab, reads
  `GET /api/pr/check-log` with the check's `checkRunId` (`checkLog`,
  `checkLogRunId`). The open PR
  re-reads `{PR}` and `/api/pr/stack` every minute while the app is
  active (the server sends no event for a provider's checks or
  reviews). A new head doesn't replace what is on screen: `PrDiffCommit`
  in `PrsLogic.swift` holds the diff's commit, which reviews, comments and
  merges use, until the user loads the new commits (`loadLatest`). It
  comes only from the file list (`{PR}/files`, with `?withHead=true` on
  Azure); without one, reviews and comments are refused. A bare list comes from
  a server too old to name it, and then the refusal says to update it. An open reply's
  text is in `ReviewAnnotationStore.replyDrafts`, by thread, since a
  thread that turns outdated moves to the Comments section.
  The list filter, row order for the arrow keys (`filterPrs`,
  `visiblePrOrder`, `stepSelection`) and N's next unviewed file
  (`nextUnviewedFile`) are in `PrsLogic.swift`, as is the saved filters'
  search state (`PrFilterSearch`), which drops an answer for a filter the
  user has moved off. The merge queue's state is `MergeQueueState` in
  `MergeQueue.swift`: a merge needs the inline confirm, a double
  click can't give it, and a reload that changes the ready PRs, their
  commits or their merge methods withdraws it. The page and Omni's
  PullRequests widgets share one `MergeQueueModel`, so only one merge runs
  at a time. Coming back to the section keeps a queue under a minute old.
- Review workspaces: every tab of the web's Review page. Diffs and files
  are an `NSTableView` with a Myers line diff and a small tokenizer for
  highlighting instead of Monaco, so code navigation is the server's
  text search only. A diff tab reads the PR's draft comments
  (`GET …/prs/{prId}/drafts`) again when the tab shows, on ↻, and when the
  head or a verification result changes (`draftsKey`), answers one with `PATCH …/drafts/{id}`, and posts
  the accepted ones with `POST …/drafts/post`, whose 502 still says how
  many went up. An accept and a post send the drafts as they were `shown`,
  and the server refuses them with a 409 if they changed; the drafts are then
  read again. Edits in progress are in `ReviewDraftEdits`, by draft id, so
  they last until you sign out or the app quits. A posted draft's `sourceKey` is how Request
  changes leaves out its finding (`postedAsDraft`). Posting parts of the
  report reads the comment the server wrote with
  `GET …/prs/{prId}/report-comment?parts=` and sends it back as `shown` with
  `POST …/report-comment`, refused with a 409 if it changed. The shortcuts for drafts
  and findings go through `ReviewItems`: a view marked `.reviewItem` or
  `.reviewFinding` is a stop, and hands over the buttons a key may press. What
  the Verification tab shows where is decided in
  `ReviewPage.swift`, a port of the web's `reviewPage.ts` with its tests, so
  a rule changed there is changed here. The claims' tests are
  `POST …/prs/{prId}/claim-proofs` and `…/claim-proofs/cancel`, held to
  mutation testing's `blocked`. Suggestions for stopping a recurring problem
  are dismissed with `POST /api/prevention-suggestions/{id}/dismiss` and sent
  to a session with `POST …/prs/{prId}/prevention/start`. Both are read from
  the checklist. "Was this right?" and what was done
  with an item are `GET` and `PUT …/prs/{prId}/verification/feedback`
  (`ReviewFeedback.swift`); an item's key must match the web's
  `JSON.stringify` byte for byte, or one app wouldn't show the other's
  answers. The tab's decision checks are
  `GET` and `POST …/prs/{prId}/decision-checks`, read again every few seconds
  while a run is going and cancelled through `POST /api/agent-runs/{id}/cancel`
  (`DecisionChecks.swift`). The verification Flow diagram and the guide's
  flow graph are drawn natively; an older report's Mermaid flow is drawn
  in a locked-down `WKWebView` (bundled by `make-app.sh` from
  `node_modules`). A session tab attaches to the
  connected workspace's `ws-claude:` PTY only while it is on screen, so a
  hidden tab doesn't hold the terminal's size. Azure's
  viewed files are kept on this Mac per server. Merge and auto-merge
  send the `headSha` the PR bar is showing (`resolveMergePin`), and
  ask first. "Merge past branch rules…" reads
  `GET {PR}/merge-bypass` for the rules to name, and sends them back with
  the merge (`POST {PR}/merge-bypass`, which needs the approve scope).
  While `GET {PR}` reads `mergeable: UNKNOWN` the conflict
  banner reads it again on `mergeabilityRecheckDelay`'s schedule
  (3s doubling to a minute, six reads) rather than the web's single
  recheck.
- Reflect: `/api/verification-reports` and its `/{id}/opened`, `/comments`,
  `/suggestions`, `/session` and `/settings` routes (`ReflectAPI.swift`),
  drawn by `ReflectView`. A report whose suggestions are still running is
  read again every 3 seconds. The Verification and Diagram tabs send the run
  ids they show to `POST …/verification/viewed` once they are on screen in a
  visible window (`recordsViewed`), as the web's `useMarkViewed` does.
- Issues: the GitHub, JIRA and Azure Boards views, their detail views
  and Start work, over the shared `/api/issues/:provider` routes,
  `/api/jira` and `/api/azure-boards` (`IssuesAPI.swift`). Detail
  answers are the summary's fields plus their own, flat, so each detail
  type decodes an `IssueSummary` from the same decoder. The list rules
  (grouping, the default transition, key and id detection in search,
  the starred lookups) follow the web views in `IssueLogic.swift`. A
  tracker's `400 … not configured` is read as a state, not an error,
  as the web's probes do. Lists are kept on the model and read again
  when the page comes back after a minute, as the web's
  `PROVIDER_FRESHNESS`.
- Memory: the web's Memories, Activity, Artifacts and
  Projects tabs (`MemoryAPI.swift`). The recap uses the chat's last
  model pick. The activity date range is `EventRange`, sent as `since`
  (inclusive) and `before` (exclusive) on `/api/events`. An activity
  row's payload line lists its keys sorted, since `JSONDecoder` doesn't
  keep the server's order. Deleting a memory or one artifact asks first;
  the web deletes those on the first click.
- Calendar: agenda, week, month and day views, and meeting alarms.
  `CalendarEvent` also decodes `location` and `htmlLink` for the
  event popover. `/api/calendar/events` sends no guest list or
  description, so the popover can't show them. A month cell's "+N more"
  (`CalendarGrid.monthCell`) opens that day, which loads only
  `dayRange`; in an Omni widget it lists the day in a popover instead.
  The popover, "+N more" and the Disconnect confirm are Mac only for
  now; the web's month view shows "+N more" as plain text.
- Alarms: the list, and a takeover driven by `alarm.fire` and
  `alarm.release` events and the `/api/alarms/stream` SSE. The takeover
  is a non-activating panel on every screen. A failed list read is kept
  for the page (`alarmListState`), so an empty list it couldn't read
  isn't shown as "No alarms set.".
- Automations: jobs (`/api/jobs/agent-jobs`), routines
  (`/api/heads-down/routines`), watches (`/api/work-streams`) and chat tasks
  (`/api/scheduled-tasks`) in one list. `buildAutomations` works out each
  row's next run, wording and what holds it back, as the web's
  `automations.ts` does. The lists are read again when a time in them passes
  (`DueRefresh`), and a write's answer beats an older read (`LoadedList`).
  Every routine route answers with the whole list. Turning a routine on or
  off is a switch in the heads-down settings, not a file write. Run now on a
  job answers only when the run ends, so its request waits up to 16 minutes,
  and the 409 the server sends for a job already running is read as the
  `busy` outcome and shown as "Already running.", as on the web. The
  specialist picker reads `/api/specialists` and offers only enabled task
  specialists. Run now is off while the job's status says it is running
  or a Run now from this app is still waiting (`canRunJobNow`), and
  switching away from an edited draft asks first (`jobDraftIsDirty`,
  against what the editor opened with). Edits typed while a save runs
  stay as unsaved edits (`keepJobEdits`). The built-in jobs under the list
  come from `/api/jobs`.
- Sessions: Live polls `/api/workspaces/live-sessions` every 5 seconds
  while it is open. The rest is the read-only `/api/cc` routes, projects and their sessions,
  a session's transcript, and the plans. Rows are keyed by session id
  (`ccSessionRows`, which also does the client-side search), so a reload
  that adds a session doesn't shift the rows below it. Projects, sessions
  and plans each keep their own read error, so a failed one hides only its
  own empty state.
- Heads-down mode: the run and the model it uses, questions and
  approvals, then the web's Overview, Conversation, History and
  Settings tabs, and the merge pop-ups. The Conversation tab reads
  `/api/heads-down/conversation`, only while it is open; a reply's tool
  calls come from `/passes/:id` when it is opened. The live pass comes from
  `/api/heads-down/stream`, which only sends what happens after it
  connects, so the lists are read again on each connect. A drop keeps
  the live pass; the read after the reconnect drops it once the pass
  list shows it finished or the run is gone (`HeadsDownLive.reconcile`).
  Reconnects back off from 1 to 30 seconds (`Backoff`). The settings form
  doesn't send the routine switches. It does send night shift
  and the pass limit as `null` to clear them, and `alwaysOn` only
  when it differs from the config the form opened with, since Stop
  turns it off on the server (`HeadsDownConfig.body(saved:)`, as the
  web's `HeadsDownSettings.tsx`). The header's `passesToday` and
  `maxPassesPerDay` come from the state, as does `usageToday`. A pass has its
  own `usage` (`TokenUsage`), and History's week by week tables come from
  `/api/heads-down/scorecard` (`HeadsDownScorecard`). The Overview's review stream
  reads `/api/review-prep/stream` with the lists. A ship stream's stages
  and review gate come from `ship` on its work stream. Mark safe to ship
  reads the PR's head with `GET /api/work-streams/:id/safe-to-ship`, asks
  about that commit, then sends it as `headSha` in a `POST`; a 409 means the
  PR has a newer one. Unmark is a `DELETE`. Marking and unmarking need the
  `approve` scope. The question cards and work streams
  disable their buttons for a moment when anything they show or sit under
  changes (`QuestionCardsShown`, `StreamCardsShown`). A held merge whose
  feedback couldn't be checked reads its tool and arguments from
  `/api/heads-down/questions`, since the attention item doesn't carry them.
  Always allow answers the question first, then sends
  `PUT /api/mcp/tools/consent` with the hash of the tool as it was asked about
  (`approveAndAlwaysAllow`).
- Tool consent (`ToolConsent.swift`): the tool manager, the approval bar and
  the heads-down cards say what a tool may do without asking. Consent
  (`PUT /api/mcp/tools/consent`) and ratings (`PUT /api/mcp/tools/risk`) name
  each tool with the content hash that was on screen, and trusting a server
  (`PUT /api/mcp/servers/:id/trust`) sends its endpoint hash. The server
  refuses one that changed since, and the app says which it skipped.
- Factory: the web's Factory page over `/api/factory`. What a run waits
  on, its column and its timeline are worked out in `FactoryBoard.swift` and
  `FactoryRunLogic.swift`, ported from the web's `factory/board.ts` and
  `FactoryRunPage.tsx`, and a stage or request purpose this build doesn't
  know still decodes. Approving a PR on a repo with `requireSignedApproval`
  isn't sent from here, since only the web UI can sign it. The request cards
  disable their buttons for a moment when anything they show or sit under
  changes (`FactoryCardsShown`). A shaping run
  (`ShapingRunModel`) attaches to its workspace's agent session only while
  `pty_exists` says it runs. Its plan is edited as a `PlanDraft`, sent with
  the hash of the version loaded. `FactoryModel` keeps each shaping page's
  model, so unsaved edits outlive the view; the web keeps them in
  `lib/shapingEdits.ts`. When to attach a session's terminal is decided in
  `SessionAttach`, which the review workspace's Ask Claude tab uses too.
  `HiddenText.swift` finds what a rendered
  page would hide in it, and in a request.
- Voice: the web's Voice page (the local speech server, saved voices
  and the studio) over the server's `/api/voice/server*`,
  `/api/voice/voices*`, `/api/voice/studio/*`, `/api/voice/config` and
  `/api/voice/providers`. Audio bodies are raw bytes, not JSON: a clip
  goes up as `PUT /voices/:id/clip` with `Content-Type: audio/wav`, and
  a clip, a test phrase or a take comes back in whatever format the
  provider sent. Recording is `AVAudioEngine`; `ClipRecording`, the
  16 kHz mono WAV encoder and the page's rules live in `YarvisClient`,
  so they're tested without a microphone. A failed status read keeps
  the last status for the port but labels it Unknown and holds back Use
  for voice (`SpeechServerCheck`), so a server that died doesn't stay
  Running. The web page keeps showing the last status. The status's
  `autoStart` and `notice` are optional: a server without the setting
  sends neither, and the checkbox is disabled.
  The microphone picked in Settings → Voice is kept in `UserDefaults`
  (`Microphones.swift`), not on the server.
  Voice in chat (the mic, Speak replies, Continuous and the turn detector
  socket) is still web only.
- Agent Field: the visualizer and its chiptune, from the
  `/api/activity/stream` SSE. `AgentField` in `YarvisClient` is
  `components/field/engine.ts` ported: the simulation, the step
  sequencer and a software renderer into a 180-pixel-high buffer the page
  scales up without smoothing. `ChipSynth` stands in for the Web Audio
  graph and plays through `AVAudioEngine`; a `tanh` limiter takes the
  compressor's place. F makes the window full screen rather than only the
  field. `FieldPromptsView` places `AnswerSheet`, the heads-down question
  card and `ToolApprovalBar` over it as cards; which items get one and where
  they go is `FieldPrompts.swift` in `YarvisClient`, the web's
  `promptLayout.ts` ported.
- Dashboard: the System card from `/health`, `/api/status` and
  `/api/db/health`, polled every 5 seconds while it shows, with a
  spinner until the first read answers.
- Settings: every web tab, plus devices, pairing tokens and the account.
  The core commands (`get_settings`, the `set_*` and secret commands)
  are typed in `CoreSettingsAPI.swift`, and the feature routes the
  Credentials, LLM Providers, Tools & MCP and
  Repositories tabs read (model catalogue, custom providers, decision
  model and its records, GitHub device flow, MCP servers and tools, repos,
  and disk space under `/api/workspaces/disk`) in
  `SettingsSidecarAPI.swift`, with the web's wording and form checks in
  `SettingsTabRules.swift`. Saving an open repo sends only what the user
  changed (`ReposRules.update`). The Repositories tab's factory lines are in
  `FactoryLines.swift` and `FactoryLineRules.swift`, and the container
  builders in `FactoryContainers.swift`. `set_factory_lines` replaces every
  line, so a save keeps the fields this app doesn't know, and is refused
  while there is a line it can't read or the server's list isn't the one the
  form opened. Exporting and importing the factory's setup is in
  `FactoryConfigFile.swift`, after the web's `lib/factoryConfigFile.ts`. It
  handles lines as raw JSON, so a setting the app doesn't know is still moved,
  compared and shown. The PR review, Voice, Embeddings, Telegram,
  Work in progress, Assistant, Appearance and Diagnostics tabs read and
  save the same feature routes and core commands as their web sections,
  with the rules (number limits, the `provider/model` check for OpenCode
  and Pi tiers, the extras JSON check, the embeddings draft check, OTP
  secrets and their `otpauth://` URI) in `YarvisClient` beside the API
  (`PrSettingsAPI.swift`, `VoiceConfigAPI.swift`, `EmbeddingsAPI.swift`,
  `TelegramSettings.swift`, `WipSettingsAPI.swift`,
  `AssistantSettingsAPI.swift`, `AppearanceAPI.swift`,
  `DiagnosticsAPI.swift`). The Keep awake switch in the sidebar and its
  settings (in Assistant and on the Heads down page) use
  `/api/keep-awake` and `/api/keep-awake/config` through `KeepAwakeAPI.swift`.
  Security keys (list, export and revoke) are in `SecurityKeys.swift`, with
  the rules for which web address a key can be added or used on. So is
  `saveRepo`, which saves an open repo with its signed-approval setting in one
  `PATCH …/repos/{id}` and asks for a code if the server wants one. The app is
  signed ad hoc, so it can't have the associated domain native passkeys need:
  adding a key and signing an approval happen in the default browser.
  The repo form's built-in decision checks come from
  `GET …/repos/builtin-decision-checks`.
  Browsing history (in Assistant) uses `/api/browser-history` through
  `BrowserHistoryAPI.swift`.
  The server uses a saved secret from its next call, so a secret change
  only reloads the pages that read answers given under the old one, and an
  MCP server's secret reconnects that server. MCP OAuth and GitHub sign-in
  open the default browser; the server takes the callback, and the tab
  polls for the outcome. The
  colour theme repaints the terminals through `TerminalAppearance`, and
  the attention animation drives the toolbar bell.
- Attention: items grouped by workspace or session, server approvals,
  answering `ask_user` questions and permission prompts (the web's
  "every question answered" rule is `QuestionDraft.allAnswered`), dismissing an
  item or a group, and opening. Viewing a workspace marks its items read,
  except questions and permission prompts. The category filter, grouping
  and risk order are `arrangeAttention`, and the bell counts
  `AttentionInbox.rowCount`. The In progress list is `GET /api/wip/overview`
  (`WipAPI.swift`), one copy (`WipModel`) shared with the Tasks page, which
  leaves the tasks out with `wipWithoutTasks`. The sidebar's dots are
  `attentionWaitingByPage`. The list's PR and issue rows open natively through
  `prRef(navTarget:)` and `issueSeed(navTarget:title:)`. New attention items
  and approvals post a macOS notification when the app runs as `Yarvis.app`
  (items the decision model kept quiet don't),
  threaded by `attentionNotificationThread`, and show in the window while the
  attention bar is collapsed (`AttentionToasts`, `wantsAttentionToast`); `NotificationClicks` (a
  `UNUserNotificationCenterDelegate`) hands a click to
  `routeNotificationTap`, which opens the item, answers a still-pending
  approval, or holds the click until the first load, and a notification is removed once its id leaves
  `AttentionInbox.pendingIds`. Telegram security alerts poll
  `GET /api/telegram/security-events` every 15 seconds with
  `TelegramAlertCursor`, as the web's `useTelegramSecurityAlerts`, except
  that after a failed poll it rereads from 0 and alerts only on events newer
  than the last seen, since the sequence restarts with the server.

In a `WKWebView` of the web UI: first-run setup, and what a native page
doesn't build yet, such as Omni's one-PR and Terminal widgets
(`apps/macos/README.md` lists them under each page).

Checked against a real `yarvis-server` without a database: sign-in with a
passphrase and TOTP, `/api/devices/me`, signing out with
`DELETE /api/devices/me` (its 4401 close, then a second revoke answered
`401`), a wrong reverify code (`403`, the device stays signed in),
`/api/events` with `since`, a shell over `/api/pty/{id}` with its
`pty.exited` event and its exited row in `GET /api/pty`, and the `4401` and
`4403` closes. Chat and attention need Postgres, so they're tested
against stubs of their JSON only.

## Each API surface and its Swift counterpart

| API surface | Swift |
|---|---|
| Setup, sign-in and `reverify` (`/api/auth/*`) | A SwiftUI form: passphrase, then a code; `URLSession` POSTs |
| Vault unlock (`/api/vault/unlock`) | A SwiftUI form for the vault passphrase |
| The device token | Keychain (`kSecClassGenericPassword`), sent as `Authorization: Bearer` |
| `/api/events` | `URLSessionWebSocketTask` |
| `/api/pty/{id}` | `URLSessionWebSocketTask` feeding SwiftTerm's `TerminalView` |
| JSON routes (`/api/core/*`, `/api/devices`, `/api/approvals`, `/api/sidecar/*`) | `URLSession` with `Codable` types; SSE streams through `URLSession.bytes` |
| Screens not rebuilt natively | `WKWebView` pointed at the server |
| Alarms, notifications, global shortcuts | Native, driven by `alarm.fire` and `alarm.release` events |

**Sign-in.** The same routes a browser uses: `POST /api/auth/login` with the
passphrase and a TOTP code (or a backup code) returns the device token, which
goes in the Keychain. Setup shows the `otpauth://` URI as a QR code (`qrSvg`
renders in any SVG view, or draw one from `otpauthUri`). Sign-in isn't tied
to a domain, so a `*.ts.net` name from `tailscale serve` works as it does in
a browser. Adding passkeys later, as a second way to sign in, would need the
Associated Domains entitlement and an `apple-app-site-association` route.

When a route answers `403 reauth_required`, ask for a code and send it to
`POST /api/auth/reverify`, then retry. A `401` means the token is gone: sign
in again.

**Events.** Open the socket, send `{"type":"auth","token":"…","since":seq}`
as the first message, and keep the last `seq` seen for the next connect. A
`{"type":"lagged"}` message means reload and reconnect without `since`. After
a drop, reconnect with `since`: missed events are replayed, but a server
restart also loses state no event records (running turns, jobs, sessions), so
reload what's on screen too. `EventStream` yields `.reconnected` for that and
`AppModel` resyncs on it; Android's `ServerEventsSocket` emits
`EventsSignal.Reconnected` the same way. Close
codes `4401` (sign in again), `4403` (missing scope) and `4400` (bad request)
arrive as `closeCode`; don't retry after them.

**Terminals.** Send the hello with `cols`, `rows` and the last `offset`. Each
binary frame is an 8-byte big-endian offset then the bytes: feed the bytes to
`TerminalView.feed(byteArray:)` and keep the offset. On `mode: "snapshot"`,
reset the terminal before feeding. The catch-up frame after a reconnect can
hold 1 MiB of scrollback, so it is fed in 32 KiB slices with a 1 ms pause
between them (`terminalFeedSlices`); in one call it would freeze the app for
seconds. The terminal and event sockets are pinged every 10 seconds and
closed when neither a pong nor any message arrives within 15 (`KeepAlive`),
since a connection that died while the Mac slept reports nothing on its own.
Send keystrokes as binary frames, and
`{"type":"resize"}` from `sizeChanged`. Opening terminals needs the
`terminal` scope. The list comes from `GET /api/pty`. Read it again on
each `pty.started` and `pty.exited` event rather than patch it from them,
since they can arrive in either order.

**WKWebView fallback.** The web view signs in on its own, with the
passphrase and a code, and becomes a device of its own. The app doesn't
inject its token into the page's `localStorage`: script on the page can read
`localStorage`, so the token would sit in a second, weaker place. The cost is
a second sign-in and a second row on the devices page.

**Chat and attention.** These are feature routes under `/api/sidecar/api`.
A chat turn is `POST /api/chat` answered as SSE (`delta`, `tool_call`,
`tool_result`, `tool_approval_request`, `error`, `done`), read through
`URLSession.bytes`; cancelling the request stops the turn. The body
carries `reasoning` and `effort` only when set, and `effort` only for a
model the catalogue tags `reasoning` (`modelTakesEffort`). Omni Chat's
turns add `context`, the screen description, capped at 7,000 characters
as the web caps it, under the server's 8,000. The attention
stream (`/api/attention/stream`) replays nothing, so the list is reloaded
each time it reconnects, and every 30 seconds for anything it missed.

**Omni.** `POST /api/omni/generate` takes only the turns and the model
pick (`messages`, `provider`, `model`); the server adds the system
prompt and refuses a conversation that doesn't end on the user's turn.
It answers as SSE (`delta`, `error`, `done`); the client parses the
deltas itself. Saved layouts are `GET`, `POST`,
`GET /:id` and `DELETE /:id` under `/api/omni/layouts`, which answer 503
without a database, so a failed list leaves the dropdown empty.

**Factory.** `FactoryAPI.swift` covers the runs, requests, config, stage
times, problem reports and feed skips under `/api/factory`, and `FactoryShaping.swift` covers shaping runs. The lines and the in-flight warning come with the
core settings (`FactoryLines.swift`). A status, stage, purpose or step kind
the app doesn't know reads as `unknown`, so a newer server doesn't fail the
whole list. The board's and a run page's rules are in `FactoryBoard.swift` and
`FactoryRunLogic.swift`, after the web's `board.ts`, `FactoryRequests.tsx` and
`FactoryRunPage.tsx`.

## What in the API gets in the way

- **A provider rejecting its token is a 502, not a 401.** The server
  answers a token GitHub or Azure refused with `502` and
  `reason: "unauthorized"`, and turns any other `401` from a feature route
  behind the device check into a `502` too, so a `401` only ever means this
  device. The PRs page's probes read the `reason` to tell a rejected token
  from an outage.
- **The feature routes have no typed schema.** `/api/sidecar/api/*` is a
  few hundred routes. A Swift client hand-writes types for each screen it
  rebuilds, so a change to a route's response has to be matched in Swift
  by hand.
- **`/api/core/{command}` is one route with untyped bodies.** Commands keep
  the Tauri names (`set_secret`, `pty_write`) and the frontend's camelCase
  arguments. That works from Swift but has no schema.
- **OAuth on a server reached on loopback only.** There, MCP and Google
  sign-ins redirect to `127.0.0.1` on the server's port, which works only
  from the server's machine. A server with an `https` origin takes them on its own
  origin instead (`/api/oauth/*/callback`), which a native client's browser
  sheet can reach.
- Nothing else is browser-specific. Auth is a bearer header, never a cookie;
  WebSockets authenticate with their first message; CSP and frame headers only
  matter to the web UI.

## An OpenAPI description

Not added. With `utoipa` and `utoipa-axum` it would take:

- `#[derive(ToSchema)]` on the request and response structs (`SignedIn`,
  `DeviceRow`, `Pending`, the account and vault bodies), and `#[utoipa::path]`
  on each handler.
- Building the routers with `OpenApiRouter` so the paths are collected as
  they're mounted, and serving the document at `/api/openapi.json`.
- A path per core command, or a `oneOf` per command, since
  `/api/core/{command}` dispatches on the name. The command bodies are parsed
  from `serde_json::Value` today, so each needs a named type first.

That covers the server's own routes; the feature routes under
`/api/sidecar/api` would need the same per handler. It doesn't cover the
WebSocket protocols, which OpenAPI can't describe (AsyncAPI could).
