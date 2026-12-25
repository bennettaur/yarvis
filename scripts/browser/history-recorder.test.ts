import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { HISTORY_KEY } from "../../extension/history.js";
import {
  advance,
  createRecorder,
  MAX_GAP_MS,
  MAX_WAITING,
  type RecorderState,
  STATE_KEY,
} from "../../extension/history-recorder.js";

const MINUTE = 60_000;
const START = Date.parse("2026-03-02T09:00:00Z");

interface SentVisit {
  id: string;
  url: string;
  title: string;
  startedAt: string;
  seconds: number;
}

/** A stand-in for the few Chrome calls the recorder makes. */
function fakeBrowser() {
  const area = () => {
    const data: Record<string, unknown> = {};
    return {
      data,
      get: async (key: string) => structuredClone({ [key]: data[key] }),
      set: async (values: Record<string, unknown>) => {
        Object.assign(data, structuredClone(values));
      },
      remove: async (key: string) => {
        delete data[key];
      },
    };
  };
  const browser = {
    local: area(),
    session: area(),
    window: { id: 1, focused: true, incognito: false } as object | null,
    tab: { id: 7, url: "https://docs.example/a", title: "A", incognito: false },
    now: START,
    connected: true,
    messages: [] as { id: string; visits: SentVisit[] }[],
  };
  Object.assign(globalThis, {
    chrome: {
      storage: { local: browser.local, session: browser.session },
      windows: {
        getLastFocused: async () => {
          if (!browser.window) throw new Error("No last-focused window");
          return browser.window;
        },
      },
      tabs: { query: async () => [browser.tab] },
    },
  });
  let ids = 0;
  const recorder = createRecorder({
    post: (message) => {
      if (browser.connected) browser.messages.push(message as (typeof browser.messages)[number]);
      return browser.connected;
    },
    now: () => browser.now,
    newId: () => `id-${++ids}`,
  });
  const configure = (config: object) => browser.local.set({ [HISTORY_KEY]: config });
  const after = async (ms: number) => {
    browser.now += ms;
    await recorder.observe();
  };
  /** Yarvis answering the last message. */
  const answer = (ok: boolean) =>
    recorder.onReply({ id: browser.messages[browser.messages.length - 1]?.id ?? "", ok });
  const go = async (url: string, title = "") => {
    browser.tab = { ...browser.tab, url, title };
    await recorder.observe();
  };
  const state = () => browser.session.data[STATE_KEY] as RecorderState | undefined;
  return { browser, recorder, configure, after, answer, go, state };
}

describe("the history recorder", () => {
  const original = (globalThis as { chrome?: unknown }).chrome;
  let t: ReturnType<typeof fakeBrowser>;
  beforeEach(() => {
    t = fakeBrowser();
  });
  afterEach(() => {
    Object.assign(globalThis, { chrome: original });
  });

  it("records nothing until it is turned on", async () => {
    await t.recorder.observe();
    await t.after(MINUTE);
    expect(t.browser.messages).toEqual([]);
    expect(t.state()).toBeUndefined();
  });

  it("sends a page once it has been in front a while, then again as it goes on", async () => {
    await t.configure({ enabled: true });
    await t.recorder.observe();
    expect(t.browser.messages).toEqual([]);
    await t.after(MINUTE);
    await t.answer(true);
    await t.after(MINUTE);
    const visits = t.browser.messages.map((m) => m.visits);
    expect(visits[0]).toEqual([
      {
        id: visits[1][0].id,
        url: "https://docs.example/a",
        title: "A",
        startedAt: "2026-03-02T09:00:00.000Z",
        seconds: 60,
      },
    ]);
    expect(visits[1][0].seconds).toBe(120);
  });

  it("ignores a page that was only flicked past", async () => {
    await t.configure({ enabled: true });
    await t.recorder.observe();
    t.browser.now += 2_000;
    await t.go("https://docs.example/b", "B");
    await t.after(MINUTE);
    expect(t.browser.messages.flatMap((m) => m.visits.map((v) => v.title))).toEqual(["B"]);
  });

  it("records nothing while Chrome isn't in front, or in an incognito window", async () => {
    await t.configure({ enabled: true });
    t.browser.window = { id: 1, focused: false, incognito: false };
    await t.recorder.observe();
    await t.after(MINUTE);
    t.browser.window = { id: 2, focused: true, incognito: true };
    await t.recorder.observe();
    await t.after(MINUTE);
    t.browser.window = { id: 1, focused: true, incognito: false };
    t.browser.tab = { ...t.browser.tab, incognito: true };
    await t.recorder.observe();
    await t.after(MINUTE);
    expect(t.browser.messages).toEqual([]);
  });

  it("leaves out the default sites until the user writes a list of their own", async () => {
    await t.configure({ enabled: true });
    await t.go("https://www.chase.com/accounts", "Accounts");
    await t.after(MINUTE);
    expect(t.browser.messages).toEqual([]);
    await t.configure({ enabled: true, excluded: "other.example" });
    await t.recorder.observe();
    await t.after(MINUTE);
    expect(t.browser.messages).toHaveLength(1);
  });

  it("drops an unsent visit to a site the user has since added to the list", async () => {
    await t.configure({ enabled: true });
    t.browser.connected = false;
    await t.recorder.observe();
    await t.after(MINUTE);
    expect(t.state()?.waiting).toHaveLength(1);
    await t.configure({ enabled: true, excluded: "docs.example" });
    await t.recorder.observe();
    expect(t.state()).toEqual({ current: null, waiting: [] });
  });

  it("stops at once when paused, and forgets everything when turned off", async () => {
    await t.configure({ enabled: true });
    t.browser.connected = false;
    await t.recorder.observe();
    await t.after(MINUTE);
    await t.go("https://docs.example/b", "B");
    await t.after(MINUTE);
    await t.configure({ enabled: true, paused: true });
    await t.after(MINUTE);
    // The page in front when it was paused goes. The one before it stays.
    expect(t.state()?.current).toBeNull();
    expect(t.state()?.waiting.map((v) => v.title)).toEqual(["A"]);
    await t.configure({ enabled: false });
    await t.recorder.observe();
    expect(t.state()).toBeUndefined();
  });

  it("keeps a visit until Yarvis says it stored it", async () => {
    await t.configure({ enabled: true });
    await t.recorder.observe();
    await t.after(MINUTE);
    await t.answer(false);
    expect(t.state()?.waiting).toHaveLength(1);
    await t.after(MINUTE);
    expect(t.browser.messages).toHaveLength(2);
    await t.answer(true);
    expect(t.state()?.waiting).toEqual([]);
  });

  it("sends a page in front once a minute, however often its title changes", async () => {
    await t.configure({ enabled: true });
    await t.recorder.observe();
    await t.after(10_000);
    await t.answer(true);
    for (let i = 0; i < 5; i++) {
      t.browser.tab = { ...t.browser.tab, title: `(${i}) A` };
      await t.after(2_000);
    }
    expect(t.browser.messages).toHaveLength(1);
    // Leaving the page sends it at once.
    await t.go("https://docs.example/b", "B");
    expect(t.browser.messages[1].visits).toMatchObject([{ title: "(4) A", seconds: 20 }]);
  });

  it("ends the visit when the last window closes", async () => {
    await t.configure({ enabled: true });
    await t.recorder.observe();
    t.browser.window = null;
    await t.after(40_000);
    expect(t.browser.messages[0].visits[0].seconds).toBe(40);
    expect(t.state()?.current).toBeNull();
  });

  it("sends a long queue a hundred at a time", async () => {
    await t.configure({ enabled: true });
    t.browser.connected = false;
    for (let i = 0; i <= 120; i++) {
      t.browser.now += 10_000;
      await t.go(`https://docs.example/${i}`);
    }
    t.browser.connected = true;
    await t.after(1_000);
    expect(t.browser.messages[0].visits).toHaveLength(100);
    await t.answer(true);
    expect(t.browser.messages[1].visits).toHaveLength(20);
  });

  it("sends again when no answer came", async () => {
    await t.configure({ enabled: true });
    await t.recorder.observe();
    await t.after(30_000);
    await t.after(30_000);
    expect(t.browser.messages).toHaveLength(1);
    await t.after(MINUTE);
    expect(t.browser.messages).toHaveLength(2);
  });
});

describe("advance", () => {
  const page = { tabId: 1, url: "https://a.example/", title: "A" };
  const visit = (id: string) => ({
    id,
    url: page.url,
    title: "",
    startedAt: START,
    lastSeen: START + MINUTE,
  });

  it("doesn't count the time the computer was asleep", () => {
    const current = { ...visit("v1"), tabId: 1 };
    const woke = START + MINUTE + MAX_GAP_MS + 1;
    const next = advance({ current, waiting: [] }, page, woke, () => "v2");
    expect(next.waiting).toEqual([{ ...visit("v1"), title: "A" }]);
    expect(next.current).toMatchObject({ id: "v2", startedAt: woke });
  });

  it("starts a new visit when the same tab shows another page", () => {
    const current = { ...visit("v1"), tabId: 1 };
    const other = { ...page, url: "https://a.example/b" };
    const next = advance({ current, waiting: [] }, other, START + 2 * MINUTE, () => "v2");
    expect(next.waiting[0].lastSeen).toBe(START + 2 * MINUTE);
    expect(next.current?.url).toBe("https://a.example/b");
  });

  it("drops the oldest visits when Yarvis has been away a long time", () => {
    const waiting = Array.from({ length: MAX_WAITING }, (_, i) => visit(`old-${i}`));
    const current = { ...visit("new"), tabId: 1 };
    const next = advance({ current, waiting }, page, START + 2 * MINUTE, () => "x");
    expect(next.waiting).toHaveLength(MAX_WAITING);
    expect(next.waiting[0].id).toBe("old-1");
  });
});
