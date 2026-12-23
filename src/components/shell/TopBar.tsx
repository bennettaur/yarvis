import { useEffect, useState } from "react";
import { getHealth } from "../../lib/api";
import { useAttentionAnimation } from "../../lib/attentionAnimation";
import { useAttentionGroups, useAttentionItems } from "../../lib/attentionStore";
import { Icon } from "./icons";

type Health = "checking" | "ok" | "down";

/**
 * Thin top bar: current view title on the left; a persistent attention indicator
 * and live server status on the right. The indicator shows the pending count and
 * opens and collapses the attention bar. While anything is pending, an amber band sweeps
 * across the bar and the bell rings every few seconds (see `index.css`). Both
 * can be turned off in Settings → Appearance; the count badge shows regardless.
 */
export default function TopBar({
  title,
  attentionBarOpen,
  onToggleAttentionBar,
  children,
}: {
  title: string;
  attentionBarOpen: boolean;
  onToggleAttentionBar: () => void;
  /** Extra controls shown left of the attention bell. */
  children?: React.ReactNode;
}) {
  const [health, setHealth] = useState<Health>("checking");
  // Counts origins, not items, so the badge matches the grouped rows in the panel.
  const count = useAttentionGroups().length;
  const animate = useAttentionAnimation();
  // The sweep and ring are keyed on the highest seq seen, so a fresh arrival
  // restarts them right away. Clearing the newest item doesn't, because the key
  // never goes back down.
  const newestSeq = useAttentionItems()[0]?.seq ?? 0;
  const [restartKey, setRestartKey] = useState(newestSeq);
  if (newestSeq > restartKey) setRestartKey(newestSeq);

  useEffect(() => {
    let cancelled = false;
    const probe = async () => {
      try {
        await getHealth();
        if (!cancelled) setHealth("ok");
      } catch {
        if (!cancelled) setHealth("down");
      }
    };
    void probe();
    const timer = setInterval(() => void probe(), 5000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, []);

  const serverHint =
    health === "checking"
      ? "Checking whether the server is running"
      : health === "ok"
        ? "The Yarvis server is running"
        : "The Yarvis server is not responding";

  const dotColor =
    health === "checking" ? "bg-zinc-500" : health === "ok" ? "bg-emerald-500" : "bg-red-500";

  return (
    <header className="relative isolate flex h-12 shrink-0 items-center justify-between overflow-hidden border-b border-zinc-800 px-5">
      {count > 0 && animate && (
        <span
          key={restartKey}
          aria-hidden="true"
          data-testid="attention-sweep"
          className="yarvis-attention-sweep pointer-events-none absolute inset-0 -z-10"
        />
      )}
      <h1 className="text-sm font-medium tracking-tight text-zinc-200">{title}</h1>
      <div className="flex items-center gap-4">
        {children}
        <button
          type="button"
          onClick={onToggleAttentionBar}
          aria-expanded={attentionBarOpen}
          title={count > 0 ? `${count} needing attention` : "Attention"}
          aria-label={count > 0 ? `Attention: ${count} pending` : "Attention"}
          className="relative flex h-7 w-7 items-center justify-center text-zinc-400 transition-colors hover:text-zinc-100"
        >
          <Icon
            key={restartKey}
            name="bell"
            className={`h-4.5 w-4.5 ${count > 0 && animate ? "yarvis-bell-ring" : ""}`}
          />
          {count > 0 && (
            <span className="absolute -right-1 -top-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-amber-400 px-1 text-[10px] font-semibold leading-none text-zinc-950">
              {count > 9 ? "9+" : count}
            </span>
          )}
        </button>
        <div className="flex items-center gap-2 text-xs text-zinc-500" title={serverHint}>
          <span className={`inline-block h-2 w-2 rounded-full ${dotColor}`} />
          server
        </div>
      </div>
    </header>
  );
}
