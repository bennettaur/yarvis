import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { cacheKey, type Machine, uncoveredInputs } from "./e2e-server-cache.ts";

const MACHINE: Machine = { rustc: "rustc 1.95.0", imageOs: "ubuntu24", arch: "X64" };
const FILES = [
  "server/src/main.rs",
  ".cargo/config.toml",
  ".github/workflows/ci.yml",
  "docs/server.md",
  "src/App.tsx",
];

describe("cacheKey", () => {
  let root: string;
  let original: string;

  const git = (...args: string[]) =>
    execFileSync(
      "git",
      [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "-c",
        "commit.gpgsign=false",
        ...args,
      ],
      { cwd: root, stdio: "pipe" },
    );
  const put = (path: string, text: string) => {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), text);
  };
  /** The key with `change` committed; the next call starts from the original again. */
  const keyAfter = (change: () => void) => {
    git("reset", "-q", "--hard", original);
    change();
    git("add", "-A");
    git("commit", "-q", "--allow-empty", "-m", "change");
    return cacheKey(root, MACHINE);
  };

  const inherited = { ...process.env };

  beforeAll(() => {
    // A git hook sets these, and they would point every call here at the real repo.
    for (const name of ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"]) delete process.env[name];
    root = mkdtempSync(join(tmpdir(), "e2e-server-cache-"));
    git("init", "-q");
    for (const file of FILES) put(file, "one");
    git("add", "-A");
    git("commit", "-q", "-m", "original");
    original = git("rev-parse", "HEAD").toString().trim();
  });
  afterAll(() => {
    rmSync(root, { recursive: true, force: true });
    Object.assign(process.env, inherited);
  });

  it("stays the same when nothing the server is built from changed", () => {
    const before = keyAfter(() => {});
    expect(keyAfter(() => put("src/App.tsx", "two"))).toBe(before);
    expect(keyAfter(() => put("docs/server.md", "two"))).toBe(before);
  });

  it.each(["server/src/main.rs", ".cargo/config.toml", ".github/workflows/ci.yml"])(
    "changes with the content of %s",
    (file) => {
      expect(keyAfter(() => put(file, "two"))).not.toBe(keyAfter(() => {}));
    },
  );

  it("changes when a file is renamed, added or removed", () => {
    const before = keyAfter(() => {});
    const rename = () =>
      renameSync(join(root, "server/src/main.rs"), join(root, "server/src/lib.rs"));
    expect(keyAfter(rename)).not.toBe(before);
    expect(keyAfter(() => put("docs/new.md", "one"))).not.toBe(before);
    expect(keyAfter(() => rmSync(join(root, "docs/server.md")))).not.toBe(before);
  });

  it("ignores a target folder restored before it runs", () => {
    const before = keyAfter(() => {});
    put("server/target/debug/yarvis-server", "binary");
    expect(cacheKey(root, MACHINE)).toBe(before);
  });

  it("changes with the toolchain, the runner image and the architecture", () => {
    const keys = [
      MACHINE,
      { ...MACHINE, rustc: "rustc 1.96.0" },
      { ...MACHINE, imageOs: "ubuntu26" },
      { ...MACHINE, arch: "ARM64" },
    ].map((machine) => cacheKey(root, machine));
    expect(new Set(keys).size).toBe(4);
  });
});

describe("uncoveredInputs", () => {
  it("names only the files outside the key", () => {
    const depInfo =
      "/re po/server/target/debug/yarvis-server: /re\\ po/server/src/main.rs /re\\ po/docs/server.md /re\\ po/assets/a\\ b.txt /re\\ po/docs-old/x.md\n";
    expect(uncoveredInputs(depInfo, "/re po")).toEqual(["assets/a b.txt", "docs-old/x.md"]);
  });

  it("refuses a list with no inputs", () => {
    for (const depInfo of ["", "/repo/server/target/debug/yarvis-server: \n"]) {
      expect(() => uncoveredInputs(depInfo, "/repo")).toThrow("lists no inputs");
    }
  });
});

describe("the e2e job", () => {
  interface Step {
    uses?: string;
    if?: string;
  }
  const workflow = Bun.YAML.parse(
    readFileSync(join(import.meta.dirname, "../.github/workflows/ci.yml"), "utf8"),
  ) as { jobs: { e2e: { steps: Step[] } } };
  const cacheSteps = workflow.jobs.e2e.steps.filter((s) => s.uses?.startsWith("actions/cache"));

  it("saves the server only from main", () => {
    // Plain actions/cache would save from a pull request too.
    expect(cacheSteps.map((s) => s.uses?.split("@")[0])).toEqual([
      "actions/cache/restore",
      "actions/cache/save",
    ]);
    expect(cacheSteps[1].if).toContain("github.ref == 'refs/heads/main' &&");
  });
});
