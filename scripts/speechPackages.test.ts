import { expect, test } from "bun:test";
import { join } from "node:path";

const ROOT = join(import.meta.dir, "..");
const SERVER = "server/crates/yarvis-server/src/features/voice/server.rs";

interface LockedPackage {
  name: string;
  version: string;
}

test("the speech packages the server installs are the versions in uv.lock", async () => {
  const lock = Bun.TOML.parse(await Bun.file(join(ROOT, "uv.lock")).text()) as {
    package: LockedPackage[];
  };
  const locked = new Map(lock.package.map((p) => [p.name, p.version]));

  const source = await Bun.file(join(ROOT, SERVER)).text();
  const constants = source.match(/^const (SERVER|DOWNLOAD)_PACKAGES?\b.*?= [^;]+;/gm);
  const specs = [...(constants ?? []).join("\n").matchAll(/"([^"]+)"/g)].map((m) => m[1]);

  const expected = ["mlx-audio[server]", "misaki[en]", "setuptools", "huggingface_hub"].map(
    (name) => `${name}==${locked.get(name.replace(/\[.*/, "").replace("_", "-"))}`,
  );
  expect(specs).toEqual(expected);
});
