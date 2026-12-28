import { type ReactNode, useEffect, useRef } from "react";
import { useFocusOnShow } from "../../lib/useArmed";

/**
 * The box around an answer dialog's header, body and footer. Normally a modal
 * over the page. `embedded`, it fills whatever holds it instead, so a page can
 * place several beside each other: it takes no focus of its own, and Escape
 * closes only the one the keyboard is in.
 */
export default function AnswerDialogFrame({
  label,
  closeLabel,
  onClose,
  canDismiss,
  focusKey,
  embedded = false,
  panelClass,
  backdropClass = "bg-black/50",
  children,
}: {
  label: string;
  closeLabel: string;
  onClose: () => void;
  /** False while the dialog ignores being closed. */
  canDismiss: boolean;
  /** Moves focus to the modal each time this changes; null leaves focus alone. */
  focusKey: string | null;
  embedded?: boolean;
  /** The modal's width and border. */
  panelClass: string;
  backdropClass?: string;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useFocusOnShow(ref, embedded ? null : focusKey);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (embedded && !ref.current?.contains(document.activeElement)) return;
      e.preventDefault();
      if (canDismiss) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose, canDismiss, embedded]);

  if (embedded) {
    return (
      <div
        ref={ref}
        tabIndex={-1}
        role="dialog"
        data-page-keys-on
        aria-label={label}
        className="flex min-h-0 flex-col outline-none"
      >
        {children}
      </div>
    );
  }

  return (
    <div className="fixed inset-0 z-[60] flex items-center justify-center p-4">
      <button
        type="button"
        aria-label={closeLabel}
        onClick={onClose}
        disabled={!canDismiss}
        className={`absolute inset-0 h-full w-full cursor-default ${backdropClass}`}
      />
      <div
        ref={ref}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-label={label}
        className={`relative flex max-h-[85vh] max-w-full flex-col rounded-lg border bg-zinc-900 shadow-2xl outline-none ${panelClass}`}
      >
        {children}
      </div>
    </div>
  );
}
