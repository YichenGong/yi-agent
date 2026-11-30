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
 * 帧分发与入站顺序链：`wsTransport` 与 `racedWsTransport` 共用同一份实现。
 *
 * 竞速传输会同时持有多条 socket，但同一时刻只有胜者一条在送帧；把「怎么分类
 * 一帧」与「二进制帧的解压不得让后到的文本帧超车」这两条语义放在这里，两条
 * 传输路径的行为就不会漂移。
 */
function createFrameRouter() {
  const messageHandlers = new Set<(message: unknown) => void>();
  const requestHandlers = new Set<(request: ApprovalRequest) => void>();
  const statusHandlers = new Set<(status: { state: string; code?: number | null }) => void>();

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
  /**
   * 把入站链挂到 `socket` 上。`shouldDispatch` 让竞速传输的落败候选直接丢帧
   * （它们仍会收到 in-flight 解压结果，只是不再交给 `RpcClient`）。
   */
  const attachInbound = (
    socket: WebSocket,
    shouldDispatch: () => boolean = () => true,
  ): void => {
    socket.onmessage = (e) => {
      if (!shouldDispatch()) return;
      if (typeof e.data === "string") {
        if (pendingInbound === 0) {
          dispatchJsonText(e.data);
          return;
        }
        pendingInbound += 1;
        inboundChain = inboundChain
          .then(() => {
            if (!shouldDispatch()) return;
            dispatchJsonText(e.data);
          })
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
            const decoded = await decodeBinaryFrame(binary);
            if (!shouldDispatch()) return;
            dispatchJsonText(decoded);
          } catch {
            // A corrupt frame is dropped; it must not poison the rest of the chain.
          }
        })
        .finally(() => {
          pendingInbound -= 1;
        });
    };
  };

  const emitStatus = (status: { state: string; code?: number | null }): void => {
    for (const h of statusHandlers) h(status);
  };
  const clearHandlers = (): void => {
    messageHandlers.clear();
    requestHandlers.clear();
    statusHandlers.clear();
  };

  return {
    messageHandlers,
    requestHandlers,
    statusHandlers,
    attachInbound,
    emitStatus,
    clearHandlers,
  };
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
  const router = createFrameRouter();
  const { messageHandlers, requestHandlers, statusHandlers } = router;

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
  router.attachInbound(socket);
  socket.onclose = (e) => {
    closed = true;
    closeCode = e.code ?? null;
    settle((w) =>
      w.reject(new ConnectionError("disconnected", `websocket closed (${closeCode ?? "unknown"})`)),
    );
    // A close we initiated (dispose on reconnect) is not a server-side exit.
    if (disposed) return;
    router.emitStatus({ state: "exited", code: closeCode });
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
      router.clearHandlers();
      try {
        socket.close(1000);
      } catch {
        // Closing an already-closed/closing socket is not an error we care about.
      }
    },
  };
}

/**
 * 局域网直连的「先发头」时长：LAN 候选拿到这段时间先接通，超时后才并发拨中继。
 *
 * 250ms 落在「同网 Wi-Fi 建连通常 < 50ms」与「用户开始察觉卡顿 ~ 300ms」之间：
 * 同网几乎总是 LAN 先赢，而离网时最多多等 250ms 就开始拨中继。
 */
export const LAN_HEAD_START_MS = 250;

export interface RacedWsTransportOptions {
  factory?: WebSocketFactory;
  /** 覆盖 {@link LAN_HEAD_START_MS}（测试用）。 */
  headStartMs?: number;
}

/**
 * Happy Eyeballs 式竞速传输：局域网候选先拨、中继后拨，先 `open` 者胜出。
 *
 * 状态机只允许**一次** `exited`：候选在选出胜者之前失败绝不外报，否则外层
 * 重连循环会被一次局域网不在同网的正常失败误触发，把中继连接也一起拆掉。
 */
export function racedWsTransport(
  lanUrls: string[],
  relayUrl: string,
  token: string,
  opts: RacedWsTransportOptions = {},
): Transport {
  const factory: WebSocketFactory = opts.factory ?? ((u) => new WebSocket(u));
  const headStartMs = opts.headStartMs ?? LAN_HEAD_START_MS;
  // 与中继相同的地址不必再竞速：两条 socket 打同一个端点，先拨的那条白费。
  const lanCandidates: string[] = [];
  for (const raw of lanUrls) {
    const url = raw.trim();
    if (!url || url === relayUrl) continue;
    if (!lanCandidates.includes(url)) lanCandidates.push(url);
  }
  // 没有可用局域网地址：退化成一模一样的中继传输，行为与改造前逐字相同。
  if (lanCandidates.length === 0) {
    return wsTransport(relayUrl, token, factory);
  }

  const router = createFrameRouter();
  const { messageHandlers, requestHandlers, statusHandlers } = router;
  const waiters: Array<{ resolve: () => void; reject: (e: Error) => void }> = [];
  const candidates: WebSocket[] = [];
  let activeSocket: WebSocket | null = null;
  /** 仍在连接中（未 open 也未 close）的候选数；决定「全失败」何时成立。 */
  let openCandidates = 0;
  let relayStarted = false;
  let headStartTimer: ReturnType<typeof setTimeout> | null = null;
  let closed = false;
  let disposed = false;
  let closeCode: number | null = null;
  /** `exited` 只允许报一次。 */
  let exited = false;

  const settle = (fn: (w: (typeof waiters)[number]) => void) => {
    for (const w of waiters.splice(0)) fn(w);
  };
  const ready = (): Promise<void> => {
    if (closed || disposed) {
      return Promise.reject(
        new ConnectionError(
          "disconnected",
          `websocket closed (${disposed ? "disposed" : (closeCode ?? "unknown")})`,
        ),
      );
    }
    if (activeSocket) return Promise.resolve();
    return new Promise<void>((resolve, reject) => waiters.push({ resolve, reject }));
  };
  const clearHeadStart = (): void => {
    if (headStartTimer !== null) {
      clearTimeout(headStartTimer);
      headStartTimer = null;
    }
  };
  /** 摘掉一条 socket 的全部处理器，之后它的开合不再影响状态机。 */
  const detach = (socket: WebSocket): void => {
    socket.onopen = null;
    socket.onmessage = null;
    socket.onclose = null;
  };
  const closeQuietly = (socket: WebSocket): void => {
    detach(socket);
    try {
      socket.close(1000);
    } catch {
      // 关闭一条已在关闭/已关闭的 socket 不是错误。
    }
  };
  const failAll = (code: number | null): void => {
    closed = true;
    closeCode = code;
    settle((w) =>
      w.reject(new ConnectionError("disconnected", `websocket closed (${code ?? "unknown"})`)),
    );
    if (disposed || exited) return;
    exited = true;
    router.emitStatus({ state: "exited", code });
  };

  const dialCandidate = (url: string): void => {
    let socket: WebSocket;
    try {
      socket = factory(withToken(url, token));
    } catch {
      // 畸形 URL 或 WebView 安全策略导致 `new WebSocket(...)` 同步抛出：
      // 视为该候选立即失败，不阻断其它候选和中继兜底。
      return;
    }
    // 与 `wsTransport` 同一理由：压缩帧要 ArrayBuffer，WebSocket 自己不解析。
    socket.binaryType = "arraybuffer";
    candidates.push(socket);
    openCandidates += 1;

    socket.onopen = () => {
      if (disposed || activeSocket !== null) {
        // 已经决出胜者（或整体已 dispose）：这条迟到者静默关掉即可。
        closeQuietly(socket);
        return;
      }
      activeSocket = socket;
      clearHeadStart();
      for (const other of candidates) {
        if (other !== socket) closeQuietly(other);
      }
      settle((w) => w.resolve());
    };
    // 只有胜者一条的帧算数。落败候选在决出胜者时已摘处理器，这里是第二道
    // 保险：它的解压结果若恰好在那一刻落地，也不能进 `RpcClient`。
    router.attachInbound(socket, () => socket === activeSocket);
    socket.onclose = (e) => {
      if (disposed) return;
      const code = e.code ?? null;
      if (socket === activeSocket) {
        activeSocket = null;
        openCandidates -= 1;
        failAll(code);
        return;
      }
      // 尚未决出胜者时落败候选的关闭是本状态机的正常输入，绝不外报 exited。
      if (activeSocket !== null) return;
      openCandidates -= 1;
      closeCode = code;
      if (!relayStarted && openCandidates === 0) {
        // 全部 LAN 候选都在头段时间内失败：不必空等剩余毫秒，立刻拨中继。
        clearHeadStart();
        startRelay();
      } else if (relayStarted && openCandidates === 0) {
        failAll(code);
      }
    };
  };

  const startRelay = (): void => {
    if (relayStarted || disposed) return;
    relayStarted = true;
    dialCandidate(relayUrl);
    // 若中继自身构造也同步抛错，openCandidates 仍为 0，需要显式 failAll 避免挂死。
    if (openCandidates === 0 && activeSocket === null) {
      failAll(null);
    }
  };

  const write = async (frame: unknown): Promise<void> => {
    await ready();
    // `ready()` 只在 `activeSocket` 存在时 resolve；若在这之间被 dispose，
    // 这里丢掉写入即可，不应抛给调用方一条莫名其妙的错误。
    activeSocket?.send(JSON.stringify(frame));
  };

  for (const url of lanCandidates) dialCandidate(url);
  if (openCandidates === 0) {
    // 全部 LAN 候选都在构造阶段同步抛错：直接切中继，不等 250ms。
    startRelay();
  } else {
    headStartTimer = setTimeout(() => {
      headStartTimer = null;
      if (disposed || activeSocket !== null || relayStarted) return;
      startRelay();
    }, headStartMs);
  }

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
      clearHeadStart();
      router.clearHandlers();
      for (const socket of candidates) closeQuietly(socket);
      candidates.length = 0;
      activeSocket = null;
      settle((w) =>
        w.reject(new ConnectionError("disconnected", "websocket closed (disposed)")),
      );
    },
  };
}
