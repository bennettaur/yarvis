import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, waitFor } from "../test/render";
import { useArmed } from "./useArmed";

function Probe({ id, ms }: { id: string | null; ms: number }) {
  return createElement("output", { "data-id": id ?? "" }, String(useArmed(id, ms)));
}

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
});

async function mount(id: string | null, ms: number) {
  const view = await mountForInteraction(createElement(Probe, { id, ms }), 0);
  unmount = view.unmount;
  await waitFor(() => view.host.textContent !== "", "the first render");
  return {
    armed: () => view.host.textContent === "true",
    async show(next: string | null) {
      view.rerender(createElement(Probe, { id: next, ms }));
      const shown = () => view.host.querySelector("output")?.getAttribute("data-id");
      await waitFor(() => shown() === (next ?? ""), "the new key to render");
    },
  };
}

describe("useArmed", () => {
  it("arms only after the delay", async () => {
    const started = Date.now();
    const probe = await mount("a", 100);
    expect(probe.armed()).toBe(false);
    await waitFor(probe.armed, "arming");
    expect(Date.now() - started).toBeGreaterThanOrEqual(100);
  });

  it("arms at once with no delay, and never with no key", async () => {
    const probe = await mount("a", 0);
    expect(probe.armed()).toBe(true);
    await probe.show(null);
    await waitFor(() => !probe.armed(), "disarming");
  });

  it("waits again for a new key, and for one that comes back", async () => {
    const probe = await mount("a", 100);
    await waitFor(probe.armed, "arming");

    await probe.show("b");
    await waitFor(() => !probe.armed(), "disarming on a new key");
    await waitFor(probe.armed, "arming the new key");

    await probe.show(null);
    await probe.show("b");
    await waitFor(() => !probe.armed(), "disarming a returning key");
    await waitFor(probe.armed, "arming it again");
  });
});
