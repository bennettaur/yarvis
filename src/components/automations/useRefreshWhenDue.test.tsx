import { afterEach, expect, it, spyOn } from "bun:test";
import { mountForInteraction, waitFor } from "../../test/render";
import { useRefreshWhenDue } from "./useRefreshWhenDue";

const realNow = Date.now;
const realSetTimeout = globalThis.setTimeout;
let ahead = 0;
/** The hook's timers, held here to run by hand instead of waited for. */
let held: { run: () => void; delay: number }[] = [];
const restore: (() => void)[] = [];

afterEach(() => {
  for (const undo of restore.splice(0)) undo();
});

function Probe({ times, refresh }: { times: string[]; refresh: () => void }) {
  useRefreshWhenDue(times, refresh);
  return null;
}

const later = (ms: number) => new Date(Date.now() + ms).toISOString();

it("refreshes when a time passes, and again a minute later once the list has moved on", async () => {
  ahead = 0;
  held = [];
  const now = spyOn(Date, "now").mockImplementation(() => realNow() + ahead);
  const timers = spyOn(globalThis, "setTimeout").mockImplementation(((
    run: () => void,
    delay = 0,
  ) => {
    if (delay < 10_000) return realSetTimeout(run, delay);
    held.push({ run, delay });
    return 0;
  }) as typeof setTimeout);
  restore.push(
    () => now.mockRestore(),
    () => timers.mockRestore(),
  );

  let refreshes = 0;
  const day = 24 * 60 * 60_000;
  // The list read again already shows tomorrow's run, so only the follow-up is left.
  const refresh = () => {
    refreshes += 1;
    view.rerender(<Probe times={[later(day)]} refresh={refresh} />);
  };
  const view = await mountForInteraction(<Probe times={[later(600_000)]} refresh={refresh} />);
  restore.push(view.unmount);
  await waitFor(() => held.length === 1, "the first timer");

  ahead += 600_000;
  held[0]?.run();
  expect(refreshes).toBe(1);
  await waitFor(() => held.length === 2, "the follow-up");
  expect(held[1]?.delay).toBeLessThanOrEqual(60_000);

  ahead += 60_000;
  held[1]?.run();
  expect(refreshes).toBe(2);
  await waitFor(() => held.length === 3, "the next run's timer");
  expect(held[2]?.delay).toBeGreaterThan(60_000);
});
