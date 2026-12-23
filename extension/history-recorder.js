// Watches which page is in front and hands the visits to Yarvis.
//
// A visit is one stretch of a page being the active tab of the focused window.
// It is sent once it has lasted long enough to be more than a flick past, and
// again each minute it goes on, under the same id, so Yarvis can answer about a
// page that is still open.
//
// The visit in progress and the ones Yarvis hasn't taken yet live in session
// storage: in memory, never on disk, and gone when Chrome quits.

import {
  DEFAULT_EXCLUDED,
  HISTORY_KEY,
  isExcluded,
  isRecording,
  loadHistoryConfig,
  parseExcluded,
  recordable,
} from "./history.js";

export const STATE_KEY = "historyState";

/** A page in front for less than this was only passed on the way to another. */
export const MIN_VISIT_MS = 5_000;

/**
 * The page in front is looked at every minute, so a longer silence means the
 * computer slept or Chrome stopped, and nobody was reading.
 */
export const MAX_GAP_MS = 3 * 60_000;

/** Kept while Yarvis isn't running. The oldest go first. */
export const MAX_WAITING = 500;

/** Matches the server's limit for one request. */
const MAX_BATCH = 100;

/** How often the page in front is sent again while it stays there. */
const RESEND_MS = 55_000;

/** An answer that hasn't come by now never will, so the visits are sent again. */
const REPLY_TIMEOUT_MS = 60_000;

const TITLE_SETTLE_MS = 1_000;

const EMPTY = { current: null, waiting: [] };

/** The state once `page` (null for nothing recordable) is seen in front at `now`. */
export function advance({ current, waiting }, page, now, newId) {
  let next = current;
  let queue = waiting;
  let slept = false;
  if (current) {
    slept = now - current.lastSeen > MAX_GAP_MS;
    if (!slept) next = { ...current, lastSeen: now };
    const samePage = page?.tabId === current.tabId && page.url === current.url;
    if (samePage && page.title) next = { ...next, title: page.title };
    if (next.lastSeen - next.startedAt >= MIN_VISIT_MS) {
      const { tabId: _, ...visit } = next;
      queue = [...waiting.filter((v) => v.id !== visit.id), visit].slice(-MAX_WAITING);
    }
    if (samePage && !slept) return { current: next, waiting: queue };
  }
  return {
    current: page && { ...page, id: newId(), startedAt: now, lastSeen: now },
    waiting: queue,
  };
}

/** The page in front, or null when Chrome isn't, or it may not be recorded. */
async function pageInFront(rules) {
  let window;
  try {
    window = await chrome.windows.getLastFocused();
  } catch {
    // Chrome refuses when it has no windows open.
    return null;
  }
  if (!window.focused || window.incognito) return null;
  const [tab] = await chrome.tabs.query({ active: true, windowId: window.id });
  return recordable(tab, rules);
}

/**
 * `post` hands a message to the native host and returns whether it could.
 * Call `observe` whenever the page in front may have changed, and every minute.
 */
export function createRecorder({ post, now = Date.now, newId = () => crypto.randomUUID() }) {
  // One at a time, so two events close together can't undo each other's change.
  let work = Promise.resolve();
  const inTurn = (task) => {
    work = work.then(task).catch(() => {
      // Chrome refuses some calls while a window closes. The next look catches up.
    });
    return work;
  };

  let sent = null;
  // The page in front when it was last sent, and when.
  let resent = { id: null, at: 0 };

  async function loadState() {
    return (await chrome.storage.session.get(STATE_KEY))[STATE_KEY] ?? EMPTY;
  }
  const saveState = (state) => chrome.storage.session.set({ [STATE_KEY]: state });

  function send({ current, waiting }) {
    if (sent && now() - sent.at < REPLY_TIMEOUT_MS) return;
    // A page that keeps changing its title is looked at far more often.
    const tooSoon = (v) =>
      v.id === current?.id && v.id === resent.id && now() - resent.at < RESEND_MS;
    const batch = waiting.filter((v) => !tooSoon(v)).slice(0, MAX_BATCH);
    if (batch.length === 0) return;
    const id = newId();
    const visits = batch.map((v) => ({
      id: v.id,
      url: v.url,
      title: v.title,
      startedAt: new Date(v.startedAt).toISOString(),
      seconds: Math.round((v.lastSeen - v.startedAt) / 1000),
    }));
    sent = post({ type: "history", id, visits }) ? { id, at: now(), batch } : null;
    if (sent && batch.some((v) => v.id === current?.id)) resent = { id: current.id, at: now() };
  }

  async function recordPageInFront() {
    const config = await loadHistoryConfig();
    if (!config.enabled) {
      await chrome.storage.session.remove(STATE_KEY);
      return;
    }
    const { rules } = parseExcluded(config.excluded ?? DEFAULT_EXCLUDED);
    let state = await loadState();
    if (isRecording(config)) {
      state = advance(state, await pageInFront(rules), now(), newId);
    } else {
      // Pausing also drops the page in front, which may be why it was paused.
      const waiting = state.waiting.filter((v) => v.id !== state.current?.id);
      state = { current: null, waiting };
    }
    // A site added to the list since is taken out of what hasn't been sent.
    state = { ...state, waiting: state.waiting.filter((v) => !isExcluded(v.url, rules)) };
    await saveState(state);
    send(state);
  }

  async function settle(reply) {
    if (reply.id !== sent?.id) return;
    const { batch } = sent;
    sent = null;
    if (!reply.ok) return;
    const state = await loadState();
    // A visit that went on while it was being sent still has news.
    const taken = new Map(batch.map((v) => [v.id, v.lastSeen]));
    const waiting = state.waiting.filter((v) => taken.get(v.id) !== v.lastSeen);
    // Nothing stored means recording was turned off since. Leave it that way.
    if (state !== EMPTY) await saveState({ ...state, waiting });
    send({ ...state, waiting });
  }

  return {
    observe: () => inTurn(recordPageInFront),
    onReply: (reply) => inTurn(() => settle(reply)),
  };
}

/** Looks again on everything that can change the page in front. */
export function watch(recorder) {
  const look = () => void recorder.observe();
  // An app may change its title just before its address. Waiting keeps the next
  // page's title off this one.
  let titleTimer;
  const lookSoon = () => {
    clearTimeout(titleTimer);
    titleTimer = setTimeout(look, TITLE_SETTLE_MS);
  };
  chrome.tabs.onActivated.addListener(look);
  chrome.tabs.onRemoved.addListener(look);
  chrome.tabs.onUpdated.addListener((_, change, tab) => {
    if (!tab.active) return;
    if (change.url) look();
    else if (change.title) lookSoon();
  });
  chrome.windows.onFocusChanged.addListener(look);
  chrome.storage.onChanged.addListener((changes, area) => {
    if (area === "local" && changes[HISTORY_KEY]) look();
  });
}
