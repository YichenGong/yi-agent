import type { Transport } from "./lib/rpc";
import {
  type RemoteConfig,
  type StorageLike,
  storedRemoteConfig,
} from "./lib/remoteConfig";
import { isTauriRuntime } from "./lib/platform";
import { LOCAL_SLOT, type Slot } from "./lib/slots";
import { tauriTransport } from "./tauriTransport";
import { racedWsTransport, wsTransport } from "./wsTransport";

/**
 * Pick the transport for this build.
 *
 * - **desktop**: the Tauri bundling of the app owns the `app-server` sidecar
 *   over stdio, so it uses the Tauri bridge (`tauriTransport`).
 * - **remote (iOS)**: there is no sidecar and no Tauri IPC at all; the app is a
 *   pure WebSocket client of the relay (`wsTransport`).
 *
 * The decision signal is *persisted config*: the iOS app, on first launch,
 * pairs (`pairing.ts`) and writes `{url, token}` under
 * `localStorage["yi-agent.remote"]`. That key is written only by the remote
 * client, so its presence distinguishes the two — cleaner than sniffing
 * `window.__TAURI_INTERNALS__` (which a desktop dev server exposes to the
 * browser too) and it survives reloads. `import.meta.env` was considered as an
 * alternative but build-time env is baked into the bundle, so it cannot express
 * "this install has paired with *that* relay".
 *
 * `opts.storage` and `opts.config` are seams: production passes the real
 * `localStorage`, tests inject a double or a fixed decision.
 */
export interface TransportFactoryOptions {
  storage?: StorageLike;
  /** Explicit config wins over storage (used by tests, and by a future paired-URL deep link). */
  config?: RemoteConfig | null;
  /**
   * 桌面端要连的槽位（`local` 或远端 profile id）。只有落到 Tauri 桥接时才
   * 有意义：ws 客户端连的是中继上的一个 session，没有「槽位」概念。
   */
  slot?: Slot;
}

export function transportFactory(
  opts: TransportFactoryOptions = {},
): Transport {
  const slot = opts.slot ?? LOCAL_SLOT;
  const config =
    opts.config ??
    storedRemoteConfig(
      opts.storage ??
        (globalThis.localStorage as StorageLike | undefined) ??
        emptyStorage,
    );
  if (!config) {
    // 普通浏览器里没有 Tauri IPC 也没有本机侧车：静默回落到 `tauriTransport`
    // 只会无限重连一个不存在的宿主。正常路径已被配对页拦住，这里显式报错。
    if (!isTauriRuntime()) {
      throw new Error("no remote configuration in browser runtime; pair first");
    }
    return tauriTransport(slot);
  }

  // 桌面端的远端槽位（SSH 服务器）走 Tauri 桥接，不经过中继：Rust 侧按
  // `remote.json` 起 ssh 子进程，帧仍从 `app-server://message/<slot>` 回来。
  // 走到这里说明这份进程是「已配对的远端客户端」（iOS），它没有 ssh 通道，
  // 也没有本机的 app-server 可分叉——非 `local` 槽位在这里就是配置错误。
  // 绝不回落到 base URL：那会开第二条连到默认 session 的连接，两个槽位静默
  // 共用一个 app-server，正是多连接要防的那件事。
  if (slot !== LOCAL_SLOT) {
    throw new Error(
      `remote slot \`${slot}\` has no transport on this client (SSH slots are desktop-only)`,
    );
  }
  // 持久化过局域网地址即说明「上次与电脑同网」：主槽位先竞速，LAN 快就绕过
  // 中继。只限主槽位——副槽位是不同的项目/端口，用这份地址会拨到别人机器上。
  if (config.lanUrls && config.lanUrls.length > 0) {
    return racedWsTransport(config.lanUrls, config.url, config.token);
  }
  return wsTransport(config.url, config.token);
}

/**
 * Put `session` in the relay URL's `session` query parameter.
 *
 * The stored `url` may already carry a `?session=` (the desktop's own), so this
 * replaces rather than appends — `?session=a&session=b` leaves the relay to
 * pick one, and which one it picks is not ours to guess.
 */
export function relayUrlForSession(url: string, session: string): string {
  const parsed = new URL(url);
  parsed.searchParams.set("session", session);
  return parsed.toString();
}

const emptyStorage: StorageLike = {
  getItem: () => null,
  setItem: () => {},
  removeItem: () => {},
};
