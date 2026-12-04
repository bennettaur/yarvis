import { describe, expect, it } from "bun:test";
// yarvis-server embeds this file, since it can't run json-render itself.
import serverPrompt from "../../../server/crates/yarvis-server/src/features/omni_prompt.md" with {
  type: "text",
};
import { catalog } from "./catalog.ts";

const prompt = catalog.prompt({ mode: "inline", editModes: ["patch"] });
const path = `${import.meta.dir}/../../../server/crates/yarvis-server/src/features/omni_prompt.md`;

describe("omni system prompt", () => {
  it("matches the server's copy of it", async () => {
    // After a catalog change: UPDATE_OMNI_PROMPT=1 bun test src/omni/prompt.test.ts
    if (process.env.UPDATE_OMNI_PROMPT) await Bun.write(path, prompt);
    else expect(serverPrompt).toBe(prompt);
  });
});
