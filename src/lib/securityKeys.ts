import { ensureOk, sidecarFetch } from "./api";
import { withFreshCode } from "./auth";
import type { Repo } from "./repos";
import { SIDECAR_FRESHNESS, useCachedResource } from "./resourceCache";
import { inTauri, serverFetch } from "./server";

/**
 * Hardware security keys (YubiKey, Google Titan) and the approvals they sign
 * (`docs/client-server.md`). The server issues a challenge, the browser has
 * the key sign it, and the server checks the answer.
 */

export interface SecurityKey {
  id: string;
  name: string;
  vendor: string;
  /** The host the key was registered on. */
  rpId: string;
  createdBy: string | null;
  createdAt: number;
  lastUsedAt: number | null;
  revokedAt: number | null;
}

/** The active keys' public halves, as `.github/approval-keys.json` holds them. */
export interface KeyExport {
  version: number;
  keys: {
    name: string;
    vendor: string;
    credentialId: string;
    publicKey: Record<string, string>;
    rpId: string;
    /** The one page address the key signs from, port included. */
    origin: string;
  }[];
}

export const SECURITY_KEYS_PREFIX = "server:security-keys";
export const SECURITY_KEYS_KEY = `${SECURITY_KEYS_PREFIX}:list`;
const KEY_EXPORT_KEY = `${SECURITY_KEYS_PREFIX}:export`;

/**
 * Why this page can't use a security key, or null when it can. WebAuthn takes
 * no IP address as a host, and the desktop app's web view has no WebAuthn.
 */
export function securityKeysUnavailable(): string | null {
  if (inTauri()) {
    return "Security keys work in a browser, not in the desktop app. Open Yarvis in your browser to use one.";
  }
  if (/^[\d.]+$|^\[/.test(window.location.hostname)) {
    return "Security keys don't work on an IP address. Open Yarvis on localhost or on its HTTPS name.";
  }
  if (typeof globalThis.PublicKeyCredential?.parseRequestOptionsFromJSON !== "function") {
    return "This browser can't use security keys here. Use a current browser, on localhost or over HTTPS.";
  }
  return null;
}

interface Ceremony {
  challengeId: string;
  publicKey: unknown;
}

async function post<T>(
  send: (path: string, init: RequestInit) => Promise<Response>,
  path: string,
  body: unknown,
  context: string,
): Promise<T> {
  const res = await send(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  await ensureOk(res, context);
  return (await res.json()) as T;
}

/** Waits on the user and their key, and says what happened in plain words. */
async function askKey(ask: () => Promise<Credential | null>): Promise<PublicKeyCredential> {
  try {
    const credential = await ask();
    if (credential) return credential as PublicKeyCredential;
  } catch (e) {
    const name = e instanceof DOMException ? e.name : "";
    if (name === "InvalidStateError") {
      throw new Error(
        "That key is already registered on this host. To use it from another port, revoke it first.",
      );
    }
    if (name !== "NotAllowedError" && name !== "AbortError") throw e;
  }
  throw new Error("The security key prompt was cancelled or timed out. Try again.");
}

export async function listSecurityKeys(): Promise<SecurityKey[]> {
  const res = await serverFetch("/api/security-keys");
  await ensureOk(res, "security keys");
  return (await res.json()) as SecurityKey[];
}

export async function exportSecurityKeys(): Promise<KeyExport> {
  const res = await serverFetch("/api/security-keys/export");
  await ensureOk(res, "export security keys");
  return (await res.json()) as KeyExport;
}

/** Registers the key the user touches. It signs only from this page's address. */
export async function registerSecurityKey(name: string): Promise<SecurityKey> {
  const { challengeId, publicKey } = await withFreshCode(() =>
    post<Ceremony>(serverFetch, "/api/security-keys/registration", {}, "start adding the key"),
  );
  const options = PublicKeyCredential.parseCreationOptionsFromJSON(
    publicKey as PublicKeyCredentialCreationOptionsJSON,
  );
  const credential = await askKey(() => navigator.credentials.create({ publicKey: options }));
  const { response } = credential.toJSON() as RegistrationResponseJSON;
  return withFreshCode(() =>
    post<SecurityKey>(
      serverFetch,
      "/api/security-keys",
      {
        challengeId,
        name,
        clientDataJson: response.clientDataJSON,
        attestationObject: response.attestationObject,
      },
      "add the key",
    ),
  );
}

export const revokeSecurityKey = (id: string) =>
  withFreshCode(async () => {
    const res = await serverFetch(`/api/security-keys/${encodeURIComponent(id)}`, {
      method: "DELETE",
    });
    await ensureOk(res, "revoke the key");
  });

/**
 * Whether a registered key can sign from this page. False on a device without
 * the admin scope, which can't read the keys.
 */
export function useCanSignHere(): boolean {
  const available = securityKeysUnavailable() === null;
  const keys = useCachedResource(
    available ? KEY_EXPORT_KEY : null,
    exportSecurityKeys,
    SIDECAR_FRESHNESS,
  );
  return keys.data?.keys.some((k) => k.origin === window.location.origin) ?? false;
}

/* ---------- Signing approvals ---------- */

/** The approval a key is about to sign. */
export interface ApprovalToSign extends Ceremony {
  /** The exact text being signed, sent back with the signature. */
  statement: string;
  /** GitHub's words, so untrusted. */
  pullRequest: { title: string; author: string; url: string; draft: boolean };
}

/** The parts of the signed statement the user checks before signing. */
export interface StatementSummary {
  repo: string;
  pr: number;
  head: string;
  base: string;
}

export interface ApprovalSignature {
  challengeId: string;
  statement: string;
  assertion: {
    credentialId: string;
    authenticatorData: string;
    clientDataJson: string;
    signature: string;
  };
}

/** What became of the merge once the bot approved. */
export type SignedMerge =
  | { state: "armed" }
  | { state: "merged" }
  | { state: "refused"; reason: string };

export const startSignedApproval = (owner: string, repo: string, number: number) =>
  post<ApprovalToSign>(
    sidecarFetch,
    "/api/signed-approvals/challenge",
    { owner, repo, number },
    "start the approval",
  );

export function readStatement(statement: string): StatementSummary {
  const { repo, pr, head, base } = JSON.parse(statement) as StatementSummary;
  return { repo, pr, head, base };
}

/**
 * Has the user's key sign the approval. Call it from a click: Safari needs one.
 * Aborting `signal` closes the browser's prompt.
 */
export async function signApproval(
  approval: ApprovalToSign,
  signal: AbortSignal,
): Promise<ApprovalSignature> {
  const options = PublicKeyCredential.parseRequestOptionsFromJSON(
    approval.publicKey as PublicKeyCredentialRequestOptionsJSON,
  );
  const credential = await askKey(() => navigator.credentials.get({ publicKey: options, signal }));
  const { id, response } = credential.toJSON() as AuthenticationResponseJSON;
  return {
    challengeId: approval.challengeId,
    statement: approval.statement,
    assertion: {
      credentialId: id,
      authenticatorData: response.authenticatorData,
      clientDataJson: response.clientDataJSON,
      signature: response.signature,
    },
  };
}

/** Has the yarvis bot approve the signed commit and set the PR to squash-merge. */
export const submitSignedApproval = (signature: ApprovalSignature) =>
  post<{ head: string; merge: SignedMerge }>(
    sidecarFetch,
    "/api/signed-approvals",
    signature,
    "approve the PR",
  );

/** Sets whether factory PRs on a repo need a signed approval. */
export const setRequireSignedApproval = (repoId: string, required: boolean) =>
  withFreshCode(async () => {
    const res = await sidecarFetch(`/api/repos/${encodeURIComponent(repoId)}/signed-approval`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ required }),
    });
    await ensureOk(res, "change the signed approval setting");
    return (await res.json()) as Repo;
  });
