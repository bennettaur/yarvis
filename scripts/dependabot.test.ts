import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { basename, dirname, join } from "node:path";

const ROOT = join(import.meta.dir, "..");

interface Entry {
  "package-ecosystem": string;
  directory?: string;
  directories?: string[];
  cooldown?: { "default-days"?: number };
  groups?: Record<string, { patterns?: string[] }>;
}

const read = (path: string) => Bun.file(join(ROOT, path)).text();

const { updates } = Bun.YAML.parse(await read(".github/dependabot.yml")) as { updates: Entry[] };
const directoriesOf = (entry: Entry) => entry.directories ?? [entry.directory ?? ""];

/** The file that marks a project of each ecosystem. */
const ECOSYSTEM_BY_FILE: Record<string, string> = {
  "bun.lock": "bun",
  "Cargo.lock": "cargo",
  "uv.lock": "uv",
  "settings.gradle.kts": "gradle",
  "Package.resolved": "swift",
};

test("every project with locked dependencies gets version updates", () => {
  const files = spawnSync("git", ["ls-files"], { cwd: ROOT, encoding: "utf8" }).stdout.split("\n");
  const projects = files.flatMap((file) => {
    const ecosystem = ECOSYSTEM_BY_FILE[basename(file)];
    return ecosystem ? [`${ecosystem} ${join("/", dirname(file))}`] : [];
  });
  const covered = updates.flatMap((entry) =>
    directoriesOf(entry).map((directory) => `${entry["package-ecosystem"]} ${directory}`),
  );

  // Workflows have no lockfile to find them by.
  expect(covered.sort()).toEqual([...projects, "github-actions /"].sort());
});

test("every cooldown matches the minimum release age Bun and Cargo enforce", async () => {
  const bunfigs = await Promise.all(["bunfig.toml", "video/bunfig.toml"].map(read));
  const bunDays = bunfigs.map((text) => {
    const { install } = Bun.TOML.parse(text) as { install: { minimumReleaseAge: number } };
    return install.minimumReleaseAge / (24 * 60 * 60);
  });
  const cargo = Bun.TOML.parse(await read(".cargo/config.toml")) as {
    registry: { "global-min-publish-age": string };
  };
  const cargoDays = Number.parseInt(cargo.registry["global-min-publish-age"], 10);

  const cooldowns = updates.map((entry) => entry.cooldown?.["default-days"]);
  expect(new Set([...cooldowns, ...bunDays, cargoDays])).toEqual(new Set([7]));
});

test("every group pattern matches a dependency", async () => {
  const dependenciesIn: Record<string, (directory: string) => Promise<string[]>> = {
    bun: async (directory) => {
      const manifest = JSON.parse(await read(join(directory, "package.json")));
      return Object.keys({ ...manifest.dependencies, ...manifest.devDependencies });
    },
    cargo: async (directory) => {
      const lock = Bun.TOML.parse(await read(join(directory, "Cargo.lock"))) as {
        package: { name: string }[];
      };
      return lock.package.map((p) => p.name);
    },
  };

  const unmatched: string[] = [];
  for (const entry of updates) {
    const patterns = Object.values(entry.groups ?? {}).flatMap((group) => group.patterns ?? []);
    if (patterns.length === 0) continue;
    const ecosystem = entry["package-ecosystem"];
    const listDependencies = dependenciesIn[ecosystem];
    if (!listDependencies)
      throw new Error(`Add ${ecosystem} to dependenciesIn to check its patterns.`);
    const installed = (await Promise.all(directoriesOf(entry).map(listDependencies))).flat();
    unmatched.push(
      ...patterns.filter((pattern) => !installed.some((name) => new Bun.Glob(pattern).match(name))),
    );
  }
  expect(unmatched).toEqual([]);
});
