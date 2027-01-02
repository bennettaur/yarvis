import { showInvisible } from "../lib/hiddenText";

/**
 * A name or description from outside the app, such as one an MCP server chose or
 * a workspace's title. Shown as plain text in its own direction, with hidden
 * characters written out, so it can't rearrange or pass for the app's words
 * around it.
 */
export default function ServerText({ text }: { text: string }) {
  return <bdi>{showInvisible(text)}</bdi>;
}
