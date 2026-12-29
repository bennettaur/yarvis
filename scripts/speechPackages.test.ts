import { expect, test } from "bun:test";
import { join } from "node:path";

const ROOT = join(import.meta.dir, "..");
const SERVER = "server/crates/yarvis-server/src/features/voice/server.rs";
const LAUNCHER_TEST = "server/crates/yarvis-server/assets/voice/speech_server_test.py";

interface LockedPackage {
  name: string;
  version: string;
}

async function lockedVersions(): Promise<Map<string, string>> {
  const lock = Bun.TOML.parse(await Bun.file(join(ROOT, "uv.lock")).text()) as {
    package: LockedPackage[];
  };
  return new Map(lock.package.map((p) => [p.name, p.version]));
}

test("the speech packages the server installs are the versions in uv.lock", async () => {
  const locked = await lockedVersions();
  const source = await Bun.file(join(ROOT, SERVER)).text();
  const constants = source.match(/^const (SERVER|DOWNLOAD)_PACKAGES?\b.*?= [^;]+;/gm);
  const specs = [...(constants ?? []).join("\n").matchAll(/"([^"]+)"/g)].map((m) => m[1]);

  const expected = ["mlx-audio[server]", "misaki[en]", "huggingface_hub"].map(
    (name) => `${name}==${locked.get(name.replace(/\[.*/, "").replace("_", "-"))}`,
  );
  expect(specs).toEqual(expected);
});

test("the launcher's tests run on the versions in uv.lock", async () => {
  const locked = await lockedVersions();
  const source = await Bun.file(join(ROOT, LAUNCHER_TEST)).text();
  const dependencies = source.match(/^# dependencies = (\[.*\])$/m)?.[1] ?? "[]";
  const expected = ["fastapi", "httpx"].map((name) => `${name}==${locked.get(name)}`);
  expect(JSON.parse(dependencies)).toEqual(expected);
});
