// Pin the timezone before any Date/Intl use so date-sensitive tests (DST
// bucketing, week/month boundaries) are deterministic regardless of the host's
// zone — CI runners default to UTC, which has no DST transitions to exercise.
process.env.TZ = "America/Toronto";

import { beforeEach, mock } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { clearResourceCache } from "../lib/resourceCache";
import { nativeInvoke } from "./nativeInvoke";
import { notificationPlugin } from "./notificationPlugin";

/**
 * Frontend test setup, preloaded for every `bun test` run under src/ (see
 * bunfig.toml). It registers a happy-dom global environment so React can render
 * into a real DOM, and stubs the Tauri runtime APIs — which only exist inside
 * the desktop shell — with inert defaults. Calls to the server's core commands
 * (`lib/core`) are answered by the same `invoke` stub; see `./coreApi`. Tests
 * that need specific server data stub `src/lib/api` through `stubSidecarApi`
 * in `./sidecarApi`.
 */

// `lib/resourceCache` outlives the components reading it on purpose, which in a
// test run means one case's server responses would be served to the next.
beforeEach(() => {
  clearResourceCache();
});

if (!("happyDOM" in globalThis)) {
  GlobalRegistrator.register();
}

mock.module("@tauri-apps/api/core", () => ({ invoke: nativeInvoke }));

mock.module("@tauri-apps/api/event", () => ({
  // No events fire in tests; return a no-op unlisten.
  listen: async () => () => {},
}));

mock.module("@tauri-apps/plugin-opener", () => ({
  openUrl: async () => {},
  revealItemInDir: async () => {},
}));

// After the Tauri stubs: `core()` answers through the `invoke` stub above.
await import("./coreApi");

// Registered here rather than by the suites that stub them: since Bun 1.5, a
// `mock.module` no longer reaches a module that imported the real one earlier
// in the run, and a suite importing `ReviewWorkspaceView` loads every review
// tab. Whichever such suite ran first would leave the tabs calling the real
// clients, past any stub a later suite set.
await import("./sidecarApi");
await import("./reviewWorkspacesApi");
await import("./reviewCommentsApi");

mock.module("@tauri-apps/plugin-notification", () => notificationPlugin);

// Monaco needs a real browser. In happy-dom it loads, but its page-wide click
// and key listeners outlive the suite that opened an editor and throw in later
// ones. Failing the load shows the editor's error state instead.
mock.module("../components/review/editor/runtime", () => {
  throw new Error("Monaco doesn't run in tests");
});
