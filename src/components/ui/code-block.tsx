import { cva, type VariantProps } from "class-variance-authority";
import type { ComponentProps } from "react";
import { cn } from "../../lib/cn";

/**
 * shadcn/ui's code block (radix-nova) at its small size, always wrapping. The
 * copy button, line numbers and highlighting are left out: it only shows a
 * tool call's raw input and output.
 */
const codeBlockVariants = cva(
  "group/code-block relative flex w-full min-w-0 flex-col overflow-hidden rounded-lg border text-xs has-[>[data-slot=code-block-content]:focus-visible]:ring-3 has-[>[data-slot=code-block-content]:focus-visible]:ring-ring/50",
  {
    variants: {
      variant: {
        default:
          "border-input bg-input/30 text-foreground has-[>[data-slot=code-block-content]:focus-visible]:border-ring",
        destructive: "border-destructive/40 text-destructive",
      },
    },
    defaultVariants: {
      variant: "default",
    },
  },
);

function CodeBlock({
  className,
  variant = "default",
  ...props
}: ComponentProps<"div"> & VariantProps<typeof codeBlockVariants>) {
  return (
    <div
      data-slot="code-block"
      data-variant={variant}
      className={cn(codeBlockVariants({ variant }), className)}
      {...props}
    />
  );
}

function CodeBlockHeader({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="code-block-header"
      className={cn("flex min-w-0 shrink-0 items-center gap-2 px-2.5 pt-2.5", className)}
      {...props}
    />
  );
}

function CodeBlockTitle({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="code-block-title"
      className={cn(
        "min-w-0 truncate font-sans font-medium text-foreground group-data-[variant=destructive]/code-block:text-destructive",
        className,
      )}
      {...props}
    />
  );
}

function CodeBlockContent({ className, children, ...props }: ComponentProps<"pre">) {
  return (
    <pre
      data-slot="code-block-content"
      dir="ltr"
      // biome-ignore lint/a11y/noNoninteractiveTabindex: the box scrolls, so the keyboard has to reach it
      tabIndex={0}
      className={cn(
        "min-h-0 min-w-0 overflow-auto p-2.5 text-start font-mono leading-relaxed whitespace-pre-wrap wrap-anywhere outline-none group-has-data-[slot=code-block-header]/code-block:pt-1.5",
        className,
      )}
      {...props}
    >
      <code data-slot="code-block-code">{children}</code>
    </pre>
  );
}

export { CodeBlock, CodeBlockContent, CodeBlockHeader, CodeBlockTitle };
