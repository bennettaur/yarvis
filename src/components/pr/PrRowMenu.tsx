import { type KeyboardEvent, useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { useDismiss } from "../review/useDismiss";

export interface PrRowMenuItem {
  label: string;
  onSelect: () => void;
}

const WIDTH = 208;
const ITEM_HEIGHT = 28;

/** A PR row's right-click menu, opened at the pointer. */
export default function PrRowMenu({
  x,
  y,
  items,
  onClose,
}: {
  x: number;
  y: number;
  items: PrRowMenuItem[];
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useDismiss(ref, true, onClose);

  useEffect(() => {
    const before = document.activeElement;
    ref.current?.querySelector("button")?.focus();
    return () => {
      if (before instanceof HTMLElement) before.focus({ preventScroll: true });
    };
  }, []);

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Tab") {
      e.preventDefault();
      onClose();
      return;
    }
    const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
    if (step === 0) return;
    e.preventDefault();
    const buttons = [...(ref.current?.querySelectorAll("button") ?? [])];
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    buttons[(at + step + buttons.length) % buttons.length]?.focus();
  };

  // On the body, so a widget that clips its content doesn't clip the menu.
  return createPortal(
    <div
      ref={ref}
      role="menu"
      tabIndex={-1}
      onKeyDown={onKeyDown}
      style={{
        width: WIDTH,
        left: Math.max(0, Math.min(x, window.innerWidth - WIDTH - 8)),
        top: Math.max(0, Math.min(y, window.innerHeight - items.length * ITEM_HEIGHT - 16)),
      }}
      className="fixed z-40 rounded-md border border-zinc-700 bg-zinc-900 p-1 shadow-lg outline-none"
    >
      {items.map((item) => (
        <button
          key={item.label}
          type="button"
          role="menuitem"
          onClick={() => {
            onClose();
            item.onSelect();
          }}
          className="block w-full rounded px-2 py-1.5 text-left text-xs text-zinc-200 hover:bg-zinc-800 focus:bg-zinc-800 focus:outline-none"
        >
          {item.label}
        </button>
      ))}
    </div>,
    document.body,
  );
}
