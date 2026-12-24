import { describe, expect, it } from "bun:test";
import type { CcSession } from "./cc";
import { ccSessionRows, ccSessionTitle } from "./ccSessions";

const session = (over: Partial<CcSession>): CcSession => ({
  id: null,
  title: null,
  firstPrompt: null,
  lastPrompt: null,
  messageCount: 0,
  cwd: null,
  gitBranch: null,
  startedAt: null,
  updatedAt: null,
  ...over,
});

const keys = (sessions: CcSession[], query?: string) =>
  ccSessionRows(sessions, query).map((row) => row.key);

describe("ccSessionRows", () => {
  it("keys rows by session id, so a reload keeps them", () => {
    const a = session({ id: "a" });
    const b = session({ id: "b" });
    expect(keys([a, b])).toEqual(["a", "b"]);
    expect(keys([session({ id: "new" }), a, b])).toEqual(["new", "a", "b"]);
  });

  it("gives a session with no id a distinct row", () => {
    const rows = keys([session({ title: "x" }), session({ id: "a" }), session({ title: "y" })]);
    expect(new Set(rows).size).toBe(3);
  });

  it("searches the title, prompts, branch and directory", () => {
    const sessions = [
      session({ id: "a", title: "Fix the login bug", gitBranch: "main" }),
      session({
        id: "b",
        firstPrompt: "Write docs",
        lastPrompt: "ship it",
        cwd: "/Users/me/dev/app",
      }),
    ];
    expect(keys(sessions, "LOGIN")).toEqual(["a"]);
    expect(keys(sessions, "ship")).toEqual(["b"]);
    expect(keys(sessions, "dev/app docs")).toEqual(["b"]);
    expect(keys(sessions, "main")).toEqual(["a"]);
    expect(keys(sessions, "nope")).toEqual([]);
  });
});

describe("ccSessionTitle", () => {
  it("falls back from the title to the first prompt, then the id", () => {
    expect(ccSessionTitle(session({ id: "a", title: "T", firstPrompt: "P" }))).toBe("T");
    expect(ccSessionTitle(session({ id: "a", firstPrompt: "p".repeat(80) }))).toBe("p".repeat(70));
    expect(ccSessionTitle(session({ id: "a" }))).toBe("a");
  });
});
