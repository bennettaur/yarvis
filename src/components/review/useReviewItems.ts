import { useCallback, useEffect, useRef } from "react";
import type { ReviewWorkspacePr } from "../../lib/reviewWorkspaces/api";
import type { ReviewDraft } from "../../lib/reviewWorkspaces/drafts";
import { tabPanelId } from "./ReviewTabGroups";
import {
  type DraftCursor,
  draftsInFileOrder,
  findingPlace,
  focusedItem,
  focusWhenShown,
  inView,
  openDraftCard,
  pressControl,
  scrollToItem,
  stepDraft,
  stepFinding,
} from "./reviewItems";
import type { ReviewItemShortcut } from "./reviewShortcuts";
import { readReviewDrafts } from "./tabs/reviewData";
import { type TabSpec, tabId } from "./tabs/types";

const panelOf = (spec: TabSpec) => document.getElementById(tabPanelId(tabId(spec)));

interface ReviewItemsOptions {
  workspaceId: string;
  /** The PR in front. */
  pr: ReviewWorkspacePr | null;
  /** The tab in front. */
  current: TabSpec | null;
  /** The PR's changed files, in the order the tree lists them. */
  changedPaths: readonly string[];
  open: (spec: TabSpec) => void;
  onError: (message: string) => void;
}

/**
 * Runs the shortcuts for findings and draft comments. On the Verification tab
 * they step through the report; anywhere else, through the PR's drafts,
 * opening each one's file.
 */
export function useReviewItems(options: ReviewItemsOptions): (action: ReviewItemShortcut) => void {
  const live = useRef(options);
  live.current = options;
  const draftCursor = useRef<DraftCursor | null>(null);
  const lastFinding = useRef<{ prId: string; item: HTMLElement; place: number } | null>(null);
  const cancelFocus = useRef(() => {});
  const steps = useRef<(1 | -1)[]>([]);
  useEffect(() => () => cancelFocus.current(), []);

  const toDraft = useCallback(async (dir: 1 | -1) => {
    const { workspaceId, pr } = live.current;
    if (!pr) return;
    cancelFocus.current();
    const left = focusedItem();
    // A draft being left must not take an accept or drop meant for the next one.
    if (left) (document.activeElement as HTMLElement).blur();
    // Presses that land while the drafts load are taken together once they have.
    steps.current.push(dir);
    if (steps.current.length > 1) return;
    const from = document.activeElement;
    let all: ReviewDraft[];
    let dirs: (1 | -1)[];
    try {
      all = await readReviewDrafts(workspaceId, pr);
    } finally {
      dirs = steps.current;
      steps.current = [];
    }
    const active = document.activeElement;
    // The reader went on to something else while the drafts loaded.
    if (live.current.pr?.id !== pr.id || (active !== from && active !== document.body)) return;
    const { current, changedPaths, open } = live.current;
    const drafts = draftsInFileOrder(all, changedPaths, pr.headSha);
    const order = drafts.map((d) => d.id);
    const path = current?.kind === "diff" ? current.path : null;
    const focused = drafts.find((d) => d.id === left?.dataset.reviewItem);
    const held = draftCursor.current;
    // Opening another file by hand moves the starting point there.
    const kept = held && (path === null || held.path === path) ? held : null;
    let cursor = focused ? { id: focused.id, path: focused.path, order } : kept;
    let next: ReviewDraft | null = null;
    for (const step of dirs) {
      next = stepDraft(drafts, cursor, changedPaths, path, step);
      if (next) cursor = { id: next.id, path: next.path, order };
    }
    if (!next) return;
    draftCursor.current = cursor;
    const spec: TabSpec = { kind: "diff", prId: pr.id, path: next.path, revealLine: next.line };
    open(spec);
    cancelFocus.current();
    cancelFocus.current = focusWhenShown(
      () => openDraftCard(panelOf(spec), next.id),
      () => {
        const front = live.current.current;
        if (front && tabId(front) === tabId(spec)) open(spec);
      },
    );
  }, []);

  /** Keeps the place of a draft about to be dropped, for the next step to go on from. */
  const keepPlace = useCallback(async (item: HTMLElement) => {
    const { workspaceId, pr, changedPaths } = live.current;
    const id = item.dataset.reviewItem;
    if (!pr || !id) return;
    const drafts = draftsInFileOrder(
      await readReviewDrafts(workspaceId, pr),
      changedPaths,
      pr.headSha,
    );
    const dropped = drafts.find((d) => d.id === id);
    if (dropped) draftCursor.current = { id, path: dropped.path, order: drafts.map((d) => d.id) };
  }, []);

  return useCallback(
    (action) => {
      const { pr, current, open, onError } = live.current;
      const panel = current && panelOf(current);
      switch (action) {
        case "next-item":
        case "prev-item": {
          const dir = action === "next-item" ? 1 : -1;
          if (current?.kind !== "verification") {
            toDraft(dir).catch((e) => onError(e instanceof Error ? e.message : String(e)));
            break;
          }
          if (!panel) break;
          // Another PR's report starts from its first item.
          const last = lastFinding.current?.prId === current.prId ? lastFinding.current : null;
          const next = stepFinding(panel, focusedItem() ?? last?.item ?? null, dir, last?.place);
          if (!next) break;
          cancelFocus.current();
          lastFinding.current = {
            prId: current.prId,
            item: next,
            place: findingPlace(panel, next),
          };
          next.focus({ preventScroll: true });
          scrollToItem(next);
          break;
        }
        case "accept":
        case "drop":
        case "edit": {
          const item = focusedItem();
          if (!item || !panel?.contains(item)) break;
          // Scrolled away since: show what the key is about to act on first.
          if (!inView(item, panel)) {
            scrollToItem(item);
            break;
          }
          if (current?.kind === "verification") {
            lastFinding.current = { prId: current.prId, item, place: findingPlace(panel, item) };
          }
          // Not reported: failing only costs the place, and the drop reports its own errors.
          if (action === "drop") keepPlace(item).catch(() => {});
          pressControl(item, action);
          // Editing a draft, rerating or rejecting a finding opens a form to type in.
          if (action !== "accept") {
            requestAnimationFrame(() =>
              item.querySelector<HTMLElement>("textarea, select, input")?.focus(),
            );
          }
          break;
        }
        case "viewed-next":
          pressControl(panel, "viewed-next");
          break;
        case "decision": {
          if (!pr) break;
          const spec: TabSpec = { kind: "verification", prId: pr.id };
          open(spec);
          cancelFocus.current();
          cancelFocus.current = focusWhenShown(
            () => panelOf(spec)?.querySelector<HTMLElement>("[data-review-decision]") ?? null,
          );
          break;
        }
      }
    },
    [toDraft, keepPlace],
  );
}
