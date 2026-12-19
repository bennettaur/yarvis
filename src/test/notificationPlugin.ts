import type { ActionPerformed, Options } from "@tauri-apps/plugin-notification";

/**
 * The stub `setup.ts` installs for `@tauri-apps/plugin-notification`. It
 * records what was sent and lets a test click a notification, so a suite can
 * check what the click does without a real notification server.
 */

let sent: Options[] = [];
const actionListeners = new Set<(event: ActionPerformed) => void>();

export const notificationPlugin = {
  isPermissionGranted: async () => true,
  requestPermission: async () => "granted",
  sendNotification: (options: Options) => {
    sent.push(options);
  },
  onAction: async (cb: (event: ActionPerformed) => void) => {
    actionListeners.add(cb);
    return { unregister: async () => void actionListeners.delete(cb) };
  },
};

/** The notifications sent since the last {@link resetSentNotifications}. */
export const sentNotifications = (): Options[] => sent;

/** Call from a `beforeEach` so one test's notifications aren't read by the next. */
export const resetSentNotifications = (): void => {
  sent = [];
};

/** Reports an action on the notification sent with `id`, as the plugin would. */
export function performNotificationAction(id: number, actionId = "tap"): void {
  const event = { actionId, inputValue: null, notification: { id } } as ActionPerformed;
  for (const listener of actionListeners) listener(event);
}
