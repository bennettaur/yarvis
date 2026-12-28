// The page side of the Android terminal. It only ever sees terminal bytes:
// the socket and the device token stay in Kotlin, which feeds output in through
// `window.yarvis` and hears keystrokes and sizes back through `YarvisBridge`.
(() => {
  const bridge = window.YarvisBridge;
  const params = new URLSearchParams(location.search);
  const DEFAULT_FONT = 12;
  const clampFont = (n) => Math.min(32, Math.max(6, Number(n) || DEFAULT_FONT));
  // The server decides the columns and rows, so the text scales to fit them.
  const serverSized = params.get("serverSized") === "1";
  let chosenFont = clampFont(params.get("fontSize"));

  const term = new Terminal({
    fontFamily: "monospace",
    fontSize: chosenFont,
    cursorBlink: true,
    scrollback: 5000,
    theme: { background: "#1e1e1e" },
    // OSC 8 links would otherwise confirm() and window.open(), and this page has nowhere to go.
    linkHandler: { activate() {} },
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  const container = document.getElementById("terminal");
  term.open(container);

  // Keep Android keyboards from composing whole words before xterm sees them.
  const textarea = container.querySelector("textarea");
  if (textarea) {
    for (const [name, value] of [
      ["autocomplete", "off"],
      ["autocorrect", "off"],
      ["autocapitalize", "off"],
      ["spellcheck", "false"],
    ]) {
      textarea.setAttribute(name, value);
    }
  }

  term.onData((data) => bridge.onData(data));
  term.onBinary((data) => bridge.onBinary(data));
  term.onResize(({ cols, rows }) => bridge.onResize(cols, rows));

  let appCursor = false;
  const reportModes = () => {
    const now = term.modes.applicationCursorKeysMode;
    if (now !== appCursor) {
      appCursor = now;
      bridge.onModes(now);
    }
  };

  // How wide a cell is at size 1.
  const cellWidth = (() => {
    const ctx = document.createElement("canvas").getContext("2d");
    if (!ctx) return 0.6;
    ctx.font = "100px monospace";
    return ctx.measureText("W").width / 100;
  })();

  // Fits the columns to the width, then adds what the user chose over the default. Larger
  // text than fits is dragged sideways.
  const scaleText = () => {
    const fitted = Math.floor((container.clientWidth / (term.cols * cellWidth)) * 10) / 10;
    term.options.fontSize = clampFont(
      clampFont(Math.min(DEFAULT_FONT, fitted)) + chosenFont - DEFAULT_FONT,
    );
    // The prompt is at the bottom, and the keyboard can leave too little room for every row.
    container.scrollTop = container.scrollHeight;
  };

  const refit = () => {
    if (container.clientWidth === 0 || container.clientHeight === 0) return;
    if (serverSized) scaleText();
    else fit.fit();
  };
  new ResizeObserver(refit).observe(container);
  window.addEventListener("resize", refit);

  // Touch scrolling is done here, in one place. xterm bundles VS Code's gesture
  // handler, which listens on the document and scrolls too; two scrollers on one
  // drag fight and leave the rows half redrawn. So touches stop at the container.
  const cellHeight = () =>
    term.element.querySelector(".xterm-rows")?.firstElementChild?.offsetHeight || 16;

  // Lines in the scrollback, or, for a full-screen app with none (vim, less,
  // htop), wheel events, which xterm turns into mouse reports or arrow keys.
  const scrollBy = (lines) => {
    if (term.buffer.active.type === "normal") {
      term.scrollLines(lines);
    } else {
      const target = term.element.querySelector(".xterm-screen") || term.element;
      for (let i = 0; i < Math.abs(lines); i++) {
        target.dispatchEvent(
          new WheelEvent("wheel", {
            deltaY: Math.sign(lines) * cellHeight(),
            deltaMode: 0,
            bubbles: true,
            cancelable: true,
          }),
        );
      }
    }
  };

  let touchX = 0;
  let touchY = null;
  let moved = false;
  let leftover = 0; // Pixels dragged that don't yet make a whole line.
  let velocity = 0; // Pixels a millisecond, positive when dragging up.
  let lastMove = 0;
  let fling = 0;

  const stopFling = () => {
    if (fling) cancelAnimationFrame(fling);
    fling = 0;
  };

  const scrollPixels = (dy) => {
    if (serverSized) {
      // Rows cut off by the screen come into view first, then the scrollback.
      const before = container.scrollTop;
      container.scrollTop += dy;
      dy -= container.scrollTop - before;
    }
    leftover += dy;
    const lines = Math.trunc(leftover / cellHeight());
    if (lines !== 0) {
      leftover -= lines * cellHeight();
      scrollBy(lines);
    }
  };

  const listen = (type, handler) =>
    container.addEventListener(
      type,
      (e) => {
        e.stopPropagation();
        handler(e);
      },
      { capture: true, passive: false },
    );

  listen("touchstart", (e) => {
    stopFling();
    if (e.touches.length !== 1) return;
    touchX = e.touches[0].clientX;
    touchY = e.touches[0].clientY;
    moved = false;
    leftover = 0;
    velocity = 0;
    lastMove = e.timeStamp;
  });
  listen("touchmove", (e) => {
    e.preventDefault();
    if (touchY === null || e.touches.length !== 1) return;
    const y = e.touches[0].clientY;
    const dy = touchY - y;
    const dx = serverSized ? touchX - e.touches[0].clientX : 0;
    if (!moved && Math.abs(dy) < 8 && Math.abs(dx) < 8) return; // A tap that wobbled.
    moved = true;
    touchX = e.touches[0].clientX;
    container.scrollLeft += dx;
    const dt = Math.max(1, e.timeStamp - lastMove);
    velocity = 0.8 * (dy / dt) + 0.2 * velocity;
    lastMove = e.timeStamp;
    touchY = y;
    scrollPixels(dy);
  });
  listen("touchend", (e) => {
    if (touchY !== null && !moved) {
      term.focus();
      bridge.onTap();
    } else if (moved && e.timeStamp - lastMove < 100 && Math.abs(velocity) > 0.3) {
      // Keep going after a quick swipe, slowing to a stop.
      let last = performance.now();
      const step = (now) => {
        const dt = now - last;
        last = now;
        scrollPixels(velocity * dt);
        velocity *= 0.995 ** dt;
        fling = Math.abs(velocity) > 0.05 ? requestAnimationFrame(step) : 0;
      };
      fling = requestAnimationFrame(step);
    }
    touchY = null;
  });
  listen("touchcancel", () => {
    touchY = null;
  });

  const decode = (b64) => {
    const raw = atob(b64);
    const bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    return bytes;
  };

  window.yarvis = {
    write(b64) {
      term.write(decode(b64), reportModes);
    },
    // `ESC c` through the write queue: output already in it is drawn first, and an escape
    // sequence that a dropped connection cut in half ends here rather than eating what follows.
    reset() {
      term.write("\x1bc", reportModes);
    },
    // Through the write queue, so output already in it is drawn first, at its own size.
    resize(cols, rows) {
      term.write("", () => {
        term.resize(cols, rows);
        refit();
      });
    },
    setFontSize(size) {
      chosenFont = clampFont(size);
      if (!serverSized) term.options.fontSize = chosenFont;
      refit();
    },
    focus() {
      term.focus();
    },
  };

  refit();
  bridge.onResize(term.cols, term.rows);
  bridge.onReady();
})();
