import { afterEach, expect, it, spyOn } from "bun:test";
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
  expect(bar.open).toBe(false);
  bar.setOpen(true);
  await waitFor(() => bar.open, "the bar to open");
  unmount();

  ({ unmount } = await mountForInteraction(<Probe />, 0));
  expect(bar.open).toBe(true);
});

it("gives way to the page only in a narrow window", async () => {
  const matchMedia = spyOn(window, "matchMedia");
  const narrow = (matches: boolean) =>
    matchMedia.mockImplementation(() => ({ matches }) as MediaQueryList);
  try {
    ({ unmount } = await mountForInteraction(<Probe />, 0));
    bar.setOpen(true);
    await waitFor(() => bar.open, "the bar to open");

    narrow(false);
    bar.collapseIfCoveringPage();
    expect(localStorage.getItem("yarvis.attention.barOpen")).toBe("1");

    narrow(true);
    bar.collapseIfCoveringPage();
    await waitFor(() => !bar.open, "the bar to collapse");
  } finally {
    matchMedia.mockRestore();
  }
});
