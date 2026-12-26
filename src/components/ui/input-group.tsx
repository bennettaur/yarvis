import type { ComponentProps } from "react";
import { cn } from "../../lib/cn";
import { Button } from "./button";

/**
 * shadcn/ui's input group (radix-nova), cut down to a textarea with a toolbar
 * below it. A disabled button or `<option>` in the toolbar doesn't dim the
 * whole group, as it would upstream; each control dims only itself.
 */
function InputGroup({ className, ...props }: ComponentProps<"div">) {
  return (
    // biome-ignore lint/a11y/useSemanticElements: a fieldset would bring its own layout and a legend
    <div
      data-slot="input-group"
      role="group"
      className={cn(
        "relative flex w-full min-w-0 flex-col items-center rounded-lg border border-input bg-input/30 transition-colors outline-none has-[[data-slot=input-group-control]:focus-visible]:border-ring has-[[data-slot=input-group-control]:focus-visible]:ring-3 has-[[data-slot=input-group-control]:focus-visible]:ring-ring/50",
        className,
      )}
      {...props}
    />
  );
}

function InputGroupAddon({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="input-group-addon"
      className={cn(
        "flex h-auto w-full items-center justify-start gap-2 px-2.5 pt-1.5 pb-2 text-sm font-medium text-muted-foreground select-none",
        className,
      )}
      {...props}
    />
  );
}

function InputGroupButton({
  className,
  variant = "ghost",
  size = "sm",
  ...props
}: ComponentProps<typeof Button>) {
  return (
    <Button variant={variant} size={size} className={cn("shadow-none", className)} {...props} />
  );
}

/**
 * Has no flex basis, unlike upstream's, because one would override the pixel
 * height a caller sets to grow the box with its text.
 */
function InputGroupTextarea({ className, ...props }: ComponentProps<"textarea">) {
  return (
    <textarea
      data-slot="input-group-control"
      className={cn(
        "block w-full shrink-0 resize-none overflow-y-auto border-0 bg-transparent px-2.5 py-2 text-sm text-foreground outline-none placeholder:text-muted-foreground disabled:cursor-not-allowed disabled:opacity-50",
        className,
      )}
      {...props}
    />
  );
}

export { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea };
