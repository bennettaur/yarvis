#!/usr/bin/env bun
/**
 * Runs only the tests that a branch's changes can reach, or a whole suite when
 * a change can't be traced that way.
 *
 *   bun run test:affected                 # every suite the change touches
 *   bun run test:affected server          # one suite
 *   bun run test:affected --base HEAD~1   # changes since another commit
 *   bun run test:affected --all           # everything
 *
 * CI builds the server's tests once and splits the run over several jobs:
 * --archive names the nextest archive to run instead of building, and
 * --partition the part of it, such as slice:1/3.
 *
 * The base defaults to where the branch left origin/main, so commits that
 * landed on main since don't pull in their tests. A base that isn't a commit
 * git has, such as CI's empty one on a nightly run, runs everything.
 *
 * The frontend suite is `bun test --changed=<base>`. It follows each test
 * file's imports (text imports of docs included) and runs the ones that reach
 * a changed file. It can't see a change that reaches tests another way: the
 * preload, dependencies, or test config. A change to any path in a suite's
 * `fullRunOn`, or a deleted source file, runs the whole suite instead. Tests that read repo files from
 * disk or scan the source tree are in `alwaysRun`, since no import links them
 * to what they check.
 *
 * affected-server-tests.ts picks the server's tests. The Tauri app and the Mac
 * app each run whole, when their folder changed.
 *
 * CI's nightly run covers everything, which catches what this misses.
 */

import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import {
  type Change,
  nextestFilter,
  readServerTree,
  selectServerTests,
} from "./affected-server-tests.ts";

interface Suite {
  /** Directory `bun test` runs in, from the repo root. */
  cwd: string;
  /** Paths handed to `bun test`, the same ones the suite's npm script uses. */
  roots: string[];
  /** Repo-root paths whose change runs the whole suite. A trailing `/` matches a folder. */
  fullRunOn: string[];
  /** Test files, relative to `cwd`, that run on every affected run. */
  alwaysRun: string[];
}

const SHARED_FULL_RUN = [
  "package.json",
  "bun.lock",
  ".github/workflows/ci.yml",
  "scripts/affected-tests.ts",
];

export const SUITES: Record<string, Suite> = {
  frontend: {
    cwd: ".",
    roots: ["./src", "./scripts", "./demo"],
    fullRunOn: [
      ...SHARED_FULL_RUN,
      "bunfig.toml",
      "tsconfig.json",
      // The preload, and what it imports, runs before every test.
      "src/test/",
      "src/lib/resourceCache.ts",
    ],
    alwaysRun: [
      // Scan every file under src/ for stubs that leak between suites.
      "./src/test/passThrough.test.ts",
      "./src/test/sidecarApi.test.ts",
      // Read the server's yarvis-guide prompt and playbook keys from disk.
      "./src/lib/appPlace.test.ts",
      "./src/lib/repos.test.ts",
      // Walks the imports under src/ to check the lazy pages stay out of the entry chunk.
      "./src/components/shell/lazyPages.test.tsx",
      // Reads the server's copy of the omni prompt.
      "./src/omni/prompt.test.ts",
      // Reads the approval key file and the workflow that uses it.
      "./scripts/approvals/approval.test.ts",
      // Compares the server's speech package versions with uv.lock.
      "./scripts/speechPackages.test.ts",
      // Checks dependabot.yml against the repo's lockfiles and manifests.
      "./scripts/dependabot.test.ts",
      // Checks that the docs pages the demo site links to exist.
      "./demo/buildSite.test.ts",
      // Checks the server's features and test modules against the selection.
      "./scripts/affected-server-tests.test.ts",
    ],
  },
};

/** The first changed file that means the whole suite has to run, or `null`. */
export function fullRunTrigger(suite: Suite, changes: Change[]): string | null {
  const trigger = changes.find(
    ({ path: file, deleted }) =>
      suite.fullRunOn.some((path) =>
        path.endsWith("/") ? file.startsWith(path) : file === path,
      ) ||
      // Bun can't follow an import to a file that's gone.
      (deleted &&
        !/\.test\.tsx?$/.test(file) &&
        suite.roots.some((root) => file.startsWith(`${root.slice(2)}/`))),
  );
  return trigger?.path ?? null;
}

/** Suites that run whole when anything in their folder changed. */
const FOLDER_SUITES: Record<string, { cwd: string; command: string[]; platform?: string }> = {
  tauri: { cwd: "src-tauri", command: ["cargo", "test", "--all-targets"] },
  macos: { cwd: "apps/macos", command: ["scripts/test.sh"], platform: "darwin" },
};

const SUITE_NAMES = [...Object.keys(SUITES), "server", ...Object.keys(FOLDER_SUITES)];

function git(args: string[]): string {
  const result = spawnSync("git", ["-c", "core.quotePath=false", ...args], {
    encoding: "utf8",
  });
  if (result.status !== 0) {
    throw new Error(`git ${args.join(" ")} failed: ${result.stderr.trim()}`);
  }
  return result.stdout.trim();
}

/** Files that differ from `base` in the working tree, untracked ones included. */
function changesSince(base: string): Change[] {
  const tracked = git(["diff", "--name-status", "--no-renames", base]);
  const untracked = git(["ls-files", "--others", "--exclude-standard"]);
  return [
    ...parseNameStatus(tracked),
    ...untracked
      .split("\n")
      .filter(Boolean)
      .map((path) => ({ path, deleted: false })),
  ];
}

/** Reads `git diff --name-status`: a status letter, a tab, then the path. */
export function parseNameStatus(output: string): Change[] {
  return output
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      const [status, path] = line.split("\t");
      return { path, deleted: status === "D" };
    });
}

export interface Options {
  suites: string[];
  all: boolean;
  /** `undefined` when not given, which is not the same as given but empty. */
  base: string | undefined;
  /** A nextest archive of the server's tests, to run without building. */
  archive?: string;
  /** Which part of the server's tests to run, as nextest's --partition takes it. */
  partition?: string;
}

export function parseArgs(argv: string[]): Options {
  const options: Options = { suites: [], all: false, base: undefined };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--all") options.all = true;
    else if (arg === "--base") {
      options.base = argv[++i];
      if (options.base === undefined) throw new Error("--base needs a git ref");
    } else if (arg === "--archive" || arg === "--partition") {
      const value = argv[++i];
      if (!value) throw new Error(`${arg} needs a value`);
      if (arg === "--archive") options.archive = resolve(value);
      else options.partition = value;
    } else if (SUITE_NAMES.includes(arg)) options.suites.push(arg);
    else {
      throw new Error(
        `usage: affected-tests.ts [${SUITE_NAMES.join("|")}]... [--base <ref>] [--all] [--archive <file>] [--partition <part>]`,
      );
    }
  }
  if (options.suites.length === 0) options.suites = SUITE_NAMES;
  return options;
}

/** The commit to compare with, or `null` to run everything. */
function resolveBase({ all, base }: Options): string | null {
  if (all) return null;
  if (base === undefined) return git(["merge-base", "HEAD", "origin/main"]);
  const commit = spawnSync("git", ["rev-parse", "--verify", "--quiet", `${base}^{commit}`], {
    encoding: "utf8",
  });
  if (commit.status === 0) return commit.stdout.trim();
  console.info(`No commit "${base}" to compare with, so running everything.`);
  return null;
}

/** Runs a command with its output shown. True when it passed. */
function run(command: string[], cwd: string): boolean {
  const result = spawnSync(command[0], command.slice(1), { cwd, stdio: "inherit" });
  if (result.error) console.error(result.error);
  return result.status === 0;
}

function runBunSuite(name: string, base: string | null, changes: Change[]): boolean {
  const suite = SUITES[name];
  const trigger = fullRunTrigger(suite, changes);
  if (base === null || trigger) {
    console.info(`${name}: running the whole suite${trigger ? `, since ${trigger} changed` : ""}.`);
    return run([process.execPath, "test", ...suite.roots], suite.cwd);
  }
  console.info(`${name}: running the tests affected by changes since ${base.slice(0, 12)}.`);
  const affected = run([process.execPath, "test", ...suite.roots, `--changed=${base}`], suite.cwd);
  // A separate run, because bun intersects named files with --changed.
  const always = run([process.execPath, "test", ...suite.alwaysRun], suite.cwd);
  return affected && always;
}

/** The nextest command for the server's tests, run from `server/`. */
export function nextestCommand({
  archive,
  partition,
}: Pick<Options, "archive" | "partition">): string[] {
  const command = ["cargo", "nextest", "run"];
  // The tests have paths to the server binary and their fixtures compiled in,
  // so the archive is unpacked where the build left it, in server/target.
  if (archive) command.push("--archive-file", archive, "--extract-to", ".");
  else command.push("--workspace", "--all-targets");
  if (partition) command.push("--partition", partition);
  return command;
}

function runServer(base: string | null, changes: Change[], options: Options): boolean {
  const command = nextestCommand(options);
  if (process.env.CI) command.push("--profile", "ci");
  if (base === null) {
    console.info("server: running the whole suite.");
  } else {
    const tree = readServerTree(".");
    const selection = selectServerTests(tree, changes);
    if (selection.kind === "none") {
      console.info("server: no change, so nothing to run.");
      return true;
    }
    if (selection.kind === "full") {
      console.info(`server: running the whole suite, since ${selection.reason}.`);
    } else {
      const { modules } = selection;
      console.info(
        `server: running ${modules.size} of the ${tree.modules.size} modules in tests/app, and every test outside it:`,
      );
      for (const [module, why] of [...modules].sort()) console.info(`  ${module} (${why})`);
      command.push("-E", nextestFilter(modules.keys()));
    }
  }
  if (!process.env.TEST_DATABASE_URL) {
    console.error('server: set TEST_DATABASE_URL first ("Test database" in docs/development.md).');
    return false;
  }
  if (spawnSync("cargo", ["nextest", "--version"]).status !== 0) {
    console.error("server: needs cargo-nextest. Install it with `brew install cargo-nextest`.");
    return false;
  }
  return run(command, "server");
}

function runFolderSuite(name: string, base: string | null, changes: Change[]): boolean {
  const { cwd, command, platform } = FOLDER_SUITES[name];
  if (platform && platform !== process.platform) {
    console.info(`${name}: runs only on ${platform}, so skipping it.`);
    return true;
  }
  if (base !== null && !changes.some((change) => change.path.startsWith(`${cwd}/`))) {
    console.info(`${name}: no change, so nothing to run.`);
    return true;
  }
  console.info(`${name}: running the whole suite.`);
  return run(command, cwd);
}

if (import.meta.main) {
  // git paths are relative to the repo root, wherever this was started.
  process.chdir(git(["rev-parse", "--show-toplevel"]));
  const options = parseArgs(process.argv.slice(2));
  const base = resolveBase(options);
  const changes = base === null ? [] : changesSince(base);
  const runSuite = (name: string) => {
    if (name === "server") return runServer(base, changes, options);
    if (name in FOLDER_SUITES) return runFolderSuite(name, base, changes);
    return runBunSuite(name, base, changes);
  };
  // Every suite runs, even after one fails.
  const failed = options.suites.filter((name) => !runSuite(name));
  if (failed.length > 0) console.error(`Failed: ${failed.join(", ")}`);
  process.exit(failed.length > 0 ? 1 : 0);
}
