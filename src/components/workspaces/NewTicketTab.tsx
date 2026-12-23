import { useEffect, useRef, useState } from "react";
import {
  draftWorkspaceTicket,
  type FiledTicket,
  fileWorkspaceTicket,
  type LinkIssueInput,
  type TicketTarget,
  workspaceTicketTargets,
} from "../../lib/workspaces";

const inputClass =
  "mt-1 w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm text-zinc-100 outline-none focus:border-zinc-500";

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** Who will be able to read the ticket, when that needs saying. */
export function visibilityWarning(target: TicketTarget): string | null {
  if (target.provider !== "github" || target.private === true) return null;
  return target.private === false
    ? `${target.destination} is public. Anyone will be able to read this ticket.`
    : `Couldn’t check whether ${target.destination} is public. Anyone may be able to read this ticket.`;
}

/**
 * Writes a ticket for work that started without one. A model drafts it from the
 * workspace, the user edits it, and it is filed only by the File ticket button.
 */
export default function NewTicketTab({
  workspaceId,
  disabled,
  onFilingChange,
  onLink,
  onFiled,
}: {
  workspaceId: string;
  disabled: boolean;
  onFilingChange: (filing: boolean) => void;
  /** Links a ticket that was filed but not linked. */
  onLink: (input: LinkIssueInput) => void;
  onFiled: () => Promise<void>;
}) {
  const [targets, setTargets] = useState<TicketTarget[] | null>(null);
  const [repoId, setRepoId] = useState("");
  const [issueType, setIssueType] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [working, setWorking] = useState<"draft" | "file" | null>(null);
  const [error, setError] = useState<string | null>(null);
  // A filed ticket the user still has to hear something about.
  const [filed, setFiled] = useState<FiledTicket | null>(null);
  // Kept across retries, so one whose answer was lost doesn't file a second ticket.
  const requestId = useRef(crypto.randomUUID());

  useEffect(() => {
    workspaceTicketTargets(workspaceId)
      .then((loaded) => {
        setTargets(loaded);
        const first = loaded.find((t) => !t.problem) ?? loaded[0];
        setRepoId(first?.workspaceRepoId ?? "");
        setIssueType(first?.defaultType ?? "");
      })
      .catch((e) => {
        setTargets([]);
        setError(message(e));
      });
  }, [workspaceId]);

  const target = targets?.find((t) => t.workspaceRepoId === repoId);
  const busy = disabled || working !== null;

  const run = async (what: "draft" | "file", work: () => Promise<void>) => {
    setWorking(what);
    setError(null);
    onFilingChange(what === "file");
    try {
      await work();
    } catch (e) {
      setError(message(e));
    } finally {
      setWorking(null);
      onFilingChange(false);
    }
  };

  // The repo's setting may be what the server refused, so show where it points now.
  const refreshTargets = async () => {
    const loaded = await workspaceTicketTargets(workspaceId).catch(() => null);
    const next = loaded?.find((t) => t.workspaceRepoId === repoId);
    if (!loaded || !next) return;
    setTargets(loaded);
    if (next.provider !== target?.provider || next.destination !== target?.destination) {
      setIssueType(next.defaultType ?? "");
    }
  };

  const draft = () =>
    run("draft", async () => {
      const drafted = await draftWorkspaceTicket(workspaceId, repoId);
      setTitle(drafted.title);
      setBody(drafted.body);
    });

  const file = () =>
    run("file", async () => {
      if (!target?.provider || !target.destination) return;
      const result = await fileWorkspaceTicket(workspaceId, {
        requestId: requestId.current,
        workspaceRepoId: target.workspaceRepoId,
        provider: target.provider,
        destination: target.destination,
        issueType: target.provider === "github" ? null : issueType.trim(),
        title: title.trim(),
        body: body.trim(),
      }).catch(async (e) => {
        await refreshTargets();
        throw e;
      });
      if (result.linkError || result.changesNotFiled) setFiled(result);
      else await onFiled();
    });

  if (filed) {
    const { issue, linkError, changesNotFiled } = filed;
    return (
      <div className="space-y-3 text-xs text-zinc-300">
        <p>
          Filed{" "}
          <a
            href={issue.url}
            target="_blank"
            rel="noreferrer"
            className="text-indigo-400 hover:underline"
          >
            {issue.displayId}
          </a>
          {linkError ? ", but couldn’t link it to this workspace." : "."}
        </p>
        {changesNotFiled && (
          <p className="text-amber-400">
            An earlier try had already filed it, so your latest changes aren’t in it. Make them in
            the ticket itself.
          </p>
        )}
        <button
          type="button"
          disabled={disabled}
          onClick={() =>
            linkError
              ? onLink({
                  provider: issue.provider,
                  sourceKey: issue.sourceKey,
                  externalId: issue.externalId,
                  title: issue.title,
                  url: issue.url,
                })
              : void onFiled()
          }
          className="rounded-md bg-indigo-600 px-3 py-1.5 font-medium hover:bg-indigo-500 disabled:opacity-40"
        >
          {linkError ? "Try linking again" : "Done"}
        </button>
      </div>
    );
  }

  if (targets === null) {
    return <p className="py-4 text-center text-xs text-zinc-500">Loading…</p>;
  }

  const warning = target && !target.problem ? visibilityWarning(target) : null;

  return (
    <div className="space-y-3">
      {error && <p className="text-xs text-red-400">{error}</p>}
      {targets.length === 0 && !error && (
        <p className="py-4 text-center text-xs text-zinc-500">This workspace has no repos.</p>
      )}
      {target && (
        <>
          <label className="block text-xs text-zinc-400">
            Repo
            <select
              value={repoId}
              disabled={busy}
              onChange={(e) => {
                const next = targets.find((t) => t.workspaceRepoId === e.target.value);
                setRepoId(e.target.value);
                setIssueType(next?.defaultType ?? "");
              }}
              className={inputClass}
            >
              {targets.map((t) => (
                <option key={t.workspaceRepoId} value={t.workspaceRepoId}>
                  {t.destination ? `${t.repoName} → ${t.destination}` : t.repoName}
                </option>
              ))}
            </select>
          </label>
          {target.problem && <p className="text-xs text-amber-400">{target.problem}</p>}
          {warning && <p className="text-xs text-amber-400">{warning}</p>}
          <div className="flex items-center justify-between gap-3">
            <p className="text-xs text-zinc-500">
              {targets.length > 1
                ? "This workspace has several repos, so the draft uses only the chosen repo’s commits and changed files."
                : "Drafts from this workspace’s brief, commits, changed files and session."}{" "}
              Check it before you file it.
            </p>
            <button
              type="button"
              disabled={busy}
              onClick={() => void draft()}
              className="shrink-0 rounded-md border border-zinc-700 px-3 py-1.5 text-xs text-zinc-200 hover:bg-zinc-800 disabled:opacity-40"
            >
              {working === "draft" ? "Drafting…" : title || body ? "Draft again" : "Draft ticket"}
            </button>
          </div>
          {target.provider !== null && target.provider !== "github" && (
            <div className="text-xs text-zinc-400">
              <span>Type</span>
              {target.types.length > 0 ? (
                <select
                  aria-label="Type"
                  value={issueType}
                  disabled={busy}
                  onChange={(e) => setIssueType(e.target.value)}
                  className={inputClass}
                >
                  {target.types.map((t) => (
                    <option key={t} value={t}>
                      {t}
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  aria-label="Type"
                  value={issueType}
                  disabled={busy}
                  onChange={(e) => setIssueType(e.target.value)}
                  className={inputClass}
                />
              )}
            </div>
          )}
          <label className="block text-xs text-zinc-400">
            Title
            <input
              value={title}
              disabled={busy}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="Short title"
              className={inputClass}
            />
          </label>
          <label className="block text-xs text-zinc-400">
            Description
            <textarea
              value={body}
              disabled={busy}
              onChange={(e) => setBody(e.target.value)}
              placeholder="Optional description"
              rows={12}
              className={inputClass}
            />
          </label>
          <div className="flex justify-end">
            <button
              type="button"
              disabled={
                busy ||
                target.problem !== null ||
                !title.trim() ||
                (target.provider !== "github" && !issueType.trim())
              }
              onClick={() => void file()}
              className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-medium hover:bg-indigo-500 disabled:opacity-40"
            >
              {working === "file" ? "Filing…" : "File ticket"}
            </button>
          </div>
        </>
      )}
    </div>
  );
}
