import { useEffect, useLayoutEffect, useRef, useSyncExternalStore } from "react";
import type { PendingApproval } from "./chat";

/**
 * Tool calls waiting on the user in chat threads that aren't on screen. A
 * chat's turn keeps running when the user switches tabs or closes Omni Chat,
 * and its approval bar goes with it, so the app shell floats these instead.
 *
 * A module-level store, like `attentionScope.ts`: the publishers (every mounted
 * chat thread) and the consumer (the app shell) sit in unrelated parts of the tree.
 */

export interface OffscreenChat {
  /** Stable per publishing thread. */
  key: string;
  /** Where the chat lives, shown on the floating card ("Chat", "Omni Chat"). */
  label: string;
  approvals: PendingApproval[];
  respond: (id: string, approved: boolean) => void;
  alwaysAllow?: (approval: PendingApproval) => void | Promise<void>;
}

const chats = new Map<string, OffscreenChat>();
const NONE: OffscreenChat[] = [];
let snapshot: OffscreenChat[] = NONE;
const listeners = new Set<() => void>();

function rebuild(): void {
  snapshot = chats.size === 0 ? NONE : [...chats.values()];
  for (const listener of listeners) listener();
}

/** Puts a chat's waiting calls on the floating stack, or takes them off with null. */
export function setOffscreenChat(key: string, chat: OffscreenChat | null): void {
  if (chat && chat.approvals.length > 0) chats.set(key, chat);
  else if (!chats.delete(key)) return;
  rebuild();
}

function getOffscreenChats(): OffscreenChat[] {
  return snapshot;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useOffscreenChats(): OffscreenChat[] {
  return useSyncExternalStore(subscribe, getOffscreenChats);
}

/**
 * Publishes a thread's waiting calls while it is off screen, and withdraws
 * them once it is back on screen, answered or unmounted.
 */
export function usePublishOffscreenApprovals({
  key,
  label,
  approvals,
  onScreen,
  respond,
  alwaysAllow,
}: {
  key: string;
  label: string;
  approvals: PendingApproval[];
  onScreen: boolean;
  respond: (id: string, approved: boolean) => void;
  alwaysAllow?: (approval: PendingApproval) => void | Promise<void>;
}): void {
  // Read at call time, so a new callback identity doesn't republish.
  const handlers = useRef({ respond, alwaysAllow });
  useLayoutEffect(() => {
    handlers.current = { respond, alwaysAllow };
  }, [respond, alwaysAllow]);
  const canAlwaysAllow = alwaysAllow !== undefined;

  useEffect(() => {
    if (onScreen) {
      setOffscreenChat(key, null);
      return;
    }
    setOffscreenChat(key, {
      key,
      label,
      approvals,
      respond: (id, approved) => handlers.current.respond(id, approved),
      alwaysAllow: canAlwaysAllow ? (a) => handlers.current.alwaysAllow?.(a) : undefined,
    });
  }, [key, label, approvals, onScreen, canAlwaysAllow]);

  useEffect(() => () => setOffscreenChat(key, null), [key]);
}
