import { readFileSync } from "node:fs";
import { nextestFilter, readServerTree, selectServerTests } from "./affected-server-tests.ts";

if (process.argv[2]) {
  const path = `server/crates/yarvis-server/src/features/${process.argv[2]}/mod.rs`;
  const s = selectServerTests(readServerTree("."), [{ path, deleted: false }]);
  if (s.kind !== "modules") throw new Error(s.kind);
  console.log(nextestFilter(s.modules.keys()));
} else {
  const xml = readFileSync("server/target/nextest/ci/junit.xml", "utf8");
  const sums = new Map<string, [number, number]>();
  const slow: [number, string][] = [];
  for (const [tag] of xml.matchAll(/<testcase [^>]*>/g)) {
    const at = (n: string) => new RegExp(` ${n}="([^"]*)"`).exec(tag)?.[1] ?? "";
    const name = at("name");
    const time = Number(at("time"));
    const bin = at("classname");
    const key = bin.endsWith("::app") ? `app::${name.split("::")[0]}` : bin;
    const [n, t] = sums.get(key) ?? [0, 0];
    sums.set(key, [n + 1, t + time]);
    slow.push([time, `${key} ${name}`]);
  }
  const rows = [...sums].sort((a, b) => b[1][1] - a[1][1]);
  const note = (title: string, lines: string[]) =>
    console.log(`::notice title=${title}::${lines.join("%0A")}`);
  const text = rows.map(([k, [n, t]]) => `${k} ${n} ${t.toFixed(0)}s`);
  const failed = [...xml.matchAll(/<testcase [^>]*name="([^"]*)"[^>]*>\s*<failure/g)].map((m) => m[1]);
  note("failed", [String(failed.length), ...failed.slice(0, 30)]);
  note("modules1", text.slice(0, 50));
  note("modules2", text.slice(50));
  slow.sort((a, b) => b[0] - a[0]);
  note(
    "slowest",
    slow.slice(0, 25).map(([t, n]) => `${t.toFixed(1)}s ${n}`),
  );
}
