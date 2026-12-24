import { hiddenParts } from "../../lib/hiddenText";

/** Says what a rendered page would hide in `text`. */
export default function HiddenWarning({ text }: { text: string }) {
  const hidden = hiddenParts(text);
  if (hidden.length === 0) return null;
  return (
    <p role="alert" className="text-xs text-amber-400">
      This has {hidden.join(", ")}.
    </p>
  );
}
