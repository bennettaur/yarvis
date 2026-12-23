// What the side panel's chat sends, kept apart from the panel's DOM code so it
// can be tested.

/** The server refuses longer values, so they are cut here rather than failing the turn. */
export const MAX_TAB_URL_CHARS = 2_000;
export const MAX_TAB_TITLE_CHARS = 500;
export const MAX_SELECTION_CHARS = 2_000;

/**
 * The tab beside the panel, as the turn's context. Null when there is no tab
 * to describe, so the turn goes without rather than failing.
 */
export function tabContext(tab, selection, profileName) {
  if (tab?.id === undefined || tab.id < 0) return null;
  const context = {
    tabId: tab.id,
    url: (tab.url ?? "").slice(0, MAX_TAB_URL_CHARS),
    title: (tab.title ?? "").slice(0, MAX_TAB_TITLE_CHARS),
    profile: profileName,
  };
  const picked = (selection ?? "").trim();
  if (picked) context.selection = picked.slice(0, MAX_SELECTION_CHARS);
  return context;
}

/** The longest message the server takes. */
export const MAX_MESSAGE_CHARS = 20_000;

/**
 * Turns heard while a reply was running go out as one message, as many as fit.
 * Answers that message and the turns left for the next one.
 */
export function joinHeldTurns(turns) {
  let message = turns[0]?.slice(0, MAX_MESSAGE_CHARS) ?? "";
  let taken = 1;
  while (taken < turns.length) {
    const longer = `${message}\n${turns[taken]}`;
    if (longer.length > MAX_MESSAGE_CHARS) break;
    message = longer;
    taken++;
  }
  return { message, rest: turns.slice(taken) };
}

/** A new chat is titled after its first message, so the chat picker has something to show. */
export function titleFor(message) {
  const line = message.trim().split("\n")[0] ?? "";
  return line.length > 60 ? `${line.slice(0, 59)}…` : line;
}

export function sessionLabel(session) {
  const when = new Date(session.updatedAt).toLocaleDateString(undefined, {
    month: "short",
    day: "numeric",
  });
  return `${session.title || "Untitled chat"} · ${when}`;
}
