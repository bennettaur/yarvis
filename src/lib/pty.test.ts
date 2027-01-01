import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { resetCore, stubCore } from "../test/coreApi";
import { fakeSockets, installFakeSockets } from "../test/fakeSocket";
import { realPty } from "../test/ptyApi";
import { waitFor } from "../test/render";
import type { core as coreCall } from "./core";
import type { PtyOutput } from "./pty";
import { saveDeviceToken, signOut } from "./server";

const { attachPty, onPtyExit, onPtyGrid, onPtyOutput, resizePty, startReviewShell, writePty } =
  realPty;

let restore: () => void;
beforeAll(() => {
  restore = installFakeSockets();
  saveDeviceToken("tok-pty");
});
afterAll(() => {
  resetCore();
  signOut();
  restore();
});

const text = (chunk: PtyOutput) => new TextDecoder().decode(chunk.bytes);

describe("the PTY socket client", () => {
  it("attaches with the size and folder, then streams, takes input and reports exit", async () => {
    const output: PtyOutput[] = [];
    let exited = false;
    const unOutput = await onPtyOutput("tab:1", (c) => output.push(c));
    const unExit = await onPtyExit("tab:1", () => {
      exited = true;
    });

    const before = fakeSockets().length;
    const attached = attachPty("tab:1", 100, 30, "/work");
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    const socket = fakeSockets()[before];
    if (!socket) throw new Error("no socket");
    expect(socket.url).toBe("ws://yarvis.test/api/pty/tab%3A1");
    socket.open();
    expect(socket.sent[0]).toEqual({
      type: "auth",
      token: "tok-pty",
      cols: 100,
      rows: 30,
      cwd: "/work",
    });

    socket.sendJson({
      type: "attached",
      mode: "snapshot",
      startOffset: 5,
      endOffset: 10,
      exit: null,
    });
    socket.sendOutput(5, "hello");
    const snapshot = await attached;
    expect(new TextDecoder().decode(new Uint8Array(snapshot.scrollback))).toBe("hello");
    expect(snapshot.endOffset).toBe(10);

    socket.sendOutput(10, " world");
    expect(output.map((c) => [c.offset, text(c)])).toEqual([[10, " world"]]);

    await writePty("tab:1", "ls\r");
    await resizePty("tab:1", 120, 40);
    expect(socket.sent.slice(1)).toEqual([
      { type: "input", data: "ls\r" },
      { type: "resize", cols: 120, rows: 40 },
    ]);

    socket.sendJson({ type: "exit", code: 0 });
    expect(exited).toBe(true);
    unOutput();
    unExit();
    expect(socket.readyState).toBe(3);
  });

  it("reports the server's size, and when the output starts over", async () => {
    const seen: unknown[] = [];
    const unGrid = onPtyGrid("ws-teammate:w/1/0", (grid) => seen.push(grid));
    const unOutput = await onPtyOutput("ws-teammate:w/1/0", (c) => seen.push(text(c)));
    const before = fakeSockets().length;
    const attached = attachPty("ws-teammate:w/1/0", 80, 24);
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    const socket = fakeSockets()[before];
    if (!socket) throw new Error("no socket");
    socket.open();
    const header = { mode: "snapshot", startOffset: 0, endOffset: 2, exit: null, rows: 30 };
    socket.sendJson({ ...header, type: "attached", cols: 99 });
    socket.sendOutput(0, "hi");
    await attached;
    socket.sendJson({ type: "size", cols: 120, rows: 40, owner: null });
    socket.sendJson({ ...header, type: "resync", startOffset: 50, endOffset: 53, cols: 120 });
    socket.sendOutput(50, "new");
    expect(seen).toEqual([
      { cols: 99, rows: 30, repaint: false },
      { cols: 120, rows: 40, repaint: false },
      { cols: 120, rows: 30, repaint: true },
      "new",
    ]);

    seen.length = 0;
    socket.serverClose(1006);
    await waitFor(() => fakeSockets().length === before + 2, "the reconnect", 3_000);
    const second = fakeSockets()[before + 1];
    second?.sendJson({ ...header, type: "attached", mode: "resume", cols: 120 });
    second?.sendJson({ ...header, type: "attached", cols: 120 });
    expect(seen).toEqual([
      { cols: 120, rows: 30, repaint: false },
      { cols: 120, rows: 30, repaint: true },
    ]);
    unGrid();
    unOutput();
  });

  it("tries a teammate's first attach again, unless the server refused it", async () => {
    const unOutput = await onPtyOutput("ws-teammate:w/1/1", () => {});
    const before = fakeSockets().length;
    const attached = attachPty("ws-teammate:w/1/1", 80, 24);
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    fakeSockets()[before]?.serverClose(1011);
    await waitFor(() => fakeSockets().length === before + 2, "another try", 3_000);
    const second = fakeSockets()[before + 1];
    second?.sendJson({ type: "error", error: "that teammate's terminal has closed" });
    second?.serverClose(4400, "bad request");
    await expect(attached).rejects.toThrow("that teammate's terminal has closed");
    unOutput();
  });

  it("tells a teammate's viewer when the connection is lost, back, or refused", async () => {
    const id = "ws-teammate:w/1/2";
    const problems: (string | null)[] = [];
    const unOutput = await onPtyOutput(id, () => {});
    const before = fakeSockets().length;
    const attached = attachPty(id, 80, 24, undefined, (p) => problems.push(p));
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    fakeSockets()[before]?.serverClose(1011);
    await waitFor(() => fakeSockets().length === before + 2, "another try", 3_000);
    const second = fakeSockets()[before + 1];
    second?.sendJson({ type: "attached", mode: "snapshot", startOffset: 0, endOffset: 2 });
    second?.sendOutput(0, "hi");
    expect((await attached).endOffset).toBe(2);
    second?.sendJson({ type: "error", error: "that teammate's terminal has closed" });
    second?.serverClose(4400, "bad request");
    expect(problems).toEqual([
      "Can't reach this terminal. Trying again…",
      null,
      "that teammate's terminal has closed",
    ]);
    // With no socket there is no other way to type into a teammate.
    const commands: string[] = [];
    stubCore({
      core: (async (command: string) => {
        commands.push(command);
      }) as typeof coreCall,
    });
    await writePty(id, "lost");
    expect(commands).toEqual([]);
    unOutput();
  });

  it("reconnects from the last offset after a drop, at the latest size", async () => {
    const output: PtyOutput[] = [];
    const unOutput = await onPtyOutput("tab:2", (c) => output.push(c));
    const before = fakeSockets().length;
    const attached = attachPty("tab:2", 80, 24);
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    const first = fakeSockets()[before];
    if (!first) throw new Error("no socket");
    first.open();
    first.sendJson({
      type: "attached",
      mode: "snapshot",
      startOffset: 0,
      endOffset: 0,
      exit: null,
    });
    first.sendOutput(0, "");
    await attached;
    first.sendOutput(0, "abc");
    await resizePty("tab:2", 90, 20);
    first.serverClose(1006);

    await waitFor(() => fakeSockets().length === before + 2, "the reconnect", 3_000);
    const second = fakeSockets()[before + 1];
    if (!second) throw new Error("no socket");
    second.open();
    expect(second.sent[0]).toEqual({
      type: "auth",
      token: "tok-pty",
      cols: 90,
      rows: 20,
      offset: 3,
    });
    second.sendJson({ type: "attached", mode: "resume", startOffset: 3, endOffset: 5, exit: null });
    second.sendOutput(3, "de");
    expect(output.map(text)).toEqual(["abc", "de"]);
    unOutput();
  });

  /** Attaches to an agent session, then drops the socket as a restarting server does. */
  async function dropAgentSession(id: string) {
    const before = fakeSockets().length;
    const attached = attachPty(id, 80, 24);
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    const socket = fakeSockets()[before];
    socket?.open();
    socket?.sendJson({ type: "attached", endOffset: 0 });
    socket?.sendOutput(0, "");
    await attached;
    socket?.serverClose(1006);
    return before + 1;
  }

  it("reports an agent session gone after a drop instead of attaching a shell to its id", async () => {
    const asked: unknown[] = [];
    stubCore({
      core: (async (command: string, args?: unknown) => {
        asked.push([command, args]);
        return false;
      }) as typeof coreCall,
    });
    let exited = false;
    const unOutput = await onPtyOutput("ws-claude:gone", () => {});
    const unExit = await onPtyExit("ws-claude:gone", () => {
      exited = true;
    });
    const sockets = await dropAgentSession("ws-claude:gone");
    await waitFor(() => exited, "the exit", 3_000);
    expect(asked).toEqual([["pty_exists", { id: "ws-claude:gone" }]]);
    expect(fakeSockets().length).toBe(sockets);
    unOutput();
    unExit();
  });

  it("names the PR, and no folder, when it opens a PR's terminal", async () => {
    const asked: unknown[] = [];
    stubCore({
      core: (async (command: string, args?: unknown) => {
        asked.push([command, args]);
      }) as typeof coreCall,
    });
    await startReviewShell("ws", "pr1");
    expect(asked).toEqual([["pty_start_review_shell", { workspaceId: "ws", prId: "pr1" }]]);
  });

  it("doesn't attach to a PR's terminal again once the server has lost it", async () => {
    stubCore({ core: (async () => false) as typeof coreCall });
    let exited = false;
    const unOutput = await onPtyOutput("review-shell:gone", () => {});
    const unExit = await onPtyExit("review-shell:gone", () => {
      exited = true;
    });
    const sockets = await dropAgentSession("review-shell:gone");
    await waitFor(() => exited, "the exit", 3_000);
    expect(fakeSockets().length).toBe(sockets);
    unOutput();
    unExit();
  });

  it("reconnects to an agent session that still runs, asking again when it can't tell", async () => {
    let asked = 0;
    stubCore({
      core: (async () => {
        asked++;
        if (asked === 1) throw new Error("the server is restarting");
        return true;
      }) as typeof coreCall,
    });
    const unOutput = await onPtyOutput("ws-claude:up", () => {});
    const sockets = await dropAgentSession("ws-claude:up");
    await waitFor(() => fakeSockets().length === sockets + 1, "the reconnect", 4_000);
    expect(asked).toBe(2);
    unOutput();
  });

  it("closes its terminals when the device signs out", async () => {
    const unOutput = await onPtyOutput("tab:4", () => {});
    const before = fakeSockets().length;
    const attached = attachPty("tab:4", 80, 24);
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    const socket = fakeSockets()[before];
    socket?.open();
    socket?.sendJson({ type: "attached", endOffset: 0 });
    socket?.sendOutput(0, "");
    await attached;

    signOut();

    expect(socket?.readyState).toBe(3);
    saveDeviceToken("tok-pty");
    unOutput();
  });

  it("rejects the attach when the server refuses it", async () => {
    const unOutput = await onPtyOutput("tab:3", () => {});
    const before = fakeSockets().length;
    const attached = attachPty("tab:3", 80, 24);
    await waitFor(() => fakeSockets().length === before + 1, "the socket");
    fakeSockets()[before]?.serverClose(4403, "missing scope");
    await expect(attached).rejects.toThrow("missing scope");
    unOutput();
  });
});
