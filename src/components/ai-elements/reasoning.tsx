/**
 * The model's reasoning as one line that opens, built on shadcn/ui's Trace
 * (https://ui.shadcn.com/docs/ai-elements/radix/reasoning). Open while the
 * reasoning streams in, then folds itself a second after it stops, once.
 * The text shows as written rather than as markdown: it is the model thinking
 * aloud, and half-finished markdown mid-stream renders worse than plain text.
 */
import { BrainIcon } from "lucide-react";
import {
  type ComponentProps,
  createContext,
  memo,
  useContext,
  useEffect,
  useRef,
  useState,
} from "react";
import {
  Trace,
  TraceCollapsible,
  TraceCollapsibleContent,
  TraceCollapsibleTrigger,
  TraceIcon,
  TraceLine,
  TraceTitle,
} from "../ui/trace";

type ReasoningContextValue = {
  isStreaming: boolean;
  duration: number | undefined;
};

const ReasoningContext = createContext<ReasoningContextValue | null>(null);

function useReasoning(): ReasoningContextValue {
  const context = useContext(ReasoningContext);
  if (!context) throw new Error("Reasoning components must be used within Reasoning");
  return context;
}

export type ReasoningProps = Omit<
  ComponentProps<typeof TraceCollapsible>,
  "open" | "onOpenChange"
> & {
  isStreaming?: boolean;
};

export const AUTO_CLOSE_DELAY_MS = 1000;

export const Reasoning = memo(
  ({ className, isStreaming = false, defaultOpen = true, children, ...props }: ReasoningProps) => {
    const [isOpen, setIsOpen] = useState(defaultOpen);
    // Seconds spent reasoning, measured while it streams.
    const [duration, setDuration] = useState<number | undefined>(undefined);
    // Read once: a caller that derives `defaultOpen` from the live state flips
    // it to false the moment streaming stops, which would cancel the fold.
    const [opensWhileStreaming] = useState(defaultOpen);
    const [hasAutoClosed, setHasAutoClosed] = useState(false);
    const startTime = useRef<number | null>(null);

    useEffect(() => {
      if (isStreaming) {
        startTime.current ??= Date.now();
      } else if (startTime.current !== null) {
        setDuration(Math.ceil((Date.now() - startTime.current) / 1000));
        startTime.current = null;
      }
    }, [isStreaming]);

    useEffect(() => {
      if (opensWhileStreaming && !isStreaming && isOpen && !hasAutoClosed) {
        const timer = setTimeout(() => {
          setIsOpen(false);
          setHasAutoClosed(true);
        }, AUTO_CLOSE_DELAY_MS);
        return () => clearTimeout(timer);
      }
    }, [isStreaming, isOpen, opensWhileStreaming, hasAutoClosed]);

    return (
      <ReasoningContext.Provider value={{ isStreaming, duration }}>
        <Trace className={className}>
          <TraceCollapsible onOpenChange={setIsOpen} open={isOpen} {...props}>
            {children}
          </TraceCollapsible>
        </Trace>
      </ReasoningContext.Provider>
    );
  },
);

export type ReasoningTriggerProps = Omit<
  ComponentProps<typeof TraceCollapsibleTrigger>,
  "children"
>;

/** A reloaded turn has no timing, so it gets a label that doesn't claim one. */
const thinkingMessage = (isStreaming: boolean, duration?: number): string => {
  if (isStreaming) return "Thinking…";
  if (duration === undefined) return "Thought about it";
  return `Thought for ${duration === 1 ? "1 second" : `${duration} seconds`}`;
};

export const ReasoningTrigger = memo((props: ReasoningTriggerProps) => {
  const { isStreaming, duration } = useReasoning();
  return (
    <TraceCollapsibleTrigger {...props}>
      <TraceLine status={isStreaming ? "running" : undefined}>
        <TraceIcon>
          <BrainIcon />
        </TraceIcon>
        <TraceTitle>{thinkingMessage(isStreaming, duration)}</TraceTitle>
      </TraceLine>
    </TraceCollapsibleTrigger>
  );
});

export type ReasoningContentProps = ComponentProps<typeof TraceCollapsibleContent> & {
  children: string;
};

export const ReasoningContent = memo(({ children, ...props }: ReasoningContentProps) => (
  <TraceCollapsibleContent {...props}>
    <pre className="max-h-64 overflow-auto font-sans whitespace-pre-wrap">{children}</pre>
  </TraceCollapsibleContent>
));

Reasoning.displayName = "Reasoning";
ReasoningTrigger.displayName = "ReasoningTrigger";
ReasoningContent.displayName = "ReasoningContent";
