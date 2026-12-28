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

/** Drops the doc edit once it is saved, unless the user has typed more since. */
export function clearSavedDocEdit(runId: string, saved: DocEdit): void {
  if (edits.get(runId)?.doc === saved) setDocEdit(runId, undefined);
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

export function useShapingEdits(runId: string): ShapingEdits {
  return useSyncExternalStore(subscribe, () => edits.get(runId) ?? NONE);
}

/** Drops every edit, so tests don't leak them into each other. */
export function resetShapingEdits(): void {
  replace(new Map());
}
