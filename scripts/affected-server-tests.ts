/**
 * Picks which of the server's tests a change can affect.
 *
 * Nearly all the test time is in one binary, `tests/app`, which has a module
 * per feature. Only that binary is narrowed. Every other test, meaning every
 * unit test, the other crates and the auth, vault and PTY binaries, always runs.
 *
 * A changed feature (`src/features/<name>`) runs the `tests/app` modules that:
 * - are named after it (`factory_steps` for `factory`),
 * - are named after a feature that uses it directly, or
 * - use it themselves, in Rust or through its routes.
 *
 * It stops at direct users because the features depend on each other in a
 * loop: following users of users selects nearly every feature for any change.
 * The nightly full run covers what that misses. A changed file that isn't in a
 * feature or a test runs everything.
 */

import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const SERVER = "server/crates/yarvis-server/";
const FEATURES = `${SERVER}src/features/`;
const APP_TESTS = `${SERVER}tests/app/`;

/** Paths outside `server/` that decide how its tests are run. */
const SELECTION_FILES = [
  ".github/workflows/ci.yml",
  "scripts/affected-tests.ts",
  "scripts/affected-server-tests.ts",
];

/** `tests/app` modules that run on every change to the server, and why. */
export const ALWAYS_RUN: Record<string, string> = {
  // Safety checks: a change anywhere can weaken these without naming them.
  mcp_approvals: "tool approvals",
  signed_approvals: "approvals signed with a security key",
  agent_runs: "the lockdown and sandbox on headless agent runs",
  core: "secret writes and the check on which harness may start",
  factory_isolation: "locked and container builds",
  factory_container_wiring: "a container build's code never opens on the host",
  session_listener: "session routes stay off the main listener",
  // Named after no feature.
  merge_queue: "covers several features",
  provider_context: "covers several features",
  tool_families: "covers several features",
};

export interface Change {
  path: string;
  deleted: boolean;
}

export type Selection =
  | { kind: "none" }
  | { kind: "full"; reason: string }
  /** `tests/app` modules to run, each with why. */
  | { kind: "modules"; modules: Map<string, string> };

export interface ServerTree {
  /** Text of each feature's Rust files, joined, by feature name. */
  features: Map<string, string>;
  /** Text of each `tests/app` module's files, joined, by module name. */
  modules: Map<string, string>;
  /** Paths under `/api` that `features/mod.rs` hands to each feature. */
  routes: Map<string, string[]>;
}

/** Builds a tree from Rust files, by path from the repo root. */
export function serverTree(files: Map<string, string>): ServerTree {
  const features = new Map<string, string>();
  const modules = new Map<string, string>();
  const main = files.get(`${APP_TESTS}main.rs`) ?? "";
  for (const [, name] of main.matchAll(/^mod (\w+);/gm)) {
    if (name !== "common") modules.set(name, "");
  }
  for (const [path, text] of files) {
    if (path.startsWith(FEATURES) && path !== `${FEATURES}mod.rs`) {
      const name = topName(path, FEATURES);
      features.set(name, `${features.get(name) ?? ""}\n${text}`);
    } else if (path.startsWith(APP_TESTS)) {
      const module = testModuleOf(path, modules);
      if (module) modules.set(module, `${modules.get(module)}\n${text}`);
    }
  }
  const routes = new Map<string, string[]>();
  const router = files.get(`${FEATURES}mod.rs`) ?? "";
  for (const [, route, name] of router.matchAll(/\.nest\(\s*"(\/[^"]+)",\s*(\w+)::/g)) {
    routes.set(name, [...(routes.get(name) ?? []), route]);
  }
  return { features, modules, routes };
}

export function readServerTree(root: string): ServerTree {
  const files = new Map<string, string>();
  for (const folder of [FEATURES, APP_TESTS]) {
    for (const name of readdirSync(join(root, folder), { recursive: true, encoding: "utf8" })) {
      if (name.endsWith(".rs")) {
        files.set(folder + name, readFileSync(join(root, folder, name), "utf8"));
      }
    }
  }
  return serverTree(files);
}

/** The first path segment below `folder`, without `.rs`. */
function topName(path: string, folder: string): string {
  return path.slice(folder.length).split("/")[0].replace(/\.rs$/, "");
}

/** The longest of `names` that `name` equals or extends with `_`. */
function longestPrefix(name: string, names: Iterable<string>): string | null {
  let best: string | null = null;
  for (const candidate of names) {
    const matches = name === candidate || name.startsWith(`${candidate}_`);
    if (matches && candidate.length > (best?.length ?? 0)) best = candidate;
  }
  return best;
}

/** A file that `main.rs` doesn't declare belongs to the module it's named after. */
function testModuleOf(path: string, modules: Map<string, string>): string | null {
  return longestPrefix(topName(path, APP_TESTS), modules.keys());
}

/** The feature a `tests/app` module is named after. */
export function featureNamedBy(module: string, tree: ServerTree): string | null {
  return longestPrefix(module, tree.features.keys());
}

/**
 * Names that come right after one of `parents` in Rust paths:
 * `features::chat::x` and `features::{chat::x, web}`.
 */
function namesUnder(text: string, parents: string[]): Set<string> {
  const names = new Set<string>();
  const start = new RegExp(`\\b(?:${parents.join("|")})::(?:(\\w+)|\\{)`, "g");
  for (const match of text.matchAll(start)) {
    if (match[1]) {
      names.add(match[1]);
      continue;
    }
    let depth = 1;
    let atStart = true;
    for (let i = match.index + match[0].length; i < text.length && depth > 0; i++) {
      const char = text[i];
      if (char === "{") depth++;
      else if (char === "}") depth--;
      else if (char === "," && depth === 1) atStart = true;
      else if (atStart && /\w/.test(char)) {
        names.add(/^\w+/.exec(text.slice(i))?.[0] ?? "");
        atStart = false;
      }
    }
  }
  return names;
}

/** The modules a changed feature can affect. */
function modulesForFeature(feature: string, tree: ServerTree): Map<string, string> {
  const users = new Set<string>();
  for (const [name, text] of tree.features) {
    // Features reach each other through `super::` as well.
    if (name !== feature && namesUnder(text, ["features", "super"]).has(feature)) users.add(name);
  }
  const routes = (tree.routes.get(feature) ?? []).map(
    (route) => new RegExp(`/api${route}(?![\\w-])`),
  );
  const selected = new Map<string, string>();
  for (const [module, text] of tree.modules) {
    const named = featureNamedBy(module, tree);
    if (named === feature) selected.set(module, `tests ${feature}`);
    else if (named && users.has(named)) selected.set(module, `${named} uses ${feature}`);
    else if (namesUnder(text, ["features"]).has(feature) || routes.some((r) => r.test(text))) {
      selected.set(module, `calls ${feature}`);
    }
  }
  return selected;
}

/** The module a changed test file is in, and every module that shares its code. */
function modulesForTestFile(path: string, module: string, tree: ServerTree): Map<string, string> {
  const selected = new Map([[module, "its tests changed"]]);
  // A `#[path = "..."]` pulls one module's file into another.
  const file = `"${path.slice(APP_TESTS.length)}"`;
  for (const [name, text] of tree.modules) {
    if (text.includes(file) && !selected.has(name)) selected.set(name, `includes ${file}`);
  }
  // A Map's iterator also visits entries added while it runs.
  for (const [changed] of selected) {
    for (const [name, text] of tree.modules) {
      if (!selected.has(name) && namesUnder(text, ["crate", "super"]).has(changed)) {
        selected.set(name, `uses ${changed}'s helpers`);
      }
    }
  }
  return selected;
}

/**
 * The modules one changed file can affect, or `null` when that can't be told.
 * An empty map means the tests that always run cover it.
 */
function modulesForFile(path: string, tree: ServerTree): Map<string, string> | null {
  if (path.startsWith(FEATURES)) {
    const feature = topName(path, FEATURES);
    if (!tree.features.has(feature)) return null;
    const selected = modulesForFeature(feature, tree);
    return selected.size > 0 ? selected : null;
  }
  if (path.startsWith(APP_TESTS)) {
    const module = testModuleOf(path, tree.modules);
    return module ? modulesForTestFile(path, module, tree) : null;
  }
  if (path.startsWith(`${SERVER}tests/fixtures/`)) {
    const readers = [...tree.modules].filter(([, text]) => text.includes("fixtures"));
    return new Map(readers.map(([module]) => [module, "reads tests/fixtures"]));
  }
  // The server's other test binaries, and every other crate's tests.
  const alwaysRunTests = [/^server\/crates\/yarvis-server\/tests\/\w+\.rs$/];
  if (!path.startsWith(SERVER)) alwaysRunTests.push(/^server\/crates\/[\w-]+\/tests\//);
  return alwaysRunTests.some((tests) => tests.test(path)) ? new Map() : null;
}

export function selectServerTests(tree: ServerTree, changes: Change[]): Selection {
  const selection = changes.find((c) => SELECTION_FILES.includes(c.path));
  if (selection) return { kind: "full", reason: `${selection.path} changed` };

  const inServer = changes.filter((c) => c.path.startsWith("server/"));
  if (inServer.length === 0) return { kind: "none" };
  const deleted = inServer.find((c) => c.deleted);
  if (deleted) return { kind: "full", reason: `${deleted.path} was deleted or renamed` };

  // main.rs only lists the modules, so a new module's own file is what counts.
  const traced = inServer.filter((c) => c.path !== `${APP_TESTS}main.rs`);
  if (traced.length === 0) return { kind: "full", reason: "only tests/app/main.rs changed" };

  const modules = new Map(Object.entries(ALWAYS_RUN).map(([m, why]) => [m, `always: ${why}`]));
  for (const module of tree.modules.keys()) {
    if (!modules.has(module) && !featureNamedBy(module, tree)) {
      modules.set(module, "always: named after no feature");
    }
  }
  for (const { path } of traced) {
    const affected = modulesForFile(path, tree);
    if (!affected) return { kind: "full", reason: `${path} can affect any test` };
    for (const [module, why] of affected) if (!modules.has(module)) modules.set(module, why);
  }
  return { kind: "modules", modules };
}

/** The nextest filter for a selection of `tests/app` modules. */
export function nextestFilter(modules: Iterable<string>): string {
  return `not binary_id(yarvis-server::app) or test(/^(${[...modules].sort().join("|")})::/)`;
}
