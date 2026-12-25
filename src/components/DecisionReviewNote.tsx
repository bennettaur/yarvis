import type { DecisionReview } from "../lib/decisionModel";

const VERDICTS: Record<DecisionReview["decision"], { text: string; tone: string }> = {
  approve: { text: "would approve this", tone: "text-emerald-300" },
  ask: { text: "would leave this to you", tone: "text-amber-300" },
  "no-answer": { text: "gave no answer", tone: "text-zinc-400" },
};

/** The decision model's verdict on a call waiting for the user. Nothing when it wasn't asked. */
export default function DecisionReviewNote({ review }: { review?: DecisionReview | null }) {
  if (!review) return null;
  const verdict = VERDICTS[review.decision];
  return (
    <p className="mt-1 text-xs text-zinc-300 [overflow-wrap:anywhere]">
      <span className="text-zinc-500">The decision model </span>
      <span className={verdict.tone}>{verdict.text}</span>
      {review.reason && <>: {review.reason}</>}
    </p>
  );
}
