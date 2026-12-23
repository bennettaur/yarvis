import { useEffect, useState } from "react";
import { getMergeBypass } from "../../lib/pr/api";
import { MERGE_METHOD_LABEL, NO_REVIEWED_COMMIT } from "../../lib/pr/mergeMethods";
import { refDisplayRepo, refNumber } from "../../lib/pr/ref";
import type { MergeBypassOffer, MergeMethod, PrRef } from "../../lib/pr/types";

/**
 * The confirmation for merging a PR past its branch rules: which PR, at which
 * commit, and every rule the merge skips. The rules are read when it opens,
 * and again after a refused merge, so what the user agrees to is current. The
 * server refuses to skip anything that isn't on the list it is sent back.
 */
export default function MergePastRules({
  prRef,
  title,
  headSha,
  refusal,
  pending,
  onConfirm,
  onCancel,
}: {
  prRef: PrRef;
  title: string;
  /** The commit on screen, which the merge is pinned to. */
  headSha: string | null | undefined;
  /** Why there's no commit to pin to, when it isn't that none is known yet. */
  refusal?: string;
  pending: boolean;
  /** Resolves to whether the PR merged. */
  onConfirm: (method: MergeMethod, headSha: string, rules: string[]) => Promise<boolean>;
  onCancel: () => void;
}) {
  const [offer, setOffer] = useState<MergeBypassOffer | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [method, setMethod] = useState<MergeMethod | null>(null);
  const [attempt, setAttempt] = useState(0);

  // biome-ignore lint/correctness/useExhaustiveDependencies: the host keys this on the PR, and `attempt` asks for a fresh read
  useEffect(() => {
    let stale = false;
    setOffer(null);
    setError(null);
    getMergeBypass(prRef).then(
      (o) => {
        if (!stale) setOffer(o);
      },
      (e) => {
        if (!stale) setError(e instanceof Error ? e.message : String(e));
      },
    );
    return () => {
      stale = true;
    };
  }, [attempt]);

  const problem =
    error ??
    (!headSha
      ? (refusal ?? NO_REVIEWED_COMMIT)
      : offer && offer.headSha !== headSha
        ? "This pull request was pushed to since you opened it. Reload it and look again."
        : null);
  const picked =
    offer && (method && offer.mergeMethods.includes(method) ? method : offer.mergeMethods[0]);

  const confirm = async () => {
    if (!offer || !headSha || !picked) return;
    if (!(await onConfirm(picked, headSha, offer.rules))) setAttempt((n) => n + 1);
  };

  return (
    <div
      role="dialog"
      aria-label="Merge past branch rules"
      className="flex w-96 flex-col gap-2 rounded-md border border-red-800 bg-zinc-900 p-3 text-xs text-zinc-300 shadow-lg"
    >
      <p className="text-sm font-medium text-zinc-100">
        Merge {refDisplayRepo(prRef)}#{refNumber(prRef)}
        {offer?.baseRef ? ` into ${offer.baseRef}` : ""} past its branch rules?
      </p>
      <p className="break-words">{title}</p>
      {problem ? (
        <p className="text-red-400">{problem}</p>
      ) : !offer ? (
        <p className="text-zinc-500">Checking which rules this would skip…</p>
      ) : (
        <>
          <p>This skips:</p>
          <ul className="max-h-60 list-disc space-y-1 overflow-y-auto pl-4 text-amber-300">
            {offer.rules.map((rule) => (
              <li key={rule} className="break-words">
                {rule}
              </li>
            ))}
          </ul>
          <p className="text-zinc-500">
            It is pinned to {offer.headSha.slice(0, 7)}, the commit on screen.
          </p>
          <select
            aria-label="Merge method"
            value={picked ?? ""}
            onChange={(e) => setMethod(e.target.value as MergeMethod)}
            className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1"
          >
            {offer.mergeMethods.map((m) => (
              <option key={m} value={m}>
                {MERGE_METHOD_LABEL[m]}
              </option>
            ))}
          </select>
        </>
      )}
      <div className="flex justify-end gap-2">
        <button
          type="button"
          onClick={onCancel}
          className="rounded-md border border-zinc-700 px-2 py-1 text-zinc-300 hover:bg-zinc-800"
        >
          Cancel
        </button>
        <button
          type="button"
          onClick={() => void confirm()}
          disabled={pending || !offer || problem !== null}
          className="rounded-md bg-red-700 px-2 py-1 font-medium text-white hover:bg-red-600 disabled:opacity-50"
        >
          {pending ? "Merging…" : "Skip these rules and merge"}
        </button>
      </div>
    </div>
  );
}
