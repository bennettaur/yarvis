import Markdown from "../Markdown";

/**
 * A two-way switch between a markdown file's source (its diff, or the editor)
 * and its preview, for the file's header. Clicks stop there: in the PR review
 * the header is a `<summary>`, and a click that reached it would fold the file
 * the reader just asked to read.
 */
export function DiffPreviewToggle({
  preview,
  onChange,
  sourceLabel = "Diff",
}: {
  preview: boolean;
  onChange: (preview: boolean) => void;
  sourceLabel?: "Diff" | "Edit";
}) {
  const option = (value: boolean, label: string, extra = "") => (
    <button
      type="button"
      onClick={(e) => {
        e.stopPropagation();
        e.preventDefault();
        onChange(value);
      }}
      aria-pressed={preview === value}
      className={`px-2 py-0.5 ${extra} ${
        preview === value ? "bg-zinc-800 text-zinc-200" : "hover:bg-zinc-800 hover:text-zinc-200"
      }`}
    >
      {label}
    </button>
  );
  return (
    <span className="flex shrink-0 overflow-hidden rounded border border-zinc-700 text-xs text-zinc-400">
      {option(false, sourceLabel)}
      {option(true, "Preview", "border-l border-zinc-700")}
    </span>
  );
}

/**
 * A markdown file, rendered: a diff's new version, or the editor's text. Someone
 * else may have written it, so it goes through the same `Markdown` as everything else: no raw HTML, images
 * shown as their address rather than fetched, links opening where they say.
 */
export function MarkdownPreview({ content }: { content: string }) {
  return (
    <div data-markdown-preview="" className="px-5 py-3">
      {content.trim() ? (
        <Markdown>{content}</Markdown>
      ) : (
        <p className="text-xs text-zinc-600">This file is empty.</p>
      )}
    </div>
  );
}
