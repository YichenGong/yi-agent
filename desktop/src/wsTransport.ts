import { ConnectionError } from "./lib/connectionError";
import type { ApprovalRequest } from "./lib/protocol";
import type { Transport } from "./lib/rpc";

/** Minimal shape of the browser `WebSocket` this transport relies on. */
export type WebSocketFactory = (url: string) => WebSocket;

/** Close code the server uses when the handshake carried no/invalid token. */
export const UNAUTHORIZED_CLOSE_CODE = 4401;

/**
 * Append the device token as a `?token=` query parameter.
 *
 * The relay authenticates at the *WebSocket upgrade*: `Authorization: Bearer`
 * is checked first, then `?token=`. A browser — hence the iOS WKWebView — cannot
 * set request headers on a `WebSocket`, so the query form is the only one
 * available to the app; the tests pin this choice. (The plan's Step 3 sketch
 * showed an `auth` JSON frame sent after open; the committed server does not
 * accept that, so this module deliberately does not implement it. See the task
 * report "deviation from the plan".)
 */
export function withToken(url: string, token: string): string {
  const u = new URL(url);
  u.searchParams.set("token", token);
  return u.toString();
}

/**
 * Whether this webview can decompress gzip frames (`DecompressionStream("gzip")`).
 *
 * iOS Safari 16.4+ / WKWebView and every current desktop Chromium have it. When
 * it is absent we simply never negotiate compression — the server keeps sending
 * plain `Text` frames, so an old webview behaves exactly as before.
 */
export function supportsGzipDecompression(): boolean {
  return typeof DecompressionStream === "function";
}

/** gzip magic bytes (`1f 8b`): the only binary frame the server can send. */
export function isGzipHeader(bytes: Uint8Array): boolean {
  return bytes.byteLength >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b;
}

/**
 * Decode one inbound `binaryType = "arraybuffer"` frame to its JSON text.
 *
 * The server only compresses with gzip, but tolerates a plain UTF-8 payload so a
 * frame from an older server (or a relay adding a frame of its own) still works.
 * A `Blob` is accepted for webviews that ignore `binaryType`.
 */
async function decodeBinaryFrame(data: ArrayBuffer | Blob): Promise<string> {
  const buf = data instanceof Blob ? await data.arrayBuffer() : data;
  const bytes = new Uint8Array(buf);
  if (!isGzipHeader(bytes)) return new TextDecoder().decode(bytes);
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
  return new Response(stream).text();
}

/**
 * `Transport` backed by a plain WebSocket — the remote client's half of the
 * app-server protocol.
 *
 * It deliberately assumes nothing about Tauri: it is a browser `WebSocket` the
 * iOS webview can run. `factory` is the seam that keeps it unit-testable
 * without a live socket; it defaults to the global `WebSocket`.
 *
 * Frames are classified the way `RpcClient` expects:
 * - `{id, result|error}` (no `method`) → a response → `onMessage`;
 * - `{method, id}` → a reverse request (tool approval) → `onRequest`;
 * - `{method}` (no `id`) → a notification → `onMessage`.
 */
export function wsTransport(
  url: string,
  token: string,
  factory: WebSocketFactory = (u) => new WebSocket(u),
): Transport {
  const socket = factory(withToken(url, token));
  // Ask for `ArrayBuffer` (not `Blob`) so a compressed frame needs no extra async
  // conversion: the WebSocket API has no way to decode it itself.
  socket.binaryType = "arraybuffer";
  const messageHandlers = new Set<(message: unknown) => void>();
  const requestHandlers = new Set<(request: ApprovalRequest) => void>();
  const statusHandlers = new Set<(status: { state: string; code?: number | null }) => void>();

  // A real socket throws if written while CONNECTING, so `send`/`respond` wait
  // for the open. If the socket closes first the waiters reject, which keeps
  // `RpcClient` from leaving a request pending forever.
  let opened = false;
  let closed = false;
  let closeCode: number | null = null;
  // Set when we close the socket on purpose (reconnect): the resulting onclose
  // is not a server disconnect and must not be reported as `exited`, or the App
  // would treat its own teardown as a crash and schedule yet another reconnect.
  let disposed = false;
  const waiters: Array<{ resolve: () => void; reject: (e: Error) => void }> = [];

  const ready = (): Promise<void> => {
    if (closed) {
      return Promise.reject(
        new ConnectionError("disconnected", `websocket closed (${closeCode ?? "unknown"})`),
      );
    }
    if (opened) return Promise.resolve();
    return new Promise<void>((resolve, reject) => waiters.push({ resolve, reject }));
  };
  const settle = (fn: (w: (typeof waiters)[number]) => void) => {
    for (const w of waiters.splice(0)) fn(w);
  };
  const write = async (frame: unknown): Promise<void> => {
    await ready();
    socket.send(JSON.stringify(frame));
  };

  socket.onopen = () => {
    opened = true;
    settle((w) => w.resolve());
  };
  /** Classify one already-decoded JSON text frame and fan it out. */
  const dispatchJsonText = (raw: string): void => {
    let v: unknown;
    try {
      v = JSON.parse(raw);
    } catch {
      return; // A non-JSON frame is not part of the protocol; drop it.
    }
    if (typeof v !== "object" || v === null) return;
    const frame = v as { id?: unknown; method?: string };
    if (frame.method !== undefined && frame.id !== undefined) {
      for (const h of requestHandlers) h(v as ApprovalRequest);
    } else {
      for (const h of messageHandlers) h(v);
    }
  };

  // Strict inbound ordering across an *asynchronous* step. Decompressing a large
  // `Binary` frame takes a few microtasks, so a small `Text` frame arriving right
  // behind it would otherwise overtake it and hand `RpcClient` reordered frames.
  // While anything is in flight every later frame queues behind `inboundChain`;
  // when the chain is idle a `Text` frame is dispatched synchronously (zero
  // latency, and the existing synchronous tests keep working).
  let pendingInbound = 0;
  let inboundChain: Promise<void> = Promise.resolve();
  socket.onmessage = (e) => {
    if (typeof e.data === "string") {
      if (pendingInbound === 0) {
        dispatchJsonText(e.data);
        return;
      }
      pendingInbound += 1;
      inboundChain = inboundChain
        .then(() => dispatchJsonText(e.data))
        .finally(() => {
          pendingInbound -= 1;
        });
      return;
    }
    // A binary frame is always a compressed (or plain UTF-8) JSON payload.
    const binary = e.data as ArrayBuffer | Blob;
    pendingInbound += 1;
    inboundChain = inboundChain
      .then(async () => {
        try {
          dispatchJsonText(await decodeBinaryFrame(binary));
        } catch {
          // A corrupt frame is dropped; it must not poison the rest of the chain.
        }
      })
      .finally(() => {
        pendingInbound -= 1;
      });
  };
  socket.onclose = (e) => {
    closed = true;
    closeCode = e.code ?? null;
    settle((w) =>
      w.reject(new ConnectionError("disconnected", `websocket closed (${closeCode ?? "unknown"})`)),
    );
    // A close we initiated (dispose on reconnect) is not a server-side exit.
    if (disposed) return;
    for (const h of statusHandlers) h({ state: "exited", code: closeCode });
  };

  return {
    send: async (message) => write({ jsonrpc: "2.0", ...message }),
    respond: async (id, result) => write({ jsonrpc: "2.0", id, result }),
    onMessage: (cb) => {
      messageHandlers.add(cb);
      return () => messageHandlers.delete(cb);
    },
    onRequest: (cb) => {
      requestHandlers.add(cb);
      return () => requestHandlers.delete(cb);
    },
    onStatus: (cb) => {
      statusHandlers.add(cb);
      return () => statusHandlers.delete(cb);
    },
    dispose: () => {
      disposed = true;
      messageHandlers.clear();
      requestHandlers.clear();
      statusHandlers.clear();
      try {
        socket.close(1000);
      } catch {
        // Closing an already-closed/closing socket is not an error we care about.
      }
    },
  };
}
