import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import { useEffect, useId, useImperativeHandle, useRef, useState } from "react";
import "@xterm/xterm/css/xterm.css";
import { currentChordStyle } from "../lib/chords";
import { TERMINAL_THEMES } from "../lib/palette";
import {
  attachPty,
  killPty,
  onPtyExit,
  onPtyGrid,
  onPtyOutput,
  type PtyOutput,
  resizePty,
  writePty,
} from "../lib/pty";
import {
  fontSizeToFit,
  getTerminalFontSize,
  onTerminalFontSize,
  resolveFontSizeKey,
  stepTerminalFontSize,
  TERMINAL_FONT_FAMILY,
} from "../lib/terminalFont";
import { resolveTerminalKey } from "../lib/terminalKeys";
import { getColorTheme, onColorTheme } from "../lib/theme";

/** Handle exposed via `panelRef` so a parent (e.g. TerminalTabs) can move keyboard focus into the xterm. */
export interface TerminalPanelHandle {
  focus: () => void;
}

/** Coalesce ResizeObserver bursts (a window/panel drag fires at frame rate). */
const RESIZE_DEBOUNCE_MS = 80;

/** `ESC c`. Also ends an escape sequence that a dropped connection cut in half,
 * which `Terminal.reset()` leaves open. */
const FULL_RESET = new Uint8Array([0x1b, 0x63]);

/**
 * A live shell rendered with xterm.js, backed by a persistent PTY in the Rust
 * core (`lib/pty.ts`). The session is keyed by `sessionId` and survives this
 * component unmounting (tab switch, Omni layout change): on mount we reattach
 * and replay the captured scrollback rather than spawning a new shell.
 *
 * `sessionId` is namespaced by source — `tab:` for the standalone tab, `omni:`
 * for an Omni widget, `auto:` for the fallback below — so ids chosen
 * independently by different surfaces can never collide on one shell. It should
 * be stable for a given terminal. When absent (the Omni model omitted it), we
 * fall back to a per-instance id so terminals never share a shell; such a
 * session resets only if Omni itself unmounts.
 */
export default function TerminalPanel({
  sessionId,
  cwd,
  initialCommand,
  embedded,
  serverSized = false,
  onFocusRequested,
  onExit,
  takesFocus = true,
  panelRef,
}: {
  sessionId?: string;
  /** Working directory for a freshly spawned shell (ignored on reattach). */
  cwd?: string;
  /** Command to run once when the shell is first spawned (not on reattach). */
  initialCommand?: string;
  /** When true, omit the per-instance chrome (restart button, exit badge) so a
   * parent surface like TerminalTabs can own the controls. */
  embedded?: boolean;
  /** The server decides this session's columns and rows, so the text scales to
   * the space there is and the panel is as tall as its rows. */
  serverSized?: boolean;
  /** Fires when the terminal gains keyboard focus (via click or programmatic
   * focus) — used by TerminalTabs to track which pane the user is in. */
  onFocusRequested?: () => void;
  /** Fires when the session's process ends while this terminal is attached. */
  onExit?: () => void;
  /** Whether the terminal takes keyboard focus when it mounts. */
  takesFocus?: boolean;
  /** Imperative handle (see {@link TerminalPanelHandle}). */
  panelRef?: React.Ref<TerminalPanelHandle>;
}) {
  const autoId = useId();
  const id = sessionId ?? `auto:${autoId}`;
  const containerRef = useRef<HTMLDivElement | null>(null);
  const termRef = useRef<Terminal | null>(null);
  useImperativeHandle(panelRef, () => ({
    focus: () => termRef.current?.focus(),
  }));
  // Latest focus callback without re-running the attach effect.
  const onFocusRef = useRef(onFocusRequested);
  onFocusRef.current = onFocusRequested;
  const onExitRef = useRef(onExit);
  onExitRef.current = onExit;
  const takesFocusRef = useRef(takesFocus);
  takesFocusRef.current = takesFocus;
  // cwd/initialCommand only apply at first spawn; refs let the attach effect read
  // them without re-running when they change.
  const cwdRef = useRef(cwd);
  cwdRef.current = cwd;
  const initialCommandRef = useRef(initialCommand);
  initialCommandRef.current = initialCommand;
  const [exited, setExited] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Bumped by the restart control to tear down and re-attach a fresh session.
  const [generation, setGeneration] = useState(0);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `generation` is unread, but a bump must re-run the effect so Restart attaches again
  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    let disposed = false;
    // True only while xterm is parsing the replayed scrollback. Set here so both
    // the onData handler and the attach effect below can see it.
    let replayingScrollback = false;
    const cleanups: Array<() => void> = [];

    const term = new Terminal({
      cursorBlink: true,
      fontFamily: TERMINAL_FONT_FAMILY,
      fontSize: getTerminalFontSize(),
      theme: TERMINAL_THEMES[getColorTheme()],
    });
    termRef.current = term;
    const fit = new FitAddon();
    term.loadAddon(fit);
    const fitToContainer = () => {
      if (!serverSized) fit.fit();
      // Zero while the container is hidden or not laid out yet.
      else if (container.clientWidth > 0) {
        term.options.fontSize = fontSizeToFit(container.clientWidth, term.cols);
      }
    };
    term.open(container);
    // xterm turns scrolling and mouse movement into input for some programs. A
    // server-sized panel sits in a page the user scrolls past, so only one with
    // keyboard focus may send any.
    const passedOver = () => serverSized && document.activeElement !== term.textarea;
    term.attachCustomKeyEventHandler((e) => {
      const step = resolveFontSizeKey(e, currentChordStyle());
      if (step) {
        e.preventDefault();
        if (e.type === "keydown") stepTerminalFontSize(step);
        return false;
      }
      const action = resolveTerminalKey(e);
      if (action.passToXterm) return true;
      // xterm doesn't cancel an event a custom handler rejects, so the browser
      // would insert a line break into the hidden textarea and fire keypress.
      e.preventDefault();
      if (action.write) void writePty(id, action.write);
      return false;
    });
    // The size chords also work while a terminal is on screen without keyboard
    // focus. `defaultPrevented` keeps it to one step per press, however many
    // terminals are showing and whether or not one of them has focus.
    const stepWithoutFocus = (e: KeyboardEvent) => {
      if (e.defaultPrevented || container.clientWidth === 0) return;
      const step = resolveFontSizeKey(e, currentChordStyle());
      if (!step) return;
      e.preventDefault();
      stepTerminalFontSize(step);
    };
    window.addEventListener("keydown", stepWithoutFocus);
    cleanups.push(() => window.removeEventListener("keydown", stepWithoutFocus));
    const focusSub = term.textarea
      ? (() => {
          const ta = term.textarea;
          const handler = () => onFocusRef.current?.();
          ta?.addEventListener("focus", handler);
          return () => ta?.removeEventListener("focus", handler);
        })()
      : null;
    if (focusSub) cleanups.push(focusSub);
    try {
      fitToContainer();
    } catch {
      // The container can be zero-sized on first paint; the ResizeObserver
      // below fits it once it has dimensions.
    }

    const dataSub = term.onData((data) => {
      // While replaying captured scrollback, xterm answers the app's original
      // terminal queries (see the reattach path below). Those replies are stale
      // and must not reach the PTY, so drop everything for the replay's duration.
      if (replayingScrollback || passedOver()) return;
      void writePty(id, data);
    });
    cleanups.push(() => dataSub.dispose());
    const leaveWheelToPage = (e: WheelEvent) => {
      if (passedOver()) e.stopPropagation();
    };
    container.addEventListener("wheel", leaveWheelToPage, { capture: true });
    cleanups.push(() =>
      container.removeEventListener("wheel", leaveWheelToPage, { capture: true }),
    );

    void (async () => {
      try {
        // Subscribe before attaching so output emitted between shell spawn and
        // listener registration is buffered rather than lost. Buffering is what
        // makes the splice below possible: the offset to write from is only known
        // once the snapshot arrives, and writing a chunk before then would advance
        // the cursor past bytes the replay is about to cover.
        let ready = false;
        const pending: PtyOutput[] = [];
        // Stream offset this terminal has been fed up to, exclusive. Chunks are
        // written from here on, so bytes the snapshot accounts for are never
        // written twice and bytes captured after it was taken are never dropped.
        // Dropping one loses it for good: for an idle Claude Code session the
        // chunk in that window is the repaint of its input box and status line,
        // which then stay blank until something else redraws them.
        let writtenEndOffset = 0;
        const writeNewBytes = ({ offset, bytes }: PtyOutput) => {
          const end = offset + bytes.length;
          if (end <= writtenEndOffset) return;
          // Negative when the chunk starts past what we have (a dropped event),
          // where writing the whole chunk beats writing nothing.
          term.write(bytes.subarray(Math.max(writtenEndOffset - offset, 0)));
          writtenEndOffset = end;
        };
        if (serverSized) {
          cleanups.push(
            onPtyGrid(id, ({ cols, rows, repaint }) => {
              if (repaint) writtenEndOffset = 0;
              // Through the write queue, so output already in it is drawn first,
              // at its own size.
              term.write(repaint ? FULL_RESET : "", () => {
                if (disposed) return;
                term.resize(cols, rows);
                fitToContainer();
              });
            }),
          );
        }
        const unOutput = await onPtyOutput(id, (chunk) => {
          if (ready) writeNewBytes(chunk);
          else pending.push(chunk);
        });
        const unExit = await onPtyExit(id, () => {
          setExited(true);
          term.writeln("\r\n\x1b[2m[process exited]\x1b[0m");
          onExitRef.current?.();
        });
        if (disposed) {
          unOutput();
          unExit();
          return;
        }
        cleanups.push(unOutput, unExit);

        const { scrollback, endOffset } = await attachPty(
          id,
          term.cols,
          term.rows,
          cwdRef.current,
          serverSized ? setError : undefined,
        );
        if (disposed) return;
        // Synchronous from here, so no buffered event can interleave. A shell
        // that has produced nothing is one this attach just spawned. `endOffset`
        // does not answer that — a session replacing a dead one under the same id
        // carries the dead one's offsets forward, so it starts above zero.
        const fresh = scrollback.length === 0;
        if (!fresh) {
          // Replaying the snapshot re-feeds the app's original terminal queries
          // (Device Attributes, DECRQM, OSC color) to xterm's parser, which
          // answers each one via onData. Those queries were already answered
          // during the live session, so gate onData until the parser drains the
          // replay — otherwise the stale replies leak into the PTY as stray
          // input (e.g. `[?1;2c]11;rgb:...`), the garbage seen on reattach.
          replayingScrollback = true;
          term.write(new Uint8Array(scrollback), () => {
            replayingScrollback = false;
          });
        }
        writtenEndOffset = endOffset;
        for (const chunk of pending) writeNewBytes(chunk);
        pending.length = 0;
        ready = true;
        if (!serverSized) void resizePty(id, term.cols, term.rows);
        // Run the one-shot command only on a fresh spawn so a tab switch
        // (reattach) doesn't re-run it.
        const initialCommand = initialCommandRef.current;
        if (fresh && initialCommand) void writePty(id, `${initialCommand}\r`);
      } catch (e) {
        if (!disposed) setError(e instanceof Error ? e.message : String(e));
      }
    })();

    let resizeTimer: ReturnType<typeof setTimeout> | undefined;
    let lastCols = term.cols;
    let lastRows = term.rows;
    const refit = () => {
      try {
        fitToContainer();
        if (serverSized) return;
        // Only notify the PTY when the grid actually changed.
        if (term.cols !== lastCols || term.rows !== lastRows) {
          lastCols = term.cols;
          lastRows = term.rows;
          void resizePty(id, term.cols, term.rows);
        }
      } catch {
        // Ignore transient sizing errors during layout changes.
      }
    };
    const observer = new ResizeObserver(() => {
      if (resizeTimer) clearTimeout(resizeTimer);
      resizeTimer = setTimeout(refit, RESIZE_DEBOUNCE_MS);
    });
    observer.observe(container);
    cleanups.push(() => {
      if (resizeTimer) clearTimeout(resizeTimer);
      observer.disconnect();
    });
    cleanups.push(
      onColorTheme(() => {
        term.options.theme = TERMINAL_THEMES[getColorTheme()];
      }),
    );
    // A new size changes how many cells fit, so the PTY is told the new grid
    // the same way a container resize would. A server-sized panel only scales its
    // text again, with the new size as its limit.
    cleanups.push(
      onTerminalFontSize((size) => {
        term.options.fontSize = size;
        refit();
      }),
    );

    if (takesFocusRef.current) term.focus();

    return () => {
      disposed = true;
      for (const cleanup of cleanups) cleanup();
      termRef.current = null;
      term.dispose();
      // The PTY session is intentionally left running so it survives unmount;
      // it is ended only by the restart control or app exit.
    };
  }, [id, generation, serverSized]);

  const restart = () => {
    void killPty(id).finally(() => {
      setExited(false);
      setError(null);
      setGeneration((g) => g + 1);
    });
  };

  return (
    <div className="flex h-full min-h-0 w-full flex-col bg-zinc-950">
      {!embedded && (
        <div className="flex shrink-0 items-center justify-end gap-2 px-2 py-1">
          {exited && <span className="text-xs text-zinc-500">exited</span>}
          <button
            type="button"
            onClick={restart}
            title="Kill the shell and start a fresh session"
            className="rounded border border-zinc-700 px-2 py-0.5 text-xs text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
          >
            Restart
          </button>
        </div>
      )}
      {error && <p className="px-2 pb-1 text-xs text-red-400">{error}</p>}
      {embedded && exited && <p className="px-2 py-0.5 text-xs text-zinc-500">[process exited]</p>}
      <div
        ref={containerRef}
        className={serverSized ? "overflow-x-auto" : "min-h-0 flex-1 overflow-hidden px-2 pb-2"}
      />
    </div>
  );
}
