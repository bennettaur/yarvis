/** Characters that show as nothing, or change the direction text reads in. */
const INVISIBLE =
  // biome-ignore lint/suspicious/noControlCharactersInRegex: finding them is the point
  // biome-ignore lint/suspicious/noMisleadingCharacterClass: each one is matched on its own
  /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u00AD\u034F\u061C\u115F\u1160\u17B4\u17B5\u180B-\u180F\u200B-\u200F\u202A-\u202E\u2060-\u206F\u2800\u3164\uFE00-\uFE0E\uFEFF\uFFA0\uFFF9-\uFFFB\u{1D173}-\u{1D17A}\u{E0000}-\u{E0FFF}]/gu;

const LINK = /\[([^\]\n]+)\]\(\s*<?([^)\s>]+)/g;
const LOOKS_LIKE_HOST = /^(?:https?:\/\/)?((?:[a-z0-9-]+\.)+[a-z]{2,})(?:[/:?#]|$)/i;

/** The host a link's text or target names. A browser reads `a@b` as host `b`. */
function hostOf(text: string) {
  const url = text.trim().replace(/^(https?:\/\/)?[^/\\?#\s]*@/i, "$1");
  return LOOKS_LIKE_HOST.exec(url)?.[1]?.toLowerCase();
}

/** `text` with each invisible character written out, such as `⟦U+200B⟧`. */
export function showInvisible(text: string): string {
  return text.replace(
    INVISIBLE,
    (c) => `⟦U+${(c.codePointAt(0) ?? 0).toString(16).toUpperCase().padStart(4, "0")}⟧`,
  );
}

/** What a rendered page would hide in `text`, one line each. */
export function hiddenParts(text: string): string[] {
  const found: string[] = [];
  const invisible = text.match(INVISIBLE)?.length ?? 0;
  if (invisible) found.push(`${invisible} invisible or direction-changing character(s)`);
  const comments = text.match(/<!--/g)?.length ?? 0;
  if (comments) found.push(`${comments} HTML comment(s)`);
  const collapsed = text.match(/<details/gi)?.length ?? 0;
  if (collapsed) found.push(`${collapsed} collapsed section(s)`);
  for (const [, label = "", target = ""] of text.matchAll(LINK)) {
    const shown = hostOf(label);
    if (shown && shown !== hostOf(target)) {
      found.push(
        `a link that reads "${showInvisible(label)}" but goes to ${showInvisible(target)}`,
      );
    }
  }
  return found;
}
