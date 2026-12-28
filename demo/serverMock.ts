/**
 * Stands in for some of yarvis-server's routes on the page's own origin, so
 * the real frontend runs in a plain browser against the demo server.
 *
 * - `/api/core/{command}` is answered by the same handler as the Tauri mock.
 * - `/api/sidecar/*` goes to the real demo server through Vite's proxy, with
 *   the demo device's token.
 * - `/api/pty/{id}` and `/api/events` WebSockets are played in the page: the
 *   first by the scripted terminals, the second by whatever a flow emits.
 * - Sign-in and devices answer as one signed-in admin device.
 */

import { type FakeTerminals, TEAMMATE_GRID } from "./fakeShell";

type Handler = (cmd: string, args: Record<string, unknown>) => unknown;

interface Options {
  handleCommand: Handler;
  terminals: () => FakeTerminals;
  deviceToken: string;
}

const DEMO_DEVICE = {
  deviceId: "demo-device",
  name: "Demo browser",
  kind: "login",
  scopes: ["read", "chat", "terminal", "approve", "admin"],
};

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

/** A WebSocket the page opens to the server, played in the page. */
class FakeServerSocket extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  readyState = FakeServerSocket.CONNECTING;
  binaryType = "arraybuffer";
  onMessage: (data: string) => void = () => {};
  onClose: () => void = () => {};

  constructor(readonly url: string) {
    super();
    // A task later, as over a network: the page adds its listeners only after
    // its auth message is sent, and the answer to that must not beat them.
    setTimeout(() => {
      this.readyState = FakeServerSocket.OPEN;
      this.dispatchEvent(new Event("open"));
    });
  }

  send(data: string | ArrayBufferLike): void {
    if (typeof data === "string") this.onMessage(data);
  }

  close(): void {
    if (this.readyState === FakeServerSocket.CLOSED) return;
    this.readyState = FakeServerSocket.CLOSED;
    this.onClose();
    this.dispatchEvent(Object.assign(new Event("close"), { code: 1000, reason: "" }));
  }

  receive(data: string | ArrayBuffer): void {
    setTimeout(() => {
      if (this.readyState === FakeServerSocket.OPEN) {
        this.dispatchEvent(new MessageEvent("message", { data }));
      }
    });
  }
}

function outputFrame(offset: number, bytes: number[]): ArrayBuffer {
  const frame = new ArrayBuffer(8 + bytes.length);
  new DataView(frame).setBigUint64(0, BigInt(offset));
  new Uint8Array(frame, 8).set(bytes);
  return frame;
}

export function installServerMock({ handleCommand, terminals, deviceToken }: Options) {
  const ptySockets = new Map<string, Set<FakeServerSocket>>();
  const eventSockets = new Set<FakeServerSocket>();
  let seq = 0;

  const realFetch = window.fetch.bind(window);
  window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(input instanceof Request ? input.url : String(input), location.href);
    if (url.origin !== location.origin || !url.pathname.startsWith("/api/")) {
      return realFetch(input, init);
    }
    const path = url.pathname;
    if (path.startsWith("/api/sidecar/")) {
      const headers = new Headers(init?.headers);
      headers.set("Authorization", `Bearer ${deviceToken}`);
      return realFetch(url.href, { ...init, headers });
    }
    if (path.startsWith("/api/core/")) {
      const args = init?.body ? JSON.parse(String(init.body)) : {};
      try {
        const result = handleCommand(path.slice("/api/core/".length), args);
        return result === null || result === undefined
          ? new Response(null, { status: 204 })
          : json(result);
      } catch (e) {
        // The message only: the page never gets a stack or a raw thrown value.
        return json({ error: e instanceof Error ? e.message : "command failed" }, 400);
      }
    }
    switch (path) {
      case "/api/auth/status":
        return json({ setupRequired: false, vault: "absent" });
      case "/api/devices/me":
        return json(DEMO_DEVICE);
      case "/api/devices":
        return json([DEMO_DEVICE]);
      case "/api/approvals":
        return json([]);
      case "/api/account":
        return json({ backupCodesLeft: 10 });
      default:
        return json({ error: "not found" }, 404);
    }
  }) as typeof fetch;

  const fakeSocketFor = (parsed: URL): FakeServerSocket => {
    const socket = new FakeServerSocket(parsed.href);
    if (parsed.pathname === "/api/events") {
      eventSockets.add(socket);
      socket.onClose = () => eventSockets.delete(socket);
    } else if (parsed.pathname.startsWith("/api/pty/")) {
      const id = decodeURIComponent(parsed.pathname.slice("/api/pty/".length));
      socket.onMessage = (data) => {
        const msg = JSON.parse(data) as { type: string; data?: string };
        if (msg.type === "auth") {
          let set = ptySockets.get(id);
          if (!set) {
            set = new Set();
            ptySockets.set(id, set);
          }
          set.add(socket);
          const { scrollback, endOffset } = terminals().attach(id);
          const startOffset = endOffset - scrollback.length;
          socket.receive(
            JSON.stringify({
              type: "attached",
              mode: "snapshot",
              startOffset,
              endOffset,
              exit: null,
              ...(id.startsWith("ws-teammate:") ? TEAMMATE_GRID : {}),
            }),
          );
          socket.receive(outputFrame(startOffset, scrollback));
        } else if (msg.type === "input" && msg.data !== undefined) {
          terminals().write(id, msg.data);
        }
      };
      socket.onClose = () => ptySockets.get(id)?.delete(socket);
    }
    return socket;
  };

  // Only the server's routes are played here. Anything else, Vite's own reload
  // socket or the turn detector, gets a real WebSocket.
  const RealSocket = window.WebSocket;
  window.WebSocket = class {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSING = 2;
    static readonly CLOSED = 3;

    constructor(url: string | URL, protocols?: string | string[]) {
      const parsed = new URL(String(url), location.href);
      const ours = parsed.host === location.host && parsed.pathname.startsWith("/api/");
      // biome-ignore lint/correctness/noConstructorReturn: stands in for the WebSocket constructor, which `new` must keep working for
      return ours ? fakeSocketFor(parsed) : new RealSocket(url, protocols);
    }
  } as unknown as typeof WebSocket;

  return {
    /** Sends a session's output to every socket attached to it. */
    emitPtyOutput(id: string, chunk: { offset: number; bytes: number[] }): void {
      for (const socket of ptySockets.get(id) ?? []) {
        socket.receive(outputFrame(chunk.offset, chunk.bytes));
      }
    },
    /** Sends an event on `/api/events`, as the server would (e.g. `alarm.fire`). */
    emitServerEvent(kind: string, data: unknown): void {
      seq += 1;
      const message = JSON.stringify({
        type: "event",
        seq,
        at: new Date().toISOString(),
        deviceId: null,
        kind,
        data,
      });
      for (const socket of eventSockets) socket.receive(message);
    },
  };
}
