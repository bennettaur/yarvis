#!/usr/bin/env bun
/**
 * Lets the end-to-end CI job reuse a yarvis-server built by a run on main.
 *
 *   bun run scripts/e2e-server-cache.ts key                  # the cache key
 *   bun run scripts/e2e-server-cache.ts check-inputs <file>  # after a build
 *
 * `check-inputs` reads the dep-info file cargo writes beside the binary, and
 * fails when the build read a file the key doesn't cover. A change that adds
 * such a file edits `server/`, so it always gets a build and this check.
 */

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { relative, resolve } from "node:path";

/** In the key by content. ci.yml has the build command, flags and action pins. */
const BY_CONTENT = ["server", ".cargo", ".github/workflows/ci.yml"];

/**
 * In the key by file name only, since about half the changes that leave the
 * server alone edit a page. The server embeds these for the Yarvis guide's two
 * doc tools, which only a chat model can call, and the end-to-end tests set
 * none up. A test that reads a page's text needs `docs` moved to BY_CONTENT.
 * Names stay in, so removing an embedded page still fails the build.
 */
const BY_NAME = ["docs"];

export interface Machine {
  /** `rustc -vV`: the version, commit and host triple. */
  rustc: string;
  /** The runner image, such as `ubuntu24`, whose C libraries the binary links. */
  imageOs: string;
  arch: string;
}

function run(command: string, args: string[], cwd: string): string {
  const result = spawnSync(command, args, { cwd, encoding: "utf8" });
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(" ")} failed: ${result.stderr || result.error}`);
  }
  return result.stdout;
}

/** The key for the commit checked out at `root`. */
export function cacheKey(root: string, machine: Machine): string {
  const inputs = {
    // Git's tree hashes cover file names and modes, and leave out untracked
    // files, such as a target/ folder restored from a cache.
    content: BY_CONTENT.map((path) => run("git", ["rev-parse", `HEAD:${path}`], root)),
    names: run("git", ["ls-tree", "-r", "--name-only", "HEAD", "--", ...BY_NAME], root),
    ...machine,
  };
  const hash = createHash("sha256").update(JSON.stringify(inputs)).digest("hex");
  return `e2e-server-${hash}`;
}

/**
 * Files a dep-info file lists that no part of the key covers. Throws when it
 * lists none, since the check would then pass without checking anything.
 */
export function uncoveredInputs(depInfo: string, root: string): string[] {
  const inputs = depInfo
    .split("\n")
    .flatMap((line) => line.slice(line.indexOf(": ") + 2).match(/(?:\\ |\S)+/g) ?? [])
    .map((path) => relative(root, resolve(root, path.replace(/\\ /g, " "))));
  if (inputs.length === 0) throw new Error("cargo's dep-info file lists no inputs");
  const covered = [...BY_CONTENT, ...BY_NAME];
  return [...new Set(inputs)].filter(
    (file) => !covered.some((path) => file === path || file.startsWith(`${path}/`)),
  );
}

function required(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} isn't set; GitHub's runners set it`);
  return value;
}

if (import.meta.main) {
  const root = resolve(import.meta.dirname, "..");
  const [command, file] = process.argv.slice(2);
  if (command === "key") {
    const rustc = run("rustc", ["-vV"], root);
    const machine = { rustc, imageOs: required("ImageOS"), arch: required("RUNNER_ARCH") };
    process.stdout.write(`${cacheKey(root, machine)}\n`);
  } else if (command === "check-inputs" && file) {
    const uncovered = uncoveredInputs(readFileSync(file, "utf8"), root);
    if (uncovered.length > 0) {
      console.error(
        `yarvis-server is built from files the e2e cache key doesn't cover:\n${uncovered.join("\n")}\nAdd them to BY_CONTENT in scripts/e2e-server-cache.ts.`,
      );
      process.exit(1);
    }
  } else {
    console.error("usage: e2e-server-cache.ts key | check-inputs <dep-info file>");
    process.exit(2);
  }
}
