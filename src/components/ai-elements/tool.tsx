/**
 * A tool call as one line that opens to its arguments and result, built on
 * shadcn/ui's Trace and Code Block
 * (https://ui.shadcn.com/docs/ai-elements/radix/tool). It is keyed on the
 * server's `ToolActivity` status instead of the AI SDK's `ToolUIPart` state,
 * since the frontend never sees the SDK's message parts.
 */
import {
  BanIcon,
  CheckCircleIcon,
  ClockIcon,
  type LucideIcon,
  TriangleAlertIcon,
  XCircleIcon,
} from "lucide-react";
import type { ComponentProps } from "react";
import type { ToolActivity } from "../../lib/chat";
import { cn } from "../../lib/cn";
import { CodeBlock, CodeBlockContent, CodeBlockHeader, CodeBlockTitle } from "../ui/code-block";
import {
  Trace,
  TraceCollapsible,
  TraceCollapsibleContent,
  TraceCollapsibleTrigger,
  TraceDescription,
  TraceIcon,
  TraceLine,
  TraceTitle,
} from "../ui/trace";

export type ToolStatus = ToolActivity["status"];

/** Each outcome has its own icon and word, so a row reads without relying on colour. */
const STATUS_DISPLAY: Record<
  ToolStatus,
  {
    label: string;
    Icon: LucideIcon;
    iconClass?: string;
    line?: ComponentProps<typeof TraceLine>["status"];
  }
> = {
  pending: { label: "Running", Icon: ClockIcon, line: "running" },
  ok: { label: "Completed", Icon: CheckCircleIcon, iconClass: "text-success" },
  error: { label: "Error", Icon: XCircleIcon, line: "error" },
  denied: { label: "Denied", Icon: BanIcon, iconClass: "text-warning" },
};

export type ToolProps = ComponentProps<typeof TraceCollapsible>;

export const Tool = ({ className, ...props }: ToolProps) => (
  <Trace className={className}>
    <TraceCollapsible {...props} />
  </Trace>
);

export type ToolHeaderProps = {
  name: string;
  status: ToolStatus;
  /** The MCP server the tool came from, if it isn't a built-in. */
  server?: string;
  durationMs?: number;
  /** A warning about what the call returned, shown beside its outcome. */
  flag?: string | null;
  /** False when there is nothing to expand, so the header isn't a dead toggle. */
  expandable?: boolean;
  className?: string;
};

export const ToolHeader = ({
  className,
  name,
  status,
  server,
  durationMs,
  flag,
  expandable = true,
}: ToolHeaderProps) => {
  const { label, Icon, iconClass, line } = STATUS_DISPLAY[status];
  const row = (
    <TraceLine className={expandable ? undefined : className} status={line}>
      <TraceIcon className={iconClass}>
        <Icon />
      </TraceIcon>
      <TraceTitle className="font-mono" title={name}>
        {name}
      </TraceTitle>
      {server && (
        <TraceDescription className="min-w-0 shrink truncate" title={server}>
          on {server}
        </TraceDescription>
      )}
      <span className="shrink-0">{label}</span>
      {flag && (
        <span className="flex shrink-0 items-center gap-1">
          <TriangleAlertIcon className="size-3.5 text-warning" />
          {flag}
        </span>
      )}
      {durationMs !== undefined && (
        <TraceDescription>{formatDuration(durationMs)}</TraceDescription>
      )}
    </TraceLine>
  );
  if (!expandable) return row;
  return <TraceCollapsibleTrigger className={className}>{row}</TraceCollapsibleTrigger>;
};

export type ToolContentProps = ComponentProps<typeof TraceCollapsibleContent>;

export const ToolContent = ({ className, ...props }: ToolContentProps) => (
  <TraceCollapsibleContent className={cn("space-y-2", className)} {...props} />
);

export type ToolInputProps = ComponentProps<"div"> & {
  input: unknown;
};

export const ToolInput = ({ input, ...props }: ToolInputProps) => (
  <CodeBlock {...props}>
    <CodeBlockHeader>
      <CodeBlockTitle>Arguments</CodeBlockTitle>
    </CodeBlockHeader>
    <CodeBlockContent className="max-h-40">{JSON.stringify(input, null, 2)}</CodeBlockContent>
  </CodeBlock>
);

export type ToolOutputProps = ComponentProps<"div"> & {
  output: string;
  isError?: boolean;
};

export const ToolOutput = ({ output, isError = false, ...props }: ToolOutputProps) => (
  <CodeBlock variant={isError ? "destructive" : "default"} {...props}>
    <CodeBlockHeader>
      <CodeBlockTitle>{isError ? "Error" : "Result"}</CodeBlockTitle>
    </CodeBlockHeader>
    <CodeBlockContent className="max-h-40">{output}</CodeBlockContent>
  </CodeBlock>
);

function formatDuration(ms: number): string {
  return ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
}
