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
      "#!/bin/sh\nexec '/App/yarvis-server' browser-host\n",
    );
  });

  it("keeps quotes, $, backticks and spaces in the server path literal to sh", () => {
    const path = "/My Apps/it's $HOME `id`/yarvis-server";
    const script = wrapperScript(path);
    expect(script).toBe(
      "#!/bin/sh\nexec '/My Apps/it'\\''s $HOME `id`/yarvis-server' browser-host\n",
    );
    // sh must read the path back as one literal word.
    const run = Bun.spawnSync(["sh", "-c", script.replace("exec ", "printf '%s|' ")]);
    expect(run.stdout.toString()).toBe(`${path}|browser-host|`);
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
