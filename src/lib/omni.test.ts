import { afterAll, describe, expect, it } from "bun:test";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import { streamOmni } from "./omni";

afterAll(() => resetSidecarApi());

describe("streamOmni", () => {
  it("sends only the conversation and model choice, leaving the system prompt to the sidecar", async () => {
    let sentBody: unknown;
    stubSidecarApi({
      streamSSE: async function* (_path: string, init?: RequestInit) {
        sentBody = JSON.parse(String(init?.body));
        yield JSON.stringify({ type: "done" });
      },
    });

    const events = [];
    for await (const evt of streamOmni({
      messages: [{ role: "user", content: "show my tasks" }],
      provider: "anthropic",
      model: "claude-sonnet-5",
    })) {
      events.push(evt);
    }

    expect(events).toEqual([{ type: "done" }]);
    expect(sentBody).toEqual({
      messages: [{ role: "user", content: "show my tasks" }],
      provider: "anthropic",
      model: "claude-sonnet-5",
    });
  });
});
