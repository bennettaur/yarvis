import { afterAll, afterEach, beforeAll, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, waitFor } from "../../../test/render";
import GrowingTextarea from "./GrowingTextarea";

const LINE = 16;
const original = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "scrollHeight");
let laidOut = true;

// happy-dom has no layout, so stand in a height of one row per line of text.
beforeAll(() => {
  Object.defineProperty(HTMLTextAreaElement.prototype, "scrollHeight", {
    configurable: true,
    get(this: HTMLTextAreaElement) {
      return laidOut ? this.value.split("\n").length * LINE : 0;
    },
  });
});

let unmount = () => {};
afterEach(() => {
  unmount();
  laidOut = true;
});

afterAll(() => {
  if (original) Object.defineProperty(HTMLTextAreaElement.prototype, "scrollHeight", original);
  else Reflect.deleteProperty(HTMLTextAreaElement.prototype, "scrollHeight");
});

const box = (value: string) =>
  createElement(GrowingTextarea, { "aria-label": "Comment", value, onChange: () => {} });

async function mount(value: string) {
  const mounted = await mountForInteraction(box(value));
  unmount = mounted.unmount;
  return {
    field: mounted.host.querySelector("textarea") as HTMLTextAreaElement,
    rerender: (next: string) => mounted.rerender(box(next)),
  };
}

describe("GrowingTextarea", () => {
  it("measures again once it is shown or its width changes", async () => {
    const real = globalThis.ResizeObserver;
    let resized = () => {};
    globalThis.ResizeObserver = class {
      constructor(callback: ResizeObserverCallback) {
        resized = () => callback([], this);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    };
    try {
      laidOut = false;
      const { field } = await mount("a\nb\nc");
      laidOut = true;
      Object.defineProperty(field, "offsetWidth", { configurable: true, value: 300 });
      resized();
      expect(field.style.height).toBe(`${3 * LINE}px`);
    } finally {
      globalThis.ResizeObserver = real;
    }
  });

  it("is as tall as its text, and follows it as it changes", async () => {
    const { field, rerender } = await mount("a\nb\nc\nd\ne\nf\ng\nh");
    expect(field.style.height).toBe(`${8 * LINE}px`);

    rerender("a\nb");
    await waitFor(() => field.style.height === `${2 * LINE}px`, "the shorter box");
  });

  it("is left to its rows where there is no layout to measure", async () => {
    laidOut = false;
    const { field } = await mount("a\nb");
    expect(field.style.height).toBe("auto");
  });
});
