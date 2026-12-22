import { afterAll, beforeEach, describe, expect, it, mock } from "bun:test";
import { createElement } from "react";
import type { Alarm } from "../lib/alarms";
import { resetAlarms, stubAlarmsApi } from "../test/alarmFixture";
import { mountForInteraction, renderToHtml, waitFor } from "../test/render";

/**
 * Verifies the takeover's meeting affordance: a "Join meeting" button appears
 * only when the alarm carries a meet link, and clicking it both opens the link
 * and ends the alarm (acknowledge). Also covers the queue hint that tells the
 * user other alarms are waiting behind this one (issue #201).
 */

const opened: string[] = [];
const acknowledged: string[] = [];
let sidecarDown = false;

mock.module("@tauri-apps/plugin-opener", () => ({
  openUrl: async (url: string) => {
    opened.push(url);
  },
}));

stubAlarmsApi({
  acknowledgeAlarm: async (id: string) => {
    if (sidecarDown) throw new Error("sidecar unreachable");
    acknowledged.push(id);
    return { ...baseAlarm, id, status: "acknowledged" };
  },
});
afterAll(resetAlarms);

const AlarmOverlay = (await import("./AlarmOverlay")).default;

const baseAlarm: Alarm = {
  id: "a1",
  label: "Meeting: Standup",
  fireAtMs: Date.now(),
  sound: true,
  meetLink: null,
  status: "fired",
};

describe("AlarmOverlay", () => {
  beforeEach(() => {
    opened.length = 0;
    acknowledged.length = 0;
    sidecarDown = false;
  });

  it("shows a Join meeting button for meeting alarms", async () => {
    const html = await renderToHtml(
      createElement(AlarmOverlay, {
        alarm: { ...baseAlarm, meetLink: "https://meet.google.com/abc" },
        remaining: 0,
        armingMs: 0,
      }),
    );
    expect(html).toContain("Join meeting");
  });

  it("omits the Join meeting button when there is no meet link", async () => {
    const html = await renderToHtml(
      createElement(AlarmOverlay, { alarm: baseAlarm, remaining: 0 }),
    );
    expect(html).not.toContain("Join meeting");
  });

  it("says how many alarms are waiting behind this one", async () => {
    const html = await renderToHtml(
      createElement(AlarmOverlay, { alarm: baseAlarm, remaining: 2 }),
    );
    expect(html).toContain("2 more alarms waiting behind this one");
  });

  it("says nothing about a queue when this is the only alarm", async () => {
    const html = await renderToHtml(
      createElement(AlarmOverlay, { alarm: baseAlarm, remaining: 0 }),
    );
    expect(html).not.toContain("waiting behind");
  });

  it("opens the link and ends the alarm when Join meeting is clicked", async () => {
    // Mounted live rather than via renderToHtml: the click needs a real handle
    // to dispatch on, which a static HTML string can't give.
    const { host, unmount } = await mountForInteraction(
      createElement(AlarmOverlay, {
        alarm: { ...baseAlarm, meetLink: "https://meet.google.com/abc" },
        remaining: 0,
        armingMs: 0,
      }),
      50,
    );

    const joinButton = Array.from(host.querySelectorAll("button")).find(
      (b) => b.textContent === "Join meeting",
    );
    expect(joinButton).toBeDefined();
    joinButton?.click();
    await new Promise((resolve) => setTimeout(resolve, 50));

    expect(opened).toEqual(["https://meet.google.com/abc"]);
    expect(acknowledged).toEqual(["a1"]);

    unmount();
  });

  it("ignores clicks until armed, with focus on the alarm rather than a button", async () => {
    const { host, unmount } = await mountForInteraction(
      createElement(AlarmOverlay, { alarm: baseAlarm, remaining: 0, armingMs: 1_000 }),
      0,
    );
    const button = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === "Acknowledge");
    await waitFor(() => button() !== undefined, "the takeover");
    await waitFor(() => document.activeElement?.getAttribute("role") === "alertdialog", "focus");
    button()?.click();
    await waitFor(() => button()?.disabled === false, "arming");
    expect(acknowledged).toEqual([]);

    button()?.click();
    await waitFor(() => acknowledged.length === 1, "the acknowledgement");
    unmount();
  });

  it("says so when the choice couldn't be recorded", async () => {
    sidecarDown = true;
    const { host, unmount } = await mountForInteraction(
      createElement(AlarmOverlay, { alarm: baseAlarm, remaining: 0, armingMs: 0 }),
      50,
    );

    Array.from(host.querySelectorAll("button"))
      .find((b) => b.textContent === "Acknowledge")
      ?.click();
    await new Promise((resolve) => setTimeout(resolve, 50));

    expect(host.querySelector('[role="alert"]')?.textContent).toContain("Couldn't reach Yarvis");

    unmount();
  });
});
