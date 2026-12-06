import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import BootGate from "./BootGate";

let failHealthCheck: (() => void) | undefined;
let healthCheckFailed: Promise<void> = Promise.resolve();
/** Answers in order for the next checks; once empty, checks stay pending. */
let scripted: Array<{ ready: boolean; phase?: "error" | "migrating" | "ready"; error?: string }> =
  [];
/** Health checks asked for so far, and when each retry request came among them. */
let healthChecks = 0;
let retriesAfterCheck: number[] = [];
let retryFails = false;
stubSidecarApi({
  retryStartup: () => {
    retriesAfterCheck.push(healthChecks);
    return retryFails ? Promise.reject(new Error("offline")) : Promise.resolve();
  },
  // A check that stays pending until the test fails it.
  getHealth: () => {
    healthChecks += 1;
    const next = scripted.shift();
    if (next) return Promise.resolve({ status: "ok", service: "yarvis", uptimeMs: 1, ...next });
    const check = new Promise<never>((_, reject) => {
      failHealthCheck = () => reject(new Error("the server isn't running right now"));
    });
    healthCheckFailed = check.catch(() => {});
    return check;
  },
});
afterAll(resetSidecarApi);

let unmount: (() => void) | undefined;
afterEach(() => {
  unmount?.();
  unmount = undefined;
  scripted = [];
  healthChecks = 0;
  retriesAfterCheck = [];
  retryFails = false;
});

describe("BootGate", () => {
  it("stays out of the way after Continue anyway, though the server is still down", async () => {
    const mounted = await mountForInteraction(
      <BootGate slowAfterMs={10}>
        <p>the app</p>
      </BootGate>,
    );
    unmount = mounted.unmount;
    const continueAnyway = () =>
      [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === "Continue anyway");
    await waitFor(() => continueAnyway() !== undefined, "Continue anyway");
    continueAnyway()?.click();
    await waitFor(() => mounted.host.textContent === "the app", "the app");

    // The check that was running when the user clicked fails afterwards.
    failHealthCheck?.();
    await healthCheckFailed;
    await new Promise((r) => setTimeout(r, 0));
    expect(mounted.host.textContent).toBe("the app");
  });

  it("asks the server to migrate again on Retry after a failed start, then checks", async () => {
    scripted = [
      { ready: false, phase: "error", error: "couldn't set up the app's tables" },
      { ready: true },
    ];
    const mounted = await mountForInteraction(
      <BootGate>
        <p>the app</p>
      </BootGate>,
    );
    unmount = mounted.unmount;
    const retry = () =>
      [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === "Retry");
    await waitFor(() => retry() !== undefined, "Retry");
    expect(mounted.host.textContent).toContain("couldn't set up the app's tables");

    retry()?.click();
    await waitFor(() => mounted.host.textContent === "the app", "the app");
    // One retry request, sent after the failed check and before the next one.
    expect(retriesAfterCheck).toEqual([1]);
    expect(healthChecks).toBe(2);
  });

  it("still checks again when the retry request itself fails", async () => {
    retryFails = true;
    scripted = [
      { ready: false, phase: "error", error: "couldn't set up the app's tables" },
      { ready: false, phase: "error", error: "still broken" },
    ];
    const mounted = await mountForInteraction(
      <BootGate>
        <p>the app</p>
      </BootGate>,
    );
    unmount = mounted.unmount;
    const retry = () =>
      [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === "Retry");
    await waitFor(() => retry() !== undefined, "Retry");

    retry()?.click();
    await waitFor(
      () => mounted.host.textContent?.includes("still broken") ?? false,
      "the new error",
    );
    expect(retriesAfterCheck).toEqual([1]);
  });
});
