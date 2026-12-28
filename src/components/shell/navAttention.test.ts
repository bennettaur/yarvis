import { describe, expect, it } from "bun:test";
import type { AttentionItem, AttentionNavTarget } from "../../lib/attention";
import { waitingByTab } from "./navAttention";

const item = (id: string, navTarget: AttentionNavTarget | null): AttentionItem => ({
  id,
  seq: 1,
  source: "system",
  sessionKey: `heads-down:${id}`,
  workspaceId: null,
  kind: "info",
  category: "general",
  title: "Heads down has a question",
  body: null,
  status: "pending",
  navTarget,
  createdAt: "2026-01-01T00:00:00Z",
  updatedAt: "2026-01-01T00:00:00Z",
});

describe("waitingByTab", () => {
  it("counts the items that open Heads down or Reflect, and no others", () => {
    expect(
      waitingByTab([
        item("a", { type: "heads-down" }),
        item("b", { type: "heads-down" }),
        item("c", { type: "chat" }),
        item("d", null),
        item("e", { type: "verification-report", reportId: "r1" }),
      ]),
    ).toEqual({ "heads-down": 2, reflect: 1 });
  });

  it("leaves a page with nothing waiting out", () => {
    expect(waitingByTab([item("c", { type: "chat" })])).toEqual({});
  });
});
