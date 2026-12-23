import { describe, expect, it } from "bun:test";
import { join } from "node:path";
import {
  ALWAYS_RUN,
  type Change,
  featureNamedBy,
  nextestFilter,
  readServerTree,
  type Selection,
  SHARED_FEATURES,
  selectServerTests,
  serverTree,
} from "./affected-server-tests.ts";

const SERVER = "server/crates/yarvis-server";
const MODULES = ["alarms", "chat", "chat_tools", "digest", "jobs", "merge_queue", "todos", "web"];

const tree = serverTree(
  new Map([
    [
      `${SERVER}/src/features/mod.rs`,
      `.nest("/todos", todos::router())
       .nest(
           "/calendar",
           alarms::calendar_router(),
       )
       .nest("/notes", notes::ingest_router())`,
    ],
    [`${SERVER}/src/lib.rs`, "pub notebook: features::notes::State,"],
    [`${SERVER}/src/features/alarms.rs`, "state.notebook.add();"],
    [`${SERVER}/src/features/chat/mod.rs`, "use super::web::fetch;"],
    [`${SERVER}/src/features/digest/mod.rs`, "use crate::features::{chat::{Turn, web}, todos};"],
    [`${SERVER}/src/features/jobs/registry.rs`, "use crate::features::*;\nalarms::jobs();"],
    [`${SERVER}/src/features/notes.rs`, ""],
    [`${SERVER}/src/features/orphan/mod.rs`, ""],
    [`${SERVER}/src/features/todos.rs`, ""],
    [`${SERVER}/src/features/web/mod.rs`, ""],
    [`${SERVER}/tests/app/main.rs`, `mod common;\n${MODULES.map((m) => `mod ${m};`).join("\n")}`],
    [`${SERVER}/tests/app/alarms.rs`, "yarvis_server::features::web::fetch();"],
    [`${SERVER}/tests/app/chat.rs`, `#[path = "todos/fixture.rs"]\nmod fixture;`],
    [`${SERVER}/tests/app/chat_tools.rs`, "use crate::digest::Fake;"],
    [`${SERVER}/tests/app/digest.rs`, "use super::todos::seed;"],
    [`${SERVER}/tests/app/jobs.rs`, `post("/ingest/notes/new");`],
    [`${SERVER}/tests/app/todos.rs`, `api.get("/api/calendar/today"); "tests/fixtures/x.json"`],
    [`${SERVER}/tests/app/web.rs`, `api.get("/api/todos-archive");`],
  ]),
);

function changed(...paths: string[]): Change[] {
  return paths.map((path) => ({ path, deleted: false }));
}

/** What was selected beyond the modules that always run. */
function traced(selection: Selection): string[] {
  if (selection.kind !== "modules") throw new Error(`expected modules, got ${selection.kind}`);
  return [...selection.modules]
    .filter(([, why]) => !why.startsWith("always"))
    .map(([module]) => module)
    .sort();
}

function select(path: string, of = tree): string[] {
  return traced(selectServerTests(of, changed(path)));
}

describe("selectServerTests", () => {
  it("runs a feature's tests, its direct users' and those that call it", () => {
    // chat uses web, and the alarms tests call it. digest only uses chat.
    expect(select(`${SERVER}/src/features/web/mod.rs`)).toEqual([
      "alarms",
      "chat",
      "chat_tools",
      "web",
    ]);
  });

  it("finds a feature named inside a grouped import", () => {
    expect(select(`${SERVER}/src/features/todos.rs`)).toEqual(["digest", "todos"]);
  });

  it("finds a feature used after a glob import, and tests that call its routes", () => {
    // jobs has the glob, and the todos tests call /api/calendar.
    expect(select(`${SERVER}/src/features/alarms.rs`)).toEqual(["alarms", "jobs", "todos"]);
  });

  it("finds a feature used through its AppState field, and tests that call its /ingest route", () => {
    // alarms reads the field, and the jobs tests call /ingest/notes.
    expect(select(`${SERVER}/src/features/notes.rs`)).toEqual(["alarms", "jobs"]);
  });

  it("counts a prompt or fixture in a feature's folder as the feature", () => {
    expect(select(`${SERVER}/src/features/chat/prompts/system.md`)).toEqual([
      "chat",
      "chat_tools",
      "digest",
    ]);
  });

  it("runs a changed test module and the modules that share its code", () => {
    // digest uses todos, chat_tools uses digest, and chat includes the file.
    expect(select(`${SERVER}/tests/app/todos/fixture.rs`)).toEqual([
      "chat",
      "chat_tools",
      "digest",
      "todos",
    ]);
  });

  it("runs the readers of a changed test fixture", () => {
    expect(select(`${SERVER}/tests/fixtures/x.json`)).toEqual(["todos"]);
  });

  it("adds nothing for tests outside the app binary, which always run", () => {
    expect(select(`${SERVER}/tests/vault.rs`)).toEqual([]);
    expect(select("server/crates/yarvis-git/tests/git.rs")).toEqual([]);
  });

  it("always runs the safety modules and those named after no feature", () => {
    const selection = selectServerTests(tree, changed(`${SERVER}/src/features/alarms.rs`));
    if (selection.kind !== "modules") throw new Error("expected modules");
    expect([...selection.modules.keys()]).toEqual(
      expect.arrayContaining([...Object.keys(ALWAYS_RUN), "merge_queue"]),
    );
  });

  it("runs nothing when the server didn't change", () => {
    const docs = changed("docs/features/todos.md", "src/App.tsx");
    expect(selectServerTests(tree, docs)).toEqual({ kind: "none" });
  });

  const fullRuns = {
    "shared code": `${SERVER}/src/settings.rs`,
    "a feature every route relies on": `${SERVER}/src/features/scopes.rs`,
    "the feature list": `${SERVER}/src/features/mod.rs`,
    "an app migration": "server/crates/yarvis-db/migrations/0200_x.sql",
    "a server migration": `${SERVER}/migrations/0006_x.sql`,
    "another crate": "server/crates/yarvis-forge/src/github.rs",
    "a test helper": `${SERVER}/tests/common/mod.rs`,
    "the lockfile": "server/Cargo.lock",
    "nextest's config": "server/.config/nextest.toml",
    "the workflow": ".github/workflows/ci.yml",
    "the selection itself": "scripts/affected-server-tests.ts",
    "a path it doesn't know": "server/new-tool/run.sh",
    "a loose file among the features": `${SERVER}/src/features/omni_prompt.md`,
    "a test file no module claims": `${SERVER}/tests/app/stray.rs`,
    "a feature that no test covers": `${SERVER}/src/features/orphan/mod.rs`,
    "only the list of test modules": `${SERVER}/tests/app/main.rs`,
  };
  for (const [what, path] of Object.entries(fullRuns)) {
    it(`runs everything for ${what}`, () => {
      // Beside a change that can be traced, except where it has to be alone.
      const beside = path.endsWith("main.rs") ? [] : [`${SERVER}/src/features/todos.rs`];
      expect(selectServerTests(tree, changed(...beside, path)).kind).toBe("full");
    });
  }

  it("runs everything for a deleted file", () => {
    const path = `${SERVER}/src/features/todos.rs`;
    expect(selectServerTests(tree, [{ path, deleted: true }]).kind).toBe("full");
  });
});

describe("nextestFilter", () => {
  it("narrows only the app binary", () => {
    expect(nextestFilter(["web", "chat"])).toBe(
      "not binary_id(yarvis-server::app) or test(/^(chat|web)::/)",
    );
  });
});

describe("the real server", () => {
  const real = readServerTree(join(import.meta.dir, ".."));

  it("names only test modules that exist in ALWAYS_RUN", () => {
    expect(Object.keys(ALWAYS_RUN).filter((module) => !real.modules.has(module))).toEqual([]);
  });

  // Name a new module after its feature, or add it to ALWAYS_RUN.
  it("ties every test module to a feature or ALWAYS_RUN", () => {
    const loose = [...real.modules.keys()].filter(
      (module) => !featureNamedBy(module, real) && !(module in ALWAYS_RUN),
    );
    expect(loose).toEqual([]);
  });

  it("finds the source of every test module", () => {
    expect([...real.modules].filter(([, text]) => !text).map(([module]) => module)).toEqual([]);
  });

  // A feature listed here runs the full suite on every change. Add a
  // tests/app module named after it, or list it in SHARED_FEATURES.
  it("selects tests for every feature that isn't shared", () => {
    const untested = [...real.features.keys()].filter(
      (feature) =>
        !SHARED_FEATURES.includes(feature) &&
        selectServerTests(real, changed(`${SERVER}/src/features/${feature}/mod.rs`)).kind !==
          "modules",
    );
    expect(untested).toEqual([]);
  });

  it("names only features that exist in SHARED_FEATURES", () => {
    expect(SHARED_FEATURES.filter((feature) => !real.features.has(feature))).toEqual([]);
  });

  // Links that are easy to miss: a glob import, an AppState field and an
  // /ingest route.
  it("finds uses that no plain import shows", () => {
    expect(select(`${SERVER}/src/features/digest/mod.rs`, real)).toContain("jobs");
    expect(select(`${SERVER}/src/features/heads_down/mod.rs`, real)).toContain("workspaces_poller");
    const activity = selectServerTests(real, changed(`${SERVER}/src/features/activity/mod.rs`));
    expect(activity.kind === "modules" && [...activity.modules.keys()]).toContain(
      "attention_ingest",
    );
  });
});
