import { describe, expect, it } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import {
  fullRunTrigger,
  nextestCommand,
  parseArgs,
  parseNameStatus,
  SUITES,
} from "./affected-tests.ts";

const ROOT = join(import.meta.dir, "..");

function changed(paths: string[], deleted = false) {
  return paths.map((path) => ({ path, deleted }));
}

describe("SUITES", () => {
  it("hands bun test the same paths as the full frontend run", () => {
    const pkg = JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8"));
    expect(pkg.scripts.test).toBe(`bun test ${SUITES.frontend.roots.join(" ")}`);
  });

  it("names always-run test files that exist", () => {
    for (const suite of Object.values(SUITES)) {
      for (const file of suite.alwaysRun) {
        expect(existsSync(join(ROOT, suite.cwd, file))).toBe(true);
      }
    }
  });

  it("runs every suite in full when the selection itself changes", () => {
    for (const suite of Object.values(SUITES)) {
      expect(fullRunTrigger(suite, changed(["scripts/affected-tests.ts"]))).toBe(
        "scripts/affected-tests.ts",
      );
    }
  });
});

describe("fullRunTrigger", () => {
  it("leaves an ordinary source change to bun's import tracing", () => {
    expect(fullRunTrigger(SUITES.frontend, changed(["src/lib/chat.ts", "docs/x.md"]))).toBeNull();
  });

  it("runs everything when the lockfile changes", () => {
    expect(fullRunTrigger(SUITES.frontend, changed(["src/App.tsx", "bun.lock"]))).toBe("bun.lock");
  });

  it("matches a folder entry against anything inside it", () => {
    expect(fullRunTrigger(SUITES.frontend, changed(["src/test/setup.ts"]))).toBe(
      "src/test/setup.ts",
    );
  });

  it("matches a folder entry only inside that folder", () => {
    expect(
      fullRunTrigger(SUITES.frontend, changed(["src/testing/x.ts", "src/test-utils.ts"])),
    ).toBeNull();
  });

  it("runs everything for a deleted source file, but not a deleted test or doc", () => {
    const trigger = (path: string) => fullRunTrigger(SUITES.frontend, changed([path], true));
    expect(trigger("src/lib/chat.ts")).toBe("src/lib/chat.ts");
    expect(trigger("src/lib/chat.test.ts")).toBeNull();
    expect(trigger("server/crates/x.rs")).toBeNull();
  });

  it("matches a file entry exactly, not as a prefix", () => {
    expect(fullRunTrigger(SUITES.frontend, changed(["tsconfig.json.bak"]))).toBeNull();
  });
});

describe("parseNameStatus", () => {
  it("marks only deleted files as deleted", () => {
    expect(parseNameStatus("M\tsrc/a.ts\nA\tsrc/b c.ts\nD\tsrc/d.ts")).toEqual([
      { path: "src/a.ts", deleted: false },
      { path: "src/b c.ts", deleted: false },
      { path: "src/d.ts", deleted: true },
    ]);
  });
});

describe("parseArgs", () => {
  it("runs every suite when none is named", () => {
    expect(parseArgs([]).suites).toEqual(["frontend", "server", "tauri", "macos"]);
  });

  it("takes suites and a base in any order", () => {
    expect(parseArgs(["--base", "HEAD~1", "server"])).toEqual({
      suites: ["server"],
      all: false,
      base: "HEAD~1",
    });
  });

  it("keeps an empty base apart from none, since it means run everything", () => {
    expect(parseArgs(["--base", ""]).base).toBe("");
    expect(parseArgs([]).base).toBeUndefined();
  });

  it("takes an archive, made absolute since nextest runs in server/, and a part of it", () => {
    const options = parseArgs(["server", "--archive", "t.tar.zst", "--partition", "slice:1/3"]);
    expect(options.archive).toBe(resolve("t.tar.zst"));
    expect(options.partition).toBe("slice:1/3");
    expect(() => parseArgs(["--archive"])).toThrow("--archive needs a value");
    // An empty value would run every test in every job.
    expect(() => parseArgs(["--partition", ""])).toThrow("--partition needs a value");
  });

  it("rejects an unknown suite and a missing base", () => {
    expect(() => parseArgs(["sever"])).toThrow("usage");
    expect(() => parseArgs(["--base"])).toThrow("--base needs a git ref");
  });
});

describe("nextestCommand", () => {
  it("builds the whole workspace without an archive", () => {
    expect(nextestCommand({}).join(" ")).toBe("cargo nextest run --workspace --all-targets");
  });

  it("runs one part of an archive, unpacked over server/target", () => {
    expect(nextestCommand({ archive: "/a.tar.zst", partition: "slice:2/3" }).join(" ")).toBe(
      "cargo nextest run --archive-file /a.tar.zst --extract-to . --partition slice:2/3",
    );
  });
});
