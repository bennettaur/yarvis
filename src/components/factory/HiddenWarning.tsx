import { hiddenParts } from "../../lib/hiddenText";

/** Says what a rendered page would hide in `text`. `subject` names the text when
 *  its place on the page doesn't. */
export default function HiddenWarning({
  text,
  subject = "This",
}: {
  text: string;
  subject?: string;
}) {
  const hidden = hiddenParts(text);
  if (hidden.length === 0) return null;
  return (
    <p role="alert" className="text-xs text-amber-400">
      {subject} has {hidden.join(", ")}.
    </p>
  );
}
