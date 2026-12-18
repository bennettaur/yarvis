import { afterEach, describe, expect, it } from "bun:test";
import { waitFor } from "../test/render";
import { pollWhileVisible } from "./pollWhileVisible";

const hiddenDescriptor = Object.getOwnPropertyDescriptor(document, "hidden");

function setHidden(hidden: boolean): void {
  Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
  document.dispatchEvent(new Event("visibilitychange"));
}

let stop: (() => void) | null = null;

afterEach(() => {
  stop?.();
  stop = null;
  if (hiddenDescriptor) Object.defineProperty(document, "hidden", hiddenDescriptor);
  else delete (document as { hidden?: boolean }).hidden;
});

describe("pollWhileVisible", () => {
  it("runs at once and again after each interval", async () => {
    let runs = 0;
    stop = pollWhileVisible(async () => {
      runs++;
    }, 5);
    expect(runs).toBe(1);
    await waitFor(() => runs >= 3, "two more runs");
  });

  it("waits one interval first when not immediate", async () => {
    let runs = 0;
    stop = pollWhileVisible(
      async () => {
        runs++;
      },
      5,
      { immediate: false },
    );
    expect(runs).toBe(0);
    await waitFor(() => runs >= 1, "the first run");
  });

  it("resumes when the page is shown after a run ended while hidden", async () => {
    let runs = 0;
    let finished = 0;
    stop = pollWhileVisible(async () => {
      runs++;
      // Hidden during a run that a timer started, the case that used to stall.
      if (runs === 3) setHidden(true);
      await Promise.resolve();
      finished++;
    }, 5);
    await waitFor(() => finished === 3, "the run that hides the page to end");
    // Nothing can be waited on to prove no run was scheduled, so give it a few intervals.
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(runs).toBe(3);

    setHidden(false);
    await waitFor(() => runs >= 5, "polling to resume");
  });

  it("doesn't start a second loop when shown during a run", async () => {
    let inFlight = 0;
    let maxInFlight = 0;
    let runs = 0;
    stop = pollWhileVisible(async () => {
      inFlight++;
      maxInFlight = Math.max(maxInFlight, inFlight);
      await new Promise((resolve) => setTimeout(resolve, 10));
      inFlight--;
      runs++;
    }, 5);
    setHidden(true);
    setHidden(false);
    await waitFor(() => runs >= 3, "three runs");
    expect(maxInFlight).toBe(1);
  });

  it("keeps going after a tick throws", async () => {
    let runs = 0;
    stop = pollWhileVisible(async () => {
      runs++;
      throw new Error("server hiccup");
    }, 5);
    await waitFor(() => runs >= 2, "a run after the failure");
  });

  it("stops when told to", async () => {
    let runs = 0;
    const end = pollWhileVisible(async () => {
      runs++;
    }, 5);
    await waitFor(() => runs >= 2, "a scheduled run");
    end();
    const stoppedAt = runs;
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(runs).toBe(stoppedAt);
  });
});
