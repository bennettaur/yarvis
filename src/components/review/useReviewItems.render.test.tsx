import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { useState } from "react";
import type { ReviewWorkspacePr } from "../../lib/reviewWorkspaces/api";
import type { ReviewDraft } from "../../lib/reviewWorkspaces/drafts";
import type { VerificationChecklist } from "../../lib/reviewWorkspaces/verification";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetReviewApi, stubReviewApi } from "../../test/reviewWorkspacesApi";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import { tabPanelId } from "./ReviewTabGroups";
import type { ReviewItemShortcut } from "./reviewShortcuts";
import { type TabSpec, tabId } from "./tabs/types";
import { useReviewItems } from "./useReviewItems";

const HEAD = "h".repeat(40);
const diffTab: TabSpec = { kind: "diff", prId: "pr1", path: "a.ts" };

let run: (action: ReviewItemShortcut) => void;
let showPr: (id: string) => void;
let shownPr: string;
let opened: TabSpec[];
let dropped: string[];
let release: () => void;
let served: boolean;
let unmount = () => {};
let prCount = 0;

const press = (action: ReviewItemShortcut) => run(action);
const card = (id: string) =>
  document.querySelector<HTMLElement>(`[data-review-item="${id}"]`) as HTMLElement;
/** Lets the drafts load, and what waited on them run. */
const loadDrafts = async () => {
  release();
  await waitFor(() => served, "the drafts to be read");
  for (let i = 0; i < 3; i++) await new Promise((r) => requestAnimationFrame(r));
};
const focusedId = () => (document.activeElement as HTMLElement | null)?.dataset.reviewItem;

/** The drafts d1 to d3 of one file, each with a Drop button that takes it away. */
function Harness({ first }: { first: string }) {
  const [prId, setPrId] = useState(first);
  const [ids, setIds] = useState(["d1", "d2", "d3"]);
  showPr = setPrId;
  shownPr = prId;
  const current = { ...diffTab, prId: first } as TabSpec;
  run = useReviewItems({
    workspaceId: "ws",
    pr: { id: prId, headSha: HEAD } as ReviewWorkspacePr,
    current,
    changedPaths: ["a.ts"],
    open: (spec) => opened.push(spec),
    onError: () => {},
  });
  return (
    <div id={tabPanelId(tabId(current))}>
      {ids.map((id) => (
        <div key={id} data-review-item={id} tabIndex={-1}>
          <button
            type="button"
            data-review-control="drop"
            onClick={() => {
              dropped.push(id);
              setIds((all) => all.filter((other) => other !== id));
            }}
          />
        </div>
      ))}
      <textarea />
    </div>
  );
}

beforeEach(async () => {
  opened = [];
  dropped = [];
  served = false;
  const loaded = new Promise<void>((resolve) => {
    release = resolve;
  });
  stubReviewApi({
    verificationChecklist: async () =>
      ({ headSha: HEAD, themes: [], items: [], report: null }) as unknown as VerificationChecklist,
  });
  stubSidecarApi({
    sidecarFetch: async () => {
      await loaded;
      const drafts = ["d1", "d2", "d3"].map(
        (id, i) =>
          ({
            id,
            path: "a.ts",
            line: i + 1,
            headSha: HEAD,
            status: "open",
            stale: false,
          }) as ReviewDraft,
      );
      served = true;
      return new Response(JSON.stringify({ headSha: HEAD, drafts }));
    },
  });
  // A PR of its own each time, so no test reads another's cached drafts.
  const mounted = await mountForInteraction(<Harness first={`hook-pr${++prCount}`} />);
  unmount = mounted.unmount;
});
afterEach(() => {
  unmount();
  resetReviewApi();
});
afterAll(resetSidecarApi);

describe("stepping through drafts", () => {
  it("acts on nothing while the next draft is still loading", async () => {
    card("d1").focus();
    press("next-item");
    press("drop");
    expect(dropped).toEqual([]);
    release();
    await waitFor(() => focusedId() === "d2", "the next draft");
  });

  it("counts every press made while the drafts load", async () => {
    card("d1").focus();
    press("next-item");
    press("next-item");
    release();
    await waitFor(() => focusedId() === "d3", "the draft two on");
    expect(opened).toHaveLength(1);
  });

  it("leaves the reader alone once they type elsewhere", async () => {
    press("next-item");
    const box = document.querySelector("textarea") as HTMLTextAreaElement;
    box.focus();
    await loadDrafts();
    expect(opened).toEqual([]);
    expect(document.activeElement).toBe(box);
  });

  it("opens nothing once the reader changed PR", async () => {
    press("next-item");
    showPr("another");
    await waitFor(() => shownPr === "another", "the other PR");
    await loadDrafts();
    expect(opened).toEqual([]);
  });

  it("goes on from a dropped draft that was reached by a click", async () => {
    release();
    card("d2").focus();
    press("drop");
    await waitFor(() => card("d2") === null, "the draft to go");
    expect(dropped).toEqual(["d2"]);
    press("next-item");
    await waitFor(() => focusedId() === "d3", "the one after it");
  });
});

it("scrolls back to an item out of view instead of acting on it", () => {
  const item = card("d1");
  item.focus();
  item.getBoundingClientRect = () => ({ top: -90, bottom: -50 }) as DOMRect;
  let scrolled = 0;
  item.scrollIntoView = () => {
    scrolled++;
  };
  press("drop");
  expect(dropped).toEqual([]);
  expect(scrolled).toBe(1);
});
