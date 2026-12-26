/**
 * The message box, built on shadcn/ui's Input Group
 * (https://ui.shadcn.com/docs/ai-elements/radix/prompt-input): a bordered box
 * with the textarea on top and a toolbar below it. `ChatComposer` owns the
 * input state, and the chat has no attachments yet.
 */
import { ArrowUpIcon, SquareIcon } from "lucide-react";
import type { ComponentProps, HTMLAttributes } from "react";
import { cn } from "../../lib/cn";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupTextarea,
} from "../ui/input-group";
import { Loader } from "./loader";

export type PromptInputProps = HTMLAttributes<HTMLDivElement>;

export const PromptInput = (props: PromptInputProps) => <InputGroup {...props} />;

export type PromptInputTextareaProps = ComponentProps<"textarea">;

export const PromptInputTextarea = ({ className, ...props }: PromptInputTextareaProps) => (
  <InputGroupTextarea className={cn("p-3", className)} {...props} />
);

export type PromptInputFooterProps = HTMLAttributes<HTMLDivElement>;

export const PromptInputFooter = ({ className, ...props }: PromptInputFooterProps) => (
  <InputGroupAddon className={cn("justify-between", className)} {...props} />
);

export type PromptInputToolsProps = HTMLAttributes<HTMLDivElement>;

export const PromptInputTools = ({ className, ...props }: PromptInputToolsProps) => (
  <div className={cn("flex min-w-0 flex-wrap items-center gap-1", className)} {...props} />
);

export type PromptInputSelectProps = ComponentProps<"select">;

/** A native select dressed as a toolbar button, for pickers such as provider and model. */
export const PromptInputSelect = ({ className, ...props }: PromptInputSelectProps) => (
  <select
    className={cn(
      "h-7 max-w-48 truncate rounded-md border-0 bg-transparent px-2 text-xs text-muted-foreground outline-none hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50",
      className,
    )}
    {...props}
  />
);

/** Where the turn is: idle, sent and waiting for the first token, or replying. */
export type PromptInputStatus = "ready" | "submitted" | "streaming";

export type PromptInputSubmitProps = ComponentProps<typeof InputGroupButton> & {
  status?: PromptInputStatus;
};

export const PromptInputSubmit = ({
  status = "ready",
  variant = "default",
  children,
  ...props
}: PromptInputSubmitProps) => {
  let icon = <ArrowUpIcon className="size-4" />;
  if (status === "submitted") icon = <Loader />;
  else if (status === "streaming") icon = <SquareIcon className="size-3.5" />;
  return (
    <InputGroupButton variant={variant} {...props}>
      {icon}
      {children}
    </InputGroupButton>
  );
};
