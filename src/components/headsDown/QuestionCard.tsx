import { useLayoutEffect, useState } from "react";
import {
  answerQuestion,
  denialAnswer,
  dismissQuestion,
  type HeadsDownQuestion,
  MAX_ANSWER_CHARS,
} from "../../lib/headsDown";
import { effectiveRisk, setToolsConsent } from "../../lib/mcp";
import { usePromptTool } from "../../lib/usePromptTool";
import { useWorkspaceNames } from "../../lib/workspaceMentions";
import DecisionReviewNote from "../DecisionReviewNote";
import PromptToolTags from "../PromptToolTags";
import WorkspaceMentionText from "../WorkspaceMentionText";

/** An approved call whose tool couldn't be allowed for good. */
export interface AllowError {
  /** Registry id, `mcp:<server>:<tool>`. */
  tool: string;
  /** Says the tool still asks, and why. */
  message: string;
}

/**
 * One thing heads-down mode is waiting on the user for. A question offers the
 * options the loop gave plus a free-text answer; an approval shows the exact
 * call it would make, since approving lets that call, and only that one, run.
 * A denial can carry directions, which the next pass reads as the user's.
 */
export default function QuestionCard({
  question,
  armed,
  onSending,
  onAnswered,
  onDetail,
}: {
  question: HeadsDownQuestion;
  /** False while a click may have been aimed at something else; the buttons wait for it. */
  armed: boolean;
  /** Called as an answer is sent, before it is known to have arrived. */
  onSending?: () => void;
  /**
   * The answer arrived. `allowError` says why the tool still asks, when the
   * call was approved but allowing the tool failed. The card may be gone by
   * then, so the caller shows it.
   */
  onAnswered: (allowError: AllowError | null) => void;
  /**
   * Told what the card shows beyond the question itself: its error and its
   * tool's tags. They load or change later, and move this card's buttons and
   * the cards below.
   */
  onDetail: (questionId: string, detail: string) => void;
}) {
  const [answerText, setAnswerText] = useState("");
  const [directions, setDirections] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const workspaceNames = useWorkspaceNames();
  const disabled = busy || !armed;

  const send = async (input: { choice?: string; answer?: string }) => {
    setBusy(true);
    setError(null);
    onSending?.();
    try {
      await answerQuestion(question.id, input);
      onAnswered(null);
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
      onAnswered(null);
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
  // JSON writes a tool still loading (undefined) and a missing one (null) the
  // same, so `canAllow` is what tells them apart.
  const detail = JSON.stringify([error, prompt.tool, prompt.current, prompt.error, canAllow]);
  // Before paint, so the buttons never show live in a new place.
  useLayoutEffect(() => onDetail(question.id, detail), [onDetail, question.id, detail]);

  /** Approves this call, then lets heads-down mode call the tool without asking from now on. */
  const allowTool = async (inChatToo = false) => {
    if (!mcpTool || !question.toolHash) return;
    setBusy(true);
    setError(null);
    onSending?.();
    try {
      // Answered first, so a refused answer allows nothing.
      await answerQuestion(question.id, { choice: "approve" });
      let allowError: AllowError | null = null;
      try {
        const tool = { id: mcpTool, contentHash: question.toolHash };
        const { updated } = await setToolsConsent([tool], {
          headsDown: true,
          ...(inChatToo && { chat: "auto" }),
        });
        if (updated.length === 0) {
          throw new Error(
            "it or its suggested risk changed after this prompt was shown, or the server removed it.",
          );
        }
      } catch (e) {
        const why = e instanceof Error ? e.message : String(e);
        allowError = {
          tool: mcpTool,
          message: `The call was approved, but ${mcpTool} still asks each time: ${why}`,
        };
      }
      onAnswered(allowError);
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
        <pre className="mt-2 max-h-48 overflow-auto whitespace-pre-wrap [overflow-wrap:anywhere] rounded-md bg-zinc-950 p-2 text-xs text-zinc-300">
          {JSON.stringify(question.toolArgs, null, 2)}
        </pre>
      )}
      <PromptToolTags prompt={prompt} armed={armed} />
      <DecisionReviewNote review={question.decisionReview} />

      <div className="mt-3 flex flex-wrap gap-2">
        {isApproval ? (
          <>
            <button
              type="button"
              disabled={disabled}
              onClick={() => void send(denialAnswer(directions))}
              className="rounded-md border border-zinc-700 px-3 py-1 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            >
              {directions.trim() ? "Deny with directions" : "Deny"}
            </button>
            <div className="ml-auto flex flex-wrap justify-end gap-2">
              {canAllow && (
                <button
                  type="button"
                  disabled={disabled}
                  onClick={() => void allowTool()}
                  className="rounded-md border border-zinc-700 px-3 py-1 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                >
                  Always allow this tool in heads-down mode
                </button>
              )}
              {canAllow && (
                <button
                  type="button"
                  disabled={disabled}
                  onClick={() => void allowTool(true)}
                  className="rounded-md border border-zinc-700 px-3 py-1 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
                >
                  Always allow in heads-down mode and chat
                </button>
              )}
              <button
                type="button"
                disabled={disabled}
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
              disabled={disabled}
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
            if (!disabled && answerText.trim()) void send({ answer: answerText.trim() });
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
            disabled={disabled || !answerText.trim()}
            className="rounded-md bg-indigo-600 px-3 py-1 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
          >
            Answer
          </button>
        </form>
      )}

      <div className="mt-2 flex items-center justify-between">
        <button
          type="button"
          disabled={disabled}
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
