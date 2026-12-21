/** Whether a path names a markdown file, which diff views can also show rendered. */
export function isMarkdownPath(path: string): boolean {
  return /\.(md|markdown)$/i.test(path);
}
