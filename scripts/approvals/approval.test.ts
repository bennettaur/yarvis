import { describe, expect, it } from "bun:test";
import { createHash, generateKeyPairSync, type KeyObject, sign } from "node:crypto";
import { readFileSync } from "node:fs";
// Written by a server test, so it is exactly what Yarvis posts.
import fixture from "../../server/crates/yarvis-server/tests/fixtures/signed_approval.json";
import { APPROVAL_MARKER, type ApprovalKey, checkApproval, parseKeys } from "./approval.ts";
import { type CommentEvent, decide } from "./check.ts";

const HEAD = "a".repeat(40);
const EXPIRES = "2027-01-15T08:00:00Z";
const ORIGIN = "http://localhost:7878";
const POSTED = {
  repo: "acme/widget",
  pr: 5,
  defaultBranch: "main",
  createdAt: "2027-01-15T07:58:10Z",
};
const STATEMENT = {
  v: 1,
  type: "yarvis.pr-approval",
  repo: "acme/widget",
  pr: 5,
  head: HEAD,
  base: "main",
  action: "approve_and_merge",
  nonce: "n",
  expires: EXPIRES,
};

const sha256 = (data: string | Buffer) => createHash("sha256").update(data).digest();

function newKey(id: string): { key: ApprovalKey; privateKey: KeyObject } {
  const { publicKey, privateKey } = generateKeyPairSync("ec", { namedCurve: "P-256" });
  const key = {
    name: id,
    credentialId: id,
    publicKey: publicKey.export({ format: "jwk" }),
    rpId: "localhost",
    origin: ORIGIN,
  };
  return { key, privateKey };
}

const mine = newKey("mine");
const other = newKey("other");

interface Change {
  /** The statement's text, or fields to change in the usual one. */
  statement?: string | Record<string, unknown>;
  client?: Record<string, unknown>;
  flags?: number;
  rpId?: string;
  suffix?: number[];
  signer?: KeyObject;
  /** The statement to show in the comment, when not the one signed. */
  shown?: string;
}

/** A comment signed the way a browser and a key sign one, with `change` made before signing. */
function comment(change: Change = {}): string {
  const text =
    typeof change.statement === "string"
      ? change.statement
      : JSON.stringify({ ...STATEMENT, ...change.statement });
  const clientJson = Buffer.from(
    JSON.stringify({
      type: "webauthn.get",
      challenge: sha256(text).toString("base64url"),
      origin: ORIGIN,
      crossOrigin: false,
      ...change.client,
    }),
  );
  const authData = Buffer.concat([
    sha256(change.rpId ?? "localhost"),
    Buffer.from([change.flags ?? 0x05, 0, 0, 0, 1, ...(change.suffix ?? [])]),
  ]);
  const signature = sign("sha256", Buffer.concat([authData, sha256(clientJson)]), {
    key: change.signer ?? mine.privateKey,
    dsaEncoding: "der",
  });
  const payload = JSON.stringify({
    statement: change.shown ?? text,
    assertion: {
      credentialId: "mine",
      authenticatorData: authData.toString("base64url"),
      clientDataJson: clientJson.toString("base64url"),
      signature: signature.toString("base64url"),
    },
  });
  return `${APPROVAL_MARKER}\nApproved.\n\n\`\`\`json\n${payload}\n\`\`\`\n`;
}

const check = (body: string, posted = {}) =>
  checkApproval(body, [other.key, mine.key], { ...POSTED, ...posted });

describe("checkApproval", () => {
  it("accepts the comment Yarvis posts", () => {
    const { statement, key } = checkApproval(fixture.comment, [fixture.key], POSTED);
    expect(statement.head).toBe(HEAD);
    expect(key.name).toBe("Test key");
  });

  it("accepts a good signature, whichever key in the file made it", () => {
    expect(check(comment()).key.name).toBe("mine");
  });

  it("accepts a comment GitHub gave Windows line endings", () => {
    expect(check(comment().replace(/\n/g, "\r\n")).statement.head).toBe(HEAD);
  });

  it("counts nothing with no keys in the file", () => {
    expect(() => checkApproval(comment(), [], POSTED)).toThrow("no key in the key file");
  });

  const refused: [string, string, string][] = [
    ["another key's signature", comment({ signer: other.privateKey }), "doesn't verify"],
    [
      "a statement swapped after signing",
      comment({ shown: JSON.stringify({ ...STATEMENT, head: "b".repeat(40) }) }),
      "something other than this statement",
    ],
    ["another repo", comment({ statement: { repo: "acme/other" } }), "another repo"],
    ["another pull request", comment({ statement: { pr: 6 } }), "another pull request"],
    ["another base branch", comment({ statement: { base: "feature" } }), 'into "feature"'],
    ["a short commit", comment({ statement: { head: "aaaaaaa" } }), "no full commit"],
    ["another action", comment({ statement: { action: "comment" } }), "doesn't know"],
    ["another version", comment({ statement: { v: 2 } }), "doesn't know"],
    ["an unknown field", comment({ statement: { extra: true } }), "the way Yarvis writes"],
    [
      "a repeated field",
      comment({ statement: JSON.stringify(STATEMENT).replace('"pr":5', '"pr":6,"pr":5') }),
      "the way Yarvis writes",
    ],
    ["an expiry that isn't a time", comment({ statement: { expires: "soon" } }), "around the time"],
    ["another port", comment({ client: { origin: "http://localhost:3000" } }), "another page"],
    ["an embedded page", comment({ client: { crossOrigin: true } }), "embedded"],
    ["a page naming an outer one", comment({ client: { topOrigin: "https://x.dev" } }), "embedded"],
    ["a registration", comment({ client: { type: "webauthn.create" } }), "another kind"],
    ["another site", comment({ rpId: "evil.example" }), "another site"],
    ["no touch", comment({ flags: 0x04 }), "wasn't touched"],
    ["no PIN", comment({ flags: 0x01 }), "didn't check its PIN"],
    ["a synced passkey", comment({ flags: 0x0d }), "copied off its device"],
    ["a backed-up passkey", comment({ flags: 0x15 }), "copied off its device"],
    ["a new credential", comment({ flags: 0x45 }), "extras"],
    ["extensions", comment({ flags: 0x85 }), "extras"],
    ["trailing bytes", comment({ suffix: [1] }), "wrong length"],
    ["text before the marker", `hi ${comment()}`, "marker"],
    ["no signature block", APPROVAL_MARKER, "no readable signature block"],
    ["an empty payload", `${APPROVAL_MARKER}\n\`\`\`json\n{}\n\`\`\``, "no statement"],
  ];
  it.each(refused)("refuses %s", (_, body, why) => {
    expect(() => check(body)).toThrow(why);
  });

  it("refuses an approval posted again long after it was signed", () => {
    const why = "around the time it was signed";
    expect(() => check(comment(), { createdAt: "2027-01-15T08:11:00Z" })).toThrow(why);
    expect(() => check(comment(), { createdAt: "2027-01-15T07:49:00Z" })).toThrow(why);
  });
});

describe("parseKeys", () => {
  const file = (...keys: unknown[]) => JSON.stringify({ version: 1, keys });

  it("reads the committed key file", () => {
    const path = new URL("../../.github/approval-keys.json", import.meta.url);
    expect(() => parseKeys(readFileSync(path, "utf8"))).not.toThrow();
  });

  it("reads what the server exports", () => {
    expect(parseKeys(file(fixture.key))[0].origin).toBe(ORIGIN);
  });

  it("fails on a file it can't read in full, rather than dropping a key", () => {
    expect(() => parseKeys('{"version":2,"keys":[]}')).toThrow("version 1");
    expect(() => parseKeys(file(mine.key, { ...mine.key, origin: "" }))).toThrow("no origin");
    const curve = { ...mine.key, publicKey: { ...mine.key.publicKey, crv: "P-384" } };
    expect(() => parseKeys(file(curve))).toThrow("isn't a P-256 key");
    const point = { ...mine.key, publicKey: { ...mine.key.publicKey, x: mine.key.publicKey.y } };
    expect(() => parseKeys(file(point))).toThrow();
  });
});

describe("decide", () => {
  const event = (body: string): CommentEvent => ({
    issue: { number: 5 },
    comment: { body, created_at: POSTED.createdAt, html_url: "https://example.com/c/1" },
    repository: { full_name: "acme/widget", default_branch: "main" },
  });

  it("sets the status on the signed commit", () => {
    const decision = decide(event(fixture.comment), [fixture.key]);
    expect(decision).toEqual({
      sha: HEAD,
      status: {
        state: "success",
        context: "Signed approval",
        description: 'Approved with the security key "Test key"',
        target_url: "https://example.com/c/1",
      },
    });
  });

  it("sets no status for an approval that doesn't count", () => {
    expect(decide(event(comment()), [fixture.key])).toEqual({
      refused: "no key in the key file made this signature",
    });
  });
});

describe("the workflow", () => {
  const workflow = readFileSync(
    new URL("../../.github/workflows/signed-approval.yml", import.meta.url),
    "utf8",
  );

  it("starts on the marker the checker reads", () => {
    expect(workflow).toContain(`startsWith(github.event.comment.body, '${APPROVAL_MARKER}')`);
  });
});
