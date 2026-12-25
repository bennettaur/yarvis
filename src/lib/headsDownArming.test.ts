import { describe, expect, it } from "bun:test";
import type { HeadsDownQuestion, HeadsDownState, ListedWorkStream } from "./headsDown";
import { questionCardsKey, streamCardsKey } from "./headsDownArming";

const QUESTION = { id: "q1", question: "Merge it?", toolArgs: { number: 12 } } as HeadsDownQuestion;
const STATE = {
  run: { id: "r", focus: "Ship billing", pausedAt: null },
  model: null,
  passesToday: 1,
} as HeadsDownState;
const SHOWN = {
  questions: [QUESTION],
  state: STATE,
  loadError: null,
  allowError: null,
  cardDetails: {},
  workspaceNames: new Map([
    ["a", "Billing"],
    ["b", "Search"],
  ]),
};
const STREAM = {
  id: "s1",
  title: "Ship billing",
  updatedAt: "1",
  links: [{ id: "l1", state: "CI passing", observedAt: "1" }],
} as ListedWorkStream;

describe("questionCardsKey", () => {
  const key = questionCardsKey(SHOWN);

  it("changes with a question's own words and arguments, though its id stays", () => {
    for (const change of [{ question: "Merge the other?" }, { toolArgs: { number: 13 } }]) {
      const questions = [{ ...QUESTION, ...change }];
      expect(questionCardsKey({ ...SHOWN, questions })).not.toBe(key);
    }
  });

  it("changes with what sits above the cards, or resizes them", () => {
    const run = { ...STATE.run, focus: null } as HeadsDownState["run"];
    for (const change of [
      { state: { ...STATE, run } },
      { state: null },
      { loadError: "offline" },
      { allowError: "still asks" },
      { cardDetails: { q1: "already answered" } },
      { workspaceNames: new Map([["a", "Invoices"]]) },
    ]) {
      expect(questionCardsKey({ ...SHOWN, ...change })).not.toBe(key);
    }
  });

  it("stays the same for what moves nothing", () => {
    const names = new Map([...SHOWN.workspaceNames].reverse());
    const state = { ...STATE, passesToday: 2 };
    expect(questionCardsKey({ ...SHOWN, state, workspaceNames: names })).toBe(key);
  });
});

describe("streamCardsKey", () => {
  const key = streamCardsKey("cards", [], [STREAM]);

  it("changes with a stream, a link, an auto-approval or the cards above", () => {
    const [link] = STREAM.links;
    const relinked = { ...STREAM, links: [{ ...link, state: "CI failing" }] } as ListedWorkStream;
    expect(streamCardsKey("cards", [], [{ ...STREAM, title: "Ship search" }])).not.toBe(key);
    expect(streamCardsKey("cards", [], [relinked])).not.toBe(key);
    expect(streamCardsKey("cards", [QUESTION], [STREAM])).not.toBe(key);
    expect(streamCardsKey("other cards", [], [STREAM])).not.toBe(key);
  });

  it("stays the same when only the times a pass looked change", () => {
    const [link] = STREAM.links;
    const looked = { ...STREAM, updatedAt: "2", links: [{ ...link, observedAt: "2" }] };
    expect(streamCardsKey("cards", [], [looked as ListedWorkStream])).toBe(key);
  });
});
