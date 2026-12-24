import { useEffect, useMemo, useSyncExternalStore } from "react";
import {
  type AttentionItem,
  type AttentionScope,
  type AttentionStatus,
  clearAttention,
  getAttention,
  patchAttention,
  streamAttention,
} from "./attention";
import { type AttentionGroup, groupAttentionItems } from "./attentionGroups";
import { getViewedScope, isInView, useViewedScope, type ViewedScope } from "./attentionScope";
import { notify } from "./notify";

/**
 * A shared, app-wide store of the *pending* attention items — the things asking
 * for the user right now. It hydrates once, then stays live over the server's
 * SSE stream, so the persistent indicator and the attention bar read the same
 * snapshot without prop-drilling. Modeled on `calendarAlarms.ts`: the connection
 * starts on the first React subscriber and stops on the last.
 *
 * Only pending items live here; reading, resolving, or dismissing an item drops
 * it from the snapshot (its history is still recorded server-side).
 */

let snapshot: AttentionItem[] = [];
const listeners = new Set<() => void>();

/** Backoff before reopening the stream after it ends or errors. */
const RECONNECT_MS = 2_000;

/** Longer than the server takes to decide whether an item notifies. */
const RECHECK_MS = 10_000;

let controller: AbortController | null = null;
let running = false;
// Suppresses notifications for the items present at hydrate — opening the app
// shouldn't replay a backlog as fresh alerts.
let primed = false;

// Items on screen the user hasn't been told about: the server is still deciding
// whether they notify, or decided not to. One raised again with new text stops
// being quiet, and is announced then.
const unannounced = new Set<string>();

// Listeners for items raised live, so the app can react to an arrival without
// diffing snapshots.
const arrivalListeners = new Set<(item: AttentionItem) => void>();

// Listeners for clicks on the OS notifications items raised.
const notificationClickListeners = new Set<(item: AttentionItem, stillPending: boolean) => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

/**
 * Calls `listener` with each pending item that arrives over the live stream
 * after the first hydrate. Backlog, refreshes of an item already pending and
 * items the decision model quieted don't count. Returns an unsubscribe function.
 */
export function onAttentionArrived(listener: (item: AttentionItem) => void): () => void {
  arrivalListeners.add(listener);
  return () => {
    arrivalListeners.delete(listener);
  };
}

/**
 * Calls `listener` when the user clicks the OS notification an item raised,
 * with the item as it stands now and whether it is still pending. An item
 * answered or dismissed since then comes as it was when it arrived, so the
 * click can still take the user to where it came from. Returns an unsubscribe
 * function.
 */
export function onAttentionNotificationClicked(
  listener: (item: AttentionItem, stillPending: boolean) => void,
): () => void {
  notificationClickListeners.add(listener);
  return () => {
    notificationClickListeners.delete(listener);
  };
}

function emitNotificationClicked(arrived: AttentionItem): void {
  const current = snapshot.find((i) => i.id === arrived.id);
  for (const listener of notificationClickListeners) {
    // Caught here so one failing listener can't skip the rest.
    try {
      listener(current ?? arrived, current !== undefined);
    } catch (e) {
      console.error("[attention] notification click listener failed:", e);
    }
  }
}

const bySeqDesc = (a: AttentionItem, b: AttentionItem) => b.seq - a.seq;

export interface AttentionApplyResult {
  list: AttentionItem[];
  /** True when a pending item not previously in the list was added (drives notify). */
  added: boolean;
  /** True when the list actually changed (drives re-render). */
  changed: boolean;
}

/**
 * Pure reducer for one item: a pending item is upserted by id (newest-first by
 * `seq`); any other status removes it. Extracted so the merge is unit-testable
 * without an SSE/DOM harness.
 */
export function applyAttentionItem(
  list: AttentionItem[],
  item: AttentionItem,
): AttentionApplyResult {
  if (item.status !== "pending") {
    const next = list.filter((i) => i.id !== item.id);
    return { list: next, added: false, changed: next.length !== list.length };
  }
  const existing = list.some((i) => i.id === item.id);
  const next = (existing ? list.map((i) => (i.id === item.id ? item : i)) : [item, ...list]).sort(
    bySeqDesc,
  );
  return { list: next, added: !existing, changed: true };
}

/**
 * Ids that arrived via a hydrate rather than the live stream — a backlog raised
 * while the app was closed or disconnected. Auto-clear skips these: the user
 * wasn't there when they were raised, so having the workspace on screen at
 * launch is no evidence they were seen. They clear on an explicit open/dismiss.
 */
const backlog = new Set<string>();

/** Whether an item arrived as backlog rather than live. Exposed for the auto-clear pass. */
function isBacklogged(id: string): boolean {
  return backlog.has(id);
}

/** Replaces the snapshot wholesale (hydrate / re-hydrate on reconnect). */
function hydrateFrom(items: AttentionItem[]): void {
  snapshot = [...items].sort(bySeqDesc);
  backlog.clear();
  // The frame that settled an item may have been missed while disconnected.
  const settled = items.filter((i) => unannounced.has(i.id) && !isHeld(i));
  unannounced.clear();
  for (const item of items) {
    backlog.add(item.id);
    if (isHeld(item)) unannounced.add(item.id);
  }
  emit();
  for (const item of settled) announce(item);
}

/** Whether an item shows without a notification, for now or for good. */
function isHeld(item: AttentionItem): boolean {
  return Boolean(item.deciding || item.quiet);
}

/** Notifies about a new item and passes it to arrival listeners. */
function announce(item: AttentionItem): void {
  if (!primed) return;
  // An item whose origin is on screen doesn't notify: the user is looking
  // straight at it, and the auto-clear pass is about to drop it anyway.
  if (!isInView(getViewedScope(), item)) {
    void notify(item.title, item.body ?? "Wants your attention", () =>
      emitNotificationClicked(item),
    );
  }
  for (const listener of arrivalListeners) {
    // Caught here so one failing listener can't skip the rest or drop the stream.
    try {
      listener(item);
    } catch (e) {
      console.error("[attention] arrival listener failed:", e);
    }
  }
}

/**
 * Applies one streamed item to the live snapshot, announcing genuinely-new
 * items. One still being decided shows at once and is announced by the frame
 * that settles it.
 */
function applyItem(item: AttentionItem): void {
  const { list, added, changed } = applyAttentionItem(snapshot, item);
  const isNew = unannounced.delete(item.id) || added;
  if (!changed) return;
  snapshot = list;
  // Streamed while the app was watching, so it is no longer backlog.
  backlog.delete(item.id);
  emit();
  if (!isNew || item.status !== "pending") return;
  if (isHeld(item)) unannounced.add(item.id);
  else announce(item);
}

async function hydrate(): Promise<boolean> {
  try {
    hydrateFrom(await getAttention("pending"));
    return true;
  } catch (e) {
    // Server not ready yet; the stream loop re-hydrates on the next attempt.
    console.warn("[attention] hydrate failed (will retry):", e);
    return false;
  }
}

/**
 * Reads items that still show as being decided once more. The frame that
 * settled one can fall between a hydrate and the stream opening.
 */
async function recheckDeciding(): Promise<void> {
  const deciding = new Set(snapshot.filter((i) => i.deciding).map((i) => i.id));
  if (deciding.size === 0) return;
  try {
    const items = await getAttention("pending");
    for (const item of items) if (deciding.has(item.id)) applyItem(item);
  } catch (e) {
    console.warn("[attention] recheck failed:", e);
  }
}

/** Runs the hydrate + live-stream loop until the last subscriber leaves. */
function start(): void {
  if (running) return;
  running = true;
  controller = new AbortController();
  const signal = controller.signal;

  void (async () => {
    await hydrate();
    primed = true;
    while (!signal.aborted) {
      const recheck = setTimeout(() => void recheckDeciding(), RECHECK_MS);
      try {
        for await (const event of streamAttention(signal)) {
          if (event.type === "item") applyItem(event.item);
        }
      } catch (e) {
        // Stream dropped (server restart, network blip) — fall through to reconnect.
        if (!signal.aborted) console.warn("[attention] stream dropped, reconnecting:", e);
      } finally {
        clearTimeout(recheck);
      }
      if (signal.aborted) break;
      // Re-hydrate right before the stream reopens, so anything missed while
      // disconnected reappears.
      do {
        await new Promise((resolve) => setTimeout(resolve, RECONNECT_MS));
      } while (!signal.aborted && !(await hydrate()));
    }
  })();
}

function stop(): void {
  running = false;
  primed = false;
  unannounced.clear();
  controller?.abort();
  controller = null;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  if (listeners.size === 1) start();
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) stop();
  };
}

/** The pending items as they stand now, newest-first, for reading outside React. */
export function getAttentionSnapshot(): AttentionItem[] {
  return snapshot;
}

/** The live list of pending attention items, newest-first. */
export function useAttentionItems(): AttentionItem[] {
  return useSyncExternalStore(subscribe, () => snapshot);
}

/**
 * The pending stream folded to one entry per origin. Shared so the bell badge
 * and the panel it opens can't disagree about how many things are waiting.
 */
export function useAttentionGroups(): AttentionGroup[] {
  const items = useAttentionItems();
  return useMemo(() => groupAttentionItems(items), [items]);
}

/**
 * Workspace ids with something pending, for highlighting them in a list while
 * the user is looking at a different one.
 */
export function useAttentionWorkspaceIds(): ReadonlySet<string> {
  const items = useAttentionItems();
  return useMemo(
    () => new Set(items.map((i) => i.workspaceId).filter((id): id is string => Boolean(id))),
    [items],
  );
}

/** PTY session ids with something pending, for highlighting the tabs behind them. */
export function useAttentionSessionKeys(): ReadonlySet<string> {
  const items = useAttentionItems();
  return useMemo(
    () => new Set(items.map((i) => i.sessionKey).filter((key): key is string => Boolean(key))),
    [items],
  );
}

/**
 * Marks an item and optimistically drops it from the snapshot so the UI reacts
 * immediately; the server broadcast confirms it. Best-effort on failure.
 */
export async function markAttention(
  id: string,
  status: Exclude<AttentionStatus, "pending">,
): Promise<void> {
  const next = snapshot.filter((i) => i.id !== id);
  if (next.length !== snapshot.length) {
    snapshot = next;
    emit();
  }
  try {
    await patchAttention(id, status);
  } catch (e) {
    // The item stays gone locally; a re-hydrate will restore it if it's still pending.
    console.error(`[attention] failed to mark ${id} as ${status}:`, e);
  }
}

/**
 * Marks every pending item in a scope — a whole workspace, or one terminal
 * session — in a single request. Optimistic like `markAttention`. Marking read
 * leaves questions pending, matching the server: seeing a question doesn't
 * answer it.
 */
export async function markAttentionScope(
  scope: AttentionScope,
  status: Exclude<AttentionStatus, "pending">,
): Promise<void> {
  const next = snapshot.filter((i) => {
    const inScope =
      (scope.workspaceId && i.workspaceId === scope.workspaceId) ||
      (scope.sessionKey && i.sessionKey === scope.sessionKey);
    const staysPending = status === "read" && i.kind === "question";
    return staysPending || !inScope;
  });
  if (next.length !== snapshot.length) {
    snapshot = next;
    emit();
  }
  try {
    await clearAttention(scope, status);
  } catch (e) {
    console.error("[attention] failed to clear scope:", scope, e);
  }
}

/** What one auto-clear pass should mark read. */
export interface ClearTargets {
  /** One request per session, however many of its items are pending. */
  sessionKeys: string[];
  /**
   * Items with no session, cleared individually. A workspace scope would be the
   * cheaper request, but the server reads it as "everything this workspace
   * raised" — including sessions whose tabs are *not* on screen, which is
   * exactly what the session-precise rule exists to avoid.
   */
  itemIds: string[];
}

/**
 * What to clear given a snapshot and what's on screen, deduplicated so a session
 * with several pending items costs one request. Covers only items `isInView`
 * accepts — which is what keeps the auto-clear loop converging — and skips
 * backlog. Pure so those rules are testable without an SSE/DOM harness.
 */
export function clearTargetsFor(
  items: AttentionItem[],
  scope: ViewedScope,
  isBacklogged: (id: string) => boolean = () => false,
): ClearTargets {
  const sessionKeys = new Set<string>();
  const itemIds: string[] = [];
  // A permission item stays until the prompt is answered. The terminal may not
  // show the prompt while Yarvis holds it, so looking at the session is no sign
  // it was handled, and the bell is how the user reaches it. The rest of that
  // session's items clear one by one, since a session-wide clear would take it too.
  const holdsPrompt = new Set(
    items.filter((i) => i.kind === "permission" && i.sessionKey).map((i) => i.sessionKey),
  );
  for (const item of items) {
    // A question stays up until it is answered, even with its session on screen.
    if (item.kind === "question") continue;
    if (isBacklogged(item.id) || !isInView(scope, item)) continue;
    if (item.kind === "permission") continue;
    if (item.sessionKey && !holdsPrompt.has(item.sessionKey)) sessionKeys.add(item.sessionKey);
    else itemIds.push(item.id);
  }
  return { sessionKeys: [...sessionKeys], itemIds };
}

/**
 * Clears items whose origin the user is looking at — the point of the whole
 * scope machinery: opening the tab (or the workspace) that raised a flag counts
 * as having seen it, so it shouldn't need dismissing by hand. Mounted once, in
 * the app shell.
 */
export function useAttentionAutoClear(): void {
  const items = useAttentionItems();
  const scope = useViewedScope();

  useEffect(() => {
    const { sessionKeys, itemIds } = clearTargetsFor(items, scope, isBacklogged);
    for (const sessionKey of sessionKeys) void markAttentionScope({ sessionKey }, "read");
    for (const id of itemIds) void markAttention(id, "read");
  }, [items, scope]);
}
