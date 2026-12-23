/**
 * A browser with a security key plugged in, for tests: what the page asks it
 * is recorded, and it answers with fixed values. `refuseWith` makes the next
 * prompt fail the way the browser reports it.
 */
export function stubSecurityKey() {
  const asked: { create: unknown[]; get: unknown[] } = { create: [], get: [] };
  let refusal: string | null = null;
  let touch: Promise<void> | null = null;
  const answer = (credential: unknown) => {
    if (refusal) {
      const name = refusal;
      refusal = null;
      throw new DOMException("no", name);
    }
    return { toJSON: () => credential };
  };
  const saved = {
    credential: Object.getOwnPropertyDescriptor(globalThis, "PublicKeyCredential"),
    credentials: Object.getOwnPropertyDescriptor(navigator, "credentials"),
  };
  Object.defineProperty(globalThis, "PublicKeyCredential", {
    configurable: true,
    value: {
      parseCreationOptionsFromJSON: (json: unknown) => json,
      parseRequestOptionsFromJSON: (json: unknown) => json,
    },
  });
  Object.defineProperty(navigator, "credentials", {
    configurable: true,
    value: {
      create: async ({ publicKey }: { publicKey: unknown }) => {
        asked.create.push(publicKey);
        return answer({
          id: "cred",
          response: { clientDataJSON: "client", attestationObject: "attestation" },
        });
      },
      get: async ({ publicKey }: { publicKey: unknown }) => {
        asked.get.push(publicKey);
        await touch;
        return answer({
          id: "cred",
          response: { clientDataJSON: "client", authenticatorData: "auth", signature: "sig" },
        });
      },
    },
  });
  const putBack = (target: object, key: string, was: PropertyDescriptor | undefined) => {
    if (was) Object.defineProperty(target, key, was);
    else Reflect.deleteProperty(target, key);
  };
  return {
    asked,
    refuseWith: (name: string) => {
      refusal = name;
    },
    /** Holds signing prompts open until the returned function is called. */
    holdTouch: () => {
      let release = () => {};
      touch = new Promise((resolve) => {
        release = resolve;
      });
      return () => {
        release();
        touch = null;
      };
    },
    restore: () => {
      putBack(globalThis, "PublicKeyCredential", saved.credential);
      putBack(navigator, "credentials", saved.credentials);
    },
  };
}

/** The assertion `stubSecurityKey` answers with, as the server is sent it. */
export const STUB_ASSERTION = {
  credentialId: "cred",
  authenticatorData: "auth",
  clientDataJson: "client",
  signature: "sig",
};
