import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { ReviewDraft } from "../../lib/reviewWorkspaces/drafts";
import { mountForInteraction, waitFor } from "../../test/render";
import {
  draftsInFileOrder,
  findingPlace,
  focusedItem,
  focusWhenShown,
  inView,
  openDraftCard,
  pressControl,
  stepDraft,
  stepFinding,
} from "./reviewItems";
import { DraftLine } from "./tabs/ReviewDrafts";

const HEAD = "h".repeat(40);
const draft = (id: string, path: string, line: number, over: Partial<ReviewDraft> = {}) =>
  ({
    id,
    source: "verification",
    sourceKey: "tests:a.ts:t",
    label: "Bugs",
    path,
    line,
    headSha: HEAD,
    title: id,
    body: id,
    editedBody: null,
    status: "open",
    outcome: null,
    stale: false,
    ...over,
  }) as ReviewDraft;

const paths = ["b.ts", "a.ts", "c.ts"];
const [b1, b9, a4] = [draft("b1", "b.ts", 1), draft("b9", "b.ts", 9), draft("a4", "a.ts", 4)];

describe("draftsInFileOrder", () => {
  it("follows the file list, then lines, leaving out what no diff shows", () => {
    const list = [
      a4,
      b9,
      b1,
      draft("stale", "a.ts", 1, { stale: true }),
      draft("dropped", "a.ts", 2, { status: "dropped" }),
      draft("untouched", "z.ts", 2),
    ];
    expect(draftsInFileOrder(list, paths, HEAD).map((d) => d.id)).toEqual(["b1", "b9", "a4"]);
  });
});

describe("stepDraft", () => {
  const all = [b1, b9, a4];
  const at = (id: string) => ({ id, path: "b.ts", order: ["b1", "b9", "a4"] });

  it("steps both ways and wraps round", () => {
    expect(stepDraft(all, at("b1"), paths, "b.ts", 1)?.id).toBe("b9");
    expect(stepDraft(all, at("a4"), paths, "a.ts", 1)?.id).toBe("b1");
    expect(stepDraft(all, at("b1"), paths, "b.ts", -1)?.id).toBe("a4");
  });

  it("goes on from where a dropped draft was", () => {
    expect(stepDraft([b1, a4], at("b9"), paths, "b.ts", 1)?.id).toBe("a4");
    expect(stepDraft([b1, a4], at("b9"), paths, "b.ts", -1)?.id).toBe("b1");
  });

  it("starts at the file on screen, or at either end with none", () => {
    expect(stepDraft(all, null, paths, "a.ts", 1)?.id).toBe("a4");
    expect(stepDraft(all, null, paths, "b.ts", -1)?.id).toBe("b9");
    expect(stepDraft(all, null, paths, "c.ts", 1)?.id).toBe("b1");
    expect(stepDraft(all, null, paths, null, 1)?.id).toBe("b1");
    expect(stepDraft(all, null, paths, null, -1)?.id).toBe("a4");
    expect(stepDraft([], null, paths, null, 1)).toBeNull();
  });
});

it("steps through the report both ways, past what is folded away", () => {
  const panel = document.createElement("div");
  panel.innerHTML = `<p id="a" data-review-item="finding"></p>
    <details><p id="folded" data-review-item="finding"></p></details>
    <p id="b" data-review-item="finding"></p>`;
  const at = (id: string) => panel.querySelector(`#${id}`);
  expect(stepFinding(panel, null, 1)?.id).toBe("a");
  expect(stepFinding(panel, at("a"), 1)?.id).toBe("b");
  expect(stepFinding(panel, at("b"), 1)?.id).toBe("a");
  expect(stepFinding(panel, null, -1)?.id).toBe("b");
});

it("goes on from where a report item was once a rejection has folded it away", () => {
  const panel = document.createElement("div");
  panel.innerHTML = ["a", "b", "c"]
    .map((id) => `<p id="${id}" data-review-item="finding"></p>`)
    .join("");
  const b = panel.querySelector<HTMLElement>("#b") as HTMLElement;
  const place = findingPlace(panel, b);
  b.remove();
  expect(stepFinding(panel, b, 1, place)?.id).toBe("c");
  expect(stepFinding(panel, b, -1, place)?.id).toBe("a");
});

it("counts a report item behind the Decision bar as out of view", () => {
  const panel = document.createElement("div");
  panel.innerHTML = `<div><p data-review-item="finding"></p></div><p data-review-decision></p>`;
  const at = (el: Element | null, top: number, bottom: number) => {
    if (el) el.getBoundingClientRect = () => ({ top, bottom }) as DOMRect;
  };
  const item = panel.querySelector<HTMLElement>("[data-review-item]") as HTMLElement;
  at(panel, 0, 100);
  at(panel.querySelector("[data-review-decision]"), 60, 100);
  at(item.parentElement, 70, 90);
  expect(inView(item, panel)).toBe(false);
  at(item.parentElement, 40, 90);
  expect(inView(item, panel)).toBe(true);
});

describe("a draft in its diff", () => {
  let unmount = () => {};
  afterEach(() => unmount());

  const mountLine = async () => {
    const answers: string[] = [];
    const actions = {
      prId: "pr-1",
      answer: async (d: ReviewDraft, a: { action: string }) => {
        answers.push(`${a.action} ${d.id}`);
        return true;
      },
      post: async () => {
        answers.push("post");
        return true;
      },
      busy: false,
      error: null,
      notice: null,
    };
    const mounted = await mountForInteraction(
      createElement(DraftLine, { drafts: [b1, draft("b2", "b.ts", 1)], actions }),
    );
    unmount = mounted.unmount;
    return { host: mounted.host, answers };
  };

  it("opens its row, takes the focus, and answers to the keys' controls", async () => {
    const { host, answers } = await mountLine();
    expect(host.querySelector("[data-review-item]")).toBeNull();
    focusWhenShown(() => openDraftCard(host, "b2"));
    await waitFor(() => focusedItem()?.dataset.reviewItem === "b2", "the draft to be focused");

    pressControl(focusedItem(), "accept");
    pressControl(focusedItem(), "drop");
    expect(answers).toEqual(["accept b2", "drop b2"]);
  });

  it("asks for a hidden draft again until it can take the focus", async () => {
    const card = document.body.appendChild(document.createElement("div"));
    card.tabIndex = -1;
    const focus = card.focus.bind(card);
    card.focus = () => {};
    let asked = 0;
    focusWhenShown(
      () => card,
      () => {
        asked++;
        card.focus = focus;
      },
    );
    await waitFor(() => document.activeElement === card, "the card to be focused");
    expect(asked).toBe(1);
    card.remove();
  });

  it("doesn't pull the focus back once the reader has moved on", async () => {
    const { host } = await mountLine();
    let ready = false;
    focusWhenShown(() => (ready ? openDraftCard(host, "b1") : null));
    const box = document.body.appendChild(document.createElement("textarea"));
    box.focus();
    ready = true;
    for (let i = 0; i < 3; i++) await new Promise((r) => requestAnimationFrame(r));
    expect(document.activeElement).toBe(box);
    expect(host.querySelector("[data-review-item]")).toBeNull();
    box.remove();
  });
});
