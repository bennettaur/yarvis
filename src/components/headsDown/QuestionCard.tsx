import { useState } from "react";
import {
  answerQuestion,
  denialAnswer,
  dismissQuestion,
  type HeadsDownQuestion,
  MAX_ANSWER_CHARS,
} from "../../lib/headsDown";
import { effectiveRisk, setToolsConsent, toolChangedMessage } from "../../lib/mcp";
import { usePromptTool } from "../../lib/usePromptTool";
import { useWorkspaceNames } from "../../lib/workspaceMentions";
import DecisionReviewNote from "../DecisionReviewNote";
import PromptToolTags from "../PromptToolTags";
import WorkspaceMentionText from "../WorkspaceMentionText";

/**
 * One thing heads-down mode is waiting on the user for. A question offers the
 * options the loop gave plus a free-text answer; an approval shows the exact
 * call it would make, since approving lets that call, and only that one, run.
 * A denial can carry directions, which the next pass reads as the user's.
 */
export default function QuestionCard({
  question,
  onSending,
  onAnswered,
}: {
  question: HeadsDownQuestion;
  /** Called as an answer is sent, before it is known to have arrived. */
  onSending?: () => void;
  onAnswered: () => void;
}) {
  const [answerText, setAnswerText] = useState("");
  const [directions, setDirections] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const workspaceNames = useWorkspaceNames();

  const send = async (input: { choice?: string; answer?: string }) => {
    setBusy(true);
    setError(null);
    onSending?.();
    try {
      await answerQuestion(question.id, input);
      onAnswered();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const dismiss = async () => {
    setBusy(true);
    setError(null);
    onSending?.();
    try {
      await dismissQuestion(question.id);
      onAnswered();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const isApproval = question.kind === "approval";
  const mcpTool = isApproval && question.action?.startsWith("mcp:") ? question.action : null;
  const prompt = usePromptTool(mcpTool, question.toolHash);
  // A high-risk tool asks here whatever is allowed, and nothing is allowed for
  // a tool that isn't known to be the one asked about.
  const canAllow =
    mcpTool !== null &&
    question.toolHash !== null &&
    (prompt.tool === undefined ||
      (prompt.tool !== null && prompt.current && effectiveRisk(prompt.tool) !== "high"));

  /** Lets heads-down mode call the tool without asking from now on, and approves this call. */
  const allowTool = async (inChatToo = false) => {
    if (!mcpTool || !question.toolHash) return;
    setBusy(true);
    setError(null);
    try {
      const { updated } = await setToolsConsent([{ id: mcpTool, contentHash: question.toolHash }], {
        headsDown: true,
        ...(inChatToo && { chat: "auto" }),
      });
      if (updated.length === 0) {
        setError(toolChangedMessage(prompt.tool?.name ?? "the tool"));
        return;
      }
      onSending?.();
      await answerQuestion(question.id, { choice: "approve" });
      onAnswered();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="rounded-lg border border-amber-500/30 bg-amber-500/5 p-3">
      <div className="mb-1 text-xs font-medium uppercase tracking-wide text-amber-300">
        {isApproval ? "Approval" : "Question"}
      </div>
      <p className="whitespace-pre-wrap text-sm text-zinc-100">
        <WorkspaceMentionText text={question.question} names={workspaceNames} />
      </p>
      {question.situation && (
        <p className="mt-1 whitespace-pre-wrap text-xs text-zinc-400">
          <WorkspaceMentionText text={question.situation} names={workspaceNames} />
        </p>
      )}
      {isApproval && question.toolArgs !== null && (
        <pre className="mt-2 max-h-48 overflow-auto rounded-md bg-zinc-950 p-2 text-xs text-zinc-300">
          {JSON.stringify(question.toolArgs, null, 2)}
        </pre>
      )}
      <PromptToolTags prompt={prompt} />
      <DecisionReviewNote review={question.decisionReview} />

      <div className="mt-3 flex flex-wrap gap-2">
        {isApproval ? (
          <>
            <button
              type="button"
              disabled={busy}
              onClick={() => void send(denialAnswer(directions))}
              className="rounded-md border border-zinc-700 px-3 py-1 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            >
              {directions.trim() ? "Deny with directions" : "Deny"}
            </button>
            <div className="ml-auto flex flex-wrap justify-end gap-2">
              {canAllow && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void allowTool()}
                  className="rounded-md border border-zinc-700 px-3 py-1 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                >
                  Always allow this tool in heads-down mode
                </button>
              )}
              {canAllow && (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void allowTool(true)}
                  className="rounded-md border border-zinc-700 px-3 py-1 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                >
                  Always allow in heads-down mode and chat
                </button>
              )}
              <button
                type="button"
                disabled={busy}
                onClick={() => void send({ choice: "approve" })}
                className="rounded-md bg-indigo-600 px-3 py-1 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
              >
                Approve this call
              </button>
            </div>
          </>
        ) : (
          question.options.map((option) => (
            <button
              key={option}
              type="button"
              disabled={busy}
              onClick={() => void send({ choice: option })}
              className="rounded-md border border-zinc-700 px-3 py-1 text-sm text-zinc-200 hover:bg-zinc-800 disabled:opacity-50"
            >
              {option}
            </button>
          ))
        )}
      </div>

      {isApproval && (
        <textarea
          value={directions}
          onChange={(e) => setDirections(e.target.value)}
          placeholder="If you deny it, what should heads down do instead? (optional)"
          aria-label="Directions with a denial"
          maxLength={MAX_ANSWER_CHARS}
          rows={2}
          disabled={busy}
          className="mt-2 w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm"
        />
      )}

      {!isApproval && (
        <form
          className="mt-2 flex gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (answerText.trim()) void send({ answer: answerText.trim() });
          }}
        >
          <input
            value={answerText}
            onChange={(e) => setAnswerText(e.target.value)}
            placeholder="Or answer in your own words"
            aria-label="Answer"
            className="min-w-0 flex-1 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm"
          />
          <button
            type="submit"
            disabled={busy || !answerText.trim()}
            className="rounded-md bg-indigo-600 px-3 py-1 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
          >
            Answer
          </button>
        </form>
      )}

      <div className="mt-2 flex items-center justify-between">
        <button
          type="button"
          disabled={busy}
          onClick={() => void dismiss()}
          className="text-xs text-zinc-500 hover:text-zinc-300"
        >
          Dismiss
        </button>
        {error && <span className="text-xs text-red-400">{error}</span>}
      </div>
    </div>
  );
}
