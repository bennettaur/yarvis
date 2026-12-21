/**
 * Checks a signed approval: the comment Yarvis posts on a pull request, holding
 * a statement of what was approved and a WebAuthn signature over it by a
 * hardware security key. The server that posts it isn't trusted here, so this
 * repeats every check the server made that doesn't need the server's own state.
 *
 * The server's side is `server/crates/yarvis-server/src/features/signed_approvals/`
 * and `security_keys/webauthn.rs`.
 */

import { createHash, createPublicKey, type JsonWebKeyInput, verify } from "node:crypto";

/** Starts every signed approval comment. The workflow's `if` repeats it. */
export const APPROVAL_MARKER = "<!-- yarvis-signed-approval -->";

/** One key from `.github/approval-keys.json`, as `GET /api/security-keys/export` gives it. */
export interface ApprovalKey {
  name: string;
  credentialId: string;
  publicKey: JsonWebKeyInput["key"];
  /** The host and the full origin of the only page the key may sign from. */
  rpId: string;
  origin: string;
}

export interface Statement {
  v: 1;
  type: "yarvis.pr-approval";
  repo: string;
  pr: number;
  head: string;
  base: string;
  action: "approve_and_merge";
  nonce: string;
  expires: string;
}

/** Where a comment was posted, from GitHub rather than from the comment. */
export interface Posted {
  repo: string;
  pr: number;
  defaultBranch: string;
  createdAt: string;
}

/** Why an approval doesn't count. The message is safe to log. */
export class Refused extends Error {}

function refuseUnless(ok: unknown, why: string): asserts ok {
  if (!ok) throw new Refused(why);
}

const sha256 = (data: string | Buffer) => createHash("sha256").update(data).digest();

/** Reads the key file. A file it can't read in full is an error, never fewer keys. */
export function parseKeys(text: string): ApprovalKey[] {
  const file = JSON.parse(text) as { version?: unknown; keys?: unknown };
  if (file.version !== 1 || !Array.isArray(file.keys)) {
    throw new Error("the key file isn't a version 1 key list");
  }
  for (const key of file.keys) {
    for (const field of ["name", "credentialId", "rpId", "origin"]) {
      if (typeof key?.[field] !== "string" || key[field] === "") {
        throw new Error(`a key in the key file has no ${field}`);
      }
    }
    if (key.publicKey?.kty !== "EC" || key.publicKey?.crv !== "P-256") {
      throw new Error(`the key "${key.name}" isn't a P-256 key`);
    }
    // Throws on a point that isn't on the curve.
    createPublicKey({ key: key.publicKey, format: "jwk" });
  }
  return file.keys;
}

/**
 * Checks the approval in a comment and returns its statement, or throws
 * `Refused`. It counts only on the pull request it names, and only for a merge
 * into the default branch. A status belongs to a commit rather than a pull
 * request, so without that an approval into a feature branch would also pass
 * the same commit into `main`.
 */
export function checkApproval(
  body: string,
  keys: ApprovalKey[],
  posted: Posted,
): { statement: Statement; key: ApprovalKey } {
  const { text, assertion } = readComment(body);
  const key = keys.find((k) => k.credentialId === assertion.credentialId);
  refuseUnless(key, "no key in the key file made this signature");
  checkSignature(assertion, key, sha256(text));

  const statement = parseStatement(text);
  refuseUnless(statement.repo === posted.repo, "it is for another repo");
  refuseUnless(statement.pr === posted.pr, "it is for another pull request");
  refuseUnless(
    statement.base === posted.defaultBranch,
    `it is for a merge into ${JSON.stringify(statement.base)}, not ${posted.defaultBranch}`,
  );
  checkTime(statement.expires, posted.createdAt);
  return { statement, key };
}

/** The server posts within its two-minute expiry. The rest is slow calls and clock skew. */
const WINDOW_MS = 10 * 60 * 1000;

/**
 * Refuses an approval posted long after it was signed, such as an old comment
 * pasted again, and one signed to last longer than Yarvis allows.
 */
function checkTime(expires: string, createdAt: string) {
  const gap = Date.parse(expires) - Date.parse(createdAt);
  refuseUnless(Math.abs(gap) <= WINDOW_MS, "it wasn't posted around the time it was signed");
}

interface Assertion {
  credentialId: string;
  authenticatorData: string;
  clientDataJson: string;
  signature: string;
}

function readComment(body: string): { text: string; assertion: Assertion } {
  refuseUnless(body.startsWith(APPROVAL_MARKER), "it doesn't start with the marker");
  // The payload is one line, so a fence inside a branch name can't end it.
  const line = body.match(/\n```json\r?\n([^\r\n]*)\r?\n```/)?.[1];
  const payload = parseObject(line ?? "", "it has no readable signature block");
  const { statement, assertion } = payload as { statement?: unknown; assertion?: unknown };
  refuseUnless(typeof statement === "string", "it has no statement");
  const fields = (assertion ?? {}) as Record<string, unknown>;
  for (const field of ["credentialId", "authenticatorData", "clientDataJson", "signature"]) {
    refuseUnless(typeof fields[field] === "string", `its assertion has no ${field}`);
  }
  return { text: statement, assertion: assertion as Assertion };
}

function parseObject(text: string, why: string): Record<string, unknown> {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Refused(why);
  }
  refuseUnless(typeof value === "object" && value !== null && !Array.isArray(value), why);
  return value as Record<string, unknown>;
}

function parseStatement(text: string): Statement {
  const s = parseObject(text, "its statement isn't JSON") as unknown as Statement;
  refuseUnless(
    s.v === 1 && s.type === "yarvis.pr-approval" && s.action === "approve_and_merge",
    "its statement is of a kind this doesn't know",
  );
  refuseUnless(
    typeof s.repo === "string" &&
      Number.isSafeInteger(s.pr) &&
      typeof s.base === "string" &&
      typeof s.nonce === "string" &&
      typeof s.expires === "string",
    "its statement is missing a field",
  );
  refuseUnless(
    typeof s.head === "string" && /^[0-9a-f]{40}$/.test(s.head),
    "its statement names no full commit",
  );
  // Written out again it must match, so no repeated or unknown field hides in it.
  const { v, type, repo, pr, head, base, action, nonce, expires } = s;
  refuseUnless(
    JSON.stringify({ v, type, repo, pr, head, base, action, nonce, expires }) === text,
    "its statement isn't written the way Yarvis writes one",
  );
  return s;
}

/** Bits of the flags byte in the authenticator data. */
const TOUCHED = 0x01;
const PIN_CHECKED = 0x04;
const BACKUP_ELIGIBLE = 0x08;
const BACKED_UP = 0x10;
const HAS_CREDENTIAL = 0x40;
const HAS_EXTENSIONS = 0x80;

/** The RP ID's SHA-256 (32 bytes), the flags (1) and the signature counter (4). */
const AUTH_DATA_BYTES = 37;

/** Checks that `key` signed `challenge` on its own page, touched and with its PIN. */
function checkSignature(assertion: Assertion, key: ApprovalKey, challenge: Buffer) {
  const clientJson = Buffer.from(assertion.clientDataJson, "base64url");
  const authData = Buffer.from(assertion.authenticatorData, "base64url");
  // Checked first, so nothing below reads data the key didn't sign.
  const signed = Buffer.concat([authData, sha256(clientJson)]);
  refuseUnless(
    verify(
      "sha256",
      signed,
      { key: createPublicKey({ key: key.publicKey, format: "jwk" }), dsaEncoding: "der" },
      Buffer.from(assertion.signature, "base64url"),
    ),
    "the signature doesn't verify",
  );

  const client = parseObject(clientJson.toString("utf8"), "its client data isn't JSON");
  refuseUnless(client.type === "webauthn.get", "the key answered another kind of request");
  refuseUnless(
    client.challenge === challenge.toString("base64url"),
    "the key signed something other than this statement",
  );
  refuseUnless(client.origin === key.origin, "the key signed on another page");
  refuseUnless(
    !client.crossOrigin && client.topOrigin === undefined,
    "the key signed on a page embedded in another site",
  );

  refuseUnless(authData.length === AUTH_DATA_BYTES, "its authenticator data is the wrong length");
  refuseUnless(
    authData.subarray(0, 32).equals(sha256(key.rpId)),
    "the key signed for another site",
  );
  const flags = authData[32];
  refuseUnless(flags & TOUCHED, "the key wasn't touched");
  refuseUnless(flags & PIN_CHECKED, "the key didn't check its PIN");
  refuseUnless(!(flags & (BACKUP_ELIGIBLE | BACKED_UP)), "that key can be copied off its device");
  refuseUnless(!(flags & (HAS_CREDENTIAL | HAS_EXTENSIONS)), "its authenticator data has extras");
}
