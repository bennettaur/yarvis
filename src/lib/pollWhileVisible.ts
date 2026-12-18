/**
 * Runs `tick` repeatedly, `intervalMs` after each run finishes, so a slow run
 * never overlaps the next. Pauses while the page is hidden, so a backgrounded
 * app isn't hitting the server, and runs at once when it is shown again.
 *
 * `tick` reports its own errors; one that throws is ignored and the loop goes
 * on. With `immediate: false` the first run waits one interval, for a caller
 * whose data is already on screen. Returns a function that stops the loop.
 */
export function pollWhileVisible(
  tick: () => Promise<void>,
  intervalMs: number,
  { immediate = true }: { immediate?: boolean } = {},
): () => void {
  let live = true;
  let running = false;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const run = async () => {
    // Cleared before the run, so one that ends while hidden leaves nothing
    // scheduled and the page being shown again restarts the loop.
    timer = null;
    running = true;
    try {
      await tick();
    } catch {
      // The tick owns its error handling; a throw must not end the loop.
    } finally {
      running = false;
    }
    if (live && !document.hidden) timer = setTimeout(run, intervalMs);
  };

  const onVisibility = () => {
    if (live && !document.hidden && timer === null && !running) void run();
  };

  if (immediate) void run();
  else timer = setTimeout(run, intervalMs);
  document.addEventListener("visibilitychange", onVisibility);

  return () => {
    live = false;
    if (timer !== null) clearTimeout(timer);
    document.removeEventListener("visibilitychange", onVisibility);
  };
}
