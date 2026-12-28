/**
 * A turn in the thread, built on shadcn/ui's Message and Bubble
 * (https://ui.shadcn.com/docs/ai-elements/radix/message). Replies render
 * through the app's own `Markdown` rather than Streamdown, because `Markdown`
 * is what turns PR and `yarvis://` links into in-app navigation and refuses to
 * load remote images.
 */
import { type ComponentProps, createContext, type HTMLAttributes, memo, useContext } from "react";
import { cn } from "../../lib/cn";
import Markdown from "../Markdown";
import { Bubble, BubbleContent } from "../ui/bubble";
import { Button } from "../ui/button";
import {
  MessageContent as MessageBody,
  MessageFooter,
  MessageHeader,
  Message as MessageRoot,
} from "../ui/message";

export type MessageRole = "user" | "assistant";

const MessageFromContext = createContext<MessageRole>("assistant");

export type MessageProps = HTMLAttributes<HTMLDivElement> & {
  from: MessageRole;
};

export const Message = ({ className, from, children, ...props }: MessageProps) => (
  <MessageFromContext.Provider value={from}>
    <MessageRoot
      align={from === "user" ? "end" : "start"}
      className={cn("group", from === "user" ? "is-user" : "is-assistant", className)}
      {...props}
    >
      <MessageBody>{children}</MessageBody>
    </MessageRoot>
  </MessageFromContext.Provider>
);

/** Who wrote the turn, shown above it. */
export const MessageLabel = ({ className, ...props }: HTMLAttributes<HTMLDivElement>) => (
  <MessageHeader className={cn("font-normal tracking-wide uppercase", className)} {...props} />
);

export type MessageContentProps = HTMLAttributes<HTMLDivElement>;

/** The user's words in a filled bubble; a reply as bare text across the thread. */
export const MessageContent = ({ children, ...props }: MessageContentProps) => {
  const fromUser = useContext(MessageFromContext) === "user";
  return (
    <Bubble align={fromUser ? "end" : "start"} variant={fromUser ? "muted" : "ghost"} {...props}>
      <BubbleContent className="flex flex-col gap-2">{children}</BubbleContent>
    </Bubble>
  );
};

export type MessageActionsProps = ComponentProps<"div">;

export const MessageActions = ({ className, ...props }: MessageActionsProps) => (
  <MessageFooter className={cn("gap-1", className)} {...props} />
);

export type MessageActionProps = ComponentProps<typeof Button> & {
  /** Shown on hover and read by screen readers. */
  tooltip?: string;
  /** The accessible name, when it should differ from the tooltip. */
  label?: string;
};

/** An icon button under a message. The tooltip is the native `title`, not a popover. */
export const MessageAction = ({
  tooltip,
  children,
  label,
  variant = "ghost",
  size = "icon-xs",
  ...props
}: MessageActionProps) => (
  <Button size={size} variant={variant} title={tooltip} {...props}>
    {children}
    <span className="sr-only">{label ?? tooltip}</span>
  </Button>
);

export type MessageResponseProps = {
  children: string;
  className?: string;
};

/**
 * Memoized on the text because the thread re-renders on every streamed token:
 * without it, each finished reply would be re-parsed per token.
 */
export const MessageResponse = memo(({ className, children }: MessageResponseProps) => (
  <Markdown className={cn("[&>*:first-child]:mt-0 [&>*:last-child]:mb-0", className)} allowAppLinks>
    {children}
  </Markdown>
));

MessageResponse.displayName = "MessageResponse";
