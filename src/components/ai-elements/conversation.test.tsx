import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mountForInteraction, waitFor } from "../../test/render";
import { Conversation, ConversationContent, ConversationScrollButton } from "./conversation";

let cleanup: (() => void) | null = null;
afterEach(() => {
  cleanup?.();
  cleanup = null;
});

const SCROLL_BUTTON = 'button[aria-label="Scroll to the newest message"]';

/**
 * happy-dom has no layout, so the scroll pane is given a height of 100px, a
 * thread 1000px tall inside it, and a scrollTop that holds whatever is set.
 */
function giveLayout(pane: HTMLElement, startAt = 900, startHeight = 1000) {
  const thread = pane.querySelector("p");
  const content = pane.querySelector<HTMLElement>('[role="log"]');
  if (!thread || !content) throw new Error("no thread");
  let scrollTop = startAt;
  let height = startHeight;
  let hidden = false;
  Object.defineProperty(pane, "scrollHeight", { get: () => (hidden ? 0 : height) });
  Object.defineProperty(pane, "clientHeight", { get: () => (hidden ? 0 : 100) });
  Object.defineProperty(pane, "scrollTop", {
    get: () => (hidden ? 0 : scrollTop),
    set: (value: number) => {
      if (!hidden) scrollTop = value;
    },
  });
  thread.getBoundingClientRect = () =>
    hidden ? new DOMRect() : new DOMRect(0, -scrollTop, 100, height);
  return {
    scrollTo: (to: number) => {
      scrollTop = to;
      pane.dispatchEvent(new Event("scroll"));
    },
    grow: (to: number) => {
      height = to;
      observer.resized(content);
    },
    hide: () => {
      // The content's own padding (`p-4`, top and bottom) still counts while the
      // pane is hidden, so the scroller sees content below the fold.
      content.style.paddingBottom = "32px";
      hidden = true;
      observer.resized(pane, content);
    },
    show: () => {
      content.style.paddingBottom = "";
      hidden = false;
      observer.resized(pane, content);
    },
  };
}

/**
 * Stands in for the browser's ResizeObserver, which happy-dom never fires, so a
 * test can say which elements changed size. Only what observes one of them runs.
 */
function captureResizeObserver() {
  const real = globalThis.ResizeObserver;
  const observers = new Map<ResizeObserverCallback, Set<Element>>();
  globalThis.ResizeObserver = class {
    private targets = new Set<Element>();
    constructor(callback: ResizeObserverCallback) {
      observers.set(callback, this.targets);
    }
    observe(target: Element) {
      this.targets.add(target);
    }
    unobserve(target: Element) {
      this.targets.delete(target);
    }
    disconnect() {
      this.targets.clear();
    }
  } as unknown as typeof ResizeObserver;
  return {
    resized: (...elements: Element[]) => {
      for (const [callback, targets] of observers) {
        if (elements.some((element) => targets.has(element))) callback([], {} as ResizeObserver);
      }
    },
    restore: () => {
      globalThis.ResizeObserver = real;
    },
  };
}

let observer: ReturnType<typeof captureResizeObserver>;
beforeEach(() => {
  observer = captureResizeObserver();
});
afterEach(() => observer.restore());

async function mountThread() {
  const mounted = await mountForInteraction(
    <Conversation>
      <ConversationContent>
        <p>a long thread</p>
      </ConversationContent>
      <ConversationScrollButton />
    </Conversation>,
  );
  cleanup = mounted.unmount;
  const pane = mounted.host.querySelector<HTMLElement>('[data-slot="message-scroller-viewport"]');
  const button = mounted.host.querySelector<HTMLButtonElement>(SCROLL_BUTTON);
  if (!pane || !button) throw new Error("no scroll pane or button");
  return { pane, button };
}

/** The button stays mounted, so it is on offer only when it can be used. */
const isOffered = (button: HTMLButtonElement) =>
  !button.hasAttribute("inert") && button.dataset.active === "true";

/** A resize is handled on the next frame, so two frames later it has been. */
const nextFrames = () =>
  new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));

describe("Conversation", () => {
  it("opens a saved thread at its newest message without easing down to it", async () => {
    const { pane } = await mountThread();
    giveLayout(pane, 0);
    const scrolls: ScrollToOptions[] = [];
    const scrollTo = pane.scrollTo.bind(pane);
    pane.scrollTo = ((options: ScrollToOptions) => {
      scrolls.push(options);
      scrollTo(options);
    }) as typeof pane.scrollTo;

    observer.resized(pane);
    await waitFor(() => pane.scrollTop === 900, "the pane to open at the newest message");
    expect(scrolls).toEqual([{ top: 900, behavior: "auto" }]);
  });

  it("offers a jump to the newest message only after the user scrolls up", async () => {
    const { pane, button } = await mountThread();
    expect(isOffered(button)).toBe(false);

    const { scrollTo } = giveLayout(pane);
    // The scroller only lets go on a scroll upward from the last position it
    // saw, so it first has to see the pane at the bottom.
    scrollTo(900);
    await nextFrames();
    expect(isOffered(button)).toBe(false);
    scrollTo(300);
    await waitFor(() => isOffered(button), "the scroll button");

    button.click();
    await waitFor(() => !isOffered(button), "the button to go");
    await waitFor(() => pane.scrollTop === 900, "the pane to reach the newest message");
  });

  it.each([
    ["a wheel down", [new WheelEvent("wheel", { deltaY: 200, bubbles: true })]],
    ["a sideways wheel", [new WheelEvent("wheel", { deltaX: 40, bubbles: true })]],
    ["the End key", [new KeyboardEvent("keydown", { key: "End", bubbles: true })]],
    ["Space", [new KeyboardEvent("keydown", { key: " ", bubbles: true })]],
  ])("keeps following the reply after %s at the newest message", async (_name, events) => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    for (const event of events) pane.dispatchEvent(event);

    grow(1400);
    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
  });

  it.each(["touchend", "touchcancel"])(
    "keeps following when new text arrives during a touch that ends in %s",
    async (end) => {
      const { pane } = await mountThread();
      const { scrollTo, grow } = giveLayout(pane);
      scrollTo(900);
      pane.dispatchEvent(new Event("touchstart", { bubbles: true }));
      pane.dispatchEvent(new Event("touchmove", { bubbles: true }));
      grow(1400);
      await nextFrames();
      pane.dispatchEvent(new Event(end, { bubbles: true }));

      await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
    },
  );

  it("follows again after a touch drags the thread down to the newest message", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    scrollTo(300);
    pane.dispatchEvent(new Event("touchstart", { bubbles: true }));
    pane.dispatchEvent(new Event("touchmove", { bubbles: true }));
    scrollTo(900);
    pane.dispatchEvent(new Event("touchmove", { bubbles: true }));
    pane.dispatchEvent(new Event("touchend", { bubbles: true }));

    grow(1400);
    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
  });

  it("keeps following when the thread gets shorter during a touch", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    pane.dispatchEvent(new Event("touchmove", { bubbles: true }));
    grow(800);
    scrollTo(700);
    pane.dispatchEvent(new Event("touchmove", { bubbles: true }));
    pane.dispatchEvent(new Event("touchend", { bubbles: true }));

    grow(1400);
    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
  });

  it("stays where a touch dragged the thread up to, after new text moved it down", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    pane.dispatchEvent(new Event("touchstart", { bubbles: true }));
    grow(1400);
    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
    pane.dispatchEvent(new Event("touchmove", { bubbles: true }));
    scrollTo(1000);
    pane.dispatchEvent(new Event("touchend", { bubbles: true }));

    grow(1800);
    await nextFrames();
    expect(pane.scrollTop).toBe(1000);
  });

  it("stays where the user is reading on a tap partway up the thread", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    scrollTo(300);
    pane.dispatchEvent(new Event("touchstart", { bubbles: true }));
    pane.dispatchEvent(new Event("touchend", { bubbles: true }));

    grow(1400);
    await nextFrames();
    expect(pane.scrollTop).toBe(300);
  });

  it("has screen readers announce text added to a reply", async () => {
    const { pane } = await mountThread();
    const log = pane.querySelector('[role="log"]');
    expect(log?.getAttribute("aria-relevant")).toBe("additions text");
  });

  it.each([
    ["a wheel up", new WheelEvent("wheel", { deltaY: -200, bubbles: true })],
    ["Page Up", new KeyboardEvent("keydown", { key: "PageUp", bubbles: true })],
    ["Arrow Up", new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true })],
    ["Home", new KeyboardEvent("keydown", { key: "Home", bubbles: true })],
    ["Shift+Space", new KeyboardEvent("keydown", { key: " ", shiftKey: true, bubbles: true })],
  ])("lets go on %s, before the thread has moved", async (_name, event) => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    pane.dispatchEvent(event);

    grow(1400);
    await nextFrames();
    expect(pane.scrollTop).toBe(900);
  });

  it("keeps following after a wheel up on a thread that fits its pane", async () => {
    const { pane } = await mountThread();
    const { grow } = giveLayout(pane, 0, 100);
    pane.dispatchEvent(new WheelEvent("wheel", { deltaY: -200, bubbles: true }));

    grow(1400);
    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
  });

  it("keeps following after a wheel on a thread that got short enough to fit its pane", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    scrollTo(0);
    grow(100);
    await nextFrames();
    pane.dispatchEvent(new WheelEvent("wheel", { deltaY: 200, bubbles: true }));

    grow(1400);
    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
  });

  it("keeps following when a wheel down lands before the pane catches up with new text", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    grow(1400);
    pane.dispatchEvent(new WheelEvent("wheel", { deltaY: 1, bubbles: true }));

    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
  });

  it("keeps following when a wheel up scrolls a box inside the thread", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    const box = pane.querySelector("p");
    if (!box) throw new Error("no box");
    box.scrollTop = 50;
    box.dispatchEvent(new WheelEvent("wheel", { deltaY: -200, bubbles: true }));

    grow(1400);
    await waitFor(() => pane.scrollTop === 1300, "the pane to follow the reply");
  });

  it("lets go on a wheel up over a box that is already at its top", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    const wheel = new WheelEvent("wheel", { deltaY: -200, bubbles: true });
    pane.querySelector("p")?.dispatchEvent(wheel);

    grow(1400);
    await nextFrames();
    expect(pane.scrollTop).toBe(900);
  });

  it("shows the newest message when a reply grew while the thread was hidden", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow, hide, show } = giveLayout(pane);
    scrollTo(900);
    hide();
    await nextFrames();
    pane.dispatchEvent(new Event("scroll"));
    grow(1400);
    await nextFrames();

    show();
    await waitFor(() => pane.scrollTop === 1300, "the pane to show the newest message");
    grow(1800);
    await waitFor(() => pane.scrollTop === 1700, "the pane to follow the reply");
  });

  it("keeps the user's place in a thread that was hidden while scrolled up", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow, hide, show } = giveLayout(pane);
    scrollTo(900);
    scrollTo(300);
    hide();
    await nextFrames();
    grow(1400);
    show();
    await nextFrames();
    expect(pane.scrollTop).toBe(300);
  });

  it("stays where the user is reading on a wheel down partway up the thread", async () => {
    const { pane } = await mountThread();
    const { scrollTo, grow } = giveLayout(pane);
    scrollTo(900);
    scrollTo(300);
    pane.dispatchEvent(new WheelEvent("wheel", { deltaY: 20, bubbles: true }));

    grow(1400);
    await nextFrames();
    expect(pane.scrollTop).toBe(300);
  });
});
