import { useEffect, useState } from "react";
import {
  APPROVE_OPTION,
  answerFactoryRequest,
  ENDS_ONE_TICKET,
  FACTORY_CACHE_KEYS,
  FAIL_OPTION,
  type FactoryRequest,
  type FactoryRequestPurpose,
  FIX_AGAIN_OPTION,
  getFactoryRunDetail,
  LEAVE_PR_OPTION,
  listFactoryRequests,
  REFINE_AGAIN_OPTION,
  SEND_BACK_OPTION,
  STOP_RUN_OPTION,
} from "../../lib/factory";
import { showInvisible } from "../../lib/hiddenText";
import { listRepos } from "../../lib/repos";
import { useCachedResource } from "../../lib/resourceCache";
import type { ApprovalSignature } from "../../lib/securityKeys";
import { AUTO_OPEN_ARMING_MS, useArmed } from "../../lib/useArmed";
import SignApprovalDialog from "../SignApprovalDialog";
import { errorText, NO_REQUESTS } from "./board";
import HiddenWarning from "./HiddenWarning";

/** Run gates A and B, where the user approves what the planner wrote. */
function isPlanGate(request: FactoryRequest): boolean {
  return request.purpose === "gate" || request.purpose === "gate_b";
}

/** The option the server refuses without the user's own words, by the app's
 *  purpose for the request. A label alone never counts: a session's question
 *  may offer a button called "Send back". */
function needsText(request: FactoryRequest, label: string): boolean {
  if (isPlanGate(request)) return label === SEND_BACK_OPTION;
  if (request.purpose === "vague_refine") return label === REFINE_AGAIN_OPTION;
  if (request.purpose === "pr_review_unresolved") return label === FIX_AGAIN_OPTION;
  return false;
}

/** Whose words a request's notes are, by the app's purpose for it. Purposes
 *  with no notes list no speaker. */
const NOTES_SPEAKER: Record<FactoryRequestPurpose, string | null> = {
  question: null,
  blocked: null,
  unreported: null,
  gate: "The criteria checker says:",
  gate_b: "The criteria checker says:",
  gate_c: "The final check says:",
  vague_refine: "The criteria checker says:",
  review_failed: "The criteria checker says:",
  publish_failed: null,
  pr_review_unresolved: "The PR reviewer says:",
  pr_review_failed: "The PR reviewer says:",
  ship_stalled: null,
  pr_closed: null,
  stream_dropped: null,
  pr_head_changed: null,
  fed_confirm: null,
  approve_pr: null,
  app_pr_unpublished: null,
  app_checks_failed: null,
  app_head_moved: null,
  app_merge_refused: null,
  app_merge_blocked: null,
};

/** Who wrote a request's body, as its label says. The title is the app's. */
function bodyLabel(request: FactoryRequest): string | null {
  const speaker =
    request.bodySource === "builder"
      ? "The builder"
      : request.bodySource === "planner"
        ? "The planner"
        : null;
  if (!speaker) return null;
  if (request.kind === "question") return `${speaker} asks:`;
  if (isPlanGate(request)) return `${speaker} wrote:`;
  return `${speaker} says:`;
}

function notePlaceholder(request: FactoryRequest): string {
  switch (request.purpose) {
    case "question":
      return "Write your own answer";
    case "gate":
    case "gate_b":
      return "What the planner should change (needed to send back)";
    case "gate_c":
      return "Optional note, sent to whoever builds a fix";
    case "vague_refine":
      return "What the ticket is missing (needed to refine again)";
    case "pr_review_unresolved":
      return "What the builder should fix (needed to fix again)";
    default:
      return "Optional note, sent with your choice";
  }
}

/**
 * The PR a security key has to sign before this request can be approved, or
 * null when the repo doesn't require signatures. Read when the user approves,
 * since the setting covers requests that were already waiting.
 */
async function prToSign(request: FactoryRequest): Promise<number | null> {
  const required = (await listRepos()).some(
    (r) =>
      r.requireSignedApproval &&
      r.owner.toLowerCase() === request.repoOwner.toLowerCase() &&
      r.repo.toLowerCase() === request.repoName.toLowerCase(),
  );
  if (!required) return null;
  const { run } = await getFactoryRunDetail(request.runId);
  // The run's own PR is its first ticket's.
  const ticket = run.tickets.find((t) => t.id === request.ticketId);
  const prNumber = ticket ? ticket.prNumber : run.prNumber;
  if (prNumber === null) throw new Error("The factory hasn't published this run's PR.");
  return prNumber;
}

/** The options that end a ticket. They speak of the run, so with several
 *  tickets the card says what else they leave alone. */
const ENDING_OPTIONS = [FAIL_OPTION, STOP_RUN_OPTION, LEAVE_PR_OPTION];

function endsOneTicket(request: FactoryRequest): boolean {
  return (
    Boolean(request.ticketId) &&
    (request.runTickets ?? 1) > 1 &&
    request.options.some((o) => ENDING_OPTIONS.includes(o.label))
  );
}

/** Builders ask in the background, so the list re-reads on its own. */
const POLL_MS = 10_000;

export function RequestCard({
  request,
  onAnswered,
  armed = true,
}: {
  request: FactoryRequest;
  onAnswered: () => Promise<unknown>;
  /** False while a click meant for whatever was here before could still land. */
  armed?: boolean;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [signingPr, setSigningPr] = useState<number | null>(null);
  const waiting = !armed || busy || signingPr !== null;
  const isQuestion = request.kind === "question";
  const label = bodyLabel(request);

  const submit = async (choice?: string, signature?: ApprovalSignature) => {
    const answer = text.trim();
    await answerFactoryRequest(request.id, {
      ...(choice ? { choice } : {}),
      ...(answer ? { answer } : {}),
      ...(signature ? { signature } : {}),
    });
    setText("");
    await onAnswered();
  };

  const send = async (choice?: string) => {
    setBusy(true);
    setError(null);
    try {
      if (choice === APPROVE_OPTION && request.purpose === "approve_pr") {
        const prNumber = await prToSign(request);
        if (prNumber !== null) {
          setSigningPr(prNumber);
          return;
        }
      }
      await submit(choice);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <li className="space-y-2 rounded-xl border border-amber-900/60 bg-amber-950/20 px-4 py-3">
      <p className="text-sm font-medium text-zinc-100">{request.title}</p>
      <p className="text-xs text-zinc-500">{showInvisible(request.sourceTitle)}</p>
      <HiddenWarning text={request.sourceTitle} subject="The ticket's title" />
      {(request.holdsUp ?? 1) > 1 ? (
        <p className="text-xs text-amber-400">Holds up {request.holdsUp} tickets</p>
      ) : null}
      {request.body ? (
        <div className="space-y-1">
          {label ? <p className="text-xs text-zinc-500">{label}</p> : null}
          <HiddenWarning text={request.body} />
          <p className="whitespace-pre-wrap text-sm text-zinc-300">{showInvisible(request.body)}</p>
        </div>
      ) : null}
      {request.checkerNotes ? (
        <div className="space-y-1">
          {NOTES_SPEAKER[request.purpose] ? (
            <p className="text-xs text-zinc-500">{NOTES_SPEAKER[request.purpose]}</p>
          ) : null}
          <HiddenWarning text={request.checkerNotes} />
          <p className="whitespace-pre-wrap text-sm text-zinc-300">
            {showInvisible(request.checkerNotes)}
          </p>
        </div>
      ) : null}
      {endsOneTicket(request) ? <p className="text-xs text-zinc-400">{ENDS_ONE_TICKET}</p> : null}
      <HiddenWarning
        text={request.options.map((o) => o.label).join("\n")}
        subject="The text on the buttons below"
      />
      {request.options.length > 0 ? (
        <div className="flex flex-wrap gap-2">
          {request.options.map((option) => (
            <button
              key={option.label}
              type="button"
              disabled={waiting || (needsText(request, option.label) && !text.trim())}
              className={`rounded-lg border px-2 py-1 text-xs disabled:opacity-50 ${
                option.recommended
                  ? "border-indigo-700 text-indigo-200 hover:border-indigo-500"
                  : "border-zinc-700 text-zinc-300 hover:border-zinc-500"
              }`}
              onClick={() => void send(option.label)}
            >
              {showInvisible(option.label)}
              {option.recommended ? " (recommended)" : ""}
            </button>
          ))}
        </div>
      ) : null}
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          // An escalation is answered by picking an option; Enter in its note
          // field would send a note with no choice, which the server refuses.
          if (isQuestion && !waiting && text.trim()) void send();
        }}
      >
        <input
          aria-label={isQuestion ? "Your answer" : "A note for the session"}
          className="min-w-0 flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
          placeholder={notePlaceholder(request)}
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
        {isQuestion ? (
          <button
            type="submit"
            className="rounded-lg bg-indigo-600 px-3 py-1.5 text-sm text-white hover:bg-indigo-500 disabled:opacity-50"
            disabled={waiting || !text.trim()}
          >
            Send
          </button>
        ) : null}
      </form>
      {error ? <p className="text-xs text-red-400">{error}</p> : null}
      {signingPr !== null ? (
        <SignApprovalDialog
          owner={request.repoOwner}
          repo={request.repoName}
          number={signingPr}
          effect="Yarvis approves this commit as you and squash-merges it once its checks pass."
          onSigned={async (signature) => {
            await submit(APPROVE_OPTION, signature);
            setSigningPr(null);
          }}
          onClose={() => setSigningPr(null)}
        />
      ) : null}
    </li>
  );
}

const walkButton =
  "rounded-lg border border-zinc-800 px-2 py-1 text-xs text-zinc-300 hover:border-zinc-600";

/**
 * What the factory is waiting on the user for: a session's question, an
 * escalation, or gate A's criteria to approve. The title is the app's; a body
 * a session wrote is labelled as that session's words. The user can also work
 * through them one at a time, in the order the server lists them.
 */
export default function FactoryRequests({ onAnswered }: { onAnswered: () => Promise<unknown> }) {
  const res = useCachedResource<FactoryRequest[]>(FACTORY_CACHE_KEYS.requests, listFactoryRequests);
  const requests = res.data ?? NO_REQUESTS;
  const { refresh } = res;
  useEffect(() => {
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);
  const loaded = res.data !== undefined && res.data !== null;
  // While working through the list: the request on screen, and those passed over.
  const [walk, setWalk] = useState<{ id: string | null; skipped: string[] } | null>(null);
  const left = walk ? requests.filter((r) => !walk.skipped.includes(r.id)) : [];
  const current = left.find((r) => r.id === walk?.id) ?? left[0] ?? null;
  // The next request takes the place of the one just answered, buttons included.
  const armed = useArmed(current?.id ?? null, AUTO_OPEN_ARMING_MS);
  // Holds on to the request on screen, so a re-read that puts another first
  // doesn't swap it out while the user is answering. Once every one has been
  // answered or skipped, the whole list comes back.
  useEffect(() => {
    if (!loaded || !walk) return;
    if (!current) setWalk(null);
    else if (walk.id !== current.id) setWalk({ ...walk, id: current.id });
  }, [loaded, walk, current]);
  if (requests.length === 0) {
    return res.error ? <p className="text-sm text-red-400">{res.error}</p> : null;
  }
  const answered = async () => {
    await Promise.all([refresh(), onAnswered()]);
  };
  return (
    <section className="space-y-2">
      <div className="flex items-center gap-3">
        <h2 className="text-sm font-semibold text-zinc-200">Waiting on you ({requests.length})</h2>
        {walk && current ? (
          <>
            <button
              type="button"
              className={walkButton}
              onClick={() => setWalk({ id: null, skipped: [...walk.skipped, current.id] })}
            >
              Skip
            </button>
            <button type="button" className={walkButton} onClick={() => setWalk(null)}>
              Show all
            </button>
          </>
        ) : requests.length > 1 ? (
          <button
            type="button"
            className={walkButton}
            onClick={() => setWalk({ id: null, skipped: [] })}
          >
            Work through what's on me
          </button>
        ) : null}
      </div>
      <ul className="space-y-2">
        {(current ? [current] : requests).map((request) => (
          <RequestCard
            key={request.id}
            request={request}
            onAnswered={answered}
            armed={current === null || armed}
          />
        ))}
      </ul>
    </section>
  );
}
