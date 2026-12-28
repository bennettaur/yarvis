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
    ["a prefixed env variable", "OPENAI_API_KEY=abcdef123456", "abcdef123456"],
    ["a prefixed token variable", "GITHUB_TOKEN: abcdef123456", "abcdef123456"],
    [
      "a query-string signature",
      "https://x.blob.core.windows.net/c?sv=1&sig=abcDEF123%2B",
      "abcDEF123",
    ],
    ["a cookie header", "Cookie: session=abc123def456", "abc123def456"],
    [
      "a private key",
      "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
      "MIIEpAIBAAKCAQEA",
    ],
    ["a password in a URL with a long scheme", `${"a".repeat(500)}://me:s3cretpw@host`, "s3cretpw"],
    ["a URL password after another URL's", "a://b:c@d://me:s3cretpw@host", "s3cretpw"],
    ["a dashed secret name", "x-amz-api-key: abc123def456", "abc123def456"],
    ["a secret name mixing dashes and underscores", "my-app_token=abc123def456", "abc123def456"],
    ["an email address after punctuation", "...-someone@example.com", "someone@example.com"],
    ["a dotted email address", "first.last+tag@mail.example.com", "first.last"],
    ["an email address joined to another", "a@b.com-someone@example.org", "someone@example.org"],
    ["an email address after an @", "x@someone@example.com", "someone@example.com"],
    [
      "a private key cut off before its end",
      "-----BEGIN PRIVATE KEY-----\nMIIEpA\nIBAAKC",
      "IBAAKC",
    ],
    [
      "a cut off private key given as a value",
      "password=-----BEGIN RSA PRIVATE KEY-----\nMIIEpA",
      "MIIEpA",
    ],
    ["an email address ending in git", "foo.git@example.com", "foo.git@"],
    ["an email address with an accent", "andr\u00e9.git@example.com", "example.com"],
    ["an email address with a combining accent", "andre\u0301.git@example.com", "example.com"],
    [
      "each of two private keys with no start",
      "MIIEpA\n-----END PRIVATE KEY-----\nIBAAKC\n-----END PRIVATE KEY-----",
      "IBAAKC",
    ],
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

  it("keeps the text after a private key that ends", () => {
    const key = "-----BEGIN PRIVATE KEY-----\nMIIEpA\n-----END PRIVATE KEY-----";
    expect(redactSecrets(`a ${key} b ${key} c`)).toBe(
      "a [redacted private key] b [redacted private key] c",
    );
  });

  it("removes a huge private key with no end, and many starts", () => {
    const started = performance.now();
    expect(redactSecrets(`a -----BEGIN PRIVATE KEY-----${"MIIE\n".repeat(200_000)}`)).toBe(
      "a [redacted private key]",
    );
    expect(redactSecrets("-----BEGIN PRIVATE KEY-----".repeat(4_000))).toBe(
      "[redacted private key]",
    );
    expect(performance.now() - started).toBeLessThan(1_000);
  });

  it.each([
    "api-key",
    "apiKey",
    "access_token",
    "accessToken",
    "refresh_token",
    "refreshToken",
    "id_token",
    "idToken",
    "secret_access_key",
    "secretAccessKey",
    "client_secret",
    "clientSecret",
  ])("removes the value of %s", (name) => {
    expect(redactSecrets(`${name}=abc123def456`)).toBe(`${name}=[redacted]`);
  });

  it("keeps the text a JWT is joined to", () => {
    expect(redactSecrets(`id-${jwt} next`)).toBe("id-[redacted] next");
  });

  it("leaves git remotes alone", () => {
    expect(redactSecrets("-git@github.com:me/x")).toBe("-git@github.com:me/x");
    expect(redactSecrets("git@github.com:bennettaur/yarvis.git")).toBe(
      "git@github.com:bennettaur/yarvis.git",
    );
  });
});

describe("redactSecrets on a huge text with no spaces", () => {
  const secrets = `${githubToken} https://me:s3cretpw@example.com x-api_key=abc123def456 someone@example.com`;
  it.each(["d", "a-", "a_", "a.", "a+", "a@", "Ab9_-"])(
    "removes secrets after a run of %s",
    (part) => {
      const run = part.repeat(Math.floor(100_000 / part.length));
      const started = performance.now();
      const out = redactSecrets(`${run} ${secrets}`);
      expect(performance.now() - started).toBeLessThan(1_000);
      for (const secret of [githubToken, "s3cretpw", "abc123def456", "someone@"]) {
        expect(out).not.toContain(secret);
      }
    },
  );

  // Four times longer, so a pattern that rescans the run passes the time limit.
  it.each(["-eyJ", "eyJaaaaaaaa-", "a.aaaaaaaa."])("removes a JWT after a run of %s", (part) => {
    const run = part.repeat(400_000 / part.length);
    const started = performance.now();
    const out = redactSecrets(`${run} ${jwt}`);
    expect(performance.now() - started).toBeLessThan(1_000);
    expect(out).not.toContain(jwt);
  });

  // Long enough that the engine gives up on a repeated group.
  it("removes a named secret after a name with very many parts", () => {
    expect(redactSecrets(`${"a_".repeat(3_000_000)} token=abc123def456`)).not.toContain(
      "abc123def456",
    );
  });

  it.each([
    ["a URL password", "://me:s3cretpw@host", "s3cretpw"],
    ["a named secret", "-api_key=abc123def456", "abc123def456"],
    ["an email address", ".someone@example.com", "someone@"],
  ])("removes %s joined to the end of the run", (_, tail, secret) => {
    expect(redactSecrets("a-b.".repeat(25_000) + tail)).not.toContain(secret);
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

  it("removes a private key split over log lines, and keeps the lines after it", () => {
    const { body } = buildErrorReport({
      ...base,
      logLines: [
        "before -----BEGIN RSA PRIVATE KEY-----",
        "MIIEpA",
        "IBAAKC",
        "-----END RSA PRIVATE KEY----- after",
        "next line",
      ],
    });
    expect(body).not.toContain("MIIEpA");
    expect(body).not.toContain("IBAAKC");
    expect(body).toContain("before [redacted private key]");
    expect(body).toContain("[redacted private key] after\nnext line");
  });

  it("removes a private key whose start is older than the log lines", () => {
    const { body } = buildErrorReport({
      ...base,
      error: { message: "kept message", detail: "kept detail" },
      logLines: ["MIIEpA", "-----END PRIVATE KEY----- after", "next line"],
    });
    expect(body).not.toContain("MIIEpA");
    expect(body).toContain(
      "```\n[redacted private key]\n[redacted private key] after\nnext line\n```",
    );
    expect(body).toContain("kept message");
    expect(body).toContain("kept detail");
  });

  it("removes a private key whose start is missing from the message or details", () => {
    const { title, body } = buildErrorReport({
      ...base,
      error: {
        message: "MIIEpA\n-----END PRIVATE KEY----- kept message",
        detail: "IBAAKC\n-----END PRIVATE KEY----- kept detail",
      },
    });
    expect(title).toBe("Error report: [redacted private key] kept message");
    for (const part of ["MIIEpA", "IBAAKC"]) expect(body).not.toContain(part);
    expect(body).toContain("[redacted private key] kept detail");
  });

  it("removes a private key cut off in the message or running into the log", () => {
    const { title, body } = buildErrorReport({
      ...base,
      error: { message: "bad key -----BEGIN PRIVATE KEY-----MIIEpA", detail: "IBAAKC" },
      logLines: ["AQEAxy"],
    });
    expect(title).toBe("Error report: bad key [redacted private key]");
    for (const part of ["MIIEpA", "IBAAKC", "AQEAxy"]) expect(body).not.toContain(part);
    expect(body).toContain("Filed from Yarvis's Report this error.");
  });

  it("fences text holding backticks so it can't close its block early", () => {
    const { body } = buildErrorReport({ ...base, error: { message: "has ``` inside" } });
    expect(body).toContain("````\nhas ``` inside\n````");
  });

  it("leaves no start of a token the title cut through", () => {
    const message = `${"x".repeat(80)} ${githubToken}`;
    const { title } = buildErrorReport({ ...base, error: { message } });
    expect(title).not.toContain("ghp_");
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
