import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { PrRef } from "../../../lib/pr/types";
import { clearResourceCache } from "../../../lib/resourceCache";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import { resetDraftEdits, setDraftEdit } from "../../../lib/reviewWorkspaces/draftEdits";
import { draftsByLine, inlineDrafts, type ReviewDraft } from "../../../lib/reviewWorkspaces/drafts";
import { mountForInteraction, waitFor } from "../../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../../test/sidecarApi";
import {
  DRAFT_ROW_HEIGHT,
  DraftBlock,
  DraftLine,
  DraftsBar,
  useDraftActions,
} from "./ReviewDrafts";
import { useReviewDrafts } from "./reviewData";
import type { TabContext } from "./types";

const HEAD = "h".repeat(40);
const prRef: PrRef = { provider: "github", owner: "o", repo: "r", number: 7 };
const ctx = {
  workspaceId: "ws",
  pr: { id: "pr", headSha: HEAD, baseSha: null, mergeBaseSha: "b".repeat(40) } as ReviewWorkspacePr,
  prRef,
  diffMode: "split",
  openTab: () => {},
} as unknown as TabContext;
const KEY = "test:drafts";

const draft = (over: Partial<ReviewDraft>): ReviewDraft => ({
  id: "d1",
  source: "verification",
  sourceKey: "tests:a.ts:t",
  label: "Test quality",
  path: "src/a.ts",
  line: 4,
  headSha: HEAD,
  title: "Untested branch",
  body: "**Untested branch** (verification report: Test quality)\n\n> No test covers it",
  editedBody: null,
  status: "open",
  outcome: null,
  stale: false,
  ...over,
});

const last = <T,>(list: readonly T[]): T | undefined => list[list.length - 1];

/** What a request says the page showed. */
const shownAs = (d: ReviewDraft) => ({
  id: d.id,
  path: d.path,
  line: d.line,
  headSha: d.headSha,
  text: d.editedBody ?? d.body,
});

let stored: ReviewDraft[];
/** Why the server refuses the next answer or post, as a 409. */
let refuse: string | null;
let requests: { method: string; url: string; body: unknown }[];

/** The server's draft routes, over `stored`. */
function fakeSidecar() {
  stubSidecarApi({
    sidecarFetch: async (url: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      requests.push({ method, url, body });
      const reply = (value: unknown, status = 200) =>
        new Response(JSON.stringify(value), { status });
      if (method === "GET") return reply({ headSha: HEAD, drafts: stored });
      if (refuse) return reply({ error: refuse }, 409);
      if (method === "PATCH") {
        const id = last(url.split("/"));
        stored = stored.map((d) =>
          d.id !== id
            ? d
            : body.action === "accept"
              ? {
                  ...d,
                  status: "accepted",
                  outcome: body.body ? "edited" : "accepted",
                  editedBody: body.body ?? null,
                }
              : body.action === "drop"
                ? { ...d, status: "dropped", outcome: "dropped" }
                : { ...d, status: "open", outcome: null },
        );
        return reply(stored.find((d) => d.id === id));
      }
      const accepted = stored.filter((d) => d.status === "accepted");
      stored = stored.map((d) => (d.status === "accepted" ? { ...d, status: "posted" } : d));
      return reply({ posted: accepted.length }, 201);
    },
  });
}

function Harness() {
  const drafts = useReviewDrafts(ctx.workspaceId, ctx.pr.id, KEY);
  const actions = useDraftActions(ctx, KEY, drafts.refresh);
  const list = drafts.data?.drafts ?? [];
  return createElement(
    "div",
    { "data-loaded": drafts.data !== null && drafts.data !== undefined },
    createElement(DraftsBar, { ctx, drafts: list, actions, onJump: () => {} }),
    ...inlineDrafts(list, "src/a.ts", HEAD).map((d) =>
      createElement(DraftBlock, { key: d.id, draft: d, actions }),
    ),
  );
}

let unmount: (() => void) | null = null;
async function mount() {
  const mounted = await mountForInteraction(createElement(Harness));
  unmount = mounted.unmount;
  return mounted.host;
}

/** A kept edit shows in the bar before the drafts load too, so its tests wait for them. */
const draftsLoaded = (host: Element) =>
  waitFor(() => host.querySelector('[data-loaded="true"]') !== null, "the drafts");

const button = (host: Element, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label) as
    | HTMLButtonElement
    | undefined;

function typeInto(field: HTMLTextAreaElement | HTMLInputElement, value: string) {
  const proto = Object.getPrototypeOf(field);
  Object.getOwnPropertyDescriptor(proto, "value")?.set?.call(field, value);
  field.dispatchEvent(new Event("input", { bubbles: true }));
}

beforeEach(() => {
  clearResourceCache();
  resetDraftEdits();
  refuse = null;
  requests = [];
  fakeSidecar();
});

afterEach(() => {
  unmount?.();
  unmount = null;
});

afterAll(() => {
  resetSidecarApi();
  clearResourceCache();
});

describe("review drafts", () => {
  it("renders model text as markdown, never as HTML", async () => {
    stored = [
      draft({
        body: '**Bold title**\n\n> <img src="x" onerror="alert(1)"> <b>raw</b> <script>x()</script>',
      }),
    ];
    const host = await mount();
    await waitFor(() => host.textContent?.includes("Bold title") ?? false, "the draft");
    expect(host.querySelector("strong")?.textContent).toBe("Bold title");
    expect(host.querySelector("img")).toBeNull();
    expect(host.querySelector("b")).toBeNull();
    expect(host.querySelector("script")).toBeNull();
    expect(host.textContent).toContain("Draft");
    expect(host.textContent).toContain("Test quality · verification");
  });

  it("posts nothing until the user accepts and posts", async () => {
    stored = [draft({}), draft({ id: "d2", line: 9, title: "Second", body: "Second body" })];
    const host = await mount();
    await waitFor(() => host.textContent?.includes("2 to answer") ?? false, "the bar");
    expect(button(host, "Post 1 as one review")).toBeUndefined();
    expect(requests.every((r) => r.method === "GET")).toBe(true);

    button(host, "Accept")?.click();
    await waitFor(() => host.textContent?.includes("1 accepted") ?? false, "the accept");
    expect(last(requests)).toMatchObject({
      method: "PATCH",
      url: "/api/review-workspaces/ws/prs/pr/drafts/d1",
      body: { action: "accept", shown: shownAs(stored[0]) },
    });
    expect(host.textContent).toContain("Posts with the review");

    typeInto(
      host.querySelector('input[aria-label="Review summary"]') as HTMLInputElement,
      "Looks close",
    );
    button(host, "Post 1 as one review")?.click();
    await waitFor(() => host.textContent?.includes("Posted 1 comment.") ?? false, "the post");
    const post = requests.find((r) => r.method === "POST");
    expect(post).toMatchObject({
      url: "/api/review-workspaces/ws/prs/pr/drafts/post",
      body: { summary: "Looks close", headSha: HEAD, shown: [shownAs(draft({}))] },
    });
    // The posted draft leaves the diff; the undecided one stays.
    await waitFor(() => !host.textContent?.includes("Untested branch"), "the refresh");
    expect(host.textContent).toContain("Second body");
  });

  it("accepts the edited text, and drops a draft", async () => {
    stored = [draft({}), draft({ id: "d2", line: 9, title: "Second", body: "Second body" })];
    const host = await mount();
    await waitFor(() => host.textContent?.includes("2 to answer") ?? false, "the bar");

    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "My own words");
    button(host, "Save and accept")?.click();
    await waitFor(() => host.textContent?.includes("Accepted, edited") ?? false, "the edit");
    expect(last(requests)?.body).toMatchObject({
      action: "accept",
      body: "My own words",
      shown: { text: draft({}).body },
    });
    expect(host.textContent).toContain("My own words");
    expect(host.querySelector("textarea")).toBeNull();

    button(host, "Post 1 as one review")?.click();
    await waitFor(() => host.textContent?.includes("Posted 1 comment") ?? false, "the post");
    expect(requests.find((r) => r.method === "POST")?.body).toMatchObject({
      shown: [shownAs(draft({ editedBody: "My own words" }))],
    });
    await waitFor(() => host.textContent?.includes("0 accepted") ?? false, "the refresh");

    const drops = [...host.querySelectorAll("button")].filter((b) => b.textContent === "Drop");
    last(drops)?.click();
    await waitFor(() => !host.textContent?.includes("Second body"), "the drop");
    expect(last(requests)?.body).toEqual({ action: "drop" });
  });

  it("shows a draft's new text instead of accepting it when it changed", async () => {
    stored = [draft({})];
    const host = await mount();
    await waitFor(() => host.textContent?.includes("1 to answer") ?? false, "the bar");

    stored = [draft({ body: "Reworded finding" })];
    refuse = "This draft changed since it was shown, so it wasn't accepted. Read it again.";
    button(host, "Accept")?.click();
    await waitFor(() => host.textContent?.includes("Reworded finding") ?? false, "the new text");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(refuse);
    expect(requests.find((r) => r.method === "PATCH")?.body).toEqual({
      action: "accept",
      shown: shownAs(draft({})),
    });
    expect(host.textContent).toContain("1 to answer · 0 accepted");
  });

  it("keeps the typed text and asks again when the draft moved during the edit", async () => {
    stored = [draft({})];
    const host = await mount();
    await waitFor(() => button(host, "Edit") !== undefined, "the draft");
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "My own words");

    const moved = draft({ line: 40, body: "Reworded finding" });
    stored = [moved];
    refuse = "This draft changed since it was shown, so it wasn't accepted. Read it again.";
    const save = () => button(host, "Save and accept") as HTMLButtonElement;
    save().click();
    await waitFor(() => host.textContent?.includes("Reworded finding") ?? false, "the new text");
    expect(last(requests.filter((r) => r.method === "PATCH"))?.body).toMatchObject({
      shown: shownAs(draft({})),
    });
    expect(host.querySelector("textarea")?.value).toBe("My own words");
    expect(host.textContent).toContain("It is now on src/a.ts:40");
    await waitFor(() => button(host, "Keep my edit")?.disabled === false, "the answer to finish");
    expect(save().disabled).toBe(true);

    refuse = null;
    button(host, "Keep my edit")?.click();
    await waitFor(() => !save().disabled, "saving to be offered again");
    save().click();
    await waitFor(() => host.textContent?.includes("Accepted, edited") ?? false, "the accept");
    expect(last(requests.filter((r) => r.method === "PATCH"))?.body).toMatchObject({
      body: "My own words",
      shown: shownAs(moved),
    });
  });

  it("says why nothing was posted when the accepted drafts changed", async () => {
    stored = [draft({ status: "accepted", outcome: "accepted" })];
    const host = await mount();
    await waitFor(() => button(host, "Post 1 as one review") !== undefined, "the bar");
    stored = [draft({ body: "Reworded finding" })];
    refuse =
      "The accepted drafts changed since they were shown, so nothing was posted. Check them, then post again.";
    button(host, "Post 1 as one review")?.click();
    await waitFor(() => host.textContent?.includes("Reworded finding") ?? false, "the new text");
    expect(host.textContent).toContain("1 to answer · 0 accepted");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(refuse);
  });

  it("waits for an edit on an accepted draft before posting", async () => {
    stored = [
      draft({ status: "accepted", outcome: "accepted" }),
      draft({ id: "d2", line: 9, title: "Second", body: "Second body" }),
    ];
    const host = await mount();
    await waitFor(() => button(host, "Post 1 as one review") !== undefined, "the bar");
    const post = () => button(host, "Post 1 as one review") as HTMLButtonElement;
    const edits = [...host.querySelectorAll("button")].filter((b) => b.textContent === "Edit");

    // An undecided draft isn't posted, so editing it holds nothing up.
    last(edits)?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the undecided draft's editor");
    expect(post().disabled).toBe(false);

    edits[0].click();
    await waitFor(() => post().disabled, "the post button to wait");
    expect(host.textContent).toContain("Save or cancel the edit on src/a.ts:4 first.");

    button(host, "Cancel")?.click();
    await waitFor(() => !post().disabled, "the post button to come back");
    expect(host.textContent).not.toContain("Save or cancel the edit");
  });

  it.each([
    ["is deleted", []],
    ["goes stale", [draft({ stale: true, editedBody: "Older words" })]],
  ])("keeps the typed text in the bar when its draft %s during the edit", async (_, after) => {
    stored = [draft({})];
    const host = await mount();
    await waitFor(() => button(host, "Edit") !== undefined, "the draft");
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "My own words");
    expect(button(host, "Discard edit")).toBeUndefined();

    stored = after;
    refuse = "The draft is gone.";
    button(host, "Save and accept")?.click();
    await waitFor(() => button(host, "Discard edit") !== undefined, "the kept edit");
    expect(host.querySelector("textarea")).toBeNull();
    expect(host.textContent).toContain(
      "The draft you were editing on src/a.ts:4 is gone or changed.",
    );
    expect(host.textContent).toContain("My own words");

    button(host, "Discard edit")?.click();
    await waitFor(() => !host.textContent?.includes("My own words"), "the edit to go");
  });

  it.each([
    ["posted elsewhere", { status: "posted" as const }],
    ["dropped elsewhere", { status: "dropped" as const }],
    ["on another commit", { headSha: "b".repeat(40) }],
  ])("keeps the typed text in the bar when its draft is %s", async (_, over) => {
    stored = [draft(over)];
    setDraftEdit("d1", { prId: "pr", text: "My own words", shown: draft({}) });
    const host = await mount();
    await draftsLoaded(host);
    expect(host.textContent).toContain("My own words");
    expect(host.querySelector("textarea")).toBeNull();
  });

  it("keeps an edit until it is discarded, even when its stale draft is dropped", async () => {
    stored = [draft({ stale: true, editedBody: "Older words" })];
    setDraftEdit("d1", { prId: "pr", text: "My own words", shown: draft({}) });
    const host = await mount();
    await draftsLoaded(host);
    expect(host.textContent).toContain("My own words");
    button(host, "Drop")?.click();
    await waitFor(() => button(host, "Drop") === undefined, "the stale draft to go");
    expect(host.textContent).toContain("My own words");
  });

  it("leaves another PR's edits out of the bar", async () => {
    stored = [draft({})];
    setDraftEdit("other", { prId: "pr2", text: "Elsewhere", shown: draft({ id: "other" }) });
    const host = await mount();
    await waitFor(() => host.textContent?.includes("1 to answer") ?? false, "the bar");
    expect(host.textContent).not.toContain("Elsewhere");
  });

  it("lists a stale draft in the bar, not on its line", async () => {
    stored = [draft({ stale: true, status: "accepted", editedBody: "Kept" })];
    const host = await mount();
    await waitFor(() => host.textContent?.includes("Stale") ?? false, "the stale draft");
    expect(host.textContent).toContain("src/a.ts:4");
    expect(host.textContent).toContain("(edited)");
    expect(button(host, "Accept")).toBeUndefined();
    expect(button(host, "Post 1 as one review")).toBeUndefined();
  });

  it("opens a stale draft to its whole text", async () => {
    stored = [
      draft({ stale: true, status: "accepted", editedBody: "First line\n\n**The last line**" }),
    ];
    const host = await mount();
    await waitFor(() => host.textContent?.includes("Stale") ?? false, "the stale draft");
    expect(host.textContent).not.toContain("The last line");

    const title = host.querySelector("button[aria-expanded]") as HTMLButtonElement;
    title.click();
    await waitFor(() => host.querySelector("strong") !== null, "the whole text");
    expect(host.querySelector("strong")?.textContent).toBe("The last line");
    expect(title.getAttribute("aria-expanded")).toBe("true");
  });
});

/** One row per line, keyed by it as the diff's zones are. */
function LineHarness() {
  const drafts = useReviewDrafts(ctx.workspaceId, ctx.pr.id, KEY);
  const actions = useDraftActions(ctx, KEY, drafts.refresh);
  const list = drafts.data?.drafts ?? [];
  return createElement(
    "div",
    null,
    ...draftsByLine(list).map(([line, drafts]) =>
      createElement(DraftLine, { key: line, drafts, actions }),
    ),
  );
}

describe("a line's drafts", () => {
  it("show as one closed row of a fixed height that opens to the cards", async () => {
    stored = [
      draft({ id: "a", title: "Blocked turn scores 0", label: "Bugs (also Risk)" }),
      draft({ id: "b", title: "Retry passes 30s", label: "Bugs" }),
    ];
    const mounted = await mountForInteraction(createElement(LineHarness));
    unmount = mounted.unmount;
    const host = mounted.host;
    await waitFor(() => host.textContent?.includes("2 drafts") ?? false, "the row");

    const row = host.querySelector("button[aria-expanded]") as HTMLButtonElement;
    expect(row.getAttribute("aria-expanded")).toBe("false");
    expect(row.style.height).toBe(`${DRAFT_ROW_HEIGHT}px`);
    expect(row.textContent).toContain("Blocked turn scores 0 · Retry passes 30s");
    expect(row.textContent).toContain("Bugs (also Risk), Bugs");
    expect(button(host, "Accept")).toBeUndefined();

    row.click();
    await waitFor(() => row.getAttribute("aria-expanded") === "true", "the open row");
    const accepts = [...host.querySelectorAll("button")].filter((b) => b.textContent === "Accept");
    expect(accepts).toHaveLength(2);
  });

  it.each([
    ["a line of its own", []],
    ["a line with a closed row", [draft({ id: "other", line: 40, title: "Other" })]],
  ])("keep an edit in view when its draft moves to %s", async (_, others) => {
    stored = [draft({}), ...others];
    const mounted = await mountForInteraction(createElement(LineHarness));
    unmount = mounted.unmount;
    const host = mounted.host;
    await waitFor(() => host.querySelector("button[aria-expanded]") !== null, "the row");
    (host.querySelector("button[aria-expanded]") as HTMLButtonElement).click();
    await waitFor(() => button(host, "Edit") !== undefined, "the open row");
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "My own words");

    stored = [draft({ line: 40 }), ...others];
    refuse = "This draft changed since it was shown, so it wasn't accepted. Read it again.";
    button(host, "Save and accept")?.click();
    await waitFor(() => button(host, "Keep my edit")?.disabled === false, "the moved editor");
    expect(host.querySelector("textarea")?.value).toBe("My own words");
    expect(host.textContent).toContain("It is now on src/a.ts:40");
  });
});

it("holds up posting for an edit open in another tab, and keeps its text", async () => {
  stored = [draft({ status: "accepted", outcome: "accepted" })];
  const first = await mount();
  await waitFor(() => button(first, "Edit") !== undefined, "the draft");
  button(first, "Edit")?.click();
  await waitFor(() => first.querySelector("textarea") !== null, "the editor");
  typeInto(first.querySelector("textarea") as HTMLTextAreaElement, "Half written");
  unmount?.();

  const second = await mount();
  await waitFor(() => button(second, "Post 1 as one review") !== undefined, "the bar");
  expect(button(second, "Post 1 as one review")?.disabled).toBe(true);
  expect(second.querySelector("textarea")?.value).toBe("Half written");
});

describe("draftsByLine", () => {
  it("groups drafts under their line, in line order", () => {
    const list = [
      draft({ id: "a", line: 9 }),
      draft({ id: "b", line: 4 }),
      draft({ id: "c", line: 9 }),
    ];
    expect(draftsByLine(list).map(([line, ds]) => [line, ds.map((d) => d.id)])).toEqual([
      [4, ["b"]],
      [9, ["a", "c"]],
    ]);
  });
});

describe("inlineDrafts", () => {
  it("keeps the file's live drafts at the head on screen", () => {
    const list = [
      draft({ id: "a" }),
      draft({ id: "b", status: "accepted" }),
      draft({ id: "c", status: "dropped" }),
      draft({ id: "d", status: "posted" }),
      draft({ id: "e", stale: true }),
      draft({ id: "f", headSha: "o".repeat(40) }),
      draft({ id: "g", path: "other.ts" }),
    ];
    expect(inlineDrafts(list, "src/a.ts", HEAD).map((d) => d.id)).toEqual(["a", "b"]);
  });
});
