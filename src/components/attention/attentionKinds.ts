import type { AttentionKind } from "../../lib/attention";

/** Accent colour per attention kind — amber for blocked, others muted. */
export const KIND_DOT: Record<AttentionKind, string> = {
  permission: "bg-amber-400",
  idle: "bg-amber-400",
  error: "bg-red-500",
  completed: "bg-emerald-500",
  info: "bg-indigo-400",
  question: "bg-sky-400",
  action: "bg-orange-400",
  message: "bg-zinc-400",
};

/** Tooltip for the kind dot, which carries its meaning by colour alone. */
export const KIND_HINT: Record<AttentionKind, string> = {
  permission: "Needs permission to continue",
  idle: "Waiting for your input",
  error: "Hit an error",
  completed: "Finished and ready for you",
  info: "Wants your attention",
  question: "Has a question for you",
  action: "Something for you to do",
  message: "A note for you to read",
};
