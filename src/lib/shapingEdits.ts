import { useSyncExternalStore } from "react";
import type { PlanReview, RepoPlan } from "./factoryShaping";

export interface DocEdit {
  text: string;
  /** The version being edited, so a save is refused when the session has written a newer one. */
  hash: string;
}

/** The parts of a repo's plan as they are typed, with one criterion a line. */
export interface RepoDraft extends Omit<RepoPlan, "criteria"> {
  key: number;
  criteria: string;
  registered: string | null;
}

export interface PlanDraft {
  /** The plan as it was loaded. */
  plan: PlanReview;
  title: string;
  lineId: string;
  repos: RepoDraft[];
}

interface ShapingEdits {
  doc?: DocEdit;
  plan?: PlanDraft;
  /** How many plans were accepted, so a page opened during an accept sees it land. */
  accepts?: number;
}

const NONE: ShapingEdits = {};

/** Unsaved edits per shaping run. They outlive the page, which unmounts on every tab switch. */
let edits: ReadonlyMap<string, ShapingEdits> = new Map();
const listeners = new Set<() => void>();

function replace(next: ReadonlyMap<string, ShapingEdits>): void {
  edits = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function setDocEdit(runId: string, doc: DocEdit | undefined): void {
  replace(new Map(edits).set(runId, { ...edits.get(runId), doc }));
}

/** Drops the doc edit once it is saved. Text typed since stays, as an edit of the saved version. */
export function docSaved(runId: string, saved: DocEdit, hash: string): void {
  const doc = edits.get(runId)?.doc;
  if (doc === saved) setDocEdit(runId, undefined);
  else if (doc?.hash === saved.hash) setDocEdit(runId, { ...doc, hash });
}

export function planEdit(runId: string): PlanDraft | undefined {
  return edits.get(runId)?.plan;
}

/**
 * Changes the plan as edited so far, or `loaded` when it has no edits. It
 * reads the latest edit itself, so two changes made before a render both count.
 */
export function editPlan(
  runId: string,
  loaded: PlanDraft,
  change: (draft: PlanDraft) => Partial<PlanDraft>,
): void {
  const draft = edits.get(runId)?.plan ?? loaded;
  replace(new Map(edits).set(runId, { ...edits.get(runId), plan: { ...draft, ...change(draft) } }));
}

export function clearPlanEdit(runId: string): void {
  if (!edits.get(runId)?.plan) return;
  replace(new Map(edits).set(runId, { ...edits.get(runId), plan: undefined }));
}

export function planAccepted(runId: string): void {
  const run = edits.get(runId);
  replace(new Map(edits).set(runId, { ...run, plan: undefined, accepts: (run?.accepts ?? 0) + 1 }));
}

export function useShapingEdits(runId: string): ShapingEdits {
  return useSyncExternalStore(subscribe, () => edits.get(runId) ?? NONE);
}

/** Drops every edit, so tests don't leak them into each other. */
export function resetShapingEdits(): void {
  replace(new Map());
}
