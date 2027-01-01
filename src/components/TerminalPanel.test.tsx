import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { createElement, type ReactElement } from "react";
import { createRoot } from "react-dom/client";
import type { PtyGrid, PtyOutput } from "../lib/pty";
import {
  DEFAULT_TERMINAL_FONT_SIZE,
  getTerminalFontSize,
  loadTerminalFontSize,
  setTerminalFontSize,
} from "../lib/terminalFont";
import { resetPtyApi, stubPtyApi } from "../test/ptyApi";
import { renderToHtml, waitFor } from "../test/render";

const encoder = new TextEncoder();
// Terminal queries an app emits: a Primary Device Attributes request (`ESC [ c`)
// and an OSC 11 background-color query (`ESC ] 11 ; ? ESC \`). xterm's parser
// answers each of these — a DA reply of `[?1;2c` and an OSC reply of `]11;rgb:…`
// — which is exactly what the bug leaked into the PTY on reattach.
const QUERY_BYTES = "\x1b[c\x1b]11;?\x1b\\";

// The stubs are set once for the file, so they record into module-scoped state
// that beforeEach resets between tests.
let scrollbackToReturn: number[] = [];
/** Stream offset the stubbed snapshot ends at. Defaults to covering exactly the
 * bytes it carries; set it higher to model a capture the core has trimmed. */
let endOffsetToReturn: number | null = null;
const writes: string[] = [];
/** Session lifecycle calls, in the order the panel made them. */
const sessionCalls: string[] = [];
let resizeCalls = 0;
let ptyOutput: ((chunk: PtyOutput) => void) | null = null;
let ptyExit: (() => void) | null = null;
let ptyGrid: ((grid: PtyGrid) => void) | null = null;
/** Runs inside the attachPty stub, standing in for output the reader thread
 * captured after the snapshot was cloned but before the frontend flushed. */
let emitDuringAttach: (() => void) | null = null;
/** Holds the attach back, with the callback that reports a lost connection. */
let holdAttach: ((onProblem?: (problem: string | null) => void) => Promise<void>) | null = null;

stubPtyApi({
  attachPty: async (_id, _cols, _rows, _cwd, onProblem) => {
    sessionCalls.push("attach");
    await holdAttach?.(onProblem);
    emitDuringAttach?.();
    return {
      scrollback: scrollbackToReturn,
      endOffset: endOffsetToReturn ?? scrollbackToReturn.length,
    };
  },
  writePty: async (_id: string, data: string) => {
    writes.push(data);
  },
  resizePty: async () => {
    resizeCalls += 1;
  },
  killPty: async () => {
    sessionCalls.push("kill");
  },
  onPtyOutput: async (_id: string, cb: (chunk: PtyOutput) => void) => {
    ptyOutput = cb;
    return () => {};
  },
  onPtyGrid: (_id: string, cb: (grid: PtyGrid) => void) => {
    ptyGrid = cb;
    return () => {};
  },
  onPtyExit: async (_id: string, cb: () => void) => {
    ptyExit = cb;
    return () => {};
  },
});
afterAll(resetPtyApi);

const { default: TerminalPanel } = await import("./TerminalPanel");

/** Mounts and lets effects/async settle, but stays mounted so a test can drive
 * live PTY output or read what xterm rendered. `renderToHtml` unmounts before it
 * returns, which the reattach-then-input test below cannot use. */
async function mountSettled(
  element: ReactElement,
  settleMs = 120,
): Promise<{ host: HTMLElement; screen: () => string; unmount: () => void }> {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  root.render(element);
  await new Promise((resolve) => setTimeout(resolve, settleMs));
  return {
    host,
    // xterm renders its rows into the DOM, so the text on screen is what the
    // user would see — the symptom these tests are about.
    screen: () => host.textContent ?? "",
    unmount: () => {
      root.unmount();
      host.remove();
    },
  };
}

beforeEach(() => {
  scrollbackToReturn = [];
  endOffsetToReturn = null;
  writes.length = 0;
  sessionCalls.length = 0;
  resizeCalls = 0;
  ptyOutput = null;
  ptyExit = null;
  ptyGrid = null;
  emitDuringAttach = null;
  holdAttach = null;
});

describe("TerminalPanel text size", () => {
  const shrink = (target: EventTarget) => {
    const event = new KeyboardEvent("keydown", {
      key: "–",
      code: "Minus",
      ctrlKey: true,
      altKey: true,
      bubbles: true,
      cancelable: true,
    });
    // happy-dom reports AltGr whenever Alt is held, and AltGr is left to typing.
    event.getModifierState = () => false;
    target.dispatchEvent(event);
  };

  /** Two terminals laid out `width` wide; happy-dom reports 0 for everything. */
  async function withTwoTerminals(
    width: number,
    run: (mounted: { host: HTMLElement; screen: () => string }) => void,
  ) {
    const real = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth");
    Object.defineProperty(HTMLElement.prototype, "clientWidth", {
      configurable: true,
      get: () => width,
    });
    const mounted = await mountSettled(
      createElement(
        "div",
        null,
        createElement(TerminalPanel, { sessionId: "tab:a", takesFocus: false }),
        createElement(TerminalPanel, { sessionId: "tab:b", takesFocus: false }),
      ),
    );
    try {
      run(mounted);
    } finally {
      mounted.unmount();
      loadTerminalFontSize(null);
      if (real) Object.defineProperty(HTMLElement.prototype, "clientWidth", real);
      else Reflect.deleteProperty(HTMLElement.prototype, "clientWidth");
    }
  }

  it("draws a stored size that loads after the terminal opened", () =>
    withTwoTerminals(600, ({ screen }) => {
      expect(screen()).toContain(`font-size: ${DEFAULT_TERMINAL_FONT_SIZE}px`);
      loadTerminalFontSize(12);
      expect(screen()).toContain("font-size: 12px");
      expect(screen()).not.toContain(`font-size: ${DEFAULT_TERMINAL_FONT_SIZE}px`);
    }));

  it("steps once per press when no terminal has focus", () =>
    withTwoTerminals(600, () => {
      shrink(document.body);
      expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE - 1);
    }));

  it("steps once per press from a focused terminal", () =>
    withTwoTerminals(600, ({ host }) => {
      shrink(host.querySelector("textarea") as HTMLTextAreaElement);
      expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE - 1);
    }));

  it("leaves the chord alone while every terminal is hidden", () =>
    withTwoTerminals(0, () => {
      shrink(document.body);
      expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE);
    }));
});

describe("TerminalPanel scrollback replay", () => {
  it("does not leak xterm's query replies into the PTY during replay", async () => {
    scrollbackToReturn = Array.from(encoder.encode(`hi\r\n${QUERY_BYTES}`));

    await renderToHtml(createElement(TerminalPanel, { sessionId: "tab:replay" }));

    // resizePty runs immediately after the replay, confirming the attach path
    // actually executed and parsed the scrollback (rather than the mock silently
    // doing nothing).
    expect(resizeCalls).toBeGreaterThan(0);

    // The replay must not send the app's stale query answers back to the shell.
    const sent = writes.join("");
    expect(sent).not.toContain("[?1;2c");
    expect(sent).not.toContain("]11;rgb");
  });

  it("re-opens the gate so live query replies still reach the PTY after replay", async () => {
    scrollbackToReturn = Array.from(encoder.encode(`hi\r\n${QUERY_BYTES}`));

    const { unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:reopen" }),
    );
    try {
      // Replay has settled; drop any replay-era writes so the assertion below
      // only sees what the *live* query produces.
      writes.length = 0;
      expect(ptyOutput).not.toBeNull();

      // The app re-queries after reattach; that arrives as live output, and its
      // reply must be forwarded — proving the gate did not stay shut and swallow
      // real terminal traffic (which would silently drop all subsequent input).
      ptyOutput?.({
        offset: scrollbackToReturn.length,
        bytes: encoder.encode("\x1b[c"),
      });
      await new Promise((resolve) => setTimeout(resolve, 20));

      expect(writes.join("")).toContain("[?1;2c");
    } finally {
      unmount();
    }
  });

  it("forwards the initial command on a fresh spawn without gating", async () => {
    scrollbackToReturn = []; // empty scrollback => fresh shell, not a reattach

    await renderToHtml(
      createElement(TerminalPanel, { sessionId: "tab:fresh", initialCommand: "echo hello" }),
    );

    // A fresh spawn is never gated, so the one-shot command reaches the PTY.
    expect(writes.join("")).toContain("echo hello\r");
  });
});

describe("TerminalPanel restart", () => {
  it("kills the session, attaches a fresh one and runs the initial command again", async () => {
    const { host, unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:restart", initialCommand: "echo hello" }),
    );
    try {
      host.querySelector<HTMLButtonElement>('button[title^="Kill the shell"]')?.click();
      await new Promise((resolve) => setTimeout(resolve, 120));

      expect(sessionCalls).toEqual(["attach", "kill", "attach"]);
      expect(writes.filter((w) => w === "echo hello\r")).toHaveLength(2);
      expect(host.querySelectorAll(".xterm")).toHaveLength(1);
    } finally {
      unmount();
    }
  });

  it("clears the exited label when restarting a shell that has exited", async () => {
    const { host, unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:exited" }),
    );
    try {
      const exitedLabel = () =>
        Array.from(host.querySelectorAll("span")).find((s) => s.textContent === "exited");
      ptyExit?.();
      await new Promise((resolve) => setTimeout(resolve, 20));
      expect(exitedLabel()).toBeDefined();

      host.querySelector<HTMLButtonElement>('button[title^="Kill the shell"]')?.click();
      await new Promise((resolve) => setTimeout(resolve, 120));

      expect(exitedLabel()).toBeUndefined();
      expect(sessionCalls).toEqual(["attach", "kill", "attach"]);
    } finally {
      unmount();
    }
  });
});

/** Encodes `text` as a snapshot and reports the offset the stream reaches, so a
 * test names the boundary once instead of hardcoding a fixture's byte length. */
function snapshotOf(text: string): number {
  scrollbackToReturn = Array.from(encoder.encode(text));
  return scrollbackToReturn.length;
}

// These assert on what xterm rendered rather than on bytes handed to it: the
// reported symptom is text missing from the screen, and a count of a marker's
// occurrences catches a chunk written twice as readily as one never written.
describe("TerminalPanel splices the snapshot and the live stream", () => {
  it("writes output captured after the snapshot rather than dropping it", async () => {
    const end = snapshotOf("REPLAYED\r\n");
    // Captured after the core cloned the snapshot but before the frontend
    // flushed, so it is in no snapshot and dropping it loses it for good. For an
    // idle Claude Code session this chunk is the repaint of its bottom UI.
    emitDuringAttach = () => ptyOutput?.({ offset: end, bytes: encoder.encode("LIVETAIL") });

    const { screen, unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:after" }),
    );
    try {
      expect(screen()).toContain("REPLAYED");
      expect(screen()).toContain("LIVETAIL");
    } finally {
      unmount();
    }
  });

  it("writes output captured while a fresh shell was spawning", async () => {
    // Same window, other branch: a spawn has no snapshot to replay, and the
    // chunk in flight carries the shell's first prompt.
    snapshotOf("");
    emitDuringAttach = () => ptyOutput?.({ offset: 0, bytes: encoder.encode("FIRSTPROMPT") });

    const { screen, unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:spawning" }),
    );
    try {
      expect(screen()).toContain("FIRSTPROMPT");
    } finally {
      unmount();
    }
  });

  it("skips output the snapshot already captured", async () => {
    // Captured before the snapshot but delivered to the webview after it, so the
    // replay and the chunk carry the same bytes and one of them must be dropped.
    const end = snapshotOf("REPLAYED\r\nDUPED");
    emitDuringAttach = () => ptyOutput?.({ offset: end - 5, bytes: encoder.encode("DUPED") });

    const { screen, unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:dup" }),
    );
    try {
      // Present once, not twice — the replay put it there and the chunk did not.
      expect(screen().match(/DUPED/g)).toHaveLength(1);
    } finally {
      unmount();
    }
  });

  it("skips a chunk inside scrollback the capture already trimmed away", async () => {
    // The capture hit its cap: it holds the tail of a stream that already reached
    // 1000 bytes, so offsets below that are accounted for even though the bytes
    // themselves are gone. Splicing on the byte count instead of the offset would
    // write this chunk again.
    snapshotOf("TRIMMED");
    endOffsetToReturn = 1000;
    emitDuringAttach = () => ptyOutput?.({ offset: 993, bytes: encoder.encode("TRIMMED") });

    const { screen, unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:trimmed" }),
    );
    try {
      expect(screen().match(/TRIMMED/g)).toHaveLength(1);
    } finally {
      unmount();
    }
  });

  it("writes only the tail of a chunk the snapshot partly captured", async () => {
    // The snapshot ends mid-chunk: "HALF" is already in the replay and must be
    // skipped, "TAIL" is new and must be written.
    const end = snapshotOf("REPLAYED\r\nHALF");
    emitDuringAttach = () => ptyOutput?.({ offset: end - 4, bytes: encoder.encode("HALFTAIL") });

    const { screen, unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:partial" }),
    );
    try {
      expect(screen()).toContain("HALFTAIL");
      expect(screen().match(/HALF/g)).toHaveLength(1);
    } finally {
      unmount();
    }
  });
});

describe("TerminalPanel at the server's size", () => {
  const rowCount = (host: HTMLElement) => host.querySelectorAll(".xterm-rows > div").length;
  const teammatePanel = () =>
    createElement(TerminalPanel, {
      sessionId: "ws-teammate:w/1/0",
      embedded: true,
      serverSized: true,
      takesFocus: false,
    });

  it("takes the server's rows, never sends its own, and replaces the screen on a repaint", async () => {
    const end = snapshotOf("BEFORE");
    emitDuringAttach = () => ptyGrid?.({ cols: 60, rows: 12, repaint: false });
    const { host, screen, unmount } = await mountSettled(teammatePanel());
    try {
      await waitFor(() => screen().includes("BEFORE"), "the snapshot");
      await waitFor(() => rowCount(host) === 12, "the server's rows");
      ptyGrid?.({ cols: 60, rows: 14, repaint: false });
      await waitFor(() => rowCount(host) === 14, "the server's new rows");
      expect(screen()).toContain("BEFORE");

      // All at once, so STALE is still queued when the repaint is announced. The
      // offset goes back too, as it can in a stream that starts over.
      ptyOutput?.({ offset: end, bytes: encoder.encode("STALE") });
      ptyGrid?.({ cols: 50, rows: 12, repaint: true });
      ptyOutput?.({ offset: 0, bytes: encoder.encode(`${"x".repeat(51)}AFTER`) });
      await waitFor(() => screen().includes("AFTER"), "the repaint");
      expect(screen()).not.toContain("BEFORE");
      expect(screen()).not.toContain("STALE");
      const firstRow = host.querySelector(".xterm-rows > div")?.textContent;
      expect(firstRow?.trim()).toBe("x".repeat(50));
      expect(resizeCalls).toBe(0);
    } finally {
      unmount();
    }
  });

  it("sends a teammate nothing for scrolling past it, until the user clicks into it", async () => {
    // On the alternate screen, where xterm turns the wheel into arrow keys.
    snapshotOf("\x1b[?1049hPAGER");
    const { host, screen, unmount } = await mountSettled(teammatePanel());
    try {
      await waitFor(() => screen().includes("PAGER"), "the snapshot");
      const scroll = () => {
        const init = { deltaY: 3, deltaMode: 1, bubbles: true, cancelable: true };
        const wheel = new WheelEvent("wheel", init);
        host.querySelector(".xterm")?.dispatchEvent(wheel);
        return wheel;
      };
      // Not cancelled, so the page scrolls instead.
      expect(scroll().defaultPrevented).toBe(false);
      // A query xterm answers by itself, as it does mouse movement.
      ptyOutput?.({ offset: 1_000, bytes: encoder.encode("\x1b[cASKED") });
      await waitFor(() => screen().includes("ASKED"), "the query");
      expect(writes).toEqual([]);
      host.querySelector<HTMLTextAreaElement>("textarea")?.focus();
      expect(scroll().defaultPrevented).toBe(true);
      expect(writes).toEqual(["\x1b[B"]);
    } finally {
      unmount();
    }
  });

  it("scales its text to the width it has, and still sends no size", async () => {
    const real = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth");
    Object.defineProperty(HTMLElement.prototype, "clientWidth", {
      configurable: true,
      get: () => 600,
    });
    const { screen, unmount } = await mountSettled(teammatePanel());
    try {
      await waitFor(() => !!ptyGrid, "the panel");
      ptyGrid?.({ cols: 100, rows: 12, repaint: false });
      await waitFor(() => screen().includes("font-size: 10px"), "text that fits 100 columns");
      setTerminalFontSize(20);
      expect(screen()).toContain("font-size: 10px");
      expect(resizeCalls).toBe(0);
    } finally {
      unmount();
      setTerminalFontSize(DEFAULT_TERMINAL_FONT_SIZE);
      if (real) Object.defineProperty(HTMLElement.prototype, "clientWidth", real);
      else Reflect.deleteProperty(HTMLElement.prototype, "clientWidth");
    }
  });

  it("leaves an ordinary terminal to its own size", async () => {
    const { unmount } = await mountSettled(
      createElement(TerminalPanel, { sessionId: "tab:own-size" }),
    );
    try {
      await waitFor(() => resizeCalls > 0, "its own size to be sent");
      expect(ptyGrid).toBeNull();
    } finally {
      unmount();
    }
  });

  it("says it is trying again until a teammate's terminal can be reached", async () => {
    snapshotOf("HELLO");
    let reach = () => {};
    holdAttach = (onProblem) => {
      onProblem?.("Trying again");
      return new Promise((resolve) => {
        reach = () => {
          onProblem?.(null);
          resolve();
        };
      });
    };
    const { host, screen, unmount } = await mountSettled(teammatePanel());
    try {
      await waitFor(() => !!host.textContent?.includes("Trying again"), "the notice");
      reach();
      await waitFor(() => screen().includes("HELLO"), "the terminal");
      expect(host.textContent).not.toContain("Trying again");
    } finally {
      unmount();
    }
  });
});
