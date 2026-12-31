/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Mock } from "vitest";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { StrictMode } from "react";
import { t } from "./lib/i18n";
import { CACHE_SCOPE_KEY } from "./lib/cacheScope";
import { SELECTED_THREAD_KEY } from "./lib/selectedThread";
import { THREAD_LIST_CACHE_KEY } from "./lib/sessionCache";
import { EXPANDED_WORKSPACES_STORAGE_KEY } from "./lib/workspaceExpansion";
import { REMOTE_STORAGE_KEY, storedRemoteConfig } from "./lib/remoteConfig";
import type { ConsumePairDeps, ConsumePairResult } from "./lib/pairingUrl";
import type { PairedDevice } from "./pairing";

type RedeemMock = Mock<
  (url: string, code: string, deviceName: string) => Promise<PairedDevice>
>;
type ConsumeMock = Mock<(deps?: ConsumePairDeps) => Promise<ConsumePairResult>>;

const { clients, pairingTest, pairingUrlTest } = vi.hoisted(() => ({
  clients: [] as Array<{
    requests: Array<{ method: string; params: unknown }>;
    /** 建连那一刻旧缓存是否已被清掉（验证 resetCacheScope 先于 bump）。 */
    cacheClearedAtConnect: boolean;
  }>,
  pairingTest: {
    redeemSpy: null as RedeemMock | null,
  },
  pairingUrlTest: {
    consumeSpy: null as ConsumeMock | null,
  },
}));

vi.mock("./pairing", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./pairing")>();
  return {
    ...actual,
    redeemPairCode: (url: string, code: string, deviceName: string) => {
      if (!pairingTest.redeemSpy) throw new Error("redeem spy not configured");
      return pairingTest.redeemSpy(url, code, deviceName);
    },
  };
});

vi.mock("./lib/pairingUrl", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./lib/pairingUrl")>();
  const spied: ConsumeMock = vi.fn(actual.consumePairCodeFromUrl);
  pairingUrlTest.consumeSpy = spied;
  return { ...actual, consumePairCodeFromUrl: spied };
});

vi.mock("./lib/rpc", () => ({
  RpcClient: class {
    requests: Array<{ method: string; params: unknown }> = [];
    cacheClearedAtConnect: boolean;
    constructor() {
      this.cacheClearedAtConnect = localStorage.getItem(SELECTED_THREAD_KEY) === null;
      clients.push(this);
    }
    onNotification() {
      return () => {};
    }
    onApproval() {
      return () => {};
    }
    onStatus() {
      return () => {};
    }
    /** 与真实 `RpcClient` 同形：跨环境会话中继按 method 过筛订阅反向请求。 */
    onReverseRequest() {
      return () => {};
    }
    /** 回帧出口（中继处理器唯一会用到的）；本假实现不接反向请求，记录为 no-op。 */
    async respondRaw() {
      return undefined;
    }
    dispose() {}
    async requestRaw(method: string, params: unknown) {
      return this.request(method, params);
    }
    async request(method: string, params: unknown): Promise<unknown> {
      this.requests.push({ method, params });
      switch (method) {
        case "initialize":
          return {};
        case "thread/listAll":
          return {
            groups: [
              {
                workspace: "/w",
                exists: true,
                threads: [
                  {
                    thread_id: "t1",
                    cwd: "/w",
                    model: "m",
                    created_at: 0,
                    updated_at: 0,
                    title: "one",
                    permission_mode: "normal",
                    status: "idle",
                    pinned: false,
                    last_read_at: 0,
                    last_completed_at: 0,
                  },
                ],
                groups: [],
              },
            ],
            pinned: [],
          };
        case "workspace/list":
          return { workspaces: [] };
        case "build/info":
          return { build_kind: "release", version: "test" };
        case "flags/list":
          return { flags: [] };
        case "ui/settings/read":
          return { theme: "dark" };
        case "onboarding/status":
          return { needed: false, dismissed: false, reasons: [] };
        case "thread/readItems":
          return { items: [], hasOlder: false };
        case "thread/resume":
          return { thread_id: "t1", cwd: "/w", model: "m", permission_mode: "normal" };
        case "thread/subscribe":
          return {};
        case "process/list":
          return { processes: [] };
        case "kanban/installed":
          return { installed: [] };
        default:
          return {};
      }
    }
  },
}));

vi.mock("./transportFactory", () => ({ transportFactory: () => ({}) }));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string) => {
    if (cmd === "remote_enabled") return false;
    if (cmd === "island_report" || cmd === "island_set_enabled") return undefined;
    throw new Error(`no tauri host: ${cmd}`);
  },
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async () => () => {},
}));

import App from "./App";

const PAIRED: PairedDevice = {
  device_id: "dev-1",
  token: "yia_tok",
  scope: "control",
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

URL.createObjectURL = vi.fn(() => "blob:test-thumb");
URL.revokeObjectURL = vi.fn();

beforeEach(() => {
  window.history.replaceState(null, "", "/");
  localStorage.clear();
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  delete document.documentElement.dataset.theme;
  Element.prototype.scrollIntoView = vi.fn();
  clients.length = 0;
  pairingUrlTest.consumeSpy?.mockClear();
  const redeemSpy = vi.fn<
    (url: string, code: string, deviceName: string) => Promise<PairedDevice>
  >(async () => PAIRED);
  pairingTest.redeemSpy = redeemSpy;
});

afterEach(async () => {
  cleanup();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 5));
  });
  window.history.replaceState(null, "", "/");
  localStorage.clear();
  vi.unstubAllGlobals();
});

describe("App browser ?pair= startup flow", () => {
  it("(a) shows the bootstrap loading state on frame 1 without flashing PairingScreen while redemption is pending", () => {
    const pending = deferred<PairedDevice>();
    pairingTest.redeemSpy!.mockReturnValue(pending.promise);
    window.history.replaceState(null, "", "/?pair=CODE123");
    render(<App />);

    expect(screen.getByRole("status").textContent).toBe(t("pairing.bootstrap"));
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
    expect(screen.queryByRole("button", { name: "设置" })).toBeNull();
    expect(pairingUrlTest.consumeSpy).toHaveBeenCalledTimes(1);
    expect(pairingTest.redeemSpy).toHaveBeenCalledTimes(1);
    expect(pairingTest.redeemSpy).toHaveBeenCalledWith(
      `ws://${location.host}/ws`,
      "CODE123",
      "Web Browser",
    );
  });

  it("(b) holds back the connection effect until redemption finishes", async () => {
    const pending = deferred<PairedDevice>();
    pairingTest.redeemSpy!.mockReturnValue(pending.promise);
    window.history.replaceState(null, "", "/?pair=CODE123");
    render(<App />);
    await act(async () => {
      await Promise.resolve();
    });

    expect(clients.length).toBe(0);

    await act(async () => {
      pending.resolve(PAIRED);
    });
    await waitFor(() => expect(clients.length).toBe(1));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    expect(screen.queryByText(t("pairing.bootstrap"))).toBeNull();
    expect(screen.getByRole("button", { name: "设置" })).toBeTruthy();
  });

  it("(c) success resets the cache scope before bumping pairingVersion and enters the main UI", async () => {
    const newWs = `ws://${location.host}/ws`;
    localStorage.setItem(CACHE_SCOPE_KEY, JSON.stringify("ws://old-host/ws"));
    localStorage.setItem(SELECTED_THREAD_KEY, "old-thread");
    localStorage.setItem(THREAD_LIST_CACHE_KEY, "stale-list-cache");
    localStorage.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, JSON.stringify(["/old"]));
    window.history.replaceState(null, "", "/?pair=CODE123");
    render(<App />);

    await waitFor(() => expect(clients.length).toBe(1));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "设置" })).toBeTruthy(),
    );
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();

    // 建连时旧缓存已被同步清掉：resetCacheScope 在 bump 之前执行。
    expect(clients[0].cacheClearedAtConnect).toBe(true);
    await waitFor(() =>
      expect(localStorage.getItem(CACHE_SCOPE_KEY)).toBe(JSON.stringify(newWs)),
    );
    expect(localStorage.getItem(SELECTED_THREAD_KEY)).not.toBe("old-thread");
    expect(localStorage.getItem(THREAD_LIST_CACHE_KEY)).not.toBe("stale-list-cache");
    expect(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)).not.toBe(
      JSON.stringify(["/old"]),
    );
    expect(storedRemoteConfig(localStorage)).toMatchObject({
      url: newWs,
      token: "yia_tok",
    });
    expect(location.search).toBe("");
  });

  it("(d) failure with an existing storedRemoteConfig continues connecting", async () => {
    const oldConfig = {
      url: "ws://old-agent.test/ws",
      token: "yia_old",
      scope: "control",
    };
    localStorage.setItem(REMOTE_STORAGE_KEY, JSON.stringify(oldConfig));
    pairingTest.redeemSpy!.mockRejectedValue({
      code: 4401,
      message: "invalid or expired pairing code",
    });
    window.history.replaceState(null, "", "/?pair=EXPIRED&foo=1#hash");
    render(<App />);

    await waitFor(() => expect(clients.length).toBe(1));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    expect(screen.getByRole("button", { name: "设置" })).toBeTruthy();
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
    expect(screen.queryByText(t("pairing.invalidCode"))).toBeNull();
    expect(storedRemoteConfig(localStorage)).toMatchObject({
      url: oldConfig.url,
      token: oldConfig.token,
    });
    expect(location.search).toBe("?foo=1");
    expect(location.hash).toBe("#hash");
  });

  it("(d) failure without config renders PairingScreen with the notice forwarded through PairingShell", async () => {
    pairingTest.redeemSpy!.mockRejectedValue({
      code: 4401,
      message: "invalid or expired pairing code",
    });
    window.history.replaceState(null, "", "/?pair=EXPIRED");
    render(<App />);

    await waitFor(() =>
      expect(screen.getByRole("form", { name: "配对" })).toBeTruthy(),
    );
    expect(screen.getByText(t("pairing.invalidCode"))).toBeTruthy();
    expect((screen.getByLabelText("设备名称") as HTMLInputElement).value).toBe(
      "Web Browser",
    );
    expect((screen.getByLabelText("服务器地址") as HTMLInputElement).value).toBe(
      `ws://${location.host}/ws`,
    );
    expect(clients.length).toBe(0);
    expect(location.search).toBe("");
  });

  it("(e) StrictMode double-invokes effects but consumes and redeems the ?pair= code only once", async () => {
    const pending = deferred<PairedDevice>();
    pairingTest.redeemSpy!.mockReturnValue(pending.promise);
    window.history.replaceState(null, "", "/?pair=CODE123");
    render(
      <StrictMode>
        <App />
      </StrictMode>,
    );

    expect(pairingUrlTest.consumeSpy).toHaveBeenCalledTimes(1);
    expect(pairingTest.redeemSpy).toHaveBeenCalledTimes(1);
    expect(clients.length).toBe(0);

    await act(async () => {
      pending.resolve(PAIRED);
    });
    await waitFor(() => expect(clients.length).toBe(1));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    expect(pairingUrlTest.consumeSpy).toHaveBeenCalledTimes(1);
    expect(pairingTest.redeemSpy).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "设置" })).toBeTruthy();
  });
});
