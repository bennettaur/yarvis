import { describe, expect, it } from "bun:test";
import { contextLabel, contextPercent, type LiveSession, sessionStatus } from "./liveSessions";

const SESSION: LiveSession = {
  workspaceId: "w1",
  workspaceName: "alpha",
  sessionKey: "ws-claude:w1",
  claudeSessionId: "s1",
  blocked: false,
  work: "testing",
  lastAction: null,
  model: null,
  contextTokens: 84_200,
  contextWindow: 200_000,
  subagents: [],
};

describe("live session labels", () => {
  it("shows context use against the window, and only tokens without one", () => {
    expect(contextLabel(SESSION)).toBe("84k of 200k tokens (42%)");
    expect(contextLabel({ ...SESSION, contextWindow: null })).toBe("84k tokens");
    expect(contextLabel({ ...SESSION, contextTokens: 900, contextWindow: null })).toBe(
      "900 tokens",
    );
  });

  it("shows nothing for context use that isn't known", () => {
    expect(contextLabel({ ...SESSION, contextTokens: null })).toBeNull();
    expect(contextPercent({ ...SESSION, contextTokens: null })).toBeNull();
  });

  it("never reads over full", () => {
    expect(contextPercent({ ...SESSION, contextTokens: 300_000 })).toBe(100);
  });

  it("puts a permission prompt before the kind of work, and doesn't guess at missing work", () => {
    expect(sessionStatus(SESSION)).toBe("🧪 testing");
    expect(sessionStatus({ ...SESSION, blocked: true })).toBe("✋ waiting for permission");
    expect(sessionStatus({ ...SESSION, work: null })).toBe("No activity reported yet");
  });
});
