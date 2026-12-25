import { type KeyboardEvent, useEffect, useRef } from "react";

const WIDTH = 160;
/** The menu's rough rendered height, used to keep it on screen. */
const HEIGHT = 120;
const ITEM =
  "block w-full rounded px-2 py-1 text-left text-sm text-zinc-200 enabled:hover:bg-zinc-800 enabled:focus:bg-zinc-800 focus:outline-none disabled:opacity-40";

/** The right-click menu on a job row, opened at the pointer. */
export default function JobRowMenu({
  x,
  y,
  opener,
  canRun,
  onRun,
  onEdit,
  onDelete,
  onClose,
}: {
  x: number;
  y: number;
  /** Gets focus back when the menu closes. WebKit doesn't focus a pressed
   *  button, so the focused element isn't reliably the row. */
  opener: HTMLElement;
  canRun: boolean;
  onRun: () => void;
  onEdit: () => void;
  onDelete: () => void;
  onClose: () => void;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;

  useEffect(() => {
    menu.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus();

    const onPointerDown = (e: Event) => {
      if (!menu.current?.contains(e.target as Node)) close.current();
    };
    const onLeave = () => close.current();
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("scroll", onLeave, true);
    window.addEventListener("resize", onLeave);
    window.addEventListener("blur", onLeave);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("scroll", onLeave, true);
      window.removeEventListener("resize", onLeave);
      window.removeEventListener("blur", onLeave);
      // Only when nothing else took it, such as the confirm that Delete opens.
      // Without a scroll, since scrolling the row away may be what closed it.
      if (document.activeElement === document.body) opener.focus({ preventScroll: true });
    };
  }, [opener]);

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Escape" || e.key === "Tab") {
      e.preventDefault();
      onClose();
      return;
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    e.preventDefault();
    const items = [
      ...(menu.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? []),
    ];
    const at = items.indexOf(document.activeElement as HTMLButtonElement);
    const step = e.key === "ArrowDown" ? 1 : -1;
    items[(at + step + items.length) % items.length]?.focus();
  };

  const item = (label: string, action: () => void, className = "", disabled = false) => (
    <button
      type="button"
      role="menuitem"
      disabled={disabled}
      className={`${ITEM} ${className}`}
      onClick={() => {
        onClose();
        action();
      }}
    >
      {label}
    </button>
  );

  return (
    <div
      ref={menu}
      role="menu"
      tabIndex={-1}
      onKeyDown={onKeyDown}
      style={{
        width: WIDTH,
        left: Math.max(0, Math.min(x, window.innerWidth - WIDTH)),
        top: Math.max(0, Math.min(y, window.innerHeight - HEIGHT)),
      }}
      className="fixed z-40 rounded-lg border border-zinc-700 bg-zinc-900 p-1 shadow-lg"
    >
      {item("Run now", onRun, "", !canRun)}
      {item("Edit", onEdit)}
      <div className="my-1 border-t border-zinc-800" />
      {item("Delete…", onDelete, "text-red-300")}
    </div>
  );
}
