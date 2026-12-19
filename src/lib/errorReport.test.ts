import { describe, expect, it } from "bun:test";
import { buildErrorReport, describeOs, redactSecrets } from "./errorReport";

// Built at runtime so the repo holds no string a secret scanner would flag.
const githubToken = `ghp_${"a1".repeat(18)}`;
const apiKey = `sk-ant-${"x".repeat(24)}`;
const jwt = `eyJ${"h".repeat(12)}.${"p".repeat(12)}.${"s".repeat(12)}`;

describe("redactSecrets", () => {
  it.each([
    ["a GitHub token", `token is ${githubToken} here`, githubToken],
    ["a provider key", `key ${apiKey}`, apiKey],
    ["a bearer header", "Authorization: Bearer abcdefgh12345678", "abcdefgh12345678"],
    ["a JWT", `session ${jwt}`, jwt],
    ["a named secret", 'password="hunter2hunter2"', "hunter2hunter2"],
    ["a JSON field", '{"api_key": "abc123def456"}', "abc123def456"],
    ["a URL password", "https://me:s3cretpw@example.com/x", "s3cretpw"],
    ["an email address", "signed in as someone@example.com", "someone@example.com"],
    ["a home folder's user name", "/Users/someone/dev/yarvis", "someone"],
  ])("removes %s", (_, input, secret) => {
    expect(redactSecrets(input)).not.toContain(secret);
  });

  it("keeps the text around what it removes", () => {
    expect(redactSecrets("/Users/someone/dev/yarvis/src")).toBe("/Users/[user]/dev/yarvis/src");
    expect(redactSecrets("password=hunter2hunter2 next")).toBe("password=[redacted] next");
  });

  it("leaves ordinary log text alone", () => {
    const line = "2026-12-18T10:00:00Z INFO [chat] turn finished max_tokens=4096 in 812ms";
    expect(redactSecrets(line)).toBe(line);
  });

  it("leaves git remotes alone", () => {
    expect(redactSecrets("git@github.com:bennettaur/yarvis.git")).toBe(
      "git@github.com:bennettaur/yarvis.git",
    );
  });
});

describe("buildErrorReport", () => {
  const base = {
    view: "Chat",
    error: { message: "Provider returned 500", detail: "at runTurn (chat.ts:10)" },
    appVersion: "0.1.0",
    os: "Macintosh; Intel Mac OS X 10_15_7",
    logLines: ["2026-12-18T10:00:00Z ERROR [chat] provider failed"],
  };

  it("names the view, version, OS, error, detail and log", () => {
    const { title, body } = buildErrorReport(base);
    expect(title).toBe("Error report: Provider returned 500");
    for (const part of [
      "**View:** Chat",
      "**App version:** 0.1.0",
      "**OS:** Macintosh; Intel Mac OS X 10_15_7",
      "Provider returned 500",
      "at runTurn (chat.ts:10)",
      "ERROR [chat] provider failed",
    ]) {
      expect(body).toContain(part);
    }
  });

  it("redacts the title and every section", () => {
    const { title, body } = buildErrorReport({
      ...base,
      error: { message: `bad token ${githubToken}`, detail: `header Bearer ${apiKey}` },
      logLines: [`request with ${jwt}`],
    });
    for (const secret of [githubToken, apiKey, jwt]) {
      expect(title).not.toContain(secret);
      expect(body).not.toContain(secret);
    }
  });

  it("fences text holding backticks so it can't close its block early", () => {
    const { body } = buildErrorReport({ ...base, error: { message: "has ``` inside" } });
    expect(body).toContain("````\nhas ``` inside\n````");
  });

  it("says why the log is missing", () => {
    const { body } = buildErrorReport({ ...base, logLines: [], logError: "server unreachable" });
    expect(body).toContain("Couldn't read the server log: server unreachable");
  });

  it("stays under GitHub's body limit with a huge detail and long log lines", () => {
    const { body } = buildErrorReport({
      ...base,
      error: { message: "x", detail: "d".repeat(100_000) },
      logLines: Array.from({ length: 40 }, () => "l".repeat(5_000)),
    });
    expect(body.length).toBeLessThan(65_536);
  });
});

describe("describeOs", () => {
  it("takes the platform from the user agent", () => {
    expect(
      describeOs(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)",
      ),
    ).toBe("Macintosh; Intel Mac OS X 10_15_7");
  });
});
