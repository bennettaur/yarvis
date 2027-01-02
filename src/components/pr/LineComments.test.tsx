import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { createRoot } from "react-dom/client";
import * as sidecar from "../../lib/api";
import type {
  DiffSide,
  NewComment,
  PostedCommentResult,
  PrFile,
  PrRef,
  ReviewThread,
  SeenCommits,
} from "../../lib/pr/types";
import { fakeExpansion } from "../../test/expansion";
import { resetPrApi, stubPrApi } from "../../test/prApi";
import { mountForInteraction, typeInto, waitFor } from "../../test/render";
import { reviewThread } from "../../test/reviewThread";
import {
  hasLineComments,
  LineCommentBlock,
  type LineComments,
  SELECTED_GUTTER_CLASS,
  useLineComments,
} from "./LineComments";
import { DiffBody } from "./PrFileDiffs";
import { clearReplyDrafts } from "./useThreadActions";

const sent: NewComment[] = [];
/** The commits each comment was sent with. */
const sentSeen: (SeenCommits | undefined)[] = [];
/** The commits the harness's diff is showing. */
let shown: SeenCommits | undefined;
/** Thread writes as the server receives them: method, path and body. */
const threadWrites: { path: string; body: unknown }[] = [];

const record = async (comment: NewComment) => {
  sent.push(comment);
  return { ok: true };
};

/** Swapped per-test rather than re-mocking, since `mock.module` is global. */
let post: (comment: NewComment) => Promise<PostedCommentResult> = record;
/** The status the server answers thread writes with. */
let threadWriteStatus = 200;

// Thread writes are stubbed one layer down, with a spy that ends with this
// file, so the real reply/resolve dispatch stays in place for other tests.
const sidecarFetch = spyOn(sidecar, "sidecarFetch").mockImplementation(
  async (path: string, init?: RequestInit) => {
    threadWrites.push({ path, body: init?.body ? JSON.parse(String(init.body)) : null });
    return threadWriteStatus === 200
      ? new Response(JSON.stringify({ ok: true }), { status: 200 })
      : new Response(JSON.stringify({ error: "forbidden" }), { status: threadWriteStatus });
  },
);

afterAll(() => {
  sidecarFetch.mockRestore();
});

const prRef: PrRef = { provider: "github", owner: "octo", repo: "repo", number: 1 };

const file: PrFile = {
  filename: "foo.ts",
  status: "modified",
  additions: 1,
  deletions: 0,
  patch: "",
};

const thread = (line: number | null, body: string, side: DiffSide = "RIGHT"): ReviewThread =>
  reviewThread({ path: file.filename, line, side, bodies: [body] });

const right = (line: number) => ({ side: "RIGHT" as const, line });

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

function Harness({
  line,
  side,
  threads,
  onComments,
}: {
  line: number;
  side: DiffSide;
  threads: ReviewThread[];
  onComments: (comments: LineComments) => void;
}) {
  const comments = useLineComments(prRef, file, threads, shown, (line) => `text ${line}`);
  onComments(comments);
  return createElement(LineCommentBlock, { side, line, comments });
}

/**
 * Mounts the hook behind the block that renders it, so a test can post through
 * it and then hand it a new set of threads — what a subscriber refetch does to
 * a file still on screen — and read back both the state and the markup.
 */
function mount(line: number, side: DiffSide = "RIGHT") {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  let latest: LineComments | null = null;

  const onComments = (comments: LineComments) => {
    latest = comments;
  };

  return {
    async render(threads: ReviewThread[]) {
      root.render(createElement(Harness, { line, side, threads, onComments }));
      await settle();
      return latest as LineComments;
    },
    get html() {
      return host.innerHTML;
    },
    host,
    dispose() {
      root.unmount();
      host.remove();
    },
  };
}

let view: ReturnType<typeof mount>;

beforeEach(() => {
  clearReplyDrafts();
  sent.length = 0;
  sentSeen.length = 0;
  shown = undefined;
  threadWrites.length = 0;
  post = record;
  threadWriteStatus = 200;
  stubPrApi({
    postPrComment: (_ref, comment, seen) => {
      sentSeen.push(seen);
      return post(comment);
    },
  });
  view = mount(4);
});

afterEach(() => {
  view.dispose();
  resetPrApi();
});

/** Mounts against no threads and posts one comment on line 4. */
async function posted(body: string): Promise<LineComments> {
  const comments = await view.render([]);
  await comments.submit(right(4), body);
  await settle();
  return await view.render([]);
}

describe("useLineComments", () => {
  it("shows a posted comment optimistically", async () => {
    const comments = await posted("looks off");

    expect(sent).toEqual([{ path: "foo.ts", line: 4, body: "looks off" }]);
    expect(comments.pending.map((p) => p.body)).toEqual(["looks off"]);
  });

  it("drops the optimistic copy once the refetched threads carry it", async () => {
    await posted("looks off");

    const refetched = await view.render([thread(4, "looks off")]);
    expect(refetched.pending).toEqual([]);
    expect(refetched.threadsAt("RIGHT", 4)).toHaveLength(1);
  });

  it("keeps the optimistic copy when the refetch missed the comment", async () => {
    await posted("looks off");

    // A thread on the same line, but somebody else's — the provider hasn't
    // caught up with this session's write yet.
    const refetched = await view.render([thread(4, "unrelated")]);
    expect(refetched.pending.map((p) => p.body)).toEqual(["looks off"]);
  });

  it("matches a body the provider echoed back with its own line endings", async () => {
    await posted("first\nsecond");

    const refetched = await view.render([thread(4, "first\r\nsecond\n")]);
    expect(refetched.pending).toEqual([]);
  });

  it("leaves an identical body on another line alone", async () => {
    await posted("looks off");

    const refetched = await view.render([thread(9, "looks off")]);
    expect(refetched.pending.map((p) => p.body)).toEqual(["looks off"]);
  });

  it("leaves an identical body on the other side of the same line alone", async () => {
    await posted("looks off");

    const refetched = await view.render([thread(4, "looks off", "LEFT")]);
    expect(refetched.pending.map((p) => p.body)).toEqual(["looks off"]);
  });

  it("does not resurrect a settled comment when its thread goes outdated", async () => {
    await posted("looks off");
    await view.render([thread(4, "looks off")]);

    // New commits pushed: the provider keeps the thread but drops its line, so
    // nothing on line 4 carries the body any more.
    const outdated = await view.render([thread(null, "looks off")]);
    expect(outdated.pending).toEqual([]);
  });

  it("keeps ids stable when an earlier comment settles", async () => {
    const comments = await view.render([]);
    await comments.submit(right(4), "first");
    await comments.submit(right(4), "second");
    await settle();

    const refetched = await view.render([thread(4, "first")]);
    expect(refetched.pending.map((p) => ({ id: p.id, body: p.body }))).toEqual([
      { id: 1, body: "second" },
    ]);
  });

  it("adds no optimistic copy when GitHub moved the comment onto the file", async () => {
    post = async () => ({ ok: true, placement: "file" });
    const comments = await view.render([]);
    await comments.submit(right(4), "looks off");

    const after = await view.render([]);
    expect(after.pending).toEqual([]);
    expect(after.composer).toBeNull();
    expect(after.movedToFile).toEqual(right(4));
    // The diff renderers only mount a line's block when it has something to show.
    expect(hasLineComments("RIGHT", 4, after)).toBe(true);
    expect(hasLineComments("LEFT", 4, after)).toBe(false);
    expect(hasLineComments("RIGHT", 5, after)).toBe(false);
  });

  it("moves the composer, rather than growing it, on a plain click", async () => {
    (await view.render([])).openComposer("RIGHT", 4);
    (await view.render([])).openComposer("RIGHT", 9);
    expect((await view.render([])).composer).toEqual({ side: "RIGHT", line: 9 });
  });

  it("forgets where a comment moved once another composer opens", async () => {
    post = async () => ({ ok: true, placement: "file" });
    const comments = await view.render([]);
    await comments.submit(right(4), "looks off");
    const moved = await view.render([]);
    expect(moved.movedToFile).toEqual(right(4));

    moved.openComposer("RIGHT", 9);
    expect((await view.render([])).movedToFile).toBeNull();
  });

  it("adds no optimistic copy when the post fails", async () => {
    post = async () => {
      throw new Error("nope");
    };
    const comments = await view.render([]);
    await expect(comments.submit(right(4), "looks off")).rejects.toThrow("nope");
    await settle();

    const after = await view.render([]);
    expect(after.pending).toEqual([]);
  });

  it("posts an old-side range with its side and start line", async () => {
    const comments = await view.render([]);
    await comments.submit({ side: "LEFT", line: 6, startLine: 3 }, "why?");
    expect(sent).toEqual([{ path: "foo.ts", line: 6, side: "LEFT", startLine: 3, body: "why?" }]);
  });

  it("grows the open composer into a range on shift-click", async () => {
    let comments = await view.render([]);
    comments.openComposer("RIGHT", 4);
    comments = await view.render([]);
    comments.openComposer("RIGHT", 9, true);
    comments = await view.render([]);
    expect(comments.composer).toEqual({ side: "RIGHT", line: 9, startLine: 4 });

    // Back up past the start: the range covers both ends.
    comments.openComposer("RIGHT", 2, true);
    comments = await view.render([]);
    expect(comments.composer).toEqual({ side: "RIGHT", line: 9, startLine: 2 });
  });

  it("starts over when a shift-click lands on the other side", async () => {
    let comments = await view.render([]);
    comments.openComposer("RIGHT", 4);
    comments = await view.render([]);
    comments.openComposer("LEFT", 9, true);
    comments = await view.render([]);
    expect(comments.composer).toEqual({ side: "LEFT", line: 9 });
  });

  describe("when the diff moves to a newer commit while a comment is open", () => {
    const old = { headSha: "a".repeat(40) };
    const newer = { headSha: "b".repeat(40) };

    async function openAtOldThenMove() {
      shown = old;
      (await view.render([])).openComposer("RIGHT", 4);
      await view.render([]);
      shown = newer;
      return view.render([]);
    }

    it("posts at the commit the lines were picked on", async () => {
      await openAtOldThenMove();
      expect(view.host.textContent).toContain("Commenting on line 4 at aaaaaaa");
      typeInto(view.host.querySelector("textarea") as HTMLTextAreaElement, "looks off");
      const comment = () =>
        Array.from(view.host.querySelectorAll("button")).find((b) => b.textContent === "Comment");
      await waitFor(() => comment()?.disabled === false, "the Comment button");
      comment()?.click();
      await waitFor(() => sent.length === 1, "the comment to be sent");
      expect(sentSeen).toEqual([old]);
      await settle();
      // Line 4 of the newer file is other code, so no copy hangs there.
      expect((await view.render([])).pending).toEqual([]);
    });

    it("takes a posted comment off the line once the diff moves on", async () => {
      shown = old;
      const comments = await view.render([]);
      await comments.submit({ ...right(4), seen: old }, "looks off");
      expect((await view.render([])).pending.map((p) => p.body)).toEqual(["looks off"]);
      shown = newer;
      expect((await view.render([])).pending).toEqual([]);
    });

    it("offers no suggested change, which would quote the newer file", async () => {
      const comments = await openAtOldThenMove();
      expect(comments.composer && comments.suggestionFor(comments.composer)).toBeNull();
      expect(comments.suggestionFor({ ...right(4), seen: newer })).toBe("text 4");
    });

    it("starts a new comment rather than growing the old one across commits", async () => {
      (await openAtOldThenMove()).openComposer("RIGHT", 9, true);
      expect((await view.render([])).composer).toEqual({ ...right(9), seen: newer });
    });

    it("keeps the commit a drag started on", async () => {
      shown = old;
      (await view.render([])).startDrag("RIGHT", 4);
      shown = newer;
      await view.render([]);
      window.dispatchEvent(new Event("mouseup"));
      expect((await view.render([])).composer).toEqual({ ...right(4), seen: old });
    });
  });
});

describe("LineCommentBlock", () => {
  // The reported symptom: once the refetch lands, the body must appear as the
  // server's thread only, not alongside the optimistic card as well.
  it("renders a posted comment once after the refetch carries it", async () => {
    await posted("looks off");
    expect(view.html.split("looks off")).toHaveLength(2);

    await view.render([thread(4, "looks off")]);
    expect(view.html.split("looks off")).toHaveLength(2);
  });

  it("says on the line that the comment went on the whole file", async () => {
    post = async () => ({ ok: true, placement: "file" });
    await (await view.render([])).submit(right(4), "looks off");
    await view.render([]);
    expect(view.html).toContain("Posted on the whole file instead");
    expect(view.host.querySelector('[role="status"]')?.textContent).toContain("line 4");

    Array.from(view.host.querySelectorAll("button"))
      .find((b) => b.textContent === "Dismiss")
      ?.click();
    await view.render([]);
    expect(view.html).not.toContain("Posted on the whole file instead");
  });

  it("shows the note only under the line it is about", async () => {
    view.dispose();
    view = mount(5);
    post = async () => ({ ok: true, placement: "file" });
    await (await view.render([])).submit(right(4), "looks off");
    expect((await view.render([])).movedToFile).toEqual(right(4));
    expect(view.html).not.toContain("Posted on the whole file instead");
  });

  it("shows the note only on the side it is about", async () => {
    view.dispose();
    view = mount(4, "LEFT");
    post = async () => ({ ok: true, placement: "file" });
    await (await view.render([])).submit(right(4), "looks off");
    expect((await view.render([])).movedToFile).toEqual(right(4));
    expect(view.html).not.toContain("Posted on the whole file instead");
  });

  it("renders only the threads on its own side", async () => {
    await view.render([thread(4, "new side"), thread(4, "old side", "LEFT")]);
    expect(view.html).toContain("new side");
    expect(view.html).not.toContain("old side");
  });
});

describe("thread actions", () => {
  const button = (label: string) =>
    Array.from(view.host.querySelectorAll("button")).find((b) => b.textContent === label);

  const textarea = () => view.host.querySelector("textarea");

  function type(text: string) {
    const box = textarea();
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set?.call(box, text);
    box?.dispatchEvent(new Event("input", { bubbles: true }));
  }

  /** `thread` with `bodies` appended, as a refetch that carries new replies returns it. */
  const withReplies = (t: ReviewThread, ...bodies: string[]): ReviewThread => ({
    ...t,
    comments: [
      ...t.comments,
      ...bodies.map((body, i) => ({ ...t.comments[0]!, id: `r${i}`, body })),
    ],
  });

  it("resolves a thread and shows it resolved before the refetch agrees", async () => {
    const open = thread(4, "nit");
    const comments = await view.render([open]);
    await comments.threadActions.viewProps(open).onResolve?.();
    await view.render([open]);

    expect(threadWrites.map((w) => w.path)).toEqual([
      `/api/github/pr/octo/repo/1/threads/${open.id}/resolve`,
    ]);
    expect(view.html).toContain("resolved");
    expect(button("Unresolve")).toBeDefined();
  });

  // The flip changes which permission applies: having been allowed to resolve
  // says nothing about being allowed to reopen.
  it("hides Unresolve after a resolve when the viewer may not reopen", async () => {
    const open = { ...thread(4, "nit"), canUnresolve: false };
    const comments = await view.render([open]);
    await comments.threadActions.viewProps(open).onResolve?.();
    await view.render([open]);

    expect(view.html).toContain("resolved");
    expect(button("Unresolve")).toBeUndefined();
  });

  it("follows the server again once it has caught up", async () => {
    const open = thread(4, "nit");
    const comments = await view.render([open]);
    await comments.threadActions.viewProps(open).onResolve?.();
    await view.render([{ ...open, isResolved: true }]);

    // Someone reopened it elsewhere: that change must not be masked.
    await view.render([open]);
    expect(button("Resolve")).toBeDefined();
  });

  it("leaves the thread as it was when resolving fails", async () => {
    threadWriteStatus = 403;
    const open = thread(4, "nit");
    await view.render([open]);
    button("Resolve")?.click();
    await settle();

    expect(view.host.querySelector(".text-red-400")).not.toBeNull();
    expect(button("Resolve")).toBeDefined();
  });

  it("shows a reply until the refetched thread carries it", async () => {
    const open = thread(4, "nit");
    const comments = await view.render([open]);
    await comments.threadActions.viewProps(open).onReply?.("fixed");
    await view.render([open]);

    expect(threadWrites).toEqual([
      { path: `/api/github/pr/octo/repo/1/threads/${open.id}/replies`, body: { body: "fixed" } },
    ]);
    expect(view.html).toContain("you · just now");

    await view.render([withReplies(open, "fixed")]);
    expect(view.html).not.toContain("you · just now");
    expect(view.html.split("fixed")).toHaveLength(2);
  });

  // "done" is already the thread's first comment, so matching on body alone
  // would take that for the echo and drop the reply before the server has it.
  it("keeps a reply that repeats an earlier comment until the refetch carries it", async () => {
    const open = thread(4, "done");
    const comments = await view.render([open]);
    await comments.threadActions.viewProps(open).onReply?.("done");
    await view.render([open]);
    expect(view.html).toContain("you · just now");

    await view.render([withReplies(open, "done")]);
    expect(view.html).not.toContain("you · just now");
  });

  it("keeps the reply text and shows the error when the reply fails", async () => {
    threadWriteStatus = 403;
    await view.render([thread(4, "nit")]);
    button("Reply")?.click();
    await settle();
    type("are you sure?");
    await settle();
    button("Reply")?.click();
    await settle();

    expect(textarea()?.value).toBe("are you sure?");
    expect(view.host.querySelector(".text-red-400")).not.toBeNull();
    expect(view.html).not.toContain("you · just now");
  });

  it("hides the controls the viewer may not use", async () => {
    await view.render([{ ...thread(4, "nit"), canReply: false, canResolve: false }]);
    expect(button("Reply")).toBeUndefined();
    expect(button("Resolve")).toBeUndefined();
  });

  // In the unified view a deleted line has only an old-file number, so its "+"
  // is the one way to comment on the old side there.
  it("posts a comment from a deleted line in the unified view against the old file", async () => {
    const patch = ["@@ -1,2 +1,1 @@", " a", "-b"].join("\n");
    const mounted = await mountForInteraction(
      createElement(DiffBody, {
        prRef,
        file: { ...file, patch },
        threads: [],
        expansion: fakeExpansion(patch),
        headSha: "a".repeat(40),
      }),
    );
    try {
      const pluses = mounted.host.querySelectorAll<HTMLButtonElement>(
        'button[aria-label^="Comment on this line"]',
      );
      // One per row: the context line, then the deleted one.
      expect(pluses).toHaveLength(2);
      pluses[1]!.click();
      await settle();
      const box = mounted.host.querySelector("textarea");
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set?.call(
        box,
        "why remove this?",
      );
      box?.dispatchEvent(new Event("input", { bubbles: true }));
      await settle();
      Array.from(mounted.host.querySelectorAll("button"))
        .find((b) => b.textContent === "Comment")
        ?.click();
      await settle();

      expect(sent).toEqual([{ path: "foo.ts", line: 2, side: "LEFT", body: "why remove this?" }]);
    } finally {
      mounted.unmount();
    }
  });

  describe("drag to select and suggested changes", () => {
    const patch = [
      "@@ -1,3 +1,4 @@",
      " const a = 1;",
      "-const b = 2;",
      "+const b = 3;",
      "+const c = 4;",
      " end();",
    ].join("\n");

    async function mountDiff(ref: PrRef = prRef, diff = patch) {
      return mountForInteraction(
        createElement(DiffBody, {
          prRef: ref,
          file: { ...file, patch: diff },
          threads: [],
          expansion: fakeExpansion(diff),
          headSha: "a".repeat(40),
        }),
      );
    }

    /** The "+" on each row, in row order. */
    const pluses = (host: HTMLElement) =>
      Array.from(
        host.querySelectorAll<HTMLButtonElement>('button[aria-label^="Comment on this line"]'),
      );

    /** The row element a "+" sits in, which takes the drag's mouseover. */
    const rowOf = (plus: HTMLElement) => plus.closest(".group\\/line") as HTMLElement;

    const buttonText = (host: HTMLElement, text: string) =>
      Array.from(host.querySelectorAll("button")).find((b) => b.textContent === text);

    const press = (el: HTMLElement) =>
      el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    /** Moves over a row with the primary button held, as during a drag. */
    const hover = (el: HTMLElement, buttons = 1) =>
      el.dispatchEvent(new MouseEvent("mouseover", { bubbles: true, buttons }));
    const release = () => window.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));

    /** Presses the "+" on row `from`, moves over each row to `to`, and lets go. */
    function drag(host: HTMLElement, from: number, to: number) {
      const rows = pluses(host);
      press(rows[from]!);
      const step = from <= to ? 1 : -1;
      for (let i = from; i !== to + step; i += step) hover(rowOf(rows[i]!));
      release();
    }

    const shadedSelector = `.${CSS.escape(SELECTED_GUTTER_CLASS.split(" ")[0]!)}`;

    const labelled = (host: HTMLElement, text: string) =>
      waitFor(() => host.textContent?.includes(text) ?? false, `"${text}"`);

    it("selects every new-file line a drag passes over and posts the range", async () => {
      const mounted = await mountDiff();
      try {
        // Rows: context (new 1), deleted (old 2), added (new 2), added (new 3), context (new 4).
        // The deleted row is on the old side, so the drag over it leaves the range alone.
        drag(mounted.host, 0, 3);
        await labelled(mounted.host, "Commenting on lines 1–3");

        // Moving on after the button is up leaves the range where it was,
        // which the suggestion below shows: it has no line 4.
        hover(rowOf(pluses(mounted.host)[4]!));
        buttonText(mounted.host, "Suggest change")?.click();
        const expected = "```suggestion\nconst a = 1;\nconst b = 3;\nconst c = 4;\n```\n";
        await waitFor(
          () => mounted.host.querySelector("textarea")?.value === expected,
          "the suggestion in the box",
        );

        buttonText(mounted.host, "Comment")?.click();
        await waitFor(() => sent.length === 1, "the comment to post");
        expect(sent).toEqual([{ path: "foo.ts", line: 3, startLine: 1, body: expected.trim() }]);
      } finally {
        mounted.unmount();
      }
    });

    it("covers the range back to the start when the drag goes up", async () => {
      const mounted = await mountDiff();
      try {
        drag(mounted.host, 4, 2);
        await labelled(mounted.host, "Commenting on lines 2–4");
      } finally {
        mounted.unmount();
      }
    });

    it("opens no composer until the button comes up", async () => {
      const mounted = await mountDiff();
      try {
        const rows = pluses(mounted.host);
        press(rows[2]!);
        hover(rowOf(rows[3]!));
        await waitFor(
          () => mounted.host.querySelectorAll(shadedSelector).length === 2,
          "the dragged lines to be shaded",
        );
        expect(mounted.host.querySelector("textarea")).toBeNull();
        release();
        await labelled(mounted.host, "Commenting on lines 2–3");
      } finally {
        mounted.unmount();
      }
    });

    it("shrinks back to one line when the drag returns to where it started", async () => {
      const mounted = await mountDiff();
      try {
        const rows = pluses(mounted.host);
        press(rows[2]!);
        hover(rowOf(rows[3]!));
        hover(rowOf(rows[2]!));
        release();
        await waitFor(() => mounted.host.querySelector("textarea") != null, "the composer");
        expect(mounted.host.textContent).not.toContain("Commenting on lines");
      } finally {
        mounted.unmount();
      }
    });

    // Losing focus mid-press can swallow the mouseup; the drag must not keep
    // following a pointer whose button is up.
    it("ends a drag whose mouseup was missed on the next move", async () => {
      const mounted = await mountDiff();
      try {
        const rows = pluses(mounted.host);
        press(rows[2]!);
        hover(rowOf(rows[3]!));
        hover(rowOf(rows[4]!), 0);
        await labelled(mounted.host, "Commenting on lines 2–3");
        hover(rowOf(rows[4]!));
        await waitFor(() => mounted.host.querySelector("textarea") != null, "the composer");
        expect(mounted.host.textContent).toContain("Commenting on lines 2–3");
      } finally {
        mounted.unmount();
      }
    });

    // A mouse press opens the composer on mousedown. The click that follows
    // must not start over on that line, or a drag ending there would lose its range.
    it("keeps the dragged range through the click that ends the press", async () => {
      const mounted = await mountDiff();
      try {
        const rows = pluses(mounted.host);
        press(rows[3]!);
        hover(rowOf(rows[2]!));
        hover(rowOf(rows[3]!));
        hover(rowOf(rows[0]!));
        release();
        await labelled(mounted.host, "Commenting on lines 1–3");
        rows[3]!.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 }));
        // Shift-clicking another line afterwards still extends the range, so the
        // click above would have shown by now had it reset it.
        rows[4]!.dispatchEvent(
          new MouseEvent("click", { bubbles: true, detail: 1, shiftKey: true }),
        );
        await labelled(mounted.host, "Commenting on lines 1–4");
      } finally {
        mounted.unmount();
      }
    });

    it("adds the block on its own line after text already typed", async () => {
      const mounted = await mountDiff();
      try {
        pluses(mounted.host)[0]!.click();
        await waitFor(() => mounted.host.querySelector("textarea") != null, "the composer");
        const box = mounted.host.querySelector("textarea")!;
        typeInto(box, "maybe:");
        await waitFor(() => box.value === "maybe:", "the typed text");
        box.setSelectionRange(box.value.length, box.value.length);
        buttonText(mounted.host, "Suggest change")?.click();
        await waitFor(
          () => box.value === "maybe:\n```suggestion\nconst a = 1;\n```\n",
          "the suggestion after the text",
        );
      } finally {
        mounted.unmount();
      }
    });

    it("fences code that has its own fence with a longer one", async () => {
      const md = ["@@ -1,1 +1,1 @@", "-old", "+```ts"].join("\n");
      const mounted = await mountDiff(prRef, md);
      try {
        pluses(mounted.host)[1]!.click();
        await waitFor(() => mounted.host.querySelector("textarea") != null, "the composer");
        buttonText(mounted.host, "Suggest change")?.click();
        await waitFor(
          () => mounted.host.querySelector("textarea")?.value === "````suggestion\n```ts\n````\n",
          "the longer fence",
        );
      } finally {
        mounted.unmount();
      }
    });

    it("offers no suggestion on the old file", async () => {
      const mounted = await mountDiff();
      try {
        pluses(mounted.host)[1]!.click();
        await waitFor(() => mounted.host.querySelector("textarea") != null, "the composer");
        expect(buttonText(mounted.host, "Suggest change")).toBeUndefined();
      } finally {
        mounted.unmount();
      }
    });

    it("offers no suggestion on Azure DevOps", async () => {
      const mounted = await mountDiff({
        provider: "azure",
        org: "o",
        project: "p",
        repo: "r",
        prId: 1,
      });
      try {
        pluses(mounted.host)[0]!.click();
        await waitFor(() => mounted.host.querySelector("textarea") != null, "the composer");
        expect(buttonText(mounted.host, "Suggest change")).toBeUndefined();
      } finally {
        mounted.unmount();
      }
    });
  });

  it("links the thread on the provider's site", async () => {
    const open = thread(4, "nit");
    open.comments[0]!.url = "https://github.com/octo/repo/pull/1#discussion_r9";
    await view.render([open]);
    expect(button("open on GitHub ↗")).toBeDefined();
  });
});
