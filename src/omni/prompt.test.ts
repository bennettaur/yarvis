import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { catalog } from "./catalog.ts";

// yarvis-server embeds this file, since it can't run json-render itself.
const path = join(import.meta.dir, "../../server/crates/yarvis-server/src/features/omni_prompt.md");
const prompt = catalog.prompt({ mode: "inline", editModes: ["patch"] });

describe("omni system prompt", () => {
  it("matches the server's copy of it", async () => {
    // After a catalog change: UPDATE_OMNI_PROMPT=1 bun test src/omni/prompt.test.ts
    if (process.env.UPDATE_OMNI_PROMPT) await Bun.write(path, prompt);
    else expect(readFileSync(path, "utf8")).toBe(prompt);
  });
});
