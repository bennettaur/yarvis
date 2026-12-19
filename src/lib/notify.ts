import {
  isPermissionGranted,
  onAction,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";
import { inTauri } from "./server";

/**
 * What runs when the user clicks a notification, keyed by the id it was sent
 * with. Only the newest few are kept: a notification nobody clicks stays in
 * Notification Center indefinitely, and its handler would otherwise never go.
 */
const clickHandlers = new Map<number, () => void>();
const MAX_CLICK_HANDLERS = 50;

let clickListener: Promise<unknown> | undefined;

/**
 * Starts listening for clicks on the desktop app's notifications. The plugin
 * only reports a click on a notification shown while some listener existed.
 * The Rust handler that brings the window forward (`src-tauri/src/lib.rs`)
 * already counts, but waiting for this one too keeps routing from depending on
 * it.
 */
function listenForClicks(): Promise<unknown> {
  clickListener ??= onAction((event) => {
    if (event.actionId !== "tap") return;
    const id = event.notification?.id;
    if (id === undefined) return;
    const onClick = clickHandlers.get(id);
    clickHandlers.delete(id);
    onClick?.();
  }).catch((e) => {
    // Try again with the next notification; this one still shows, just inert.
    clickListener = undefined;
    console.warn("[notify] couldn't listen for notification clicks:", e);
  });
  return clickListener;
}

function rememberClick(id: number, onClick: () => void): void {
  clickHandlers.set(id, onClick);
  if (clickHandlers.size > MAX_CLICK_HANDLERS) {
    const oldest = clickHandlers.keys().next().value;
    if (oldest !== undefined) clickHandlers.delete(oldest);
  }
}

async function notifyInDesktopApp(title: string, body: string, onClick?: () => void) {
  let granted = await isPermissionGranted();
  if (!granted) granted = (await requestPermission()) === "granted";
  if (!granted) return;
  await listenForClicks();
  // Random rather than counted: a reloaded page starts over, and a click on a
  // notification the previous page sent must not run this page's handler.
  const id = Math.floor(Math.random() * 2 ** 31);
  if (onClick) rememberClick(id, onClick);
  sendNotification({ id, title, body });
}

/**
 * A browser asks for permission only from a click or key press, which
 * `primeAlarmAudio` handles, so without it the notification is skipped.
 */
function notifyInBrowser(title: string, body: string, onClick?: () => void) {
  if (typeof Notification === "undefined" || Notification.permission !== "granted") return;
  const note = new Notification(title, { body });
  note.onclick = () => {
    window.focus();
    note.close();
    onClick?.();
  };
}

/**
 * Shows an OS notification, asking for permission on first use in the desktop
 * app (a browser tab asks on the first click instead). Clicking it
 * brings Yarvis forward and then runs `onClick`, which should take the user to
 * whatever the notification is about. Best-effort: any failure (e.g.
 * permission denied) is swallowed so callers don't have to guard.
 */
export async function notify(title: string, body: string, onClick?: () => void): Promise<void> {
  try {
    if (inTauri()) await notifyInDesktopApp(title, body, onClick);
    else notifyInBrowser(title, body, onClick);
  } catch {
    // ignore — notifications are a nicety, not a requirement
  }
}
