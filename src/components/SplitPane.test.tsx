import { describe, expect, it } from "bun:test";
import { createElement as h, useEffect } from "react";
import { renderToHtml } from "../test/render";
import SplitPane, { usePersistedBoolean, usePersistedRatio } from "./SplitPane";

interface ProbeProps<T> {
  storageKey: string;
  initial: T;
  /** Saved once mounted, when given. */
  next?: T;
  onValue: (value: T) => void;
}

function RatioProbe({ storageKey, initial, next, onValue }: ProbeProps<number>) {
  const [ratio, setRatio] = usePersistedRatio(storageKey, initial);
  onValue(ratio);
  useEffect(() => {
    if (next !== undefined) setRatio(next);
  }, [next, setRatio]);
  return null;
}

function FlagProbe({ storageKey, initial, next, onValue }: ProbeProps<boolean>) {
  const [flag, setFlag] = usePersistedBoolean(storageKey, initial);
  onValue(flag);
  useEffect(() => {
    if (next !== undefined) setFlag(next);
  }, [next, setFlag]);
  return null;
}

describe("SplitPane", () => {
  it("renders both panes and a draggable divider", async () => {
    const html = await renderToHtml(
      h(SplitPane, {
        orientation: "horizontal",
        ratio: 0.6,
        onRatioChange: () => {},
        first: h("div", null, "left pane"),
        second: h("div", null, "right pane"),
      }),
    );
    expect(html).toContain("left pane");
    expect(html).toContain("right pane");
    expect(html).toContain("cursor-col-resize");
  });

  it("fills the container with the first pane, and no divider, when there is no second", async () => {
    const html = await renderToHtml(
      h(SplitPane, {
        orientation: "horizontal",
        ratio: 0.3,
        onRatioChange: () => {},
        first: h("div", null, "only pane"),
        second: null,
      }),
    );
    expect(html).toContain("only pane");
    expect(html).toContain("flex-basis: 100%");
    expect(html).not.toContain("cursor-col-resize");
  });

  it("sizes the first pane from the ratio", async () => {
    const html = await renderToHtml(
      h(SplitPane, {
        orientation: "horizontal",
        ratio: 0.3,
        onRatioChange: () => {},
        first: h("div", null, "a"),
        second: h("div", null, "b"),
      }),
    );
    expect(html).toContain("flex-basis: 30%");
  });

  it("clamps an out-of-range ratio to the min bound", async () => {
    const html = await renderToHtml(
      h(SplitPane, {
        orientation: "vertical",
        ratio: 2,
        onRatioChange: () => {},
        minRatio: 0.2,
        first: h("div", null, "a"),
        second: h("div", null, "b"),
      }),
    );
    // ratio 2 clamps to 1 - minRatio = 0.8.
    expect(html).toContain("flex-basis: 80%");
    expect(html).toContain("cursor-row-resize");
  });
});

describe("usePersistedRatio", () => {
  it("falls back to the initial value when nothing is stored", async () => {
    localStorage.removeItem("test.ratio.a");
    let seen = -1;
    const onValue = (ratio: number) => {
      seen = ratio;
    };
    await renderToHtml(h(RatioProbe, { storageKey: "test.ratio.a", initial: 0.42, onValue }));
    expect(seen).toBe(0.42);
  });

  it("reads a previously stored value and persists updates", async () => {
    localStorage.setItem("test.ratio.b", "0.25");
    let seen = -1;
    const onValue = (ratio: number) => {
      seen = ratio;
    };
    await renderToHtml(
      h(RatioProbe, { storageKey: "test.ratio.b", initial: 0.5, next: 0.75, onValue }),
    );
    expect(seen).toBe(0.75);
    expect(localStorage.getItem("test.ratio.b")).toBe("0.75");
  });
});

describe("usePersistedBoolean", () => {
  it("falls back to the initial value when nothing is stored", async () => {
    localStorage.removeItem("test.flag.a");
    let seen = false;
    const onValue = (flag: boolean) => {
      seen = flag;
    };
    await renderToHtml(h(FlagProbe, { storageKey: "test.flag.a", initial: true, onValue }));
    expect(seen).toBe(true);
  });

  it("reads a stored '1'/'0' and persists updates", async () => {
    localStorage.setItem("test.flag.b", "0");
    let seen = false;
    const onValue = (flag: boolean) => {
      seen = flag;
    };
    await renderToHtml(
      h(FlagProbe, { storageKey: "test.flag.b", initial: true, next: true, onValue }),
    );
    expect(seen).toBe(true);
    expect(localStorage.getItem("test.flag.b")).toBe("1");
  });
});
