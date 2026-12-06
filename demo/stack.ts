/**
 * Starts everything a demo needs: a fresh demo database, the fake chat model,
 * GitHub and Google servers, a yarvis-server pointed at all of them, and the
 * Vite dev server serving `demo/index.html`, which proxies `/api` to it.
 *
 * The server's data dir, home directory and settings file point into
 * `demo/output/.state/` and its workspaces root into `/tmp/yarvis-demo/`, so
 * nothing from the real Yarvis install (its memories, Claude Code sessions,
 * workspaces) can show up in a screenshot. One run at a time per machine:
 * runs share the demo database and the workspaces root.
 */

import { type ChildProcess, spawn, spawnSync } from "node:child_process";
import { chmodSync, existsSync, lstatSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import type { Server } from "node:http";
import { createServer } from "node:net";
import { dirname, join } from "node:path";
import { startFakeGithub } from "./fakeGithub/server";
import { startFakeGoogle } from "./fakeGoogle/server";
import { FAKE_MODEL, startFakeLlm } from "./fakeLlm/server";
import { OUTPUT_DIR, REPO_ROOT } from "./paths";

const STATE_DIR = join(OUTPUT_DIR, ".state");
/**
 * The app shows a workspace's full path, so workspaces live somewhere that
 * doesn't reveal the developer's username or folder layout.
 */
const DEMO_TMP = "/tmp/yarvis-demo";
const WORKSPACES_ROOT = join(DEMO_TMP, "workspaces");

/**
 * Makes `/tmp/yarvis-demo` ours before anything under it is deleted. Any local
 * user can create paths in /tmp, so one that's a symlink, someone else's, or
 * writable by others could redirect the cleanup or the workspace writes.
 */
function claimDemoTmp(): void {
  mkdirSync(DEMO_TMP, { recursive: true, mode: 0o700 });
  const info = lstatSync(DEMO_TMP);
  const ours = info.isDirectory() && !info.isSymbolicLink() && info.uid === process.getuid?.();
  if (!ours) {
    throw new Error(`refusing to use ${DEMO_TMP}: it must be a directory you own, not a symlink`);
  }
  // Ours already, so closing it to everyone else is safe; the workspaces
  // inside are wiped and recreated after this.
  chmodSync(DEMO_TMP, 0o700);
}

const DEFAULT_DATABASE_URL = "postgres://localhost:5432/yarvis_demo";

/** Provider keys the server may use when they're set in the runner's env. */
export const PASSTHROUGH_SECRETS = ["ANTHROPIC_API_KEY", "GEMINI_API_KEY", "CEREBRAS_API_KEY"];

/**
 * The custom provider that points at the fake model. Its id is fixed so the
 * fixture can select it before the page loads.
 */
export const FAKE_PROVIDER_ID = "00000000-0000-4000-8000-00000000de70";
const FAKE_PROVIDER_NAME = "Demo model";

/** Shown in Settings, so it should look like a Google OAuth client id. */
export const DEMO_GOOGLE_CLIENT_ID = "123456789012-demo.apps.googleusercontent.com";

/**
 * Registers the fake model as a custom provider, written straight into the
 * server's settings file the way its own custom-provider routes store one,
 * beside the Google client id the Calendar page needs.
 */
function writeSettings(settingsPath: string, fakeLlmUrl: string): void {
  const now = new Date().toISOString();
  const provider = {
    id: FAKE_PROVIDER_ID,
    name: FAKE_PROVIDER_NAME,
    baseUrl: `${fakeLlmUrl}/v1`,
    apiKind: "openai-chat",
    models: [FAKE_MODEL],
    headerNames: [],
    createdAt: now,
    updatedAt: now,
  };
  mkdirSync(dirname(settingsPath), { recursive: true });
  writeFileSync(
    settingsPath,
    JSON.stringify(
      { customProviders: { [provider.id]: provider }, googleClientId: DEMO_GOOGLE_CLIENT_ID },
      null,
      2,
    ),
  );
}

export interface Stack {
  /** The app's URL, `demo/index.html` on the Vite dev server. */
  appUrl: string;
  databaseUrl: string;
  /** The server's feature routes, `/api/sidecar` on its own port. */
  apiUrl: string;
  /** A device token with every scope, for seeding and for the page's requests. */
  deviceToken: string;
  stop(): Promise<void>;
}

const closeServers = (servers: Server[]) =>
  Promise.all(servers.map((s) => new Promise((resolve) => s.close(resolve))));

/** Starts the fake model, GitHub and Google, closing any already running if one fails. */
async function startFakes(ports: { llm: number; github: number; google: number }) {
  const started: Server[] = [];
  try {
    started.push(await startFakeLlm(ports.llm));
    started.push(await startFakeGithub(ports.github));
    started.push(await startFakeGoogle(ports.google));
  } catch (e) {
    await closeServers(started);
    throw e;
  }
  return started;
}

function findFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.unref();
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      server.close(() => {
        if (address && typeof address === "object") resolve(address.port);
        else reject(new Error("could not pick a free port"));
      });
    });
  });
}

const LOCAL_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]"]);

/** URL query keys that make Postgres clients connect to a different database than the path names. */
const DATABASE_OVERRIDE_PARAMS = ["database", "dbname", "db"];

export interface DemoDatabase {
  name: string;
  /** Connection to the server's `postgres` database, for dropping and creating `name`. */
  adminUrl: string;
}

/**
 * Checks that `databaseUrl` names a local database that is safe to drop. The
 * run deletes it, so a mistyped URL would wipe real data. The same URL is
 * what the server connects to, so anything that could send it to another
 * database is refused too.
 */
export function demoDatabase(databaseUrl: string): DemoDatabase {
  const url = new URL(databaseUrl);
  const name = url.pathname.replace(/^\//, "");
  if (!/^[A-Za-z0-9_]*demo[A-Za-z0-9_]*$/i.test(name)) {
    throw new Error(
      `refusing to use database "${name}": a demo database name has "demo" in it and only letters, digits and underscores`,
    );
  }
  if (!LOCAL_HOSTS.has(url.hostname)) {
    throw new Error(
      `refusing to use database host "${url.hostname}": demo databases must be local`,
    );
  }
  for (const param of DATABASE_OVERRIDE_PARAMS) {
    if (url.searchParams.has(param)) {
      throw new Error(
        `refusing "?${param}=" in the demo database URL: it overrides the database name`,
      );
    }
  }
  url.pathname = "/postgres";
  return { name, adminUrl: url.toString() };
}

/** Drops and recreates the demo database so every run starts from the same seed. */
function recreateDatabase({ name, adminUrl }: DemoDatabase): void {
  for (const sql of [
    `DROP DATABASE IF EXISTS "${name}" WITH (FORCE)`,
    `CREATE DATABASE "${name}"`,
  ]) {
    const result = spawnSync("psql", [adminUrl, "-v", "ON_ERROR_STOP=1", "-qc", sql], {
      encoding: "utf8",
    });
    if (result.status !== 0) {
      throw new Error(`psql failed running ${sql}: ${result.stderr || result.error}`);
    }
  }
}

/** The server the demo runs, built beforehand like the e2e suite's. */
const SERVER_BIN =
  process.env.YARVIS_SERVER_BIN ?? join(REPO_ROOT, "server", "target", "debug", "yarvis-server");

/** Vite proxies `/api` to the port this far above its own (`vite.config.ts`). */
const SERVER_PORT_OFFSET = 6000;

function portIsFree(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const server = createServer();
    server.unref();
    server.once("error", () => resolve(false));
    server.listen(port, "127.0.0.1", () => server.close(() => resolve(true)));
  });
}

/**
 * A free port for Vite whose proxy target, 6000 above it, is free too. Picked
 * below the OS's ephemeral range, where adding 6000 would overflow.
 */
async function findVitePort(): Promise<number> {
  for (let tries = 0; tries < 50; tries++) {
    const port = 20_000 + Math.floor(Math.random() * 20_000);
    if ((await portIsFree(port)) && (await portIsFree(port + SERVER_PORT_OFFSET))) return port;
  }
  throw new Error("could not find a free pair of ports for Vite and the server");
}

/** Runs one of the server's CLI commands, returning what it printed on stdout. */
function serverCli(configPath: string, args: string[], env: NodeJS.ProcessEnv, input?: string) {
  const result = spawnSync(SERVER_BIN, ["--config", configPath, ...args], {
    env,
    input,
    encoding: "utf8",
  });
  if (result.status !== 0) {
    throw new Error(`yarvis-server ${args.join(" ")} failed: ${result.stderr || result.error}`);
  }
  return result.stdout.trim();
}

interface StartedProcess {
  child: ChildProcess;
  /** Rejects if the process fails to start or exits, so a startup wait can stop early. */
  exited: Promise<never>;
}

function startProcess(
  name: string,
  command: string,
  args: string[],
  env: NodeJS.ProcessEnv,
): StartedProcess {
  const child = spawn(command, args, { cwd: REPO_ROOT, env, stdio: ["ignore", "pipe", "pipe"] });
  const exited = new Promise<never>((_, reject) => {
    child.once("error", (e) => reject(new Error(`${name} failed to start: ${e.message}`)));
    child.once("exit", (code, signal) =>
      reject(new Error(`${name} exited during startup (${signal ?? `code ${code}`})`)),
    );
  });
  // Only startup waits on this; once they're done, an exit is expected.
  exited.catch(() => {});
  const isVerbose = process.env.DEMO_VERBOSE === "1";
  const prefixLines = (chunk: Buffer) =>
    chunk
      .toString()
      .split("\n")
      .filter(Boolean)
      .map((line) => `[${name}] ${line}\n`)
      .join("");
  child.stdout?.on("data", (chunk: Buffer) => {
    if (isVerbose) process.stdout.write(prefixLines(chunk));
  });
  // Errors always show: a server that fails to boot otherwise looks like a
  // timeout with no explanation.
  child.stderr?.on("data", (chunk: Buffer) => process.stderr.write(prefixLines(chunk)));
  return { child, exited };
}

async function waitFor(what: string, check: () => Promise<boolean>, timeoutMs = 60_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await check()) return;
    } catch (e) {
      // `fetch` throws a TypeError while nothing is listening yet; anything
      // else is a real failure.
      if (!(e instanceof TypeError)) throw e;
    }
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`timed out waiting for ${what}`);
}

function stopChild(child: ChildProcess): Promise<void> {
  // A child killed by a signal has no exit code, only a signal code.
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();
  return new Promise((resolve) => {
    const forceKill = setTimeout(() => child.kill("SIGKILL"), 5_000);
    child.once("exit", () => {
      clearTimeout(forceKill);
      resolve();
    });
    child.kill("SIGTERM");
  });
}

export async function startStack(): Promise<Stack> {
  const databaseUrl = process.env.YARVIS_DEMO_DATABASE_URL ?? DEFAULT_DATABASE_URL;
  recreateDatabase(demoDatabase(databaseUrl));

  rmSync(STATE_DIR, { recursive: true, force: true });
  claimDemoTmp();
  rmSync(WORKSPACES_ROOT, { recursive: true, force: true });
  const home = join(STATE_DIR, "home");
  mkdirSync(home, { recursive: true });
  mkdirSync(WORKSPACES_ROOT, { recursive: true });

  const vitePort = await findVitePort();
  const serverPort = vitePort + SERVER_PORT_OFFSET;
  const [fakeLlmPort, fakeGithubPort, fakeGooglePort] = await Promise.all(
    Array.from({ length: 3 }, findFreePort),
  );
  const serverUrl = `http://127.0.0.1:${serverPort}`;
  const appOrigin = `http://localhost:${vitePort}`;
  const fakeLlmUrl = `http://127.0.0.1:${fakeLlmPort}`;
  const fakeGithubUrl = `http://127.0.0.1:${fakeGithubPort}`;
  const fakeGoogleUrl = `http://127.0.0.1:${fakeGooglePort}`;

  if (!existsSync(SERVER_BIN)) {
    throw new Error(
      `build the server first: cargo build --manifest-path server/Cargo.toml (${SERVER_BIN})`,
    );
  }
  const settingsPath = join(home, ".yarvis", "settings.json");
  writeSettings(settingsPath, fakeLlmUrl);
  // The vault keeps the server's secrets inside the state dir, so nothing
  // touches the Keychain or 1Password.
  const configPath = join(STATE_DIR, "server.toml");
  writeFileSync(
    configPath,
    [
      "[server]",
      `bind = "127.0.0.1:${serverPort}"`,
      `data_dir = ${JSON.stringify(join(STATE_DIR, "server"))}`,
      "[auth]",
      `origins = [${JSON.stringify(appOrigin)}]`,
      "[secrets]",
      `backend = "vault"`,
      "[database]",
      `url = ${JSON.stringify(databaseUrl)}`,
      "",
    ].join("\n"),
    // It holds the database URL, and the server warns when others can read it.
    { mode: 0o600 },
  );

  // Built from scratch rather than inheriting process.env, so a token or key
  // in the developer's shell can't leak into the demo by accident.
  const serverEnv: NodeJS.ProcessEnv = {
    PATH: process.env.PATH,
    // Postgres falls back to the OS user when the URL names no role.
    USER: process.env.USER,
    HOME: home,
    // No pollers or scheduled jobs, so nothing changes the seeded data or
    // calls out to GitHub mid-recording.
    YARVIS_INSTANCE: "demo",
    YARVIS_BACKGROUND_WORKERS: "0",
    YARVIS_SETTINGS_PATH: settingsPath,
    // GitHub and Google point at the fakes; their credentials are set below.
    YARVIS_GITHUB_API_URL: fakeGithubUrl,
    YARVIS_GITHUB_GRAPHQL_URL: `${fakeGithubUrl}/graphql`,
    YARVIS_GOOGLE_CALENDAR_API_URL: `${fakeGoogleUrl}/calendar/v3`,
    YARVIS_GOOGLE_TOKEN_URL: `${fakeGoogleUrl}/token`,
    YARVIS_AGENTS_DIR: join(home, ".yarvis", "agents"),
    YARVIS_ROUTINES_DIR: join(home, ".yarvis", "routines"),
    YARVIS_WORKSPACES_ROOT: WORKSPACES_ROOT,
    CLAUDE_HOME: join(home, ".claude"),
    RUST_LOG: process.env.DEMO_VERBOSE === "1" ? "info" : "warn",
  };
  for (const key of PASSTHROUGH_SECRETS) {
    if (process.env[key]) serverEnv[key] = process.env[key];
  }
  const vaultPassphrase = "the demo vault's passphrase";
  serverCli(configPath, ["vault", "init", "--passphrase-stdin"], serverEnv, `${vaultPassphrase}\n`);
  const deviceToken = serverCli(
    configPath,
    ["device", "add", "--name", "demo", "--scopes", "read,chat,terminal,approve,admin"],
    serverEnv,
  );

  const fakes = await startFakes({
    llm: fakeLlmPort,
    github: fakeGithubPort,
    google: fakeGooglePort,
  });
  const server = startProcess("server", SERVER_BIN, ["--config", configPath], serverEnv);
  // Vite only hands `VITE_*` variables to the page, so it can keep the shell's
  // env. `TAURI_DEV_HOST` is dropped: it would bind the dev server to the LAN.
  const { TAURI_DEV_HOST: _, ...viteEnv } = process.env;
  const vite = startProcess("vite", join(REPO_ROOT, "node_modules", ".bin", "vite"), [], {
    ...viteEnv,
    YARVIS_DEV_PORT: String(vitePort),
  });
  const stop = async () => {
    await Promise.all([server.child, vite.child].map(stopChild));
    await closeServers(fakes);
  };

  const api = async (method: string, path: string, body: unknown) => {
    const res = await fetch(`${serverUrl}${path}`, {
      method,
      headers: { Authorization: `Bearer ${deviceToken}`, "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    if (!res.ok) throw new Error(`${method} ${path} failed: ${res.status} ${await res.text()}`);
  };

  try {
    await Promise.race([
      server.exited,
      waitFor("the server to finish migrating", async () => {
        const res = await fetch(`${serverUrl}/api/sidecar/health`, {
          headers: { Authorization: `Bearer ${deviceToken}` },
        });
        const body = (await res.json()) as { ready?: boolean; phase?: string; error?: string };
        if (body.phase === "error") throw new Error(`server migration failed: ${body.error}`);
        return body.ready === true;
      }),
    ]);
    await api("POST", "/api/vault/unlock", { passphrase: vaultPassphrase });
    // The fakes ignore these values; they only have to be present for the
    // server to call GitHub and Google at all.
    await api("POST", "/api/core/set_secret", { key: "github_token", value: "demo-github-token" });
    await api("POST", "/api/core/set_secret", {
      key: "google_client_secret",
      value: "demo-google-secret",
    });
    // The fake model ignores its key, but a provider without one isn't called.
    await api("POST", "/api/core/set_custom_provider_secret", {
      providerId: FAKE_PROVIDER_ID,
      slot: "apiKey",
      value: "demo",
    });
    await Promise.race([
      vite.exited,
      waitFor("the Vite dev server", async () => (await fetch(appOrigin)).ok),
    ]);
  } catch (e) {
    await stop();
    throw e;
  }

  return {
    appUrl: `${appOrigin}/demo/index.html`,
    databaseUrl,
    apiUrl: `${serverUrl}/api/sidecar`,
    deviceToken,
    stop,
  };
}
