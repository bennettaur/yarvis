import { useEffect, useRef, useState } from "react";
import {
  finishShapingRun,
  getShapingRun,
  SHAPING_CACHE_KEYS,
  type ShapingDoc,
  type ShapingRun,
  saveShapingDoc,
} from "../../lib/factoryShaping";
import { ptyExists } from "../../lib/pty";
import { useCachedResource } from "../../lib/resourceCache";
import {
  clearPlanEdit,
  type DocEdit,
  docSaved,
  setDocEdit,
  useShapingEdits,
} from "../../lib/shapingEdits";
import Markdown from "../Markdown";
import ConfirmDialog from "../review/ConfirmDialog";
import TerminalPanel from "../TerminalPanel";
import { agentSessionId } from "../workspaces/agentTab";
import { errorText } from "./board";
import PlanReviewPanel from "./PlanReviewPanel";

/** The session writes the doc as it goes, so the page keeps up with it. */
const POLL_MS = 4_000;

const BUTTON =
  "rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600 disabled:opacity-50";

/**
 * The run's terminal. It mounts only once the session exists: attaching to an
 * id with no session would start a plain shell under it.
 */
function Session({ run }: { run: ShapingRun }) {
  const [live, setLive] = useState(false);
  const sessionId = run.workspaceId ? agentSessionId(run.workspaceId) : null;
  useEffect(() => {
    if (!sessionId) return;
    let gone = false;
    const check = async () => {
      // A failed check says nothing about the session, so keep what's shown.
      const exists = await ptyExists(sessionId).catch(() => null);
      if (exists !== null && !gone) setLive(exists);
    };
    void check();
    const timer = setInterval(() => void check(), POLL_MS);
    return () => {
      gone = true;
      clearInterval(timer);
    };
  }, [sessionId]);

  if (live && sessionId) return <TerminalPanel sessionId={sessionId} embedded />;
  return (
    <p className="p-4 text-sm text-zinc-500">
      {run.workspaceStatus === "active"
        ? "No session is running. Open the workspace to start one."
        : run.workspaceStatus === "creating"
          ? "Starting the session…"
          : "The session isn't running."}
    </p>
  );
}

function Doc({
  run,
  doc,
  edit,
  onSaved,
}: {
  run: ShapingRun;
  doc: ShapingDoc;
  edit: DocEdit | undefined;
  onSaved: () => Promise<unknown>;
}) {
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { content, hash } = doc;

  const act = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const save = (draft: DocEdit) =>
    act(async () => {
      const saved = await saveShapingDoc(run.id, draft.text, draft.hash);
      docSaved(run.id, draft, saved.hash);
      await onSaved();
    });

  // A save changes the version too, until the page has read it back.
  const changedSince = !busy && edit !== undefined && hash !== null && hash !== edit.hash;

  return (
    <section aria-label="Requirements" className="flex min-h-0 flex-col gap-2 overflow-y-auto p-4">
      <div className="flex items-center gap-2">
        <h2 className="mr-auto text-sm font-medium text-zinc-100">Requirements</h2>
        {content !== null && !edit ? (
          <>
            <button
              type="button"
              className={BUTTON}
              onClick={() =>
                void act(async () => {
                  await navigator.clipboard.writeText(content);
                  setCopied(content);
                })
              }
            >
              {copied === content ? "Copied" : "Copy markdown"}
            </button>
            {hash !== null ? (
              <button
                type="button"
                className={BUTTON}
                onClick={() => setDocEdit(run.id, { text: content, hash })}
              >
                Edit
              </button>
            ) : null}
          </>
        ) : null}
      </div>
      {error ? (
        <p role="alert" className="text-xs text-red-400">
          {error}
        </p>
      ) : null}
      {edit ? (
        <>
          {changedSince ? (
            <p className="text-xs text-amber-400">
              The session has changed the doc since you started editing, so this can't be saved.
              Copy what you need, cancel, and edit the new version.
            </p>
          ) : null}
          <textarea
            aria-label="Requirements doc"
            className="min-h-96 flex-1 resize-none rounded-md border border-zinc-800 bg-zinc-950 p-3 font-mono text-xs text-zinc-100 outline-none focus:border-zinc-600"
            value={edit.text}
            onChange={(e) => setDocEdit(run.id, { ...edit, text: e.target.value })}
          />
          <div className="flex gap-2">
            <button
              type="button"
              className={BUTTON}
              disabled={busy || changedSince}
              onClick={() => void save(edit)}
            >
              {busy ? "Saving…" : "Save"}
            </button>
            <button
              type="button"
              className={BUTTON}
              disabled={busy}
              onClick={() => setDocEdit(run.id, undefined)}
            >
              Cancel
            </button>
          </div>
        </>
      ) : content !== null ? (
        <Markdown>{content}</Markdown>
      ) : (
        <p className="text-sm text-zinc-500">
          {doc.problem ??
            (run.status === "done"
              ? "The run finished without a requirements doc."
              : "The session writes the requirements here as you talk.")}
        </p>
      )}
    </section>
  );
}

/** A shaping run: its session beside the requirements doc it is writing. */
export default function ShapingRunPage({
  runId,
  onBack,
  onOpenWorkspace,
  onOpenBuild,
}: {
  runId: string;
  onBack: () => void;
  onOpenWorkspace: (workspaceId: string) => void;
  onOpenBuild: (factoryRunId: string) => void;
}) {
  const res = useCachedResource(SHAPING_CACHE_KEYS.run(runId), () => getShapingRun(runId));
  const [finishing, setFinishing] = useState(false);
  const finishButton = useRef<HTMLButtonElement | null>(null);
  const edits = useShapingEdits(runId);
  const editing = edits.doc !== undefined;
  const [reviewing, setReviewing] = useState(edits.plan !== undefined);
  // An accept closes the review, even one sent before the page was left.
  const { accepts } = edits;
  const [seenAccepts, setSeenAccepts] = useState(accepts);
  if (accepts !== seenAccepts) {
    setSeenAccepts(accepts);
    setReviewing(false);
  }
  const { refresh } = res;
  const run = res.data?.run;
  const active = run?.status === "active";

  useEffect(() => {
    if (run && !active) return;
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [refresh, run, active]);

  const over = run !== undefined && !active;
  useEffect(() => {
    if (over) clearPlanEdit(runId);
  }, [over, runId]);

  const ending = run?.workspaceStatus === "archiving";
  const { workspaceId } = run ?? {};
  const builds = res.data?.builds ?? [];

  return (
    <div className="flex h-full min-h-0 flex-col gap-3">
      <header className="flex flex-wrap items-center gap-2">
        <button type="button" className={BUTTON} onClick={onBack}>
          Back
        </button>
        <h1 className="mr-auto min-w-0 truncate text-lg font-semibold text-zinc-100">
          {run?.title ?? "Shaping"}
        </h1>
        {active && workspaceId ? (
          <button type="button" className={BUTTON} onClick={() => onOpenWorkspace(workspaceId)}>
            Open workspace
          </button>
        ) : null}
        {active && !ending && !reviewing ? (
          <button
            type="button"
            className={BUTTON}
            disabled={editing || res.data?.doc.content == null}
            title={editing ? "Save or cancel your edit first" : undefined}
            onClick={() => setReviewing(true)}
          >
            Build it
          </button>
        ) : null}
        {active ? (
          <button
            type="button"
            className={BUTTON}
            disabled={editing || (ending && !run.workspaceError)}
            title={editing ? "Save or cancel your edit first" : undefined}
            ref={finishButton}
            onClick={() => setFinishing(true)}
          >
            {ending && !run.workspaceError ? "Finishing…" : "Finish"}
          </button>
        ) : null}
      </header>
      {res.error ? <p className="text-sm text-red-400">{res.error}</p> : null}
      {run?.workspaceError ? (
        <p role="alert" className="text-sm text-red-400">
          {run.workspaceError}
        </p>
      ) : null}
      {builds.length > 0 ? (
        <section aria-label="Builds" className="flex flex-wrap items-center gap-2 text-xs">
          <h2 className="font-medium text-zinc-100">Builds</h2>
          {builds.map((build) => (
            <button
              key={`${build.id}:${build.repo}`}
              type="button"
              className={BUTTON}
              onClick={() => onOpenBuild(build.id)}
            >
              {build.repo}: {build.status.replace("_", " ")}
            </button>
          ))}
        </section>
      ) : null}
      {active && reviewing ? (
        <PlanReviewPanel
          runId={runId}
          edited={edits.plan}
          onClose={() => setReviewing(false)}
          onAccepted={refresh}
        />
      ) : run && res.data ? (
        <div className="grid min-h-0 flex-1 grid-cols-1 overflow-hidden rounded-xl border border-zinc-800 lg:grid-cols-2">
          {active ? (
            <div className="min-h-0 border-zinc-800 border-b lg:border-r lg:border-b-0">
              <Session run={run} />
            </div>
          ) : (
            <section aria-label="What you said" className="min-h-0 overflow-y-auto p-4">
              <h2 className="text-sm font-medium text-zinc-100">What you said</h2>
              <p className="mt-2 whitespace-pre-wrap text-sm text-zinc-300">{run.pitch}</p>
            </section>
          )}
          <Doc run={run} doc={res.data.doc} edit={edits.doc} onSaved={refresh} />
        </div>
      ) : null}
      {finishing ? (
        <ConfirmDialog
          title="Finish this run?"
          confirmLabel="Finish"
          busyLabel="Finishing…"
          opener={finishButton.current}
          onConfirm={async () => {
            await finishShapingRun(runId);
            setFinishing(false);
            await refresh();
          }}
          onClose={() => setFinishing(false)}
        >
          This ends the session and deletes its workspace, with any repos it cloned and any other
          files in it.{" "}
          {res.data?.doc.content == null
            ? "There is no requirements doc to keep yet."
            : "The requirements doc stays here."}
        </ConfirmDialog>
      ) : null}
    </div>
  );
}
