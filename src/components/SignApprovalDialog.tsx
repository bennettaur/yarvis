import { useCallback, useEffect, useRef, useState } from "react";
import {
  type ApprovalSignature,
  type ApprovalToSign,
  readStatement,
  securityKeysUnavailable,
  signApproval,
  startSignedApproval,
} from "../lib/securityKeys";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * Shows the approval a security key is about to sign, then has the key sign
 * it. `onSigned` submits the signature; the dialog stays open with the reason
 * when that fails. A challenge is good once, so every retry gets a new one.
 */
export default function SignApprovalDialog({
  owner,
  repo,
  number,
  reviewedHead,
  effect,
  onSigned,
  onClose,
}: {
  owner: string;
  repo: string;
  number: number;
  /** The commit on screen. Signing is refused when the PR's head is another one. */
  reviewedHead?: string;
  /** What signing sets off, in the user's words: more than an approval. */
  effect: string;
  onSigned: (signature: ApprovalSignature) => Promise<unknown>;
  onClose: () => void;
}) {
  const [unavailable] = useState(securityKeysUnavailable);
  const [approval, setApproval] = useState<ApprovalToSign | null>(null);
  const [error, setError] = useState<string | null>(unavailable);
  const [busy, setBusy] = useState(false);
  // Only the latest request may fill the dialog in.
  const latest = useRef(0);
  const prompt = useRef<AbortController | null>(null);
  const close = useRef<HTMLButtonElement>(null);

  const start = useCallback(async () => {
    const request = ++latest.current;
    setApproval(null);
    setError(null);
    try {
      const next = await startSignedApproval(owner, repo, number);
      if (request === latest.current) setApproval(next);
    } catch (e) {
      if (request === latest.current) setError(errorText(e));
    }
  }, [owner, repo, number]);

  useEffect(() => {
    if (!unavailable) void start();
    return () => {
      latest.current++;
    };
  }, [start, unavailable]);

  // A key touched after the dialog is gone must not approve anything.
  useEffect(() => () => prompt.current?.abort(), []);

  // Focus moves in, so the keyboard can't press what is behind the dialog.
  useEffect(() => {
    close.current?.focus();
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !busy) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [busy, onClose]);

  const statement = approval && readStatement(approval.statement);
  const moved = !!statement && !!reviewedHead && statement.head !== reviewedHead;

  const sign = async () => {
    if (!approval) return;
    const controller = new AbortController();
    prompt.current = controller;
    const { signal } = controller;
    setBusy(true);
    setError(null);
    try {
      const signature = await signApproval(approval, signal);
      if (signal.aborted) return;
      await onSigned(signature);
    } catch (e) {
      setApproval(null);
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Approve with a security key"
        className="flex w-96 max-w-[90vw] flex-col gap-3 rounded-xl border border-zinc-700 bg-zinc-900 p-5 text-left text-sm text-zinc-300"
      >
        <h2 className="font-medium text-zinc-100">Approve with a security key</h2>
        {statement && approval && (
          <>
            <p className="break-words text-zinc-100">{approval.pullRequest.title}</p>
            <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
              <dt className="text-zinc-500">Pull request</dt>
              <dd className="break-all">
                {statement.repo} #{statement.pr}
              </dd>
              <dt className="text-zinc-500">Author</dt>
              <dd className="break-all">{approval.pullRequest.author}</dd>
              <dt className="text-zinc-500">Commit</dt>
              <dd className="break-all font-mono">{statement.head}</dd>
              <dt className="text-zinc-500">Merges into</dt>
              <dd className="break-all">{statement.base}</dd>
            </dl>
          </>
        )}
        {!approval && !error && <p className="text-zinc-500">Reading the pull request…</p>}
        {moved && (
          <p role="alert" className="text-red-400">
            The PR has moved past the commit you're looking at. Close this, reload the PR and read
            the new commits first.
          </p>
        )}
        {approval && !moved && !error && (
          <p className="text-xs text-zinc-500">
            {busy
              ? "Enter the key's PIN if your browser asks, then touch the key."
              : `${effect} The signature is posted on the PR as a comment.`}
          </p>
        )}
        {error && (
          <p role="alert" className="break-words text-red-400">
            {error}
          </p>
        )}
        <div className="flex gap-2">
          {approval && !moved && (
            <button
              type="button"
              className="rounded-md bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-50"
              disabled={busy}
              onClick={() => void sign()}
            >
              {busy ? "Waiting for your key…" : "Sign and approve"}
            </button>
          )}
          {error && !unavailable && (
            <button
              type="button"
              className="rounded-md border border-zinc-700 px-3 py-1.5 text-xs text-zinc-200 hover:bg-zinc-800"
              onClick={() => void start()}
            >
              Try again
            </button>
          )}
          <button
            ref={close}
            type="button"
            className="rounded-md border border-zinc-700 px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            disabled={busy}
            onClick={onClose}
          >
            {approval && !moved ? "Cancel" : "Close"}
          </button>
        </div>
      </div>
    </div>
  );
}
