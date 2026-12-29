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
            // In lines, because xterm slows a pixel distance this small to a third.
            deltaY: Math.sign(lines),
            deltaMode: WheelEvent.DOM_DELTA_LINE,
            bubbles: true,
            cancelable: true,
          }),
        );
      }
    }
  };

  // Selecting. xterm selects with a mouse, so a long press and two handles drive its selection
  // API instead. Offsets count cells from the start of the scrollback, and an end is exclusive.
  const LONG_PRESS_MS = 500;
  const HANDLE_SIZE = 22;
  const HANDLE_REACH = 26; // How far from a handle's middle a finger still grabs it, in pixels.
  const WORD_BREAKS = " ()[]{}<>'\"`,;|";
  const screen = term.element.querySelector(".xterm-screen");
  const handles = {};
  for (const edge of ["start", "end"]) {
    handles[edge] = document.createElement("div");
    handles[edge].className = `handle ${edge}`;
    handles[edge].hidden = true;
    document.body.append(handles[edge]);
  }

  const grid = () => {
    const { left, top, width, height } = screen.getBoundingClientRect();
    return { left, top, cellW: width / term.cols, cellH: height / term.rows };
  };

  const selectedRange = () => {
    const at = term.getSelectionPosition();
    if (!at) return null;
    return {
      start: at.start.y * term.cols + at.start.x,
      end: at.end.y * term.cols + at.end.x,
    };
  };

  // xterm keeps a selection's length when the scrollback drops its first line, so it would slide
  // onto text nobody chose. This marks that line, to end the selection when the line goes.
  let anchor = null;
  const releaseAnchor = () => {
    const marker = anchor;
    anchor = null;
    marker?.dispose();
  };
  const anchorTo = (row) => {
    releaseAnchor();
    const { baseY, cursorY } = term.buffer.active;
    const marker = term.registerMarker(row - baseY - cursorY);
    anchor = marker;
    marker?.onDispose(() => {
      if (anchor !== marker) return;
      anchor = null;
      // Once xterm has moved the selection too. A program that only erased the line leaves it
      // in place, away from the top, and the selection stays.
      queueMicrotask(() => {
        const range = selectedRange();
        if (!range || anchor) return;
        const start = Math.floor(range.start / term.cols);
        if (start === 0) term.clearSelection();
        else anchorTo(start);
      });
    });
  };

  const select = (start, end) => {
    const row = Math.floor(start / term.cols);
    term.select(start % term.cols, row, end - start);
    anchorTo(row);
  };

  // Where an edge of the selection is drawn: the bottom corner of its first or last cell.
  const edgePoint = (edge, range) => {
    const { left, top, cellW, cellH } = grid();
    const cell = edge === "start" ? range.start : range.end - 1;
    const row = Math.floor(cell / term.cols) - term.buffer.active.viewportY;
    const col = (cell % term.cols) + (edge === "start" ? 0 : 1);
    return { x: left + col * cellW, y: top + (row + 1) * cellH };
  };

  let selecting = false;
  const syncSelection = () => {
    const range = selectedRange();
    if (!range && !selecting) return;
    if (!range) releaseAnchor();
    const bounds = container.getBoundingClientRect();
    for (const [edge, handle] of Object.entries(handles)) {
      const at = range && edgePoint(edge, range);
      const inView = at && at.y > bounds.top && at.y - grid().cellH < bounds.bottom;
      handle.hidden = !inView;
      if (!inView) continue;
      const x = edge === "start" ? at.x - HANDLE_SIZE : at.x;
      // Kept on screen, so the handles of the last row and the outer columns can be reached.
      handle.style.left = `${Math.min(Math.max(x, 0), innerWidth - HANDLE_SIZE)}px`;
      handle.style.top = `${Math.min(at.y, innerHeight - HANDLE_SIZE)}px`;
    }
    if (selecting !== (range !== null)) {
      selecting = range !== null;
      bridge.onSelecting(selecting);
    }
  };
  term.onSelectionChange(syncSelection);
  // Output can move the selection with no selection event.
  term.onRender(syncSelection);
  container.addEventListener("scroll", syncSelection);
  // The columns decide what an offset means, and a resize can rewrap every line.
  let selectionCols = term.cols;
  term.onResize(({ cols }) => {
    if (cols !== selectionCols) term.clearSelection();
    selectionCols = cols;
  });

  const wordAt = (cell) => {
    const buffer = term.buffer.active;
    const inWord = (at) => {
      const char = buffer.getLine(Math.floor(at / term.cols))?.getCell(at % term.cols);
      if (!char) return false;
      // The second half of a wide character has no text of its own.
      return (
        char.getWidth() === 0 || (char.getChars() !== "" && !WORD_BREAKS.includes(char.getChars()))
      );
    };
    // A long URL carries on over the lines it wraps onto.
    const joined = (at) => at % term.cols !== 0 || buffer.getLine(at / term.cols)?.isWrapped;
    let start = cell;
    let end = cell + 1;
    if (!inWord(cell)) return { start, end };
    while (start > 0 && joined(start) && inWord(start - 1)) start--;
    while (joined(end) && inWord(end)) end++;
    return { start, end };
  };

  // The edge being dragged, and how far the finger is from it. After a long press the finger is
  // on the text itself, so the letter under it counts, and the edge is null until it leaves the
  // word that was selected.
  let drag = null;
  let finger = null;
  let edgeScroll = 0;

  const endDrag = () => {
    clearInterval(edgeScroll);
    edgeScroll = 0;
    drag = null;
  };

  const moveEdge = () => {
    const range = selectedRange();
    if (!range) return endDrag();
    const { left, top, cellW, cellH } = grid();
    const x = Math.min(Math.max((finger.x - drag.dx - left) / cellW, 0), term.cols);
    const row = Math.min(
      Math.max(Math.floor((finger.y - drag.dy - top) / cellH), 0),
      term.rows - 1,
    );
    const line = (row + term.buffer.active.viewportY) * term.cols;
    const cell = line + Math.min(Math.floor(x), term.cols - 1);
    if (!drag.edge) {
      if (cell >= range.start && cell < range.end) return;
      drag.edge = cell < range.start ? "start" : "end";
    }
    const fixed = drag.edge === "start" ? range.end : range.start;
    const moving = drag.onText ? (cell < fixed ? cell : cell + 1) : line + Math.round(x);
    if (moving === fixed) return;
    drag.edge = moving < fixed ? "start" : "end";
    select(Math.min(moving, fixed), Math.max(moving, fixed));
  };

  // Dragging past the top or bottom scrolls, so a selection can be longer than the screen.
  const scrollAtEdge = () => {
    const { top, bottom } = container.getBoundingClientRect();
    const { cellH } = grid();
    const y = finger.y - drag.dy;
    // A word on the first or last line can be pressed without meaning to scroll.
    if (!drag.edge && y >= top && y <= bottom) return;
    const direction = y < top + cellH / 4 ? -1 : y > bottom - cellH / 4 ? 1 : 0;
    if (direction === 0) return;
    const before = container.scrollTop;
    container.scrollTop += direction * cellH;
    if (container.scrollTop === before) term.scrollLines(direction);
    moveEdge();
  };

  const startDrag = (edge, dx, dy) => {
    drag = { edge, dx, dy, onText: edge === null };
    edgeScroll = setInterval(scrollAtEdge, 50);
  };

  const grabHandle = ({ x, y }) => {
    const range = selectedRange();
    if (!range) return false;
    let nearest = null;
    let distance = HANDLE_REACH;
    for (const [edge, handle] of Object.entries(handles)) {
      if (handle.hidden) continue;
      const { left, top } = handle.getBoundingClientRect();
      const away = Math.hypot(x - left - HANDLE_SIZE / 2, y - top - HANDLE_SIZE / 2);
      if (away < distance) {
        nearest = edge;
        distance = away;
      }
    }
    if (!nearest) return false;
    const at = edgePoint(nearest, range);
    startDrag(nearest, x - at.x, y - (at.y - grid().cellH / 2));
    return true;
  };

  let longPress = 0;
  const selectWord = () => {
    const { left, top, cellW, cellH } = grid();
    const col = Math.floor((finger.x - left) / cellW);
    const row = Math.floor((finger.y - top) / cellH);
    if (col < 0 || col >= term.cols || row < 0 || row >= term.rows) return;
    const { start, end } = wordAt((row + term.buffer.active.viewportY) * term.cols + col);
    select(start, end);
    startDrag(null, 0, 0);
    touchY = null; // From here on it's a drag, never a tap or a scroll.
    bridge.onLongPress();
  };

  let touchX = 0;
  let touchY = null;
  let moved = false;
  let stoppedFling = false;
  let leftover = 0; // Pixels dragged that don't yet make a whole line.
  let recentMoves = []; // How far each recent move went, and when it began.
  let lastMove = 0;
  let fling = 0;

  const VELOCITY_WINDOW_MS = 80; // How far back a swipe's speed is averaged.
  const FLING_SLOWDOWN = 0.998; // The share of its speed a fling keeps each millisecond.

  // Pixels a millisecond, positive when dragging up. Averaged, because a finger often slows for
  // the last move before it lifts.
  const dragVelocity = () => {
    const distance = recentMoves.reduce((sum, move) => sum + move.dy, 0);
    const since = recentMoves[0]?.startedAt ?? lastMove;
    return distance / Math.max(1, lastMove - since);
  };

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

  // A long press would otherwise open the WebView's own selection on xterm's hidden input.
  listen("contextmenu", (e) => e.preventDefault());
  listen("touchstart", (e) => {
    stoppedFling = fling !== 0;
    stopFling();
    clearTimeout(longPress);
    endDrag();
    if (e.touches.length !== 1) {
      touchY = null;
      return;
    }
    finger = { x: e.touches[0].clientX, y: e.touches[0].clientY };
    if (grabHandle(finger)) {
      e.preventDefault();
      touchY = null;
      return;
    }
    longPress = setTimeout(selectWord, LONG_PRESS_MS);
    touchX = e.touches[0].clientX;
    touchY = e.touches[0].clientY;
    moved = false;
    leftover = 0;
    recentMoves = [];
    lastMove = e.timeStamp;
  });
  listen("touchmove", (e) => {
    e.preventDefault();
    if (drag) {
      finger = { x: e.touches[0].clientX, y: e.touches[0].clientY };
      moveEdge();
      return;
    }
    if (touchY === null || e.touches.length !== 1) return;
    const y = e.touches[0].clientY;
    const dy = touchY - y;
    const dx = touchX - e.touches[0].clientX;
    if (!moved && Math.abs(dy) < 8 && Math.abs(dx) < 8) return; // A tap that wobbled.
    moved = true;
    clearTimeout(longPress);
    touchX = e.touches[0].clientX;
    if (serverSized) container.scrollLeft += dx;
    // The newest move always counts, even one that a busy page delivered late.
    recentMoves = recentMoves.filter((move) => e.timeStamp - move.startedAt <= VELOCITY_WINDOW_MS);
    recentMoves.push({ dy, startedAt: lastMove });
    lastMove = e.timeStamp;
    touchY = y;
    scrollPixels(dy);
  });
  listen("touchend", (e) => {
    clearTimeout(longPress);
    if (drag) {
      e.preventDefault();
      endDrag();
    } else if (touchY !== null && !moved && term.hasSelection()) {
      e.preventDefault();
      // A tap that only stops the scrolling keeps it, so you can scroll to the far handle.
      if (!stoppedFling) term.clearSelection();
    } else if (touchY !== null && !moved) {
      term.focus();
      bridge.onTap();
    } else if (moved && e.timeStamp - lastMove < 100 && Math.abs(dragVelocity()) > 0.3) {
      // Keep going after a quick swipe, slowing to a stop.
      let velocity = dragVelocity();
      let last = performance.now();
      const step = (now) => {
        const dt = now - last;
        last = now;
        scrollPixels(velocity * dt);
        velocity *= FLING_SLOWDOWN ** dt;
        fling = Math.abs(velocity) > 0.05 ? requestAnimationFrame(step) : 0;
      };
      fling = requestAnimationFrame(step);
    }
    touchY = null;
  });
  listen("touchcancel", () => {
    clearTimeout(longPress);
    endDrag();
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
    copySelection() {
      // Without the blank rows below the prompt, which would paste as Enter.
      bridge.onCopy(term.getSelection().replace(/\n+$/, ""));
      term.clearSelection();
    },
    selectAll() {
      // No anchor: xterm's own select all always covers whatever the scrollback holds.
      releaseAnchor();
      term.selectAll();
    },
    clearSelection() {
      term.clearSelection();
    },
    paste(b64) {
      // Text copied from a web page can hide control characters. An escape sequence or a Ctrl-C
      // would end the bracketed paste early and run the rest.
      const text = new TextDecoder().decode(decode(b64));
      term.paste(text.replace(/(?![\t\r\n])\p{Cc}/gu, ""));
    },
  };

  refit();
  bridge.onResize(term.cols, term.rows);
  bridge.onReady();
})();
