/**
 * The thread's scroll container, built on shadcn/ui's Message Scroller like its
 * Chat pattern (https://ui.shadcn.com/docs/ai-elements/radix/chat). It keeps the
 * thread pinned to the newest message while the user is at the bottom, and lets
 * go as soon as they scroll up to read.
 */
import {
  type ComponentProps,
  type KeyboardEvent,
  type ReactNode,
  type UIEvent,
  useEffect,
  useRef,
  type WheelEvent,
} from "react";
import { cn } from "../../lib/cn";
import {
  MessageScroller,
  MessageScrollerButton,
  MessageScrollerContent,
  MessageScrollerProvider,
  MessageScrollerViewport,
  useMessageScroller,
} from "../ui/message-scroller";

export type ConversationProps = ComponentProps<typeof MessageScroller>;

export const Conversation = ({ className, ...props }: ConversationProps) => (
  <MessageScrollerProvider autoScroll>
    <MessageScroller className={cn("flex-1", className)} {...props} />
  </MessageScrollerProvider>
);

/**
 * Message Scroller lists the ways a pane can still scroll in `data-scrollable`,
 * and leaves out "end" while the thread is at, or following, its newest message.
 */
const isAtNewest = (pane: HTMLElement) => !pane.dataset.scrollable?.includes("end");

const isScrollUpKey = (event: KeyboardEvent) =>
  ["ArrowUp", "Home", "PageUp"].includes(event.key) || (event.key === " " && event.shiftKey);

/**
 * Whether scrolling up from `target` moves the thread. A box inside it that can
 * scroll up, such as a long tool result, takes the scroll for itself.
 */
function canScrollThreadUp(pane: HTMLElement, target: EventTarget) {
  let element = target instanceof Element ? target : null;
  while (element && element !== pane) {
    if (element.scrollTop > 0) return false;
    element = element.parentElement;
  }
  return pane.scrollTop > 0;
}

/**
 * Keeps the thread following its newest message in two cases where Message
 * Scroller would let go:
 *
 * - Any wheel, touch or scroll key, even one that can't move the thread, such
 *   as a trackpad coasting on at the bottom. The input handlers run after the
 *   scroller's own. If the thread was at its newest message, they follow again
 *   unless it is about to scroll up.
 * - A hidden pane, such as a chat behind another tab. It measures zero, which
 *   the scroller takes for a scroll up, so it follows again once shown.
 */
function useKeepFollowing() {
  const { scrollToEnd } = useMessageScroller();
  const paneRef = useRef<HTMLDivElement>(null);
  // As of the last scroll while visible. `data-scrollable` alone isn't enough:
  // once the scroller has let go, new text or hiding the pane adds "end" to it,
  // though the user hasn't moved.
  const wasAtNewest = useRef(true);

  useEffect(() => {
    const pane = paneRef.current;
    if (!pane) return;
    let hidden = false;
    const observer = new ResizeObserver(() => {
      if (pane.clientHeight === 0) {
        hidden = true;
      } else if (hidden) {
        hidden = false;
        if (wasAtNewest.current) scrollToEnd({ behavior: "auto" });
      }
    });
    observer.observe(pane);
    return () => observer.disconnect();
  }, [scrollToEnd]);

  const followIfAtNewest = (event: UIEvent<HTMLElement>) => {
    // A thread that gets shorter can reach its newest message with no scroll.
    if (wasAtNewest.current || isAtNewest(event.currentTarget)) scrollToEnd({ behavior: "auto" });
  };

  return {
    ref: paneRef,
    onScroll: (event: UIEvent<HTMLElement>) => {
      const pane = event.currentTarget;
      if (pane.clientHeight > 0) wasAtNewest.current = isAtNewest(pane);
    },
    onWheel: (event: WheelEvent<HTMLElement>) => {
      if (event.deltaY < 0 && canScrollThreadUp(event.currentTarget, event.target)) return;
      followIfAtNewest(event);
    },
    onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
      if (isScrollUpKey(event) && canScrollThreadUp(event.currentTarget, event.target)) return;
      followIfAtNewest(event);
    },
    // By the time the finger lifts, a drag up has already scrolled the thread.
    onTouchEnd: followIfAtNewest,
    onTouchCancel: followIfAtNewest,
  };
}

export type ConversationContentProps = ComponentProps<typeof MessageScrollerContent>;

export const ConversationContent = ({ className, ...props }: ConversationContentProps) => (
  <MessageScrollerViewport {...useKeepFollowing()}>
    <MessageScrollerContent
      // Announces text added to a streaming reply, not only new messages.
      aria-relevant="additions text"
      className={cn("p-4", className)}
      {...props}
    />
  </MessageScrollerViewport>
);

export type ConversationEmptyStateProps = Omit<ComponentProps<"div">, "children"> & {
  title?: string;
  description?: string;
  icon?: ReactNode;
};

export const ConversationEmptyState = ({
  className,
  title = "No messages yet",
  description = "Start a conversation to see messages here",
  icon,
  ...props
}: ConversationEmptyStateProps) => (
  <div
    className={cn(
      "flex size-full flex-col items-center justify-center gap-3 p-8 text-center",
      className,
    )}
    {...props}
  >
    {icon && <div className="text-muted-foreground">{icon}</div>}
    <div className="space-y-1">
      <h3 className="text-sm font-medium">{title}</h3>
      {description && <p className="text-sm text-muted-foreground">{description}</p>}
    </div>
  </div>
);

export type ConversationScrollButtonProps = ComponentProps<typeof MessageScrollerButton>;

/** While the thread is at its newest message the button stays mounted, but hidden and inert. */
export const ConversationScrollButton = ({
  className,
  ...props
}: ConversationScrollButtonProps) => (
  <MessageScrollerButton
    aria-label="Scroll to the newest message"
    className={cn("rounded-full", className)}
    {...props}
  />
);
