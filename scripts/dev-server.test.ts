import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  allowedOrigins,
  builtServer,
  checkDatabaseIsOurs,
  claimInstance,
  instanceDatabase,
  instancePaths,
  isolatedEnv,
  parseDevServerArgs,
  psqlTarget,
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
    for (const path of Object.values(paths)) {
      expect(path.startsWith(`${HOME}/.yarvis-dev/try-it`)).toBe(true);
    }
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

  it("keeps an ssh-agent that isn't Yarvis's", () => {
    expect(isolatedEnv({ SSH_AUTH_SOCK: "/tmp/agent.sock" }, HOME)).toEqual({
      SSH_AUTH_SOCK: "/tmp/agent.sock",
    });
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

  it("takes over from a run that has gone", () => {
    writeFileSync(file, "10\n11\n");
    claimInstance(file, 20, () => false);
    expect(readFileSync(file, "utf8")).toBe("20\n");
  });
});

describe("checkDatabaseIsOurs", () => {
  it("refuses a database that exists before the instance's first run", () => {
    const missing = join(tmpdir(), "no-such-instance", "server.toml");
    expect(() => checkDatabaseIsOurs("yarvis_dev_x", true, missing)).toThrow("already exists");
    expect(() => checkDatabaseIsOurs("yarvis_dev_x", false, missing)).not.toThrow();
    expect(() => checkDatabaseIsOurs("yarvis_dev_x", true, import.meta.path)).not.toThrow();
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
      await serverReady((server.address() as AddressInfo).port, child);
      expect(asked).toBe(2);
    } finally {
      server.close();
      await stopChild(child);
    }
  });
});
