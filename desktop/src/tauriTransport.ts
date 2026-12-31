import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { ReverseRequestFrame, Transport } from "./lib/rpc";
import { LOCAL_SLOT, type Slot, eventName } from "./lib/slots";

/**
 * Subscribes to a bridge event and returns an unsubscribe function that is safe
 * to call before `listen` resolves. Without the `disposed` flag an early
 * unsubscribe would be lost: `listen` would later assign the real unlistener
 * into a closure that nobody calls, leaking the listener.
 */
function subscribe<T>(event: string, cb: (payload: T) => void): () => void {
  let unlisten: (() => void) | null = null;
  let disposed = false;
  void listen<T>(event, (e) => cb(e.payload))
    .then((u) => {
      if (disposed) u();
      else unlisten = u;
    })
    .catch((e) => console.error(`failed to listen on ${event}`, e));
  return () => {
    disposed = true;
    unlisten?.();
  };
}

/**
 * `Transport` backed by the Tauri bridge. Each hook subscribes to a bridge
 * event; `send`/`respond` invoke the two commands the Rust side exposes.
 */
export function tauriTransport(slot: Slot = LOCAL_SLOT): Transport {
  // Every subscription must be unlistened on `dispose`. A Tauri event listener
  // (unlike a closed WebSocket) keeps firing forever if it is never removed, so
  // a client replaced on reconnect would otherwise keep applying every frame
  // alongside its successor.
  const unsubscribers = new Set<() => void>();
  const track = (off: () => void): (() => void) => {
    unsubscribers.add(off);
    return () => {
      unsubscribers.delete(off);
      off();
    };
  };
  return {
    send: async (message) => {
      await invoke("rpc", { ...(message as object), slot });
    },
    respond: async (id, result) => {
      await invoke("rpc_respond", { id, result, slot });
    },
    // 批处理（数组）与单帧（对象）共用同一个 `message` 事件：数组展开成逐条
    // 回调，保证上层客户端与流式帧顺序无关地看到每一帧。
    onMessage: (cb) =>
      track(
        subscribe<unknown>(eventName("message", slot), (payload) => {
          if (Array.isArray(payload)) {
            for (const item of payload) cb(item);
          } else {
            cb(payload);
          }
        }),
      ),
    // 反向请求（工具审批，以及跨环境会话互通的 `peer/*`）都走 `request` 事件：
    // 桥接原样转发 JSON-RPC 帧，故这里交出的就是带 `method`/`id` 的原始帧。
    onRequest: (cb) => track(subscribe<ReverseRequestFrame>(eventName("request", slot), cb)),
    onStatus: (cb) =>
      track(subscribe<{ state: string; code?: number | null }>(eventName("status", slot), cb)),
    dispose: () => {
      for (const off of [...unsubscribers]) off();
      unsubscribers.clear();
    },
  };
}
