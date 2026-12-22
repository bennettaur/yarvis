import { type ComponentProps, useCallback, useEffect, useLayoutEffect, useRef } from "react";

/**
 * A textarea as tall as its text, for drafted comments: in a fixed box the
 * reviewer sees only part of what they are about to post. `rows` is the
 * shortest it gets.
 */
export default function GrowingTextarea({
  value,
  ...props
}: Omit<ComponentProps<"textarea">, "ref" | "value"> & { value: string }) {
  const ref = useRef<HTMLTextAreaElement>(null);

  const fit = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "auto";
    // With no layout (a hidden tab) scrollHeight is 0, which would pin the box shut.
    if (el.scrollHeight === 0) return;
    const style = window.getComputedStyle(el);
    const borders =
      (Number.parseFloat(style.borderTopWidth) || 0) +
      (Number.parseFloat(style.borderBottomWidth) || 0);
    el.style.height = `${el.scrollHeight + borders}px`;
  }, []);

  // biome-ignore lint/correctness/useExhaustiveDependencies: re-measure on every value change
  useLayoutEffect(fit, [value, fit]);

  // A narrower box wraps onto more lines, and a hidden one gets its size when shown.
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let width = el.offsetWidth;
    const observer = new ResizeObserver(() => {
      if (el.offsetWidth === width) return;
      width = el.offsetWidth;
      fit();
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [fit]);

  return <textarea {...props} ref={ref} value={value} />;
}
