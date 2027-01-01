import { describe, expect, it } from "bun:test";
import { locatePastedPath, type RepoWorktree } from "./pastedPath";

const at = (repoId: string, path: string, primary = true): RepoWorktree => ({
  repoId,
  worktree: { path, branch: "b", primary },
});
const WEB = at("r1", "/ws/web");
const STACKED = at("r1", "/ws/web-api", false);
const NESTED = at("r1", "/ws/web/.claude/worktrees/x", false);
const SERVER = at("r2", "/ws/server");
const ALL = [WEB, STACKED, NESTED, SERVER];

const locate = (pasted: string, files: string[] = [], viewed = WEB) => {
  const found = locatePastedPath(pasted, ALL, viewed, files);
  return found && [found.worktree.path, found.path];
};

describe("locatePastedPath", () => {
  it("finds the worktree a full path is in", () => {
    expect(locate("/ws/server/docs/plan.md")).toEqual(["/ws/server", "docs/plan.md"]);
    // A name that only starts like another worktree's isn't inside it.
    expect(locate("/ws/web-api/plan.md")).toEqual(["/ws/web-api", "plan.md"]);
    expect(locate("/ws/web/.claude/worktrees/x/plan.md")).toEqual([
      "/ws/web/.claude/worktrees/x",
      "plan.md",
    ]);
  });

  it("reads a relative path from the worktree on screen, or from the workspace folder", () => {
    expect(locate("docs/plan.md")).toEqual(["/ws/web", "docs/plan.md"]);
    expect(locate("./docs/plan.md")).toEqual(["/ws/web", "docs/plan.md"]);
    expect(locate("docs/plan.md", [], STACKED)).toEqual(["/ws/web-api", "docs/plan.md"]);
    expect(locate("server/docs/plan.md")).toEqual(["/ws/server", "docs/plan.md"]);
  });

  it("places a relative path in a nested worktree only by its whole path", () => {
    expect(locate("x/plan.md")).toEqual(["/ws/web", "x/plan.md"]);
    expect(locate("web/.claude/worktrees/x/plan.md")).toEqual([
      "/ws/web/.claude/worktrees/x",
      "plan.md",
    ]);
  });

  it("prefers a listed file when a repo holds a folder named like a worktree", () => {
    expect(locate("web/plan.md", ["web/plan.md"])).toEqual(["/ws/web", "web/plan.md"]);
    expect(locate("web/plan.md")).toEqual(["/ws/web", "plan.md"]);
  });

  it("drops the spaces, quotes and backticks a path was copied with", () => {
    expect(locate(" `docs/my plan.md` ")).toEqual(["/ws/web", "docs/my plan.md"]);
    expect(locate("'/ws/server/a.md'\n")).toEqual(["/ws/server", "a.md"]);
    expect(locate("` docs/a.md `")).toEqual(["/ws/web", "docs/a.md"]);
  });

  it("keeps quotes that are part of the name", () => {
    expect(locate("docs/'draft'")).toEqual(["/ws/web", "docs/'draft'"]);
    expect(locate("'a'.md")).toEqual(["/ws/web", "'a'.md"]);
  });

  it("finds nothing outside the worktrees", () => {
    for (const pasted of [
      "",
      "/ws/plan.md",
      "/ws/web",
      "/ws/web/",
      "/etc/hosts",
      "~/notes.md",
      "../plan.md",
      "/ws/web/../plan.md",
    ]) {
      expect(locate(pasted)).toBeNull();
    }
  });
});
