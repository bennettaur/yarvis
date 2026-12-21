import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { parsePatch } from "../../lib/pr/diff";
import { expandAllGaps } from "../../lib/pr/expand";
import type { PrFile, PrRef, ReviewThread } from "../../lib/pr/types";
import { fakeExpansion } from "../../test/expansion";
import { mountForInteraction, renderToHtml, textOf, waitFor } from "../../test/render";
import { reviewThread } from "../../test/reviewThread";
import { SELECTED_GUTTER_CLASS } from "./LineComments";
import SplitDiffBody, { pairAroundGaps } from "./SplitDiffBody";

const prRef: PrRef = { provider: "github", owner: "octo", repo: "repo", number: 1 };

const file: PrFile = {
  filename: "foo.ts",
  status: "modified",
  additions: 0,
  deletions: 0,
  patch: "",
};

const render = (
  patch: string,
  threads: ReviewThread[] = [],
  highlight?: { start: number; end: number } | null,
) =>
  renderToHtml(
    createElement(SplitDiffBody, {
      prRef,
      file: { ...file, patch },
      threads,
      expansion: fakeExpansion(patch),
      highlight,
    }),
  );

let cleanup: (() => void) | null = null;
afterEach(() => {
  cleanup?.();
  cleanup = null;
});

/** Renders live, for the assertions that have to read an element's classes. */
async function mount(
  patch: string,
  options?: Parameters<typeof fakeExpansion>[1],
): Promise<HTMLElement> {
  const mounted = await mountForInteraction(
    createElement(SplitDiffBody, {
      prRef,
      file: { ...file, patch },
      threads: [],
      expansion: fakeExpansion(patch, options),
    }),
  );
  cleanup = mounted.unmount;
  return mounted.host;
}

/**
 * The code half of each pair. Picked out by what they are not — the gutters
 * carry `group/line` and everything belonging to neither file spans all four
 * columns — so the test doesn't select on the classes it goes on to assert.
 */
const codeCells = (host: HTMLElement) =>
  [...(host.querySelector("div.grid")?.children ?? [])].filter(
    (el) =>
      el.tagName === "SPAN" &&
      !el.classList.contains("group/line") &&
      !el.classList.contains("col-span-4"),
  );

describe("SplitDiffBody", () => {
  // The whole point of the split view: the old file's numbering on the left and
  // the new file's on the right, which diverge as soon as a hunk adds a line.
  it("renders both files' line numbers", async () => {
    const html = await render(["@@ -10,2 +20,2 @@", " a", "-old", "+new"].join("\n"));
    expect(html).toContain(">10<");
    expect(html).toContain(">20<");
    expect(html).toContain(">11<");
    expect(html).toContain(">21<");
  });

  it("strips the marker column from the code cells", async () => {
    // Read as text, not markup: the fixture is a `.ts` file, so its code cells
    // come out wrapped in syntax-coloring spans that a raw substring match
    // would trip over.
    const text = textOf(await render(["@@ -1,1 +1,1 @@", "-old()", "+new()"].join("\n")));
    expect(text).toContain("old()");
    expect(text).toContain("new()");
    expect(text).not.toContain("-old()");
    expect(text).not.toContain("+new()");
  });

  // Hunk headers belong to neither file, so they run the full width instead of
  // being pushed into one of the two columns.
  it("spans hunk headers across both columns", async () => {
    const html = await render(["@@ -1,1 +1,1 @@", "+a"].join("\n"));
    expect(html).toContain("col-span-4");
    expect(html).toContain("@@ -1,1 +1,1 @@");
  });

  // Three deletions across from one addition leaves two right-hand cells empty;
  // they get the filler background so the gap reads as "nothing here" rather
  // than as an unchanged blank line.
  it("fills the blank half of an uneven change", async () => {
    const html = await render(["@@ -1,3 +1,1 @@", "-a", "-b", "-c", "+d"].join("\n"));
    expect(html).toContain("bg-zinc-900/40");
  });

  // Issue #296: a diff is rendered at full height, so it has nothing of its own
  // to scroll vertically.
  it("leaves vertical scrolling to the review pane", async () => {
    const html = await render(["@@ -1,1 +1,1 @@", "+a"].join("\n"));
    expect(html).toContain("overflow-y-hidden");
  });

  const CONTAINER_MARKER = "font-sans";

  it("renders no comment container on lines without comments", async () => {
    const html = await render(["@@ -1,2 +1,2 @@", "-a", "+b"].join("\n"));
    expect(html).not.toContain(CONTAINER_MARKER);
  });

  it("anchors a thread to its right-side line", async () => {
    const thread = reviewThread({ path: file.filename, line: 2, bodies: ["needs a guard"] });
    const html = await render(["@@ -1,2 +1,2 @@", " a", "+b"].join("\n"), [thread]);
    expect(html).toContain(CONTAINER_MARKER);
    expect(html).toContain("needs a guard");
  });

  // A gap belongs to neither file, so like a hunk header it runs the full width
  // rather than being pushed into one of the two columns.
  it("spans a gap marker across both columns", async () => {
    const html = await render(["@@ -40,1 +40,1 @@", "+x"].join("\n"));
    expect(html).toContain("⋯ 39 lines");
    expect(html).toContain("col-span-4");
  });

  // Pairing runs per stretch of rows, so a deletion above a gap can never be
  // matched up with an addition below it — they are not related changes. If
  // they had been paired there would be one row carrying both, and neither
  // line number would sit alone.
  it("does not pair changes across a gap", async () => {
    const patch = ["@@ -1,1 +1,1 @@", "-a", "@@ -40,1 +40,1 @@", "+b"].join("\n");
    const rows = pairAroundGaps(fakeExpansion(patch).rows).filter((r) => r.kind === "pair");
    expect(rows).toEqual([
      { kind: "pair", left: { kind: "del", text: "a", line: 1 }, right: null },
      { kind: "pair", left: null, right: { kind: "add", text: "b", line: 40 } },
    ]);
  });

  // Deleted lines exist only in the old file, so the left gutter's "+" is the
  // one way to comment on them, and the composer says which file it targets.
  it("comments on a deleted line against the old file", async () => {
    const host = await mount(["@@ -1,2 +1,0 @@", "-a", "-b"].join("\n"));
    const plus = host.querySelector<HTMLButtonElement>(
      'button[aria-label^="Comment on this line"]',
    );
    plus?.click();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(host.querySelector("textarea")).not.toBeNull();
    expect(host.textContent).toContain("Commenting on line 1 (old)");
  });

  // Each side's gutter is its own drag target, so a drag on the new file
  // selects only new-file lines and shades their gutters.
  it("selects a range by dragging down the new file's gutter", async () => {
    const host = await mount(["@@ -1,1 +1,3 @@", " a", "+b", "+c"].join("\n"));
    const pluses = Array.from(
      host.querySelectorAll<HTMLButtonElement>('button[aria-label^="Comment on this line"]'),
    );
    // Index 0 is the context row's left "+"; the added rows have no old line,
    // so the rest are the new file's, one per row.
    const right = pluses.slice(1);
    right[0]!.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    for (const plus of right) {
      plus
        .closest(".group\\/line")!
        .dispatchEvent(new MouseEvent("mouseover", { bubbles: true, buttons: 1 }));
    }
    window.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
    await waitFor(
      () => host.textContent?.includes("Commenting on lines 1–3") ?? false,
      "the composer on the range",
    );

    const shaded = `.${CSS.escape(SELECTED_GUTTER_CLASS.split(" ")[0]!)}`;
    expect(host.querySelectorAll(shaded)).toHaveLength(3);
    expect(
      Array.from(host.querySelectorAll("button")).some((b) => b.textContent === "Suggest change"),
    ).toBe(true);
  });

  it("anchors an old-side thread below the deleted line", async () => {
    const thread = reviewThread({ path: file.filename, line: 1, side: "LEFT", bodies: ["gone?"] });
    const html = await render(["@@ -1,1 +1,1 @@", "-a", "+b"].join("\n"), [thread]);
    expect(html).toContain("gone?");
    expect(html).toContain("line 1 (old)");
  });

  // A code column sized to its content grows to the longest line in the file,
  // which pushes the new file off the right edge of the pane — the "after" side
  // reads as if it had disappeared. These are structural assertions on Tailwind
  // classes because the defect is layout and a static DOM has none to measure:
  // what can be pinned is that the tracks are bounded by the pane and that the
  // cells inside them are free to wrap.
  it("bounds the two code columns to the pane's width", async () => {
    const grid = (await mount(["@@ -1,1 +1,1 @@", "-a", "+b"].join("\n"))).querySelector(
      "div.grid",
    );
    expect(grid?.className).toContain("grid-cols-[3rem_minmax(0,1fr)_3rem_minmax(0,1fr)]");
    // Anything content-sized here — `w-max`, `w-fit` — is the defect itself.
    expect(grid?.className).toContain("w-full");
  });

  it("wraps code lines rather than letting them run off sideways", async () => {
    const cells = codeCells(await mount(["@@ -1,1 +1,1 @@", "-a", "+b"].join("\n")));
    expect(cells.length).toBeGreaterThan(0);
    for (const cell of cells) {
      expect(cell.classList.contains("whitespace-pre-wrap")).toBe(true);
      // Anywhere, not break-word: a line with no break opportunity at all —
      // a minified bundle, a base64 blob — has to wrap too.
      expect(cell.classList.contains("wrap-anywhere")).toBe(true);
    }
  });

  // Whole-file mode is where the collapse was reported, because expanding pulls
  // in lines the patch never showed — including whichever is longest.
  it("wraps the context whole-file mode pulls in", async () => {
    const long = `const x = "${"y".repeat(400)}";`;
    const host = await mount("@@ -3,1 +3,1 @@\n+c", {
      fileLines: [long, "b", "c"],
      wholeFile: true,
    });
    const revealed = codeCells(host).filter((cell) => cell.textContent === long);
    expect(revealed.length).toBeGreaterThan(0);
    for (const cell of revealed) {
      expect(cell.classList.contains("whitespace-pre-wrap")).toBe(true);
      expect(cell.classList.contains("wrap-anywhere")).toBe(true);
    }
  });

  // A wrapped line makes its row several lines tall, and the number belongs
  // beside the line's first visual row rather than adrift in the middle.
  it("top-aligns the line numbers", async () => {
    const host = await mount(["@@ -1,1 +1,1 @@", "-a", "+b"].join("\n"));
    const gutters = [...host.querySelectorAll("[class~='group/line']")];
    expect(gutters.length).toBeGreaterThan(0);
    for (const gutter of gutters) {
      expect(gutter.classList.contains("items-start")).toBe(true);
    }
  });
});

describe("SplitDiffBody guided-review highlighting", () => {
  const patch = ["@@ -1,4 +1,4 @@", " a", "+b", "+c", " d"].join("\n");

  // One marker per row, on its leftmost cell: grid cells are siblings with no
  // row element between them, so there is nothing spanning the row to mark.
  it("marks one edge per row in the range", async () => {
    const html = await render(patch, [], { start: 2, end: 3 });
    expect(html.split("inset 3px").length - 1).toBe(2);
  });

  it("anchors the first line of the range for scrolling", async () => {
    const html = await render(patch, [], { start: 2, end: 3 });
    expect(html.split("data-pr-focus").length - 1).toBe(1);
  });

  it("marks nothing without a range", async () => {
    expect(await render(patch)).not.toContain("inset 3px");
  });
});

describe("SplitDiffBody whole-file view", () => {
  const patch = ["@@ -3,1 +3,1 @@", "-old", "+new"].join("\n");
  const fileLines = ["l1", "l2", "l3", "l4", "l5"];

  // Issue #191: with the file shown in full, a header marks a jump the reader
  // can see did not happen.
  it("draws no hunk header once the whole file is showing", async () => {
    const html = await renderToHtml(
      createElement(SplitDiffBody, {
        prRef,
        file: { ...file, patch },
        threads: [],
        expansion: fakeExpansion(patch, {
          fileLines,
          expansions: expandAllGaps(parsePatch(patch), fileLines.length),
          wholeFile: true,
        }),
      }),
    );
    expect(html).not.toContain("@@ -3,1 +3,1 @@");
    expect(html).toContain(">old<");
    expect(html).toContain(">new<");
  });
});
