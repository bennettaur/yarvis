/**
 * Registers the native-messaging host with Chrome:
 *
 *   bun run browser:install <extension-id> [<extension-id> ...]
 *
 * The host is `yarvis-server browser-host`. Chrome only starts a host named in a
 * manifest under its NativeMessagingHosts directory, and only for the extension
 * ids that manifest allows — which is what stops any other extension from
 * reaching the server through it. The manifest's `path` must be a single
 * executable (no arguments), and Chrome starts it with a minimal PATH, so a
 * small wrapper pins the absolute path of the server binary and its argument.
 *
 * The binary is the installed app's, else this checkout's release build, else
 * its debug build. `YARVIS_SERVER_BIN` names another.
 */
import { existsSync } from "node:fs";
import { chmod, mkdir, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, resolve } from "node:path";

export const HOST_NAME = "com.yarvis.browser";

const EXTENSION_ID = /^[a-p]{32}$/;

export function hostManifest(hostPath: string, extensionIds: string[]) {
  return {
    name: HOST_NAME,
    description: "Lets Yarvis read the pages open in this Chrome",
    path: hostPath,
    type: "stdio",
    allowed_origins: extensionIds.map((id) => `chrome-extension://${id}/`),
  };
}

export function wrapperScript(serverBin: string): string {
  // Single-quoted so spaces, `$` and backticks in the path stay literal to sh.
  const quoted = `'${serverBin.replace(/'/g, "'\\''")}'`;
  return `#!/bin/sh\nexec ${quoted} browser-host\n`;
}

/** The first of `candidates` that exists, so the wrapper never names a missing file. */
export function findServerBin(
  candidates: string[],
  exists: (path: string) => boolean = existsSync,
): string | undefined {
  return candidates.find((path) => isAbsolute(path) && exists(path));
}

if (import.meta.main) {
  const ids = process.argv.slice(2);
  if (ids.length === 0 || ids.some((id) => !EXTENSION_ID.test(id))) {
    console.error(
      "usage: bun run browser:install <extension-id> [...]\n" +
        "The id is the 32-letter one chrome://extensions shows under the loaded Yarvis extension.",
    );
    process.exit(1);
  }

  const wrapperPath = join(homedir(), ".yarvis", "browser", "yarvis-browser-host");
  const manifestPath = join(
    homedir(),
    "Library",
    "Application Support",
    "Google",
    "Chrome",
    "NativeMessagingHosts",
    `${HOST_NAME}.json`,
  );

  const root = resolve(import.meta.dir, "..", "..");
  const serverBin = findServerBin(
    process.env.YARVIS_SERVER_BIN
      ? [resolve(process.env.YARVIS_SERVER_BIN)]
      : [
          "/Applications/Yarvis.app/Contents/MacOS/yarvis-server",
          join(root, "server", "target", "release", "yarvis-server"),
          join(root, "server", "target", "debug", "yarvis-server"),
        ],
  );
  if (!serverBin) {
    console.error(
      "No yarvis-server binary found. Install the app, build the server " +
        "(cargo build --manifest-path server/Cargo.toml), or set YARVIS_SERVER_BIN.",
    );
    process.exit(1);
  }

  await mkdir(dirname(wrapperPath), { recursive: true });
  await writeFile(wrapperPath, wrapperScript(serverBin));
  await chmod(wrapperPath, 0o755);

  await mkdir(dirname(manifestPath), { recursive: true });
  await writeFile(manifestPath, `${JSON.stringify(hostManifest(wrapperPath, ids), null, 2)}\n`);

  console.log(`Wrote ${manifestPath}\nRestart Chrome (or reload the extension) to pick it up.`);
}
