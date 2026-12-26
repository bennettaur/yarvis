import { afterAll, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, renderToHtml, textOf, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

const BASE = {
  kind: "fact",
  sourceRef: null,
  metadata: null,
  createdAt: "2026-10-08T10:00:00.000Z",
  supersededAt: null,
  validFrom: "2026-10-08T10:00:00.000Z",
  confirmedAt: "2026-10-08T10:00:00.000Z",
  confirmCount: 0,
};

const MEMORIES = [
  {
    ...BASE,
    id: "m1",
    content: "GitHub is down",
    validUntil: "2026-10-08T11:00:00.000Z",
    validity: "expired",
  },
  {
    ...BASE,
    id: "m2",
    content: "The user is on vacation",
    validFrom: "2026-10-20T00:00:00.000Z",
    validUntil: null,
    validity: "upcoming",
  },
  {
    ...BASE,
    id: "m3",
    content: "The deploy freeze holds",
    validUntil: "2099-01-01T00:00:00.000Z",
    validity: "current",
  },
  {
    ...BASE,
    id: "m4",
    content: "The user prefers dark mode",
    validUntil: null,
    validity: "current",
  },
];

const HITS = [
  { ...MEMORIES[3], id: "h1", score: 0.7, similarity: 0.4, wordMatch: 1, strength: 1 },
  { ...MEMORIES[3], id: "h2", score: 0.3, similarity: 0.3, strength: 1 },
];

stubSidecarApi({
  getHealth: async () => ({
    status: "ok",
    service: "sidecar",
    uptimeMs: 0,
    ready: true,
    phase: "ready" as const,
  }),
  getStatus: async () => ({
    service: "sidecar",
    databaseConfigured: true,
    providers: { anthropic: false, gemini: false, cerebras: false, huggingface: false },
  }),
  getDbHealth: async () => ({ configured: true, reachable: true }),
  streamSSE: async function* streamSSE() {},
  sidecarFetch: async (path: string) =>
    new Response(
      JSON.stringify(
        path.startsWith("/api/memory/search")
          ? HITS
          : { items: MEMORIES, total: MEMORIES.length, limit: 50, offset: 0 },
      ),
      {
        status: 200,
        headers: { "content-type": "application/json" },
      },
    ),
});

const MemoryLibrary = (await import("./MemoryLibrary")).default;

/** The rendered line for one memory, from its content to the next memory's. */
function lineFor(text: string, content: string): string {
  const from = text.indexOf(content);
  const next = MEMORIES.map((m) => text.indexOf(m.content, from + content.length))
    .filter((i) => i > from)
    .sort((a, b) => a - b)[0];
  return text.slice(from, next);
}

describe("MemoryLibrary", () => {
  it("marks an expired memory and says when it expired", async () => {
    const text = textOf(await renderToHtml(createElement(MemoryLibrary)));
    expect(text).toContain("expired");
    expect(lineFor(text, "GitHub is down")).toContain("· expired ");
  });

  it("marks an upcoming memory and says when it starts", async () => {
    const text = textOf(await renderToHtml(createElement(MemoryLibrary)));
    expect(text).toContain("upcoming");
    expect(lineFor(text, "The user is on vacation")).toContain("· from ");
  });

  it("shows when a current memory with a window ends, and nothing for an open-ended one", async () => {
    const text = textOf(await renderToHtml(createElement(MemoryLibrary)));
    expect(lineFor(text, "The deploy freeze holds")).toContain("· until ");
    const openEnded = lineFor(text, "The user prefers dark mode");
    expect(openEnded).not.toContain("until");
    expect(openEnded).not.toContain("expired");
  });

  it("splits a hit's match score, naming the words only when some matched", async () => {
    const { host, unmount } = await mountForInteraction(createElement(MemoryLibrary));
    try {
      const field = host.querySelector<HTMLInputElement>('[aria-label="Search memories"]');
      if (!field) throw new Error("no search field");
      typeInto(field, "dark mode");
      field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
      const scores = () => [...host.querySelectorAll('span[title$="strength"]')];
      await waitFor(() => scores().length === 2, "the search results");
      expect(scores().map((s) => s.getAttribute("title"))).toEqual([
        "40% similar · 100% of words · 100% strength",
        "30% similar · 100% strength",
      ]);
    } finally {
      unmount();
    }
  });
});

afterAll(resetSidecarApi);
