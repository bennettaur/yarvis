import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { waitFor } from "../test/render";
import { useThrottledText } from "./useThrottledText";

const last = (list: string[]) => list[list.length - 1];

let unmount = () => {};
afterEach(() => unmount());

function Probe({ text, seen }: { text: string; seen: string[] }) {
  const shown = useThrottledText(text);
  if (last(seen) !== shown) seen.push(shown);
  return null;
}

function mount() {
  const seen: string[] = [];
  const root = createRoot(document.createElement("div"));
  unmount = () => root.unmount();
  /** Renders with its effects run before returning. */
  const push = (text: string) => flushSync(() => root.render(createElement(Probe, { text, seen })));
  return { seen, push };
}

describe("useThrottledText", () => {
  it("passes a growing reply on in steps, ending with all of it", async () => {
    const { seen, push } = mount();
    push("");
    let text = "";
    for (let i = 0; i < 50; i++) {
      text += "x";
      push(text);
    }
    await waitFor(() => last(seen) === text, "the whole reply");
    expect(seen.length).toBeLessThan(10);
    expect(seen[1]).toBe("x");
  });

  it("passes cleared and replaced text on at once", () => {
    const { seen, push } = mount();
    push("first");
    push("first reply");
    push("");
    expect(last(seen)).toBe("");
    push("next");
    expect(last(seen)).toBe("next");
    push("other chat");
    expect(last(seen)).toBe("other chat");
  });

  it("paces the reply after a cleared one from its first words", () => {
    const { seen, push } = mount();
    push("a");
    push("a reply");
    push("");
    push("n");
    push("ne");
    expect(seen).not.toContain("a reply");
    expect(last(seen)).toBe("n");
  });
});
