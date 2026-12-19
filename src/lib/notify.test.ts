import { afterAll, afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import { actAsDesktopApp } from "../test/desktopApp";
import {
  performNotificationAction,
  resetSentNotifications,
  sentNotifications,
} from "../test/notificationPlugin";
import { notify } from "./notify";

describe("notify in the desktop app", () => {
  let leaveDesktopApp: () => void;
  beforeEach(() => {
    leaveDesktopApp = actAsDesktopApp();
    resetSentNotifications();
  });
  afterEach(() => leaveDesktopApp());

  function sentId(): number {
    const sent = sentNotifications();
    const id = sent[sent.length - 1]?.id;
    if (id === undefined) throw new Error("no notification was sent with an id");
    return id;
  }

  it("runs the click handler when its notification is clicked", async () => {
    const onClick = mock(() => {});
    await notify("Fix API", "Waiting for your input", onClick);

    expect(sentNotifications()).toMatchObject([
      { title: "Fix API", body: "Waiting for your input" },
    ]);
    performNotificationAction(sentId());
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it("runs each notification's own handler, once", async () => {
    const first = mock(() => {});
    const second = mock(() => {});
    await notify("One", "", first);
    const firstId = sentId();
    await notify("Two", "", second);

    performNotificationAction(firstId);
    performNotificationAction(firstId);

    expect(first).toHaveBeenCalledTimes(1);
    expect(second).not.toHaveBeenCalled();
  });

  it("ignores an action other than a click on the notification itself", async () => {
    const onClick = mock(() => {});
    await notify("Fix API", "", onClick);

    performNotificationAction(sentId(), "dismiss");

    expect(onClick).not.toHaveBeenCalled();
  });
});

describe("notify in a browser tab", () => {
  const realNotification = globalThis.Notification;
  const realFocus = window.focus;
  let shown: FakeNotification[] = [];

  class FakeNotification {
    static permission: NotificationPermission = "granted";
    onclick: (() => void) | null = null;
    closed = false;
    constructor(
      readonly title: string,
      readonly options: NotificationOptions,
    ) {
      shown.push(this);
    }
    close() {
      this.closed = true;
    }
  }

  beforeEach(() => {
    shown = [];
    FakeNotification.permission = "granted";
    (globalThis as { Notification: unknown }).Notification = FakeNotification;
  });
  afterAll(() => {
    (globalThis as { Notification: unknown }).Notification = realNotification;
    window.focus = realFocus;
  });

  it("brings the tab forward and runs the click handler when clicked", async () => {
    const focus = mock(() => {});
    window.focus = focus;
    const onClick = mock(() => {});
    await notify("Fix API", "Waiting for your input", onClick);

    expect(shown.map((n) => [n.title, n.options.body])).toEqual([
      ["Fix API", "Waiting for your input"],
    ]);
    shown[0].onclick?.();

    expect(focus).toHaveBeenCalledTimes(1);
    expect(onClick).toHaveBeenCalledTimes(1);
    expect(shown[0].closed).toBe(true);
  });

  it("shows nothing without permission", async () => {
    FakeNotification.permission = "default";
    await notify("Fix API", "", () => {});
    expect(shown).toEqual([]);
  });
});
