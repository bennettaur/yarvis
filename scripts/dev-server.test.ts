import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import { spawn } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DEV_SERVER_PORT_OFFSET } from "./dev-instance.ts";
import {
  allowedOrigins,
  builtServer,
  claimInstance,
  holdsInstance,
  instanceDatabase,
  instancePaths,
  isolatedEnv,
  parseDevServerArgs,
  psqlTarget,
  releaseInstance,
  serverConfig,
  serverEnv,
  serverReady,
  stopChild,
  summary,
  viteEnv,
} from "./dev-server.ts";

const HOME = "/Users/someone";
const paths = instancePaths(HOME, "try-it");

describe("parseDevServerArgs", () => {
  it("leaves the background workers off unless asked", () => {
    expect(parseDevServerArgs(["try-it"])).toEqual({ name: "try-it", workers: false, origins: [] });
    expect(parseDevServerArgs(["try-it", "--workers"]).workers).toBe(true);
  });

  it("takes several origins and writes them as a browser would", () => {
    const args = ["x", "--origin", "https://Mac.tail1.ts.net/", "--origin=https://b.ts.net:8443"];
    expect(parseDevServerArgs(args).origins).toEqual([
      "https://mac.tail1.ts.net",
      "https://b.ts.net:8443",
    ]);
  });

  it("refuses an origin that is more than a scheme, host and port", () => {
    for (const origin of [
      "mac.ts.net",
      "ftp://mac.ts.net",
      "https://mac.ts.net/path",
      "https://me@mac.ts.net",
      "https://mac.ts.net/?q",
    ]) {
      expect(() => parseDevServerArgs(["x", "--origin", origin])).toThrow("--origin");
    }
  });

  it("refuses a missing name, a second name and an unknown flag", () => {
    expect(() => parseDevServerArgs([])).toThrow("name the instance");
    expect(() => parseDevServerArgs(["a", "b"])).toThrow("unexpected argument: b");
    expect(() => parseDevServerArgs(["a", "--wokers"])).toThrow();
  });
});

describe("instancePaths", () => {
  it("keeps everything in the instance's own folder", () => {
    const root = `${HOME}/.yarvis-dev/try-it`;
    expect(paths).toEqual({
      root,
      config: `${root}/server.toml`,
      databaseId: `${root}/database-id`,
      dataDir: `${root}/data`,
      vault: `${root}/data/vault.json`,
      setupCode: `${root}/data/setup-code`,
      settingsDir: `${root}/settings`,
      settings: `${root}/settings/settings.json`,
      workspaces: `${root}/workspaces`,
      agents: `${root}/agents`,
      routines: `${root}/routines`,
      browserInstances: `${root}/browser/instances`,
      tmp: `${root}/tmp`,
      pidFile: `${root}/running.pid`,
    });
  });
});

describe("instanceDatabase", () => {
  it("names the database after the instance", () => {
    expect(instanceDatabase("try-it")).toEqual({
      name: "yarvis_dev_try_it",
      url: "postgres://localhost:5432/yarvis_dev_try_it",
      adminUrl: "postgres://localhost:5432/postgres",
    });
  });

  it("keeps the server's host and login but not the database it names", () => {
    const { url, adminUrl } = instanceDatabase(
      "x",
      "postgres://me:pw@db:6000/yarvis?sslmode=require",
    );
    expect(url).toBe("postgres://me:pw@db:6000/yarvis_dev_x?sslmode=require");
    expect(adminUrl).toBe("postgres://me:pw@db:6000/postgres?sslmode=require");
  });

  it("refuses the main database, however its URL names it", () => {
    for (const main of [
      "postgres://localhost/yarvis_dev_x",
      "postgres://h/a?dbname=yarvis_dev_x",
    ]) {
      expect(() => instanceDatabase("x", undefined, main)).toThrow("may be your main one");
    }
    expect(instanceDatabase("x", undefined, "postgres://localhost/yarvis").name).toBe(
      "yarvis_dev_x",
    );
  });

  it("refuses a query that would connect somewhere else", () => {
    expect(() => instanceDatabase("x", "postgres://localhost?dbname=yarvis")).toThrow("dbname");
  });

  it("refuses a URL without slashes, which would keep its own database", () => {
    expect(() => instanceDatabase("x", "postgres:localhost/yarvis")).toThrow("isn't a postgres://");
  });

  it("leaves the password out of its errors", () => {
    for (const url of ["mysql://me:s3cret@h/d", "s3cret", "postgres://me:s3cret@h/?db=x"]) {
      let message = "";
      try {
        instanceDatabase("x", url);
      } catch (e) {
        message = String(e);
      }
      expect(message).toContain("YARVIS_DEV_POSTGRES_URL");
      expect(message).not.toContain("s3cret");
    }
  });
});

describe("psqlTarget", () => {
  it("moves the password from the arguments to the environment", () => {
    expect(psqlTarget("postgres://me:p%40ss@h/d")).toEqual({
      url: "postgres://me@h/d",
      env: { PGPASSWORD: "p@ss" },
    });
    expect(psqlTarget("postgres://me@h/d?password=pw")).toEqual({
      url: "postgres://me@h/d",
      env: { PGPASSWORD: "pw" },
    });
    expect(psqlTarget("postgres://h/d")).toEqual({ url: "postgres://h/d", env: {} });
  });
});

describe("serverConfig", () => {
  const origins = allowedOrigins(1430, ["https://mac.ts.net", "http://localhost:1430"]);
  const config = Bun.TOML.parse(
    serverConfig({ paths, serverPort: 7430, origins, databaseUrl: "postgres://h/yarvis_dev_x" }),
  );

  it("stays on loopback with its own vault, data and database", () => {
    expect(config).toEqual({
      server: { bind: "127.0.0.1:7430", data_dir: paths.dataDir },
      auth: { origins },
      secrets: { backend: "vault" },
      database: { url: "postgres://h/yarvis_dev_x" },
    });
  });

  it("allows the page, the server itself and each extra origin once", () => {
    expect(origins).toEqual([
      "http://localhost:1430",
      "http://127.0.0.1:1430",
      "http://localhost:7430",
      "http://127.0.0.1:7430",
      "https://mac.ts.net",
    ]);
  });
});

describe("the environment", () => {
  const base = {
    PATH: "/bin",
    YARVIS_DATABASE_URL: "postgres://localhost/yarvis",
    YARVIS_SESSION_TOKEN: "tok",
    YARVIS_DEV_PORT: "1420",
    TAURI_DEV_HOST: "192.168.1.2",
    SSH_AUTH_SOCK: `${HOME}/.yarvis/server/ssh-agent.sock`,
  };
  const options = {
    base,
    home: HOME,
    systemTemp: "/var/folders/x/T",
    slug: "try-it",
    paths,
    databaseUrl: "postgres://h/yarvis_dev_try_it",
    workers: false,
  };

  it("drops everything that points at the main instance", () => {
    expect(isolatedEnv(base, HOME)).toEqual({ PATH: "/bin" });
  });

  it("drops the desktop app's ssh-agent, which is outside ~/.yarvis", () => {
    const socket = `${HOME}/Library/Application Support/com.mikebennett.yarvis/server/ssh-agent.sock`;
    expect(isolatedEnv({ SSH_AUTH_SOCK: socket }, HOME)).toEqual({});
  });

  it("keeps an ssh-agent that isn't Yarvis's, and a shell without one", () => {
    for (const env of [
      { SSH_AUTH_SOCK: "/tmp/agent.sock" },
      { SSH_AUTH_SOCK: `${HOME}/Library/Group Containers/1password/t/agent.sock` },
      { PATH: "/bin" },
    ]) {
      expect(isolatedEnv(env, HOME)).toEqual(env);
    }
  });

  it("points the server at the instance's own state", () => {
    expect(serverEnv(options)).toEqual({
      PATH: "/bin",
      YARVIS_INSTANCE: "try-it",
      YARVIS_BACKGROUND_WORKERS: "0",
      YARVIS_DATABASE_URL: "postgres://h/yarvis_dev_try_it",
      YARVIS_SETTINGS_PATH: paths.settings,
      YARVIS_WORKSPACES_ROOT: paths.workspaces,
      YARVIS_AGENTS_DIR: paths.agents,
      YARVIS_ROUTINES_DIR: paths.routines,
      YARVIS_BROWSER_INSTANCES_DIR: paths.browserInstances,
    });
    expect(serverEnv({ ...options, workers: true }).YARVIS_BACKGROUND_WORKERS).toBe("1");
  });

  it("replaces a shared temp folder, which would send files to ~/.yarvis", () => {
    expect(serverEnv({ ...options, systemTemp: "/tmp/" }).TMPDIR).toBe(paths.tmp);
    expect(serverEnv({ ...options, systemTemp: "/private/tmp" }).TMPDIR).toBe(paths.tmp);
  });

  it("gives Vite only its port", () => {
    expect(viteEnv(base, HOME, 1430)).toEqual({ PATH: "/bin", YARVIS_DEV_PORT: "1430" });
  });
});

describe("summary", () => {
  const options = { slug: "try-it", port: 1430, paths, database: "yarvis_dev_try_it" };

  it("names the instance, its addresses and where the setup code is", () => {
    const text = summary({ ...options, workers: false });
    for (const part of [
      "try-it",
      "http://localhost:1430",
      "http://127.0.0.1:7430",
      paths.setupCode,
      "off (pass --workers",
    ]) {
      expect(text).toContain(part);
    }
  });

  it("says when the background workers run", () => {
    expect(summary({ ...options, workers: true })).toMatch(/Workers: +on$/m);
  });
});

describe("builtServer", () => {
  it("reads the binary's path from cargo's messages", () => {
    const artifact = (name: string, executable: string | null) =>
      JSON.stringify({ reason: "compiler-artifact", target: { name }, executable });
    const output = [
      artifact("serde", null),
      "not json",
      artifact("yarvis-server", null),
      artifact("other-tool", "/target/debug/other-tool"),
      artifact("yarvis-server", "/target/debug/yarvis-server"),
      JSON.stringify({ reason: "build-finished", success: true }),
    ].join("\n");
    expect(builtServer(output)).toBe("/target/debug/yarvis-server");
  });

  it("fails when nothing was built", () => {
    expect(() => builtServer("")).toThrow("no yarvis-server binary");
  });
});

describe("claimInstance", () => {
  let dir: string;
  let file: string;
  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), "dev-server-"));
    file = join(dir, "running.pid");
  });
  afterEach(() => rmSync(dir, { recursive: true, force: true }));

  it("refuses while the launcher or its server is still running", () => {
    writeFileSync(file, "10\n11\n");
    expect(() => claimInstance(file, 20, (pid) => pid === 11)).toThrow("process 11");
    expect(readFileSync(file, "utf8")).toBe("10\n11\n");
  });

  it("claims an instance nobody has started", () => {
    claimInstance(file, 20);
    expect(readFileSync(file, "utf8")).toBe("20\n");
  });

  it("sees a live process without being told", () => {
    writeFileSync(file, `${process.pid}\n`);
    expect(() => claimInstance(file, 20)).toThrow(`process ${process.pid}`);
  });

  it("takes over from a run that has gone", async () => {
    const child = spawn("true");
    await new Promise((done) => child.once("exit", done));
    writeFileSync(file, `${child.pid}\n`);
    claimInstance(file, 20);
    expect(readFileSync(file, "utf8")).toBe("20\n");
  });

  it("releases only its own claim", () => {
    claimInstance(file, 20);
    expect(holdsInstance(file, 20)).toBe(true);
    expect(holdsInstance(file, 2)).toBe(false);
    releaseInstance(file, 21);
    expect(existsSync(file)).toBe(true);
    releaseInstance(file, 20);
    expect(existsSync(file)).toBe(false);
  });
});

describe("stopChild", () => {
  const started = (script: string) => {
    const child = spawn("/bin/sh", ["-c", script], { stdio: ["ignore", "pipe", "ignore"] });
    return new Promise<typeof child>((done) => child.stdout.once("data", () => done(child)));
  };

  it("lets a process that stops when asked end on its own", async () => {
    const child = await started("trap 'exit 3' TERM; echo up; while :; do sleep 0.05; done");
    await stopChild(child);
    expect(child.exitCode).toBe(3);
  });

  it("kills one that ignores the request", async () => {
    const child = await started("trap '' TERM; echo up; while :; do sleep 0.05; done");
    await stopChild(child, 50);
    expect(child.signalCode).toBe("SIGKILL");
  });
});

describe("serverReady", () => {
  it("waits until the health check passes", async () => {
    const child = spawn("sleep", ["60"]);
    let asked = 0;
    const server = createServer((request, response) => {
      // The test DOM's fetch sends a CORS preflight first.
      const status = request.method === "OPTIONS" ? 204 : ++asked < 2 ? 503 : 200;
      response.writeHead(status, { "access-control-allow-origin": "*" }).end();
    });
    await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
    try {
      expect(await serverReady((server.address() as AddressInfo).port, child)).toBe(true);
      expect(asked).toBe(2);
    } finally {
      server.close();
      await stopChild(child);
    }
  });

  it("gives up on a server that has gone", async () => {
    const child = spawn("true");
    await new Promise((done) => child.once("exit", done));
    expect(await serverReady(1, child)).toBe(false);
  });
});

// The whole command, with stubs for psql, cargo, the server and the `node` that
// runs Vite. The server stub exits when asked to serve, unless a test tells it to
// stay up or to answer the health check, which starts Vite.
describe("bun run dev:server", () => {
  // macOS checks each new executable on its first run, which can take seconds.
  const TIMEOUT_MS = 60_000;
  let bin: string;
  let dir: string;
  let home: string;
  let root: string;
  const at = (name: string) => join(dir, name);
  const log = (name: string) => (existsSync(at(name)) ? readFileSync(at(name), "utf8") : "");
  const script = (name: string, body: string) =>
    writeFileSync(join(bin, name), `#!/bin/sh\ndir="$HOME/.."\n${body}\n`, { mode: 0o755 });

  beforeAll(() => {
    bin = mkdtempSync(join(tmpdir(), "dev-server-bin-"));
    // Answers the lookup from `found`, which COMMENT ON DATABASE fills in.
    script(
      "psql",
      `echo "$*" >> "$dir/psql.log"
case "$*" in
  *"SELECT 'found '"*) cat "$dir/found" 2>/dev/null; exit 0 ;;
  *"CREATE DATABASE"*)
    [ ! -e "$dir/fail-create" ] || exit 1
    echo "$*" | sed "s/.* IS '\\([^']*\\)'.*/found \\1/" > "$dir/found" ;;
esac`,
    );
    const artifact = {
      reason: "compiler-artifact",
      target: { name: "yarvis-server" },
      executable: join(bin, "server"),
    };
    script(
      "cargo",
      `[ ! -e "$dir/steal" ] || echo 1 > "$HOME/.yarvis-dev/try-it/running.pid"
echo '${JSON.stringify(artifact)}'`,
    );
    script(
      "server",
      `echo "ran $*" >> "$dir/server.log"
env | grep -E '^(YARVIS_|SSH_AUTH_SOCK)' >> "$dir/server.log"
case "$*" in *"vault init") touch "$HOME/.yarvis-dev/try-it/data/vault.json"; exit 0 ;; esac
[ ! -e "$dir/healthy" ] || exec "${process.execPath}" "${join(bin, "health.ts")}" "$2" "$dir"
[ -e "$dir/stay" ] || exit 1
trap 'echo stopped >> "$dir/server.log"; exit 0' TERM
echo up >> "$dir/server.log"
while [ -e "$dir/stay" ]; do sleep 0.05; done`,
    );
    writeFileSync(
      join(bin, "health.ts"),
      `import { appendFileSync, readFileSync } from "node:fs";
const [config, dir] = process.argv.slice(2);
process.on("SIGTERM", () => {
  appendFileSync(dir + "/server.log", "stopped\\n");
  process.exit(0);
});
const [hostname, port] = Bun.TOML.parse(readFileSync(config, "utf8")).server.bind.split(":");
Bun.serve({
  hostname,
  port,
  fetch: ({ url }) => new Response(null, { status: url.endsWith("/api/health") ? 200 : 404 }),
});
`,
    );
    script(
      "node",
      `trap 'echo stopped >> "$dir/vite.log"; exit 0' TERM
echo "$$ $(basename "$1") $YARVIS_DEV_PORT" >> "$dir/vite.log"
while [ -e "$dir/healthy" ]; do sleep 0.05; done`,
    );
  });
  afterAll(() => rmSync(bin, { recursive: true, force: true }));

  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), "dev-server-run-"));
    home = at("home");
    root = join(home, ".yarvis-dev", "try-it");
    mkdirSync(home);
  });
  afterEach(() => rmSync(dir, { recursive: true, force: true }));

  const launch = (env: Record<string, string> = {}) => {
    const child = spawn(process.execPath, [join(import.meta.dirname, "dev-server.ts"), "try-it"], {
      // Bun reads a `.env` in the working folder, and the repo may have one.
      cwd: dir,
      env: { PATH: `${bin}:/usr/bin:/bin`, HOME: home, TMPDIR: dir, ...env },
      stdio: ["ignore", "ignore", "pipe"],
      // A process group of its own, as a terminal gives a command.
      detached: true,
    });
    let stderr = "";
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    const ended = new Promise<{ code: number | null; stderr: string }>((done) =>
      child.once("close", (code) => done({ code, stderr })),
    );
    return { child, ended };
  };
  const run = (env?: Record<string, string>) => launch(env).ended;

  it(
    "starts the server only on the instance's own state",
    async () => {
      const { stderr } = await run({
        YARVIS_DATABASE_URL: "postgres://localhost/yarvis",
        YARVIS_SETTINGS_PATH: "/main/settings.json",
        YARVIS_SESSION_TOKEN: "main-token",
        SSH_AUTH_SOCK: `${home}/.yarvis/server/ssh-agent.sock`,
      });
      expect(stderr).toContain("yarvis-server stopped (code 1)");
      const config = join(root, "server.toml");
      const [, init, serve] = log("server.log").split("ran ");
      expect(init).toStartWith(`--config ${config} vault init\n`);
      expect(serve).toStartWith(`--config ${config}\n`);
      for (const started of [init, serve]) {
        expect(started?.trim().split("\n").slice(1).sort()).toEqual([
          `YARVIS_AGENTS_DIR=${root}/agents`,
          "YARVIS_BACKGROUND_WORKERS=0",
          `YARVIS_BROWSER_INSTANCES_DIR=${root}/browser/instances`,
          "YARVIS_DATABASE_URL=postgres://localhost:5432/yarvis_dev_try_it",
          "YARVIS_INSTANCE=try-it",
          `YARVIS_ROUTINES_DIR=${root}/routines`,
          `YARVIS_SETTINGS_PATH=${root}/settings/settings.json`,
          `YARVIS_WORKSPACES_ROOT=${root}/workspaces`,
        ]);
      }
      expect(Bun.TOML.parse(readFileSync(config, "utf8"))).toMatchObject({
        secrets: { backend: "vault" },
        database: { url: "postgres://localhost:5432/yarvis_dev_try_it" },
      });
      expect(statSync(config).mode & 0o777).toBe(0o600);
      expect(existsSync(join(home, ".yarvis"))).toBe(false);
      expect(existsSync(join(root, "running.pid"))).toBe(false);
    },
    TIMEOUT_MS,
  );

  it(
    "uses the database it created again",
    async () => {
      await run();
      const { stderr } = await run();
      expect(stderr).toContain("yarvis-server stopped (code 1)");
      expect(log("psql.log").match(/CREATE DATABASE/g)).toHaveLength(1);
    },
    TIMEOUT_MS,
  );

  it(
    "leaves a database it didn't create alone, even after an earlier run",
    async () => {
      for (const comment of ["", "yarvis dev:server another-instance"]) {
        writeFileSync(at("found"), `found ${comment}\n`);
        const { code, stderr } = await run();
        expect(code).toBe(1);
        expect(stderr).toContain("without this instance's mark");
      }
      expect(log("psql.log")).not.toContain("CREATE");
      expect(log("server.log")).toBe("");

      rmSync(at("found"));
      await run();
      rmSync(at("server.log"));
      writeFileSync(at("found"), "found \n");
      expect((await run()).stderr).toContain("without this instance's mark");
      expect(log("server.log")).toBe("");
    },
    TIMEOUT_MS,
  );

  it(
    "refuses the shell's own database without connecting",
    async () => {
      const { code, stderr } = await run({
        YARVIS_DATABASE_URL: "postgres://localhost/yarvis_dev_try_it",
      });
      expect(code).toBe(1);
      expect(stderr).toContain("may be your main one");
      expect(log("psql.log")).toBe("");
    },
    TIMEOUT_MS,
  );

  it(
    "finishes a first run that couldn't create the database",
    async () => {
      writeFileSync(at("fail-create"), "");
      expect((await run()).stderr).toContain("psql failed");
      expect(log("server.log")).toBe("");
      rmSync(at("fail-create"));
      expect((await run()).stderr).toContain("yarvis-server stopped (code 1)");
    },
    TIMEOUT_MS,
  );

  it(
    "stops the server and frees the instance when the terminal closes",
    async () => {
      writeFileSync(at("stay"), "");
      const { child, ended } = launch();
      while (!log("server.log").includes("up\n") && child.exitCode === null) await Bun.sleep(20);
      const pidFile = join(root, "running.pid");
      const recorded = () => readFileSync(pidFile, "utf8").trim().split("\n");
      // The server can be up before the launcher has written its process ID down.
      while (recorded().length < 2 && child.exitCode === null) await Bun.sleep(20);
      const [launcher, server] = recorded();
      expect(launcher).toBe(String(child.pid));
      expect(Number(server)).toBeGreaterThan(0);
      expect((await run()).stderr).toContain(`already running (process ${child.pid})`);

      // A closing terminal signals the whole group, not only the launcher.
      process.kill(-(child.pid as number), "SIGHUP");
      expect((await ended).code).toBe(129);
      expect(log("server.log")).toEndWith("up\nstopped\n");
      expect(existsSync(pidFile)).toBe(false);
    },
    TIMEOUT_MS,
  );

  it(
    "starts Vite once the server answers, and records its process",
    async () => {
      writeFileSync(at("healthy"), "");
      const { child, ended } = launch();
      while (!log("vite.log").includes("\n") && child.exitCode === null) await Bun.sleep(20);
      const pidFile = join(root, "running.pid");
      const [vitePid, program, vitePort] = log("vite.log").trim().split(" ");
      expect(program).toBe("vite");
      const config = Bun.TOML.parse(readFileSync(join(root, "server.toml"), "utf8")) as {
        server: { bind: string };
      };
      expect(config.server.bind).toBe(`127.0.0.1:${Number(vitePort) + DEV_SERVER_PORT_OFFSET}`);
      const recorded = () => readFileSync(pidFile, "utf8").trim().split("\n");
      // Vite can start before the launcher has written its process ID down.
      while (recorded().length < 3 && child.exitCode === null) await Bun.sleep(20);
      expect(recorded()).toEqual([String(child.pid), expect.any(String), vitePid]);

      child.kill("SIGTERM");
      expect((await ended).code).toBe(143);
      expect(log("vite.log")).toEndWith("\nstopped\n");
      expect(log("server.log")).toEndWith("stopped\n");
      expect(existsSync(pidFile)).toBe(false);
    },
    TIMEOUT_MS,
  );

  it(
    "gives up when another run takes the instance while it starts",
    async () => {
      writeFileSync(at("steal"), "");
      expect((await run()).stderr).toContain("another run took this instance");
      expect(log("server.log").match(/^ran /gm)).toHaveLength(1);
      expect(readFileSync(join(root, "running.pid"), "utf8")).toBe("1\n");
    },
    TIMEOUT_MS,
  );
});
