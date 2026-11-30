import { gzipSync } from "node:zlib";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  LAN_HEAD_START_MS,
  isGzipHeader,
  racedWsTransport,
  supportsGzipDecompression,
  withToken,
  wsTransport,
} from "./wsTransport";

/**
 * Minimal stand-in for the browser `WebSocket` so the transport can be driven
 * deterministically: `open()` settles the handshake, `receive()` pushes a frame,
 * `close()` fires the close handler.
 *
 * Note the frames the transport writes are captured verbatim in `sent` *after*
 * `open()`: a real socket throws when you `send()` while still CONNECTING, so
 * the transport must await the open before writing.
 */
class FakeWebSocket {
  readyState = 0; // CONNECTING
  binaryType = "blob";
  sent: string[] = [];
  onopen: ((ev?: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: { code?: number }) => void) | null = null;
  onerror: ((ev?: unknown) => void) | null = null;

  constructor(readonly url: string) {}

  send(data: string): void {
    this.sent.push(data);
  }

  close(code = 1000): void {
    this.readyState = 3;
    this.onclose?.({ code });
  }

  open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }

  /** Push a frame as the server would deliver it (text or binary per binaryType). */
  receive(data: string | ArrayBuffer): void {
    this.onmessage?.({ data });
  }
}

function make(url = "wss://relay.test/ws", token = "yia_tok") {
  const fake = new FakeWebSocket(url);
  let captured = url;
  const transport = wsTransport(url, token, (u) => {
    captured = u;
    return fake as unknown as WebSocket;
  });
  return { fake, transport, url: () => captured };
}

describe("withToken", () => {
  it("carries the token in the URL query (the WKWebView-compatible handshake)", () => {
    const url = new URL(withToken("wss://relay.test/ws", "yia_abc"));
    expect(url.searchParams.get("token")).toBe("yia_abc");
    expect(url.pathname).toBe("/ws");
  });

  it("preserves an existing query on the relay url", () => {
    const url = new URL(withToken("wss://relay.test/ws?x=1", "yia_abc"));
    expect(url.searchParams.get("x")).toBe("1");
    expect(url.searchParams.get("token")).toBe("yia_abc");
  });
});

describe("wsTransport", () => {
  it("connects to the token-bearing url", () => {
    const { url } = make();
    expect(new URL(url()).searchParams.get("token")).toBe("yia_tok");
  });

  it("sends a JSON-RPC frame containing the method, after open", async () => {
    const { fake, transport } = make();
    fake.open();
    await transport.send({ id: 1, method: "initialize", params: {} });
    expect(fake.sent).toHaveLength(1);
    const frame = JSON.parse(fake.sent[0]);
    expect(frame).toMatchObject({ jsonrpc: "2.0", id: 1, method: "initialize" });
  });

  it("queues a send issued before the socket opens", async () => {
    const { fake, transport } = make();
    const pending = transport.send({ id: 7, method: "thread/list", params: {} });
    expect(fake.sent).toHaveLength(0); // nothing on the wire yet
    fake.open();
    await pending;
    expect(JSON.parse(fake.sent[0]).method).toBe("thread/list");
  });

  it("rejects a send if the socket closes before opening", async () => {
    const { fake, transport } = make();
    const pending = transport.send({ id: 1, method: "initialize", params: {} });
    fake.close(4401);
    await expect(pending).rejects.toThrow(/4401/);
  });

  it("delivers an incoming response to onMessage", () => {
    const { fake, transport } = make();
    const seen: unknown[] = [];
    transport.onMessage((m) => seen.push(m));
    fake.receive(JSON.stringify({ jsonrpc: "2.0", id: 1, result: { ok: true } }));
    expect(seen).toEqual([{ jsonrpc: "2.0", id: 1, result: { ok: true } }]);
  });

  it("routes a reverse request (method + id) to onRequest", () => {
    const { fake, transport } = make();
    const requests: unknown[] = [];
    const messages: unknown[] = [];
    transport.onRequest((r) => requests.push(r));
    transport.onMessage((m) => messages.push(m));
    fake.receive(
      JSON.stringify({
        jsonrpc: "2.0",
        id: "perm-0",
        method: "item/toolCall/requestApproval",
        params: { tool_name: "bash" },
      }),
    );
    expect(requests).toHaveLength(1);
    expect((requests[0] as { method: string }).method).toBe("item/toolCall/requestApproval");
    expect(messages).toHaveLength(0);
  });

  it("routes a notification (method, no id) to onMessage", () => {
    const { fake, transport } = make();
    const messages: unknown[] = [];
    transport.onMessage((m) => messages.push(m));
    fake.receive(
      JSON.stringify({ jsonrpc: "2.0", method: "item/delta", params: { delta: "x" } }),
    );
    expect(messages).toHaveLength(1);
  });

  it("answers a reverse request by correlating respond(id, result)", async () => {
    const { fake, transport } = make();
    fake.open();
    await transport.respond("perm-0", { decision: "allow_once" });
    expect(JSON.parse(fake.sent[0])).toEqual({
      jsonrpc: "2.0",
      id: "perm-0",
      result: { decision: "allow_once" },
    });
  });

  it("reports an exited status (with the close code) on close", () => {
    const { fake, transport } = make();
    const statuses: Array<{ state: string; code?: number | null }> = [];
    transport.onStatus((s) => statuses.push(s));
    fake.close(4401);
    expect(statuses).toEqual([{ state: "exited", code: 4401 }]);
  });

  it("unsubscribes handlers", () => {
    const { fake, transport } = make();
    const seen: unknown[] = [];
    const off = transport.onMessage((m) => seen.push(m));
    off();
    fake.receive(JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }));
    expect(seen).toHaveLength(0);
  });

  it("dispose stops delivery, closes the socket, and does not report an exit", () => {
    const { fake, transport } = make();
    const messages: unknown[] = [];
    const statuses: unknown[] = [];
    transport.onMessage((m) => messages.push(m));
    transport.onStatus((s) => statuses.push(s));
    fake.open();

    transport.dispose();
    // A deliberately closed socket must not look like a server disconnect
    // (that would make the App schedule another reconnect for its own teardown).
    expect(statuses).toHaveLength(0);
    // Frames arriving after dispose (a race with the close) reach nobody.
    fake.receive(JSON.stringify({ jsonrpc: "2.0", method: "item/delta", params: { delta: "x" } }));
    expect(messages).toHaveLength(0);
  });

  it("ignores a non-JSON frame without throwing", () => {
    const { fake, transport } = make();
    const seen: unknown[] = [];
    transport.onMessage((m) => seen.push(m));
    expect(() => fake.receive("not json")).not.toThrow();
    expect(seen).toHaveLength(0);
  });
});

/** Poll until `predicate` holds (keeps the async frame tests deterministic). */
async function vi_waitFor(predicate: () => boolean, timeoutMs = 2000): Promise<void> {
  const started = Date.now();
  while (!predicate()) {
    if (Date.now() - started > timeoutMs) throw new Error("timed out waiting for condition");
    await new Promise((r) => setTimeout(r, 5));
  }
}

/**
 * End-to-end gzip frames. The server compresses frames `>= 1024 B` on a connection
 * that negotiated `compression: ["gzip"]`; the transport must decompress them and,
 * critically, keep delivery order when a decompression is still in flight and a
 * small plain `Text` frame arrives right behind it.
 */
describe("wsTransport gzip binary frames", () => {
  /** A real gzip-compressed JSON frame as an `ArrayBuffer`, like the server sends. */
  function gzipFrame(frame: unknown): ArrayBuffer {
    const gz = gzipSync(Buffer.from(JSON.stringify(frame), "utf8"));
    // A fresh ArrayBuffer copy, exactly what `binaryType = "arraybuffer"` yields.
    return gz.buffer.slice(gz.byteOffset, gz.byteOffset + gz.byteLength) as ArrayBuffer;
  }

  it("asks the socket for ArrayBuffer binary frames", () => {
    const { fake } = make();
    expect(fake.binaryType).toBe("arraybuffer");
  });

  it("detects the gzip magic and reports decompression support", () => {
    expect(isGzipHeader(new Uint8Array([0x1f, 0x8b, 0x08]))).toBe(true);
    expect(isGzipHeader(new Uint8Array([0x7b, 0x22]))).toBe(false);
    expect(isGzipHeader(new Uint8Array([]))).toBe(false);
    expect(supportsGzipDecompression()).toBe(true);
  });

  it("decompresses a gzip ArrayBuffer frame and hands it to onMessage", async () => {
    const { fake, transport } = make();
    const seen: unknown[] = [];
    transport.onMessage((m) => seen.push(m));
    fake.receive(gzipFrame({ jsonrpc: "2.0", id: 9, result: { ok: true } }));
    // Decompression is asynchronous; flush the microtask/stream turns.
    await vi_waitFor(() => seen.length === 1);
    expect(seen[0]).toEqual({ jsonrpc: "2.0", id: 9, result: { ok: true } });
  });

  it("decodes a plain UTF-8 ArrayBuffer frame as a fallback", async () => {
    const { fake, transport } = make();
    const seen: unknown[] = [];
    transport.onMessage((m) => seen.push(m));
    const plain = new TextEncoder().encode(
      JSON.stringify({ jsonrpc: "2.0", method: "item/delta", params: { delta: "x" } }),
    );
    fake.receive(plain.buffer as ArrayBuffer);
    await vi_waitFor(() => seen.length === 1);
    expect((seen[0] as { method: string }).method).toBe("item/delta");
  });

  it("delivers a large gzip frame before a small Text frame that arrives right behind it", async () => {
    const { fake, transport } = make();
    const order: string[] = [];
    transport.onMessage((m) => order.push((m as { method: string }).method));
    // Frame "a" is compressed (async to decode); "b" is a tiny plain Text frame
    // that must NOT overtake it.
    fake.receive(gzipFrame({ jsonrpc: "2.0", method: "a" }));
    fake.receive(JSON.stringify({ jsonrpc: "2.0", method: "b" }));
    await vi_waitFor(() => order.length === 2);
    expect(order).toEqual(["a", "b"]);
  });

  it("keeps order across several compressed frames interleaved with text", async () => {
    const { fake, transport } = make();
    const order: string[] = [];
    transport.onMessage((m) => order.push((m as { method: string }).method));
    fake.receive(gzipFrame({ jsonrpc: "2.0", method: "a" }));
    fake.receive(JSON.stringify({ jsonrpc: "2.0", method: "b" }));
    fake.receive(gzipFrame({ jsonrpc: "2.0", method: "c" }));
    fake.receive(JSON.stringify({ jsonrpc: "2.0", method: "d" }));
    await vi_waitFor(() => order.length === 4);
    expect(order).toEqual(["a", "b", "c", "d"]);
  });

  it("drops a corrupt gzip frame without stalling the frames after it", async () => {
    const { fake, transport } = make();
    const order: string[] = [];
    transport.onMessage((m) => order.push((m as { method: string }).method));
    // Valid gzip magic, garbage body: decoding rejects.
    fake.receive(new Uint8Array([0x1f, 0x8b, 0x00, 0x01]).buffer as ArrayBuffer);
    fake.receive(JSON.stringify({ jsonrpc: "2.0", method: "after" }));
    await vi_waitFor(() => order.length === 1);
    expect(order).toEqual(["after"]);
  });
});

describe("racedWsTransport", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("picks LAN when it opens within headStartMs without dialing relay", async () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );

    expect(opened).toHaveLength(1);
    expect(opened[0].url).toContain("ws://192.168.1.5:19735/ws");
    const sendP = t.send({ id: 1, method: "initialize", params: {} });

    vi.advanceTimersByTime(50);
    opened[0].open();
    await sendP;

    vi.advanceTimersByTime(LAN_HEAD_START_MS + 100);
    expect(opened).toHaveLength(1); // 从未拨中继
    expect(opened[0].sent).toHaveLength(1);
  });

  it("dials relay immediately without waiting headStartMs when LAN fails early", async () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const statuses: Array<{ state: string; code?: number | null }> = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );
    t.onStatus((s) => statuses.push(s));

    // LAN 立即失败关闭：不得触发 exited，且应立刻拨中继。
    opened[0].close(1006);
    expect(statuses).toEqual([]);
    expect(opened).toHaveLength(2);
    expect(opened[1].url).toContain("wss://relay.test/ws");

    const sendP = t.send({ id: 1, method: "ping", params: {} });
    opened[1].open();
    await sendP;
    expect(opened[1].sent).toHaveLength(1);
  });

  it("dials relay after headStartMs when LAN hangs, and closes losing LAN socket when relay wins", async () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );

    expect(opened).toHaveLength(1);
    vi.advanceTimersByTime(LAN_HEAD_START_MS);
    expect(opened).toHaveLength(2);
    expect(opened[1].url).toContain("wss://relay.test/ws");

    // 中继先 open：中继胜出，LAN socket 被关闭且不触发 exited。
    const statuses: unknown[] = [];
    t.onStatus((s) => statuses.push(s));
    opened[1].open();
    expect(opened[0].readyState).toBe(3);
    expect(statuses).toEqual([]);
  });

  it("closes losing relay socket if LAN wins after headStartMs", () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );

    vi.advanceTimersByTime(LAN_HEAD_START_MS);
    expect(opened).toHaveLength(2);
    opened[0].open();
    expect(opened[1].readyState).toBe(3);
  });

  it("emits exited exactly once when both LAN and relay fail, and dispose silences all sockets", () => {
    vi.useFakeTimers();
    const opened: FakeWebSocket[] = [];
    const statuses: Array<{ state: string; code?: number | null }> = [];
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );
    t.onStatus((s) => statuses.push(s));

    opened[0].close(1006);
    opened[1].close(1006);
    expect(statuses).toEqual([{ state: "exited", code: 1006 }]);

    // dispose 场景：提前 dispose 后推进定时器不再拨中继、不触发 exited。
    const opened2: FakeWebSocket[] = [];
    const statuses2: unknown[] = [];
    const t2 = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          const s = new FakeWebSocket(u);
          opened2.push(s);
          return s as unknown as WebSocket;
        },
      },
    );
    t2.onStatus((s) => statuses2.push(s));
    t2.dispose();
    vi.advanceTimersByTime(LAN_HEAD_START_MS + 100);
    expect(opened2).toHaveLength(1);
    expect(opened2[0].readyState).toBe(3);
    expect(statuses2).toEqual([]);
  });

  it("rejects send/respond called after dispose instead of hanging forever", async () => {
    vi.useFakeTimers();
    const t = racedWsTransport(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => new FakeWebSocket(u) as unknown as WebSocket,
      },
    );
    t.dispose();
    await expect(t.send({ id: 1, method: "ping", params: {} })).rejects.toThrow("disposed");
    await expect(t.respond("1", { decision: "allow_once" })).rejects.toThrow("disposed");
  });

  it("falls back immediately to relay when all LAN candidates throw synchronously in WebSocket constructor", async () => {
    vi.useFakeTimers();
    const dialed: string[] = [];
    const opened: FakeWebSocket[] = [];
    const t = racedWsTransport(
      ["ws://[::1/ws", "ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
      {
        factory: (u) => {
          dialed.push(u);
          if (u.startsWith("ws://")) {
            throw new DOMException("invalid url", "SyntaxError");
          }
          const s = new FakeWebSocket(u);
          opened.push(s);
          return s as unknown as WebSocket;
        },
      },
    );

    // 第一条畸形 URL 在 withToken 解析阶段同步抛错，第二条在 WebSocket 构造阶段同步抛错；
    // 全部 LAN 失败后无需等 250ms，立刻拨通中继。
    expect(dialed).toEqual([
      "ws://192.168.1.5:19735/ws?token=yia_tok",
      "wss://relay.test/ws?token=yia_tok",
    ]);
    expect(opened).toHaveLength(1);
    expect(opened[0].url).toBe("wss://relay.test/ws?token=yia_tok");
    opened[0].open();
    await t.send({ id: 1, method: "ping", params: {} });
    expect(opened[0].sent).toHaveLength(1);
  });
});
