import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import BootGate from "./BootGate";

let failHealthCheck: (() => void) | undefined;
let healthCheckFailed: Promise<void> = Promise.resolve();
/** Answers in order for the next checks; once empty, checks stay pending. */
let scripted: Array<{ ready: boolean; phase?: "error" | "migrating" | "ready"; error?: string }> =
  [];
stubSidecarApi({
  // A check that stays pending until the test fails it.
  getHealth: () => {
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

  it("checks again on Retry after a failed start", async () => {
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
  });
});
