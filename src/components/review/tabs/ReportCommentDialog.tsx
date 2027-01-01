import { useEffect, useRef, useState } from "react";
import { SidecarError } from "../../../lib/api";
import { prDetailKey } from "../../../lib/pr/cache";
import { refDisplayRepo, refNumber } from "../../../lib/pr/ref";
import type { PrRef } from "../../../lib/pr/types";
import { invalidate } from "../../../lib/resourceCache";
import {
  postReportComment,
  previewReportComment,
  type ReportCommentPart,
  type ReportCommentPreview,
} from "../../../lib/reviewWorkspaces/reportComment";

const BUTTON =
  "rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-40";

const messageOf = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A post can fail after the provider took the comment, and a retry would double it. */
const postFailure = (e: unknown) =>
  e instanceof SidecarError && e.status < 500
    ? messageOf(e)
    : `The comment may have been posted. Check the pull request before posting again: ${messageOf(e)}`;

/**
 * Picks parts of the verification report and posts them to the PR as one
 * comment. The server refuses the post when the text is no longer the one
 * shown, and the dialog then shows the new text.
 */
export default function ReportCommentDialog({
  workspaceId,
  prId,
  prRef,
  onClose,
}: {
  workspaceId: string;
  prId: string;
  prRef: PrRef;
  onClose: () => void;
}) {
  const [picked, setPicked] = useState<ReportCommentPart[]>([]);
  const [preview, setPreview] = useState<ReportCommentPreview | null>(null);
  // False while the preview on screen isn't the picked parts' current one.
  const [fresh, setFresh] = useState(false);
  const [reads, setReads] = useState(0);
  const [readFailed, setReadFailed] = useState(false);
  const [state, setState] = useState<"idle" | "posting" | "posted">("idle");
  const [error, setError] = useState<string | null>(null);
  const dialog = useRef<HTMLDivElement>(null);
  const busy = state === "posting";

  useEffect(() => {
    dialog.current?.focus();
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !busy) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [busy, onClose]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `reads` asks for the same parts again.
  useEffect(() => {
    let live = true;
    setFresh(false);
    setReadFailed(false);
    previewReportComment(workspaceId, prId, picked)
      .then((next) => {
        if (!live) return;
        setPreview(next);
        setFresh(true);
      })
      .catch((e) => {
        if (!live) return;
        setError(messageOf(e));
        setReadFailed(true);
      });
    return () => {
      live = false;
    };
  }, [workspaceId, prId, picked, reads]);

  const reload = () => setReads((n) => n + 1);

  const toggle = (part: ReportCommentPart) => {
    setError(null);
    setPicked((was) => (was.includes(part) ? was.filter((p) => p !== part) : [...was, part]));
  };

  const post = async () => {
    if (!preview) return;
    setState("posting");
    setError(null);
    try {
      await postReportComment(workspaceId, prId, picked, preview.body);
      setState("posted");
    } catch (e) {
      setError(postFailure(e));
      setState("idle");
      if (e instanceof SidecarError && e.status === 409) reload();
    }
    // Shows the comment on the PR, also when it went up despite an error.
    invalidate(prDetailKey(prRef));
  };

  const posted = state === "posted";
  const ready = fresh && !!preview?.body && !preview.problem;

  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center bg-black/50 p-6">
      <div
        ref={dialog}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-labelledby="report-comment-title"
        className="flex max-h-full w-full max-w-2xl flex-col gap-3 overflow-y-auto rounded-xl border border-zinc-700 bg-zinc-900 p-5 outline-none"
      >
        <h3 id="report-comment-title" className="text-sm font-medium text-zinc-100">
          Post parts of the report to {refDisplayRepo(prRef)}#{refNumber(prRef)}
        </h3>
        <p className="text-xs text-zinc-400">
          The parts you pick go up as one comment under your account, for anyone who can see the PR.
        </p>

        {!preview && !error && <p className="text-sm text-zinc-500">Reading the report…</p>}
        {preview && (
          <fieldset className="flex flex-wrap gap-4 border-0 p-0">
            <legend className="sr-only">Parts to post</legend>
            {preview.available.map(({ part, label }) => (
              <label key={part} className="flex items-center gap-1.5 text-sm text-zinc-200">
                <input
                  type="checkbox"
                  checked={picked.includes(part)}
                  onChange={() => toggle(part)}
                  disabled={busy || posted}
                />
                {label}
              </label>
            ))}
            {preview.available.length === 0 && (
              <p className="text-sm text-zinc-400">The report has nothing to post yet.</p>
            )}
          </fieldset>
        )}
        {preview?.notice && <p className="text-xs text-amber-300">{preview.notice}</p>}

        {preview?.body && picked.length > 0 && !readFailed && (
          <div className="min-h-0">
            <div className="mb-1 text-xs uppercase tracking-wide text-zinc-500">
              The comment, exactly as it will post
            </div>
            <pre className="max-h-96 overflow-auto whitespace-pre-wrap break-words rounded-md border border-zinc-800 bg-zinc-950 p-3 font-mono text-xs text-zinc-200">
              {preview.body}
            </pre>
          </div>
        )}
        {preview?.problem && <p className="text-xs text-amber-300">{preview.problem}</p>}
        {error && (
          <p role="alert" className="text-xs text-red-400">
            {error}
          </p>
        )}
        {posted && (
          <p role="status" className="text-xs text-emerald-300">
            Posted to PR
          </p>
        )}

        <div className="flex justify-end gap-2">
          {readFailed && (
            <button
              type="button"
              onClick={() => {
                setError(null);
                reload();
              }}
              className={BUTTON}
            >
              Try again
            </button>
          )}
          <button type="button" onClick={onClose} disabled={busy} className={BUTTON}>
            {posted ? "Close" : "Cancel"}
          </button>
          {!posted && (
            <button
              type="button"
              onClick={() => void post()}
              disabled={busy || !ready}
              className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium hover:bg-indigo-500 disabled:opacity-40"
            >
              {busy ? "Posting…" : "Post comment"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
