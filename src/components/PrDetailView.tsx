import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { recordEvent } from "../lib/events";
import { buildFileTree, flattenFileTree } from "../lib/fileTree";
import { usePrDetail, usePrFiles, usePrStack } from "../lib/pr/cache";
import { nextUnviewedFile, stepSelection } from "../lib/pr/pageNav";
import { refKey } from "../lib/pr/ref";
import { isStacked, layerIndexOf, needsUpdateCount } from "../lib/pr/stack";
import type { CheckItem, PrRef, PrStack, PrSummary, Reviewer } from "../lib/pr/types";
import { usePrViewedFiles } from "../lib/pr/viewed";
import PrChecks from "./pr/PrChecks";
import PrDescription from "./pr/PrDescription";
import PrFileDiffs from "./pr/PrFileDiffs";
import PrFileList from "./pr/PrFileList";
import PrFloatingHeader from "./pr/PrFloatingHeader";
import PrFlowDiagramSection from "./pr/PrFlowDiagramSection";
import PrGuidePanel, { PrGuideStart } from "./pr/PrGuidePanel";
import PrNewCommits from "./pr/PrNewCommits";
import PrReviewers from "./pr/PrReviewers";
import PrStackList from "./pr/PrStackList";
import {
  askFileDiff,
  JUMP_TO_FILE_EVENT,
  prFileAnchorId,
  TOGGLE_FILE_VIEWED_EVENT,
} from "./pr/shared";
import { useLivePr } from "./pr/useLivePr";
import { isWriting, usePageKeys } from "./pr/usePageKeys";
import { usePrGuide } from "./pr/usePrGuide";
import SplitPane, { usePersistedBoolean, usePersistedRatio } from "./SplitPane";

const FILE_LIST_COLLAPSED_KEY = "yarvis.pr.fileListCollapsed";
const FILE_LIST_RATIO_KEY = "yarvis.pr.fileListRatio";

function Section({
  title,
  hint,
  action,
  children,
}: {
  title: string;
  /** Tooltip on the heading. */
  hint?: string;
  /** Optional control shown beside the heading. */
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section>
      <div className="mb-2 flex items-center gap-3">
        <h3 title={hint} className="text-sm font-medium uppercase tracking-wide text-zinc-500">
          {title}
        </h3>
        {action}
      </div>
      {children}
    </section>
  );
}

/** Short "2 passing · 1 failing" summary so the collapsed Checks header still reads. */
function checksSummary(checks: CheckItem[]): string {
  let passing = 0;
  let failing = 0;
  let pending = 0;
  for (const c of checks) {
    const conclusion = (c.conclusion ?? "").toUpperCase();
    // A legacy commit status reports "still running" as a PENDING conclusion on
    // a context that is otherwise complete; counting it as failing would have
    // this header contradict the Stack row for the same pull request.
    if (c.status !== "COMPLETED" || ["PENDING", "EXPECTED"].includes(conclusion)) pending++;
    else if (["SUCCESS", "NEUTRAL", "SKIPPED"].includes(conclusion)) passing++;
    else failing++;
  }
  const parts: string[] = [];
  if (passing) parts.push(`${passing} passing`);
  if (failing) parts.push(`${failing} failing`);
  if (pending) parts.push(`${pending} pending`);
  return parts.join(" · ");
}

/** Short "2 approved · 1 pending" summary so the collapsed Reviewers header still reads. */
function reviewersSummary(reviewers: Reviewer[]): string {
  let approved = 0;
  let changes = 0;
  let pending = 0;
  let commented = 0;
  for (const r of reviewers) {
    if (r.state === "pending") pending++;
    else if (r.state === "approved") approved++;
    else if (r.state === "changes_requested") changes++;
    else if (r.state === "commented") commented++;
  }
  const parts: string[] = [];
  if (approved) parts.push(`${approved} approved`);
  if (changes) parts.push(`${changes} requested changes`);
  if (pending) parts.push(`${pending} pending`);
  if (commented) parts.push(`${commented} commented`);
  return parts.join(" · ");
}

/** "3 PRs · you are 2 of 3 from the trunk" for the collapsed Stack header. */
function stackSummary(stack: PrStack, prRef: PrRef): string {
  // Positioned from the ref rather than the stack's `isCurrent`, which is set
  // by whichever layer's fetch produced this list — see `layerIndexOf`.
  const position = layerIndexOf(stack, prRef) + 1;
  const stale = needsUpdateCount(stack);
  const parts = [`${stack.entries.length}${stack.truncated ? "+" : ""} PRs`];
  if (position > 0) parts.push(`you are ${position} of ${stack.entries.length} from the trunk`);
  if (stale > 0) parts.push(`${stale} need${stale === 1 ? "s" : ""} restack`);
  return parts.join(" · ");
}

function CollapsibleSection({
  title,
  summary,
  defaultOpen = true,
  children,
}: {
  title: string;
  summary?: string;
  defaultOpen?: boolean;
  children: ReactNode;
}) {
  return (
    <details open={defaultOpen} className="group">
      <summary className="mb-2 flex cursor-pointer items-center gap-2 text-sm font-medium uppercase tracking-wide text-zinc-500">
        <span className="text-zinc-600 group-open:rotate-90 transition-transform">▶</span>
        {title}
        {summary && <span className="font-normal normal-case text-zinc-600">· {summary}</span>}
      </summary>
      {children}
    </details>
  );
}

/**
 * The stack to draw while this layer's own copy of it is still loading.
 *
 * Every layer fetches the stack again under its own cache key, so clicking one
 * leaves nothing to draw for a round trip — and a section that vanishes and
 * comes back on each click is the opposite of the continuity a stack view is
 * for. The held list is only reused when it names the pull request now on
 * screen, so opening an unrelated PR clears it instead of describing the wrong
 * stack.
 */
function useHeldStack(prRef: PrRef, fetched: PrStack | null): PrStack | null {
  const held = useRef<PrStack | null>(null);
  if (fetched) {
    held.current = fetched;
    return fetched;
  }
  const previous = held.current;
  return previous && layerIndexOf(previous, prRef) >= 0 ? previous : null;
}

/**
 * Full in-app PR review. Splits into a static header (title, derived lifecycle
 * status, and action buttons) at the top, and a scrolling body underneath with
 * the description, checks, and changed-file list. Owning the scroll here (the
 * tab's outer scroll is bypassed in App.tsx for the PRs tab) lets the header
 * stay anchored at the top without overlapping body content.
 *
 * The pieces share one fetch through the PR cache (keyed by the ref), so naming
 * the same PR here and in each child does not multiply requests.
 */
export default function PrDetailView({
  pr,
  onBack,
  recordView = true,
  wholePage = false,
  starred,
  onToggleStar,
}: {
  pr: PrSummary;
  onBack: () => void;
  /**
   * Whether opening this view counts as the user viewing the PR. False when the
   * panel put us here on its own — restoring a remembered place isn't a fresh
   * view, and logging one on every app-tab round-trip would flood the activity
   * log with the same PR.
   */
  recordView?: boolean;
  /** Whether this is the page itself, rather than an Omni widget; see `usePageKeys`. */
  wholePage?: boolean;
  starred: boolean;
  onToggleStar: (pr: PrSummary, starred: boolean) => Promise<void>;
}) {
  const prRef = pr.ref;
  const detailRes = usePrDetail(prRef);
  const { data: detail, loading, refreshing } = detailRes;
  // Handed to the file list and diffs below, so a review or merge is pinned to
  // the commit on screen. Read there instead, showing or hiding the file list
  // remounts them, and an old list would reload onto a newer push.
  const filesRes = usePrFiles(prRef);
  const fileSet = filesRes.data;
  // Null for a provider with no stacks (Azure), and a one-entry stack for a PR
  // that simply isn't stacked — the section renders for neither.
  const { data: fetchedStack } = usePrStack(prRef);
  const stack = useHeldStack(prRef, fetchedStack);
  // Shared so the file list and diffs stay in lockstep.
  const viewedFiles = usePrViewedFiles(prRef);
  // The last argument is what ticks off a step's files as the reader moves past
  // it; the hook decides which files that is.
  const guide = usePrGuide(prRef, pr.title, pr.url, viewedFiles.markAllViewed);

  const root = useRef<HTMLDivElement | null>(null);
  const live = useLivePr(prRef, root, {
    detail: detailRes,
    files: filesRes,
    reloadViewed: viewedFiles.reload,
  });
  const error = detailRes.error ?? live.error;

  // Kept with the PR it belongs to, since moving through a stack keeps this view mounted.
  const [picked, setPicked] = useState<{ pr: string; path: string } | null>(null);
  const pickedFile = picked?.pr === refKey(prRef) ? picked.path : null;
  const pickFile = (path: string) => setPicked({ pr: refKey(prRef), path });
  const fileOrder = useMemo(
    () =>
      flattenFileTree(buildFileTree(fileSet?.files ?? [], (f) => f.filename)).map(
        ({ file }) => file.filename,
      ),
    [fileSet],
  );
  const jumpTo = (path: string | null) => {
    if (path === null) return;
    pickFile(path);
    askFileDiff(prRef, path, JUMP_TO_FILE_EVENT);
  };

  /** Whether folding a file's diff would throw away a comment being written in it. */
  const hasDraft = (path: string) =>
    isWriting(document.getElementById(prFileAnchorId(prRef, path)));

  usePageKeys(root, wholePage, (e) => {
    switch (e.key.toLowerCase()) {
      case "escape":
        // Going back would throw away a comment being written.
        if (isWriting(root.current)) return false;
        onBack();
        return true;
      case "j":
        jumpTo(stepSelection(fileOrder, pickedFile, 1));
        return true;
      case "k":
        jumpTo(stepSelection(fileOrder, pickedFile, -1));
        return true;
      case "n":
        if (!viewedFiles.loading) {
          jumpTo(nextUnviewedFile(fileOrder, viewedFiles.viewed, pickedFile));
        }
        return true;
      case "v":
        if (pickedFile && !viewedFiles.loading && !e.repeat && !hasDraft(pickedFile)) {
          askFileDiff(prRef, pickedFile, TOGGLE_FILE_VIEWED_EVENT);
        }
        return true;
      default:
        return false;
    }
  });

  // The row that opened this is gone, and its focus with it. A widget's keys need focus inside it.
  useEffect(() => {
    if (document.activeElement === document.body) root.current?.focus({ preventScroll: true });
  }, []);

  // The file list panel is resizable (ratio) and fully collapsible, both
  // persisted so a chosen layout survives navigating between PRs.
  const [fileListRatio, setFileListRatio] = usePersistedRatio(FILE_LIST_RATIO_KEY, 0.25);
  const [fileListCollapsed, setFileListCollapsed] = usePersistedBoolean(
    FILE_LIST_COLLAPSED_KEY,
    false,
  );

  // Moving between the layers of a stack keeps this view mounted, so without
  // this the reader lands mid-diff in a pull request they have not seen — and
  // the sections that shrink to a loading line while the new layer loads leave
  // the offset somewhere arbitrary once it arrives.
  const scrollPane = useRef<HTMLDivElement | null>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on the ref identity, not the unstable pr object
  useEffect(() => {
    scrollPane.current?.scrollTo({ top: 0 });
  }, [refKey(prRef)]);

  // Record opening a PR for review. Keyed strictly by PR identity (the ref key)
  // so re-renders (and metadata edits like a rename) don't re-fire; a different
  // PR records a new event. Fire-and-forget.
  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on the ref identity, not the unstable pr object
  useEffect(() => {
    if (!recordView) return;
    void recordEvent("pr.viewed", { ref: prRef, title: pr.title, url: pr.url }, prRef.provider);
  }, [refKey(prRef), recordView]);

  return (
    <div ref={root} tabIndex={-1} className="flex h-full min-h-0 flex-col outline-none">
      <PrFloatingHeader
        pr={pr}
        detail={detail}
        diffHeadSha={fileSet?.headSha ?? null}
        diffIncomplete={fileSet?.incomplete ?? false}
        newCommits={live.newCommits !== null}
        outdatedServer={fileSet?.outdatedServer}
        loading={loading}
        refreshing={refreshing || live.refreshing}
        onRefresh={live.refresh}
        onBack={onBack}
        starred={starred}
        onToggleStar={onToggleStar}
      />

      {live.newCommits && (
        <PrNewCommits
          newCommits={live.newCommits}
          diffHead={fileSet?.headSha ?? null}
          provider={prRef.provider}
          outdatedServer={fileSet?.outdatedServer}
        />
      )}

      {/* The vertical padding lives on the inner wrapper, not this scroll
          container: a sticky file header uses `top-0` against this container, and
          a `padding-top` here would offset the sticky stop below the pane's top
          edge, letting diff content scroll up into the gap above the header.
          `data-pr-scroll` marks this element as the scroll pane so a collapsing
          file diff can re-anchor its header to the top (see PrFileDiffs'
          `toggleViewed`), files can expand on approach, and a jump can hold its
          landing (`holdInPlace`); keep the attribute if this markup moves. */}
      <div ref={scrollPane} data-pr-scroll className="min-h-0 flex-1 overflow-y-auto px-6">
        <div className="space-y-5 py-5">
          {error && <p className="text-sm text-red-400">{error}</p>}

          <PrDescription prRef={prRef} />

          <CollapsibleSection
            title="Reviewers"
            summary={detail ? reviewersSummary(detail.reviewers) : undefined}
            defaultOpen={true}
          >
            <PrReviewers prRef={prRef} />
          </CollapsibleSection>

          {isStacked(stack) && (
            <CollapsibleSection
              title="Stack"
              summary={stackSummary(stack, prRef)}
              defaultOpen={true}
            >
              <PrStackList stack={stack} currentRef={prRef} />
            </CollapsibleSection>
          )}

          <CollapsibleSection
            title="Checks"
            summary={
              detail
                ? [
                    checksSummary(detail.checks),
                    live.newCommits?.detailIsNewer && "for the new commits, not this diff",
                  ]
                    .filter(Boolean)
                    .join(" · ")
                : undefined
            }
            defaultOpen={false}
          >
            <PrChecks prRef={prRef} />
          </CollapsibleSection>

          <PrFlowDiagramSection guide={guide.guide} />

          <Section
            title="Files"
            hint="J/K: next or previous file · N: next unviewed · V: mark viewed"
            action={<PrGuideStart guide={guide} />}
          >
            {fileListCollapsed ? (
              <div className="flex gap-2">
                <button
                  type="button"
                  onClick={() => setFileListCollapsed(false)}
                  title="Show file list"
                  aria-label="Show file list"
                  className="sticky top-0 flex h-8 w-8 shrink-0 items-center justify-center self-start rounded text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                >
                  ›
                </button>
                <div className="min-w-0 flex-1">
                  <PrFileDiffs
                    prRef={prRef}
                    files={filesRes}
                    prUrl={pr.url}
                    viewed={viewedFiles.viewed}
                    onToggleViewed={viewedFiles.toggle}
                    focus={guide.focus}
                  />
                </div>
              </div>
            ) : (
              <SplitPane
                orientation="horizontal"
                ratio={fileListRatio}
                onRatioChange={setFileListRatio}
                minRatio={0.12}
                first={
                  <div className="sticky top-0 max-h-[80vh] overflow-auto pr-2">
                    <PrFileList
                      prRef={prRef}
                      files={filesRes}
                      prUrl={pr.url}
                      viewed={viewedFiles.viewed}
                      onToggleViewed={viewedFiles.toggle}
                      onCollapse={() => setFileListCollapsed(true)}
                      selected={pickedFile}
                      onSelect={pickFile}
                    />
                  </div>
                }
                second={
                  <div className="min-w-0 pl-2">
                    <PrFileDiffs
                      prRef={prRef}
                      files={filesRes}
                      prUrl={pr.url}
                      viewed={viewedFiles.viewed}
                      onToggleViewed={viewedFiles.toggle}
                      focus={guide.focus}
                    />
                  </div>
                }
              />
            )}
          </Section>

          {/* Inside the scroll pane so the box can stick to its bottom edge —
              advancing a step scrolls the diff underneath it, and a box that
              scrolled away with the content would leave the reader without a
              Next button until they scrolled back to find it. */}
          <PrGuidePanel guide={guide} />
        </div>
      </div>
    </div>
  );
}
