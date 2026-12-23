import { type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { type AttentionItem, hasAnswerDialog, headsDownQuestionId } from "../../lib/attention";
import { useAttentionItems } from "../../lib/attentionStore";
import { mergeAnnouncementOf, mergeReviewOf } from "../../lib/headsDown";
import { useOffscreenChats } from "../../lib/offscreenApprovals";
import { AUTO_OPEN_ARMING_MS, useArmed } from "../../lib/useArmed";
import PermissionRequestModal from "../attention/PermissionRequestModal";
import QuestionDialog from "../attention/QuestionDialog";
import HeadsDownQuestionDialog from "../headsDown/HeadsDownQuestionDialog";
import ToolApprovalBar from "../ToolApprovalBar";
import { layoutPrompts, type Size, type Slot } from "./promptLayout";

/**
 * Whether the field shows the item as a prompt. A merge held for review
 * feedback has its own pop-up over every page, so it isn't repeated here.
 */
export function isFieldPrompt(item: AttentionItem): boolean {
  return hasAnswerDialog(item) && !mergeReviewOf(item);
}

/** Changes when the item is raised again, so a hidden prompt comes back for a new ask. */
const versionOf = (item: AttentionItem) => `${item.id}@${item.updatedAt}`;

interface Prompt {
  key: string;
  /** Null when `render` draws a dialog, which names itself. */
  label: string | null;
  render: () => ReactNode;
}

/**
 * What agents are waiting on the user for, as 8-bit cards over the Agent Field:
 * their questions, permission prompts, heads-down mode's questions and
 * approvals, and tool calls from a chat that is off screen. Each card is the
 * dialog or bar used elsewhere, restyled by `.agent-field-prompt`.
 *
 * Hiding a card leaves its item in the attention bar.
 */
export default function FieldPrompts({
  openInDialog,
  covered,
  onOpenQuestionSession,
  onOpenPermissionSession,
  onOpenHeadsDown,
  armingMs = AUTO_OPEN_ARMING_MS,
}: {
  /** The item open in a dialog over the page, which mustn't also show as a card. */
  openInDialog: AttentionItem | null;
  /** True while a dialog or overlay is open. The cards ignore clicks for a moment after it closes. */
  covered: boolean;
  onOpenQuestionSession: (item: AttentionItem) => void;
  onOpenPermissionSession: (item: AttentionItem) => void;
  onOpenHeadsDown: () => void;
  /** How long a card ignores clicks after it appears. */
  armingMs?: number;
}) {
  const chats = useOffscreenChats();
  const items = useAttentionItems();
  const [hidden, setHidden] = useState<ReadonlySet<string>>(new Set());
  const hide = useCallback(
    (item: AttentionItem) => setHidden((prev) => new Set(prev).add(versionOf(item))),
    [],
  );

  // Items with an answer on its way. A card stays up even if its item is
  // resolved meanwhile, or an answer that came too late would look accepted.
  const [sending, setSending] = useState<ReadonlyMap<string, AttentionItem>>(new Map());
  const holdWhileSending = useCallback((item: AttentionItem, isSending: boolean) => {
    setSending((prev) => {
      const next = new Map(prev);
      if (isSending) next.set(item.id, item);
      else next.delete(item.id);
      return next;
    });
  }, []);
  const held = [...sending.values()].filter((item) => !items.some((i) => i.id === item.id));

  // The heads-down dialog walks through every heads-down question, not only the one opened.
  const inDialog = (item: AttentionItem) =>
    openInDialog !== null &&
    (item.id === openInDialog.id ||
      (headsDownQuestionId(openInDialog) !== null && headsDownQuestionId(item) !== null));

  const prompts: Prompt[] = [
    ...chats.map((chat) => ({
      key: `chat:${chat.key}`,
      label: `${chat.label} approval`,
      render: () => (
        <div className="min-h-0 overflow-y-auto">
          <p className="px-3 pt-2 text-xs text-zinc-400">{chat.label} is waiting on you</p>
          <ToolApprovalBar
            approvals={chat.approvals}
            // `A` and `D` are the field's own keys.
            shortcuts={false}
            onRespond={chat.respond}
            onAlwaysAllow={chat.alwaysAllow}
          />
        </div>
      ),
    })),
    // Oldest first: it has waited longest, so it gets a place first.
    ...[...items, ...held]
      .filter((item) => isFieldPrompt(item) && !hidden.has(versionOf(item)) && !inDialog(item))
      .sort((a, b) => a.seq - b.seq)
      .map((item) => ({
        key: item.id,
        label: null,
        render: () => (
          <ItemPrompt
            item={item}
            armingMs={armingMs}
            onHide={hide}
            onSending={holdWhileSending}
            onOpenQuestionSession={onOpenQuestionSession}
            onOpenPermissionSession={onOpenPermissionSession}
            onOpenHeadsDown={onOpenHeadsDown}
          />
        ),
      })),
  ];

  const layerRef = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState<Size>({ width: 0, height: 0 });
  useLayoutEffect(() => {
    const layer = layerRef.current;
    if (!layer) return;
    const measure = () => setSize({ width: layer.clientWidth, height: layer.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(layer);
    return () => observer.disconnect();
  }, []);

  const [slots, setSlots] = useState<ReadonlyMap<string, Slot>>(new Map());
  // Every prompt that has had a place. One that loses it when the window
  // shrinks stays mounted, so an answer being typed isn't lost.
  const [placed, setPlaced] = useState<ReadonlySet<string>>(new Set());
  // A string, so the effects run when the prompts change rather than on every render.
  const keyList = JSON.stringify(prompts.map((prompt) => prompt.key));
  useLayoutEffect(() => {
    const keys: string[] = JSON.parse(keyList);
    setSlots((prev) => layoutPrompts(keys, prev, size));
  }, [keyList, size]);
  useLayoutEffect(() => {
    const keys: string[] = JSON.parse(keyList);
    setPlaced((prev) => new Set(keys.filter((key) => prev.has(key) || slots.has(key))));
  }, [keyList, slots]);

  // A merge's pop-up covers the cards too, and isn't among the overlays `covered` knows of.
  const mergePopups = items
    .filter((item) => mergeAnnouncementOf(item) || mergeReviewOf(item))
    .map((item) => item.id)
    .join(" ");

  const waiting = prompts.filter((prompt) => !slots.has(prompt.key)).length;

  return (
    <div ref={layerRef} className="absolute inset-0">
      <p
        role="status"
        className="agent-field-glow absolute inset-x-0 top-3 text-center text-[11px] uppercase tracking-[.08em]"
      >
        {waiting > 0 &&
          (slots.size > 0
            ? `+${waiting} more waiting on you`
            : `${waiting} waiting in the attention bar`)}
      </p>
      {prompts
        .filter((prompt) => slots.has(prompt.key) || placed.has(prompt.key))
        .map((prompt) => (
          <PromptCard
            key={prompt.key}
            slot={slots.get(prompt.key) ?? null}
            label={prompt.label}
            covered={covered}
            armingKey={mergePopups}
            armingMs={armingMs}
          >
            {prompt.render()}
          </PromptCard>
        ))}
    </div>
  );
}

function PromptCard({
  slot,
  label,
  covered,
  armingKey,
  armingMs,
  children,
}: {
  /** Null while there is no room for it. */
  slot: Slot | null;
  label: string | null;
  covered: boolean;
  /** Each change makes the card ignore clicks for a moment again. */
  armingKey: string;
  armingMs: number;
  children: ReactNode;
}) {
  // Keyed on the place, so a card that moves under the pointer waits again.
  const armed = useArmed(slot && !covered ? `${slot.x},${slot.y} ${armingKey}` : null, armingMs);

  const ref = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const card = ref.current;
    // Gives focus back to the field, so its keys and Tab still work.
    return () => {
      if (!card?.contains(document.activeElement)) return;
      card.parentElement?.closest<HTMLElement>("[tabindex]")?.focus({ preventScroll: true });
    };
  }, []);

  // Answering disables the control that was pressed, which would drop focus on
  // the page and send the next keys to the field.
  useEffect(() => {
    const card = ref.current;
    if (!card) return;
    const observer = new MutationObserver(() => {
      const focused = document.activeElement;
      if (!focused || !card.contains(focused)) return;
      if (!focused.matches(":disabled") && !focused.closest("[inert]")) return;
      (card.querySelector<HTMLElement>("[role=dialog]") ?? card).focus({ preventScroll: true });
    });
    observer.observe(card, {
      subtree: true,
      attributes: true,
      attributeFilter: ["disabled", "inert"],
    });
    return () => observer.disconnect();
  }, []);

  return (
    <section
      ref={ref}
      tabIndex={-1}
      aria-label={label ?? undefined}
      hidden={!slot}
      inert={!armed}
      style={slot ? { left: slot.x, top: slot.y, width: slot.width, maxHeight: slot.height } : {}}
      className={`agent-field-prompt pointer-events-auto absolute flex-col ${slot ? "flex" : "hidden"}`}
    >
      {children}
    </section>
  );
}

/** One attention item, in the dialog that answers its kind. */
function ItemPrompt({
  item: latest,
  armingMs,
  onHide,
  onSending,
  onOpenQuestionSession,
  onOpenPermissionSession,
  onOpenHeadsDown,
}: {
  item: AttentionItem;
  armingMs: number;
  onHide: (item: AttentionItem) => void;
  onSending: (item: AttentionItem, sending: boolean) => void;
  onOpenQuestionSession: (item: AttentionItem) => void;
  onOpenPermissionSession: (item: AttentionItem) => void;
  onOpenHeadsDown: () => void;
}) {
  // The dialogs start over when their item changes, which would drop an answer
  // being typed each time the session raises the item again.
  const [item] = useState(latest);
  const close = () => onHide(latest);
  const hold = (sending: boolean) => onSending(latest, sending);

  if (headsDownQuestionId(item)) {
    return (
      <HeadsDownQuestionDialog
        embedded
        item={item}
        onClose={close}
        onSending={hold}
        onOpenPage={onOpenHeadsDown}
        armingMs={armingMs}
      />
    );
  }
  if (item.kind === "question") {
    return (
      <QuestionDialog
        embedded
        item={item}
        refreshKey={latest.updatedAt}
        onClose={close}
        onSending={hold}
        onOpenSession={onOpenQuestionSession}
        armingMs={armingMs}
      />
    );
  }
  return (
    <PermissionRequestModal
      embedded
      sessionKey={item.sessionKey}
      title={item.title}
      onClose={close}
      onSending={hold}
      onGoToSession={() => onOpenPermissionSession(item)}
      armingMs={armingMs}
    />
  );
}
