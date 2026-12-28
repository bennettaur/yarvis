# AGENTS.md: the Android app

Read the repo root's `AGENTS.md` first; this adds what is specific to this
folder.

- This client is deliberately small: chat with voice, the attention bell, workspaces,
  terminals, tasks, artifacts, automations, heads-down mode and the factory (see `README.md`). Changes to those on the web UI or in the
  API they read land here in the same PR, with the same labels and rules. If they can't, the PR
  says so and an issue tracks it. Other pages stay in the web UI.
- To add a page under More, add its `Route` and `title`, a `MorePage` entry,
  its icon in `MoreScreen.kt`, and its screen in `RouteContent`. A new tab goes
  in `Tab`, `Tab.root()` and `TabIcon`. Apart from the More icons, these live in
  `MainActivity.kt`, and `NavStateTest` covers the rules.
- A page's view model sends changes and answers in the `writes` scope it is given,
  never in `viewModelScope`, which leaving the page cancels. Following a provision is the
  exception, since the server finishes it whoever is watching.
- The toolchain is pinned in this folder's `mise.toml`; build and test as the
  README describes.
