import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { REMOTE_STORAGE_KEY, type StorageLike } from "./lib/remoteConfig";

/**
 * These tests exercise the *decision* only. `tauriTransport` and `wsTransport`
 * are spied so no real bridge/socket is touched; each returns a tagged sentinel
 * we can assert on.
 */
vi.mock("./tauriTransport", () => ({
  tauriTransport: vi.fn(() => ({ kind: "tauri" })),
}));
vi.mock("./wsTransport", () => ({
  wsTransport: vi.fn((url: string, token: string) => ({
    kind: "ws",
    url,
    token,
  })),
  racedWsTransport: vi.fn((lanUrls: string[], relayUrl: string, token: string) => ({
    kind: "raced",
    lanUrls,
    relayUrl,
    token,
  })),
}));

import { transportFactory } from "./transportFactory";
import { tauriTransport } from "./tauriTransport";
import { racedWsTransport, wsTransport } from "./wsTransport";

function storages(entries: Record<string, string> = {}): StorageLike {
  const map = new Map(Object.entries(entries));
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, v),
    removeItem: (k: string) => void map.delete(k),
  };
}

const remote = (url: string, token: string) => ({
  [REMOTE_STORAGE_KEY]: JSON.stringify({ url, token }),
});

describe("transportFactory", () => {
  beforeEach(() => {
    vi.mocked(tauriTransport).mockClear();
    // 这些用例模拟 Tauri 桌面壳（有 IPC、有侧车）。浏览器运行时另有专门用例。
    vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("throws a clear error in a plain browser with no remote configuration", () => {
    vi.stubGlobal("window", {});
    expect(() => transportFactory({ storage: storages() })).toThrow(
      "no remote configuration in browser runtime; pair first",
    );
    expect(tauriTransport).not.toHaveBeenCalled();
  });

  it("uses tauriTransport when there is no persisted remote config (desktop path)", () => {
    expect(transportFactory({ storage: storages() })).toEqual({
      kind: "tauri",
    });
    expect(tauriTransport).toHaveBeenCalled();
  });

  it("uses wsTransport with the persisted url+token when configured (remote path)", () => {
    expect(
      transportFactory({
        storage: storages(remote("wss://relay.test/ws", "yia_tok")),
      }),
    ).toEqual({
      kind: "ws",
      url: "wss://relay.test/ws",
      token: "yia_tok",
    });
    expect(wsTransport).toHaveBeenCalledWith("wss://relay.test/ws", "yia_tok");
  });

  it("lets an injected config win over storage (for tests / callers)", () => {
    const config = { url: "wss://relay.test/ws", token: "yia_inj" };
    expect(transportFactory({ storage: storages(), config })).toEqual({
      kind: "ws",
      url: "wss://relay.test/ws",
      token: "yia_inj",
    });
  });

  // 槽位只在桌面桥接上有意义：ws 客户端连的是中继上的一个 session。
  it("passes the slot through to tauriTransport", () => {
    transportFactory({ storage: storages(), slot: "proj-foo" });
    expect(tauriTransport).toHaveBeenCalledWith("proj-foo");
  });

  it("defaults the slot to local on the desktop path", () => {
    transportFactory({ storage: storages() });
    expect(tauriTransport).toHaveBeenCalledWith("local");
  });

  /**
   * 已配对的远端客户端（iOS）只有中继，没有 ssh 通道，也没有本机 app-server
   * 可分叉。非 `local` 槽位在这里就是配置错误；绝不回落到 base URL——那会开
   * 第二条连到默认 session 的连接，两个槽位静默共用一个 app-server。
   */
  it("refuses a remote slot on a relay (remote) client instead of falling back", () => {
    const config = { url: "wss://relay.test/ws", token: "t" };
    expect(() => transportFactory({ config, slot: "srv-1" })).toThrow(
      /no transport on this client/,
    );
  });

  it("falls back to tauriTransport when storage access throws", () => {
    const denied: StorageLike = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {},
      removeItem: () => {},
    };
    expect(transportFactory({ storage: denied })).toEqual({ kind: "tauri" });
  });
});

describe("transportFactory · lanUrls", () => {
  // 每个用例都断言「调用/未调用」，上一条用例的调用不能漏进来。
  beforeEach(() => {
    vi.mocked(racedWsTransport).mockClear();
    vi.mocked(wsTransport).mockClear();
  });

  it("races LAN against the relay on the primary slot when lanUrls are present", () => {
    const config = {
      url: "wss://relay.test/ws",
      token: "yia_tok",
      lanUrls: ["ws://192.168.1.5:19735/ws"],
    };
    expect(transportFactory({ storage: storages(), config })).toEqual({
      kind: "raced",
      lanUrls: ["ws://192.168.1.5:19735/ws"],
      relayUrl: "wss://relay.test/ws",
      token: "yia_tok",
    });
    expect(racedWsTransport).toHaveBeenCalledWith(
      ["ws://192.168.1.5:19735/ws"],
      "wss://relay.test/ws",
      "yia_tok",
    );
  });

  it("keeps wsTransport on the primary slot when no lanUrls are persisted", () => {
    transportFactory({
      storage: storages(remote("wss://relay.test/ws", "yia_tok")),
    });
    expect(racedWsTransport).not.toHaveBeenCalled();
    expect(wsTransport).toHaveBeenCalledWith("wss://relay.test/ws", "yia_tok");
  });

  /**
   * 远端槽位在中继客户端上是配置错误：既不竞速 LAN，也不拨任何 ws。
   */
  it("never races LAN on a remote slot and refuses it", () => {
    const config = {
      url: "wss://relay.test/ws",
      token: "t",
      lanUrls: ["ws://192.168.1.5:19735/ws"],
    };
    expect(() => transportFactory({ config, slot: "srv-1" })).toThrow();
    expect(racedWsTransport).not.toHaveBeenCalled();
    expect(wsTransport).not.toHaveBeenCalled();
  });
});
