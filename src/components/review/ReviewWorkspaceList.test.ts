import { describe, expect, it } from "bun:test";
import type { ReviewWorkspaceSummary } from "../../lib/reviewWorkspaces/api";
import { sortReviewWorkspaces } from "./ReviewWorkspaceList";

const ws = (id: string, createdAt: string, lastOpenedAt: string | null) =>
  ({ id, createdAt, lastOpenedAt }) as ReviewWorkspaceSummary;

describe("sortReviewWorkspaces", () => {
  it("lists the newest workspace first, however recently the others were opened", () => {
    const list = [
      ws("old", "2026-10-01T00:00:00.000Z", "2026-12-10T00:00:00.000Z"),
      ws("new", "2026-10-05T00:00:00.000Z", null),
      ws("middle", "2026-10-03T00:00:00.000Z", "2026-12-11T00:00:00.000Z"),
    ];
    expect(sortReviewWorkspaces(list).map((w) => w.id)).toEqual(["new", "middle", "old"]);
  });
});
