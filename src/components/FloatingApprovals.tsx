import { ShieldAlertIcon } from "lucide-react";
import { type AttentionItem, headsDownQuestionId } from "../lib/attention";
import { useAttentionItems } from "../lib/attentionStore";
import { useOffscreenChats } from "../lib/offscreenApprovals";
import ToolApprovalBar from "./ToolApprovalBar";
import { Button } from "./ui/button";

/**
 * The assistant's tool calls waiting on the user, floated over whatever page
 * is open so they aren't forgotten: calls from a chat that is off screen, and
 * heads-down mode's approvals. A chat that is on screen shows its own bar, so
 * it isn't repeated here.
 *
 * Chat calls are answered in place, without the `A`/`D` shortcuts: the user is
 * working on another page and a keypress there must not approve anything.
 * Heads-down approvals open their dialog, which shows the full call.
 */
export default function FloatingApprovals({
  hideHeadsDown = false,
  onOpenHeadsDown,
}: {
  /** True while the Heads down page is open, since it lists them itself. */
  hideHeadsDown?: boolean;
  onOpenHeadsDown: (item: AttentionItem) => void;
}) {
  const chats = useOffscreenChats();
  const attentionItems = useAttentionItems();
  const headsDownApprovals = hideHeadsDown
    ? []
    : attentionItems.filter(
        (item) => item.kind === "permission" && headsDownQuestionId(item) !== null,
      );

  if (chats.length === 0 && headsDownApprovals.length === 0) return null;

  // The items come newest first; the oldest has waited longest.
  const oldestApproval = headsDownApprovals[headsDownApprovals.length - 1];

  return (
    <>
      {chats.map((chat) => (
        <section
          key={chat.key}
          aria-label={`${chat.label} approval`}
          className="rounded-xl bg-zinc-900 shadow-lg"
        >
          <p className="px-3 pt-2 text-xs text-zinc-500">{chat.label} is waiting on you</p>
          <ToolApprovalBar
            approvals={chat.approvals}
            shortcuts={false}
            onRespond={chat.respond}
            onAlwaysAllow={chat.alwaysAllow}
          />
        </section>
      ))}
      {oldestApproval && (
        <section
          aria-label="Heads down approval"
          className="flex items-center gap-2 rounded-xl border border-amber-700/60 bg-zinc-900 px-3 py-2 text-sm shadow-lg"
        >
          <ShieldAlertIcon aria-hidden="true" className="size-4 shrink-0 text-amber-400" />
          <span className="min-w-0 flex-1">
            <span className="block text-zinc-100">{oldestApproval.title}</span>
            {oldestApproval.body && (
              <span className="block truncate text-xs text-zinc-400">{oldestApproval.body}</span>
            )}
            {headsDownApprovals.length > 1 && (
              <span className="block text-xs text-zinc-500">
                +{headsDownApprovals.length - 1} waiting
              </span>
            )}
          </span>
          <Button size="xs" onClick={() => onOpenHeadsDown(oldestApproval)}>
            Review
          </Button>
        </section>
      )}
    </>
  );
}
