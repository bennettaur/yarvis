#!/usr/bin/env bun
/**
 * Runs a second yarvis-server and the Vite web app beside the primary one, so a
 * branch can be tried in a browser without touching real data.
 *
 * Unlike `dev:instance`, which starts the desktop app on the primary's settings
 * and secrets, everything here belongs to the named instance: its state is in
 * `~/.yarvis-dev/<slug>/`, its secrets in its own vault there, and its rows in
 * its own database. `docs/development.md` lists what is still shared.
 *
 *   bun run dev:server migration-test
 *   bun run dev:server migration-test --origin https://my-mac.tail1234.ts.net
 */

import { type ChildProcess, spawn, spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { constants, homedir, tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { DEV_SERVER_PORT_OFFSET, devPortFor, resolveDevPort, slugify } from "./dev-instance.ts";

const ROOT = resolve(import.meta.dirname, "..");
const VITE_BIN = join(ROOT, "node_modules", ".bin", "vite");

/** The Postgres server the getting-started guide sets up. */
const DEFAULT_POSTGRES_URL = "postgres://localhost:5432";

const USAGE = `usage: bun run dev:server <name> [--workers] [--origin <url>]...

Runs a separate yarvis-server and the web app beside your main one.

  --workers       also run the background workers (pollers, jobs, alarms,
                  Telegram bot)
  --origin <url>  another address the server is reached on, such as a
                  \`tailscale serve\` one. Repeat it for more than one.

YARVIS_DEV_POSTGRES_URL names the Postgres server to create the instance's
database on. Default ${DEFAULT_POSTGRES_URL}.`;

/** URL query keys that connect a Postgres client to another database than the path names. */
const DATABASE_OVERRIDE_PARAMS = ["database", "dbname", "db"];

/** Longer than the 5 seconds the server gives open connections when it stops. */
const STOP_GRACE_MS = 10_000;

export interface DevServerArgs {
  name: string;
  workers: boolean;
  origins: string[];
}

export function parseDevServerArgs(argv: string[]): DevServerArgs {
  const { values, positionals } = parseArgs({
    args: argv,
    allowPositionals: true,
    options: {
      workers: { type: "boolean", default: false },
      origin: { type: "string", multiple: true, default: [] },
    },
  });
  const [name, ...extra] = positionals;
  if (!name) throw new Error("name the instance");
  if (extra.length > 0) throw new Error(`unexpected argument: ${extra.join(" ")}`);
  return { name, workers: values.workers, origins: values.origin.map(parseOrigin) };
}

/** Checks that `value` is only a scheme, host and port, and writes it as a browser would. */
function parseOrigin(value: string): string {
  const url = URL.canParse(value) ? new URL(value) : null;
  const isBare =
    url !== null &&
    ["http:", "https:"].includes(url.protocol) &&
    !url.username &&
    !url.password &&
    url.pathname === "/" &&
    !url.search &&
    !url.hash;
  if (!isBare) {
    throw new Error(`--origin takes an address like https://my-mac.tail1234.ts.net, not ${value}`);
  }
  return url.origin;
}

export interface InstancePaths {
  root: string;
  config: string;
  databaseId: string;
  dataDir: string;
  vault: string;
  setupCode: string;
  settingsDir: string;
  settings: string;
  workspaces: string;
  agents: string;
  routines: string;
  browserInstances: string;
  tmp: string;
  pidFile: string;
}

export function instancePaths(home: string, slug: string): InstancePaths {
  const root = join(home, ".yarvis-dev", slug);
  const dataDir = join(root, "data");
  // A folder of its own: the server keeps voice, cache and socket files beside
  // settings.json.
  const settingsDir = join(root, "settings");
  return {
    root,
    config: join(root, "server.toml"),
    databaseId: join(root, "database-id"),
    dataDir,
    vault: join(dataDir, "vault.json"),
    setupCode: join(dataDir, "setup-code"),
    settingsDir,
    settings: join(settingsDir, "settings.json"),
    workspaces: join(root, "workspaces"),
    agents: join(root, "agents"),
    routines: join(root, "routines"),
    browserInstances: join(root, "browser", "instances"),
    tmp: join(root, "tmp"),
    pidFile: join(root, "running.pid"),
  };
}

export interface InstanceDatabase {
  name: string;
  url: string;
  /** The same server's `postgres` database, for creating `name`. */
  adminUrl: string;
}

function databaseNameOf(databaseUrl: string | undefined): string | undefined {
  if (!databaseUrl || !URL.canParse(databaseUrl)) return undefined;
  const url = new URL(databaseUrl);
  const override = DATABASE_OVERRIDE_PARAMS.find((param) => url.searchParams.has(param));
  return override ? (url.searchParams.get(override) ?? undefined) : url.pathname.slice(1);
}

/**
 * The instance's database on the server `postgresUrl` names. `mainUrl` is the
 * `YARVIS_DATABASE_URL` in the shell, whose database is never used. Errors
 * leave the URLs out, since they can hold a password.
 */
export function instanceDatabase(
  slug: string,
  postgresUrl = DEFAULT_POSTGRES_URL,
  mainUrl?: string,
): InstanceDatabase {
  const name = `yarvis_dev_${slug.replace(/-/g, "_")}`;
  if (databaseNameOf(mainUrl) === name) {
    throw new Error(
      `YARVIS_DATABASE_URL already names the database ${name}, so it may be your main one. ` +
        "Pick another instance name, or unset the variable if it isn't.",
    );
  }
  // Without the slashes, setting the path below does nothing, which would leave
  // the URL's own database in place.
  const isPostgres = /^postgres(ql)?:\/\//i.test(postgresUrl) && URL.canParse(postgresUrl);
  const url = isPostgres ? new URL(postgresUrl) : null;
  if (!url) {
    throw new Error("YARVIS_DEV_POSTGRES_URL isn't a postgres:// URL");
  }
  const override = DATABASE_OVERRIDE_PARAMS.find((param) => url.searchParams.has(param));
  if (override) {
    throw new Error(
      `YARVIS_DEV_POSTGRES_URL can't have "?${override}=": it overrides the database name`,
    );
  }
  url.pathname = `/${name}`;
  const instanceUrl = url.toString();
  url.pathname = "/postgres";
  return { name, url: instanceUrl, adminUrl: url.toString() };
}

/** Splits the password out of `databaseUrl`, since `ps` shows psql's arguments. */
export function psqlTarget(databaseUrl: string): { url: string; env: Record<string, string> } {
  const url = new URL(databaseUrl);
  const password = url.password
    ? decodeURIComponent(url.password)
    : url.searchParams.get("password");
  if (!password) return { url: databaseUrl, env: {} };
  url.password = "";
  url.searchParams.delete("password");
  return { url: url.toString(), env: { PGPASSWORD: password } };
}

/** The addresses the page and the native apps may reach the server on. */
export function allowedOrigins(vitePort: number, extra: string[]): string[] {
  const serverPort = vitePort + DEV_SERVER_PORT_OFFSET;
  const own = [vitePort, serverPort].flatMap((port) => [
    `http://localhost:${port}`,
    `http://127.0.0.1:${port}`,
  ]);
  return [...new Set([...own, ...extra])];
}

export function serverConfig(options: {
  paths: InstancePaths;
  serverPort: number;
  origins: string[];
  databaseUrl: string;
}): string {
  const { paths, serverPort, origins, databaseUrl } = options;
  return [
    "# Written by `bun run dev:server` on every start, so edits here are lost.",
    "[server]",
    `bind = "127.0.0.1:${serverPort}"`,
    `data_dir = ${JSON.stringify(paths.dataDir)}`,
    "",
    "[auth]",
    `origins = ${JSON.stringify(origins)}`,
    "",
    "[secrets]",
    `backend = "vault"`,
    "",
    "[database]",
    "# Here as well as in the environment: without it, a yarvis-server command run",
    "# by hand on this file would open the main instance's default database.",
    `url = ${JSON.stringify(databaseUrl)}`,
    "",
  ].join("\n");
}

/**
 * Whether `socket` is a Yarvis server's own ssh-agent, which signs with that
 * server's key. The server names it `ssh-agent.sock` wherever its data folder
 * is; the desktop app's is in `~/Library/Application Support`.
 */
function isYarvisAgent(socket: string, home: string): boolean {
  return basename(socket) === "ssh-agent.sock" || socket.startsWith(join(home, ".yarvis", "/"));
}

/**
 * The shell's environment without what points at the primary instance. Every
 * `YARVIS_*` variable goes, since a terminal inside Yarvis has several.
 */
export function isolatedEnv(base: NodeJS.ProcessEnv, home: string): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...base };
  for (const key of Object.keys(env)) {
    if (key.startsWith("YARVIS_")) delete env[key];
  }
  // It would put the Vite dev server on the LAN.
  delete env.TAURI_DEV_HOST;
  // Set in a terminal inside Yarvis.
  if (env.SSH_AUTH_SOCK && isYarvisAgent(env.SSH_AUTH_SOCK, home)) delete env.SSH_AUTH_SOCK;
  return env;
}

export function serverEnv(options: {
  base: NodeJS.ProcessEnv;
  home: string;
  systemTemp: string;
  slug: string;
  paths: InstancePaths;
  databaseUrl: string;
  workers: boolean;
}): NodeJS.ProcessEnv {
  const { base, home, systemTemp, slug, paths, databaseUrl, workers } = options;
  const env: NodeJS.ProcessEnv = {
    ...isolatedEnv(base, home),
    YARVIS_INSTANCE: slug,
    YARVIS_BACKGROUND_WORKERS: workers ? "1" : "0",
    YARVIS_DATABASE_URL: databaseUrl,
    YARVIS_SETTINGS_PATH: paths.settings,
    YARVIS_WORKSPACES_ROOT: paths.workspaces,
    YARVIS_AGENTS_DIR: paths.agents,
    YARVIS_ROUTINES_DIR: paths.routines,
    YARVIS_BROWSER_INSTANCES_DIR: paths.browserInstances,
  };
  // With the shared /tmp as its temp folder, the server puts mutation runs in
  // ~/.yarvis instead (`make_run_temp_dir`).
  if (["/tmp", "/private/tmp"].includes(systemTemp.replace(/\/+$/, ""))) env.TMPDIR = paths.tmp;
  return env;
}

export function viteEnv(base: NodeJS.ProcessEnv, home: string, port: number): NodeJS.ProcessEnv {
  return { ...isolatedEnv(base, home), YARVIS_DEV_PORT: String(port) };
}

/** What is shown once both are up. */
export function summary(options: {
  slug: string;
  port: number;
  paths: InstancePaths;
  database: string;
  workers: boolean;
}): string {
  const { slug, port, paths, database, workers } = options;
  const lines = [
    `Instance:    ${slug}`,
    `Web app:     http://localhost:${port}`,
    `Server:      http://127.0.0.1:${port + DEV_SERVER_PORT_OFFSET} (for the Mac app)`,
    `Setup code:  ${paths.setupCode} (until you create the account)`,
    `Files:       ${paths.root}`,
    `Database:    ${database}`,
    `Workers:     ${workers ? "on" : "off (pass --workers to run them)"}`,
    "Ctrl-C stops both.",
  ];
  return lines.map((line) => `[dev-server] ${line}`).join("\n");
}

/** Finds the server binary in cargo's JSON output, wherever its target folder is. */
export function builtServer(cargoOutput: string): string {
  for (const line of cargoOutput.split("\n")) {
    if (!line.startsWith("{")) continue;
    const message = JSON.parse(line) as {
      reason?: string;
      target?: { name?: string };
      executable?: string | null;
    };
    if (
      message.reason === "compiler-artifact" &&
      message.target?.name === "yarvis-server" &&
      message.executable
    ) {
      return message.executable;
    }
  }
  throw new Error("cargo built no yarvis-server binary");
}

function isRunning(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    // EPERM means the process exists and belongs to someone else.
    return (e as NodeJS.ErrnoException).code === "EPERM";
  }
}

function readIfPresent(file: string): string {
  try {
    return readFileSync(file, "utf8");
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") return "";
    throw e;
  }
}

/**
 * Takes the instance for this process. Two servers on one database and data
 * folder would do the same work twice, and the port search would otherwise hand
 * the second run a free pair. The file also lists the server's and Vite's pids,
 * which outlive a launcher that was killed outright.
 */
export function claimInstance(
  file: string,
  pid: number,
  alive: (pid: number) => boolean = isRunning,
): void {
  if (writeClaim(file, pid)) return;
  const holder = readIfPresent(file).split("\n").filter(Boolean).map(Number).find(alive);
  if (holder) {
    throw new Error(
      `this instance is already running (process ${holder}). Stop that process, or delete ${file} if it isn't this instance`,
    );
  }
  rmSync(file, { force: true });
  if (!writeClaim(file, pid)) throw new Error("this instance is being started by another run");
}

/** False when the file already exists. */
function writeClaim(file: string, pid: number): boolean {
  try {
    writeFileSync(file, `${pid}\n`, { flag: "wx", mode: 0o600 });
    return true;
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code === "EEXIST") return false;
    throw e;
  }
}

/**
 * Whether the claim is still `pid`'s. Two runs that both find a stale file can
 * each replace it, and only the last to write it keeps the instance.
 */
export function holdsInstance(file: string, pid: number): boolean {
  return readIfPresent(file).split("\n")[0] === String(pid);
}

export function releaseInstance(file: string, pid: number): void {
  if (holdsInstance(file, pid)) rmSync(file, { force: true });
}

function psql(databaseUrl: string, ...statements: string[]): string {
  const target = psqlTarget(databaseUrl);
  const commands = statements.flatMap((sql) => ["-c", sql]);
  const result = spawnSync(
    "psql",
    ["-X", "-qtA", "-v", "ON_ERROR_STOP=1", ...commands, target.url],
    { encoding: "utf8", env: { ...process.env, ...target.env } },
  );
  if (result.error) {
    throw new Error("couldn't run psql. Is Postgres's bin folder on your PATH?");
  }
  if (result.status !== 0) throw new Error(`psql failed: ${result.stderr.trim()}`);
  return result.stdout.trim();
}

/** This instance's id, which marks the database it creates. */
function databaseId(file: string): string {
  const saved = readIfPresent(file).trim();
  if (saved) return saved;
  const id = randomUUID();
  writeFileSync(file, `${id}\n`, { mode: 0o600 });
  return id;
}

/**
 * Creates the instance's database, or checks that this instance created the one
 * there. The main server can take its database from its own config or secret
 * store, which this script doesn't read, so the name alone proves nothing. The
 * mark is a comment on the database itself, so it can't vouch for one of the
 * same name on another Postgres server. Never drops anything.
 */
function ensureDatabase({ name, url, adminUrl }: InstanceDatabase, id: string): void {
  const mark = `yarvis dev:server ${id}`;
  const found = psql(
    adminUrl,
    `SELECT 'found ' || coalesce(shobj_description(oid, 'pg_database'), '') FROM pg_database WHERE datname = '${name}'`,
  );
  if (!found) {
    console.log(`[dev-server] creating the database ${name}`);
    psql(adminUrl, `CREATE DATABASE "${name}"`, `COMMENT ON DATABASE "${name}" IS '${mark}'`);
  } else if (found !== `found ${mark}`) {
    throw new Error(
      `the database ${name} already exists without this instance's mark. Pick another instance name, ` +
        "or drop the database if it's left over from a removed instance or an interrupted first start.",
    );
  }
  psql(url, "CREATE EXTENSION IF NOT EXISTS vector");
}

function buildServer(): string {
  console.log("[dev-server] building yarvis-server");
  const result = spawnSync(
    "cargo",
    [
      "build",
      "--manifest-path",
      join(ROOT, "server", "Cargo.toml"),
      "--bin",
      "yarvis-server",
      "--message-format=json-render-diagnostics",
    ],
    { encoding: "utf8", stdio: ["ignore", "pipe", "inherit"], maxBuffer: 256 * 1024 * 1024 },
  );
  if (result.error) throw new Error(`couldn't run cargo: ${result.error.message}`);
  if (result.status !== 0) throw new Error("the server didn't build");
  return builtServer(result.stdout);
}

/** The server asks for the passphrase and shows the recovery key itself, on this terminal. */
function initVault(binary: string, config: string, env: NodeJS.ProcessEnv): void {
  console.log("[dev-server] creating this instance's vault");
  const result = spawnSync(binary, ["--config", config, "vault", "init"], {
    env,
    stdio: "inherit",
  });
  if (result.status !== 0) throw new Error("the vault wasn't created");
}

function hasExited(child: ChildProcess): boolean {
  return child.pid === undefined || child.exitCode !== null || child.signalCode !== null;
}

/** Resolves with why `child` ended, including a failure to start. */
function ended(name: string, child: ChildProcess): Promise<string> {
  return new Promise((done) => {
    child.once("error", (e) => done(`${name} didn't start: ${e.message}`));
    child.once("exit", (code, signal) => done(`${name} stopped (${signal ?? `code ${code}`})`));
  });
}

export function stopChild(child: ChildProcess, graceMs = STOP_GRACE_MS): Promise<void> {
  if (hasExited(child)) return Promise.resolve();
  return new Promise((done) => {
    const forceKill = setTimeout(() => child.kill("SIGKILL"), graceMs);
    child.once("exit", () => {
      clearTimeout(forceKill);
      done();
    });
    child.kill("SIGTERM");
  });
}

/** True once the server answers with its database ready, false once `child` has gone. */
export async function serverReady(port: number, child: ChildProcess): Promise<boolean> {
  while (!hasExited(child)) {
    try {
      if ((await fetch(`http://127.0.0.1:${port}/api/health`)).ok) return true;
    } catch {
      // Not listening yet.
    }
    await new Promise((r) => setTimeout(r, 250));
  }
  return false;
}

/** Runs the server, then Vite, until a signal or until either one ends. Answers the exit code. */
async function runUntilStopped(options: {
  binary: string;
  paths: InstancePaths;
  port: number;
  env: NodeJS.ProcessEnv;
  home: string;
  summary: string;
}): Promise<number> {
  const { binary, paths, port, env, home } = options;
  const stopped = new Promise<number>((done) => {
    for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"] as const) {
      process.on(signal, () => done(128 + constants.signals[signal]));
    }
  });

  let stopping = false;
  const children: ChildProcess[] = [];
  const recordPids = () => {
    const pids = [process.pid, ...children.flatMap(({ pid }) => pid ?? [])];
    writeFileSync(paths.pidFile, `${pids.join("\n")}\n`);
  };
  const start = (name: string, command: string, args: string[], childEnv: NodeJS.ProcessEnv) => {
    const child = spawn(command, args, {
      cwd: ROOT,
      env: childEnv,
      stdio: ["ignore", "inherit", "inherit"],
      // Out of the terminal's process group, so closing the terminal doesn't
      // send the server a SIGHUP, which it doesn't shut down cleanly on.
      detached: true,
    });
    children.push(child);
    const failure = ended(name, child).then((reason) => {
      if (!stopping) console.error(`[dev-server] ${reason}`);
      return 1;
    });
    return { child, failure };
  };

  try {
    const server = start("yarvis-server", binary, ["--config", paths.config], env);
    recordPids();

    const ready = serverReady(port + DEV_SERVER_PORT_OFFSET, server.child);
    const exitCode = await Promise.race([
      stopped,
      server.failure,
      // A server that couldn't be spawned counts as gone before its `error`
      // event fires, so wait for the reason instead of starting Vite.
      ready.then((up) => (up ? undefined : server.failure)),
    ]);
    if (exitCode !== undefined) return exitCode;

    const vite = start("vite", VITE_BIN, [], viteEnv(process.env, home, port));
    recordPids();
    console.log(`\n${options.summary}\n`);
    return await Promise.race([stopped, server.failure, vite.failure]);
  } finally {
    stopping = true;
    await Promise.all(children.map((child) => stopChild(child)));
  }
}

async function main(): Promise<number> {
  let args: DevServerArgs;
  try {
    args = parseDevServerArgs(process.argv.slice(2));
  } catch (e) {
    console.error(`${e instanceof Error ? e.message : e}\n\n${USAGE}`);
    return 2;
  }
  if (!existsSync(VITE_BIN)) throw new Error("run `bun install` first");

  const home = homedir();
  const slug = slugify(args.name);
  const paths = instancePaths(home, slug);
  const database = instanceDatabase(
    slug,
    process.env.YARVIS_DEV_POSTGRES_URL || undefined,
    process.env.YARVIS_DATABASE_URL,
  );
  console.log(
    `[dev-server] instance "${slug}", background workers ${args.workers ? "on" : "off (pass --workers to run them)"}`,
  );
  for (const dir of [
    paths.root,
    paths.dataDir,
    paths.settingsDir,
    paths.workspaces,
    paths.agents,
    paths.routines,
    paths.browserInstances,
    paths.tmp,
  ]) {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
  }

  claimInstance(paths.pidFile, process.pid);
  try {
    const binary = buildServer();
    ensureDatabase(database, databaseId(paths.databaseId));
    const port = await resolveDevPort(devPortFor(slug));
    writeFileSync(
      paths.config,
      serverConfig({
        paths,
        serverPort: port + DEV_SERVER_PORT_OFFSET,
        origins: allowedOrigins(port, args.origins),
        databaseUrl: database.url,
      }),
      { mode: 0o600 },
    );
    // `mode` only applies to a new file, and this one can hold a password.
    chmodSync(paths.config, 0o600);
    const env = serverEnv({
      base: process.env,
      home,
      systemTemp: tmpdir(),
      slug,
      paths,
      databaseUrl: database.url,
      workers: args.workers,
    });
    if (!existsSync(paths.vault)) initVault(binary, paths.config, env);
    if (!holdsInstance(paths.pidFile, process.pid)) {
      throw new Error("another run took this instance while it was starting");
    }
    return await runUntilStopped({
      binary,
      paths,
      port,
      env,
      home,
      summary: summary({ slug, port, paths, database: database.name, workers: args.workers }),
    });
  } finally {
    releaseInstance(paths.pidFile, process.pid);
  }
}

// Guarded so the tests can import the helpers above without starting anything.
if (import.meta.main) {
  main().then(
    (code) => process.exit(code),
    (e) => {
      console.error(`[dev-server] ${e instanceof Error ? e.message : e}`);
      process.exit(1);
    },
  );
}
