import { afterEach, expect, it } from "bun:test";
import { mountForInteraction, waitFor } from "../test/render";
import { useAttentionBarOpen } from "./useAttentionBarOpen";

let bar: ReturnType<typeof useAttentionBarOpen>;
function Probe() {
  bar = useAttentionBarOpen();
  return null;
}

let unmount: (() => void) | undefined;
afterEach(() => {
  unmount?.();
  localStorage.removeItem("yarvis.attention.barOpen");
});

it("starts collapsed and remembers the user's choice", async () => {
  ({ unmount } = await mountForInteraction(<Probe />, 0));
  expect(bar[0]).toBe(false);
  bar[1](true);
  await waitFor(() => bar[0], "the bar to open");
  unmount();

  ({ unmount } = await mountForInteraction(<Probe />, 0));
  expect(bar[0]).toBe(true);
});
