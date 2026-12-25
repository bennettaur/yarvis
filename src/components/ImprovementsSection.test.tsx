import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { ImprovementSuggestion } from "../lib/improvements";
import { clearResourceCache } from "../lib/resourceCache";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import ImprovementsSection from "./ImprovementsSection";

const FILE = "---\nname: release-notes\ntools:\n- recall\n---\n\nYou write release notes.\n";

function suggestion(overrides: Partial<ImprovementSuggestion> = {}): ImprovementSuggestion {
  return {
    id: "s1",
    kind: "specialist",
    title: "Release notes writer",
    reason: "You asked three times.",
    fromOutsideContent: false,
    suggestedBy: "chat",
    status: "pending",
    createdAt: "2026-12-20T10:00:00.000Z",
    file: { path: "/Users/me/.yarvis/agents/release-notes.md", content: FILE },
    ...overrides,
  };
}

const figma = () =>
  suggestion({ id: "s2", kind: "tool", title: "Read Figma files", reason: "Twice.", file: null });

let stored: ImprovementSuggestion[] = [];
let writes: { path: string; body: unknown }[] = [];
let refusal: string | null = null;
let reads = 0;

stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if (init?.method !== "POST") {
      reads += 1;
      return Response.json({ suggestions: stored });
    }
    writes.push({ path, body: JSON.parse(String(init.body)) });
    if (refusal) return Response.json({ error: refusal }, { status: 409 });
    const [, , , id, how] = path.split("/");
    stored = stored.flatMap((s) => {
      if (s.id !== id) return [s];
      return how === "accept" && !s.file ? [{ ...s, status: "accepted" as const }] : [];
    });
    return Response.json({ ok: true });
  },
});

beforeEach(() => {
  clearResourceCache();
  writes = [];
  refusal = null;
  reads = 0;
});

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
});
afterAll(() => {
  resetSidecarApi();
  clearResourceCache();
});

async function open(onCreated?: () => void): Promise<HTMLElement> {
  const mounted = await mountForInteraction(<ImprovementsSection onCreated={onCreated} />);
  unmount = mounted.unmount;
  await waitFor(() => mounted.host.textContent?.includes("Suggestions from Yarvis") && reads > 0);
  return mounted.host;
}

/** Clicks the button, then waits for its request and the reload after it. */
async function press(host: HTMLElement, label: string) {
  const button = Array.from(host.querySelectorAll("button")).find((b) => b.textContent === label);
  const before = reads;
  button?.click();
  await waitFor(() => writes.length === 1 && reads > before);
}

describe("ImprovementsSection", () => {
  it("shows a specialist's whole file and sends that file back when it is created", async () => {
    stored = [suggestion()];
    let created = 0;
    const host = await open(() => {
      created += 1;
    });
    await waitFor(() => host.querySelector("pre")?.textContent === FILE);
    expect(host.textContent).toContain("/Users/me/.yarvis/agents/release-notes.md");
    expect(host.textContent).not.toContain("other people wrote");

    await press(host, "Create specialist");
    expect(writes).toEqual([{ path: "/api/improvements/s1/accept", body: { file: FILE } }]);
    expect(created).toBe(1);
    await waitFor(() => host.textContent?.includes("No suggestions waiting."));
  });

  it("says when the chat behind it had read other people's text", async () => {
    stored = [suggestion({ fromOutsideContent: true, suggestedBy: "heads-down" })];
    const host = await open();
    await waitFor(() => host.textContent?.includes("Yarvis had read text other people wrote"));
    expect(host.textContent).toContain("from heads-down mode");
  });

  it("only keeps the idea of a missing tool, and lets it be removed", async () => {
    stored = [figma()];
    let created = 0;
    const host = await open(() => {
      created += 1;
    });
    await waitFor(() => host.textContent?.includes("missing tool"));
    await press(host, "Keep idea");
    await waitFor(() => host.textContent?.includes("Ideas you kept"));
    expect(created).toBe(0);

    writes = [];
    await waitFor(() => !host.querySelector("button")?.disabled);
    await press(host, "Remove");
    expect(writes[0].path).toBe("/api/improvements/s2/dismiss");
    await waitFor(() => !host.textContent?.includes("Ideas you kept"));
  });

  it("dismisses one, and shows why the server refused an answer", async () => {
    stored = [suggestion(), figma()];
    refusal = "a specialist named 'release-notes' already exists";
    let created = 0;
    const host = await open(() => {
      created += 1;
    });
    await waitFor(() => host.querySelector("pre") !== null);
    await press(host, "Create specialist");
    await waitFor(() => host.textContent?.includes("already exists"));
    expect(created).toBe(0);
    expect(host.querySelector("pre")).not.toBeNull();

    refusal = null;
    writes = [];
    await waitFor(() => !host.querySelector("button")?.disabled);
    await press(host, "Dismiss");
    expect(writes[0].path).toBe("/api/improvements/s1/dismiss");
    await waitFor(() => !host.querySelector("pre"));
  });
});
