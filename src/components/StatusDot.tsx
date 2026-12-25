/**
 * `label` names the state for hover and screen readers. Pass it only where no
 * text sits beside the dot, or a screen reader says it twice.
 */
export function StatusDot({ state, label }: { state: boolean | null; label?: string }) {
  const color = state === null ? "bg-zinc-500" : state ? "bg-emerald-500" : "bg-red-500";
  const labelProps = label ? ({ title: label, role: "img", "aria-label": label } as const) : {};
  return <span className={`inline-block h-2.5 w-2.5 rounded-full ${color}`} {...labelProps} />;
}
