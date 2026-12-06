import { describe, expect, it } from "bun:test";
import { findServerBin, hostManifest, wrapperScript } from "./install.ts";

describe("browser host install", () => {
  it("allows only the named extension ids to start the host", () => {
    const manifest = hostManifest("/h/host", ["a".repeat(32)]);
    expect(manifest.allowed_origins).toEqual([`chrome-extension://${"a".repeat(32)}/`]);
    expect(manifest.path).toBe("/h/host");
    expect(manifest.type).toBe("stdio");
  });

  it("pins the server's absolute path in the wrapper", () => {
    expect(wrapperScript("/App/yarvis-server")).toBe(
      '#!/bin/sh\nexec "/App/yarvis-server" browser-host\n',
    );
  });

  it("picks the first server binary that exists, and only an absolute one", () => {
    const present = new Set(["/b/yarvis-server", "rel/yarvis-server", "/c/yarvis-server"]);
    const exists = (p: string) => present.has(p);
    expect(
      findServerBin(["/a/yarvis-server", "/b/yarvis-server", "/c/yarvis-server"], exists),
    ).toBe("/b/yarvis-server");
    expect(findServerBin(["rel/yarvis-server"], exists)).toBeUndefined();
  });
});
