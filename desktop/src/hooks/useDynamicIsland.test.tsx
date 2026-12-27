/** @vitest-environment jsdom */
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThreadStore } from "../lib/threadStore";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";
import { useDynamicIsland, type UseDynamicIslandDeps } from "./useDynamicIsland";

const invokeSpy = vi.hoisted(() => vi.fn(async () => undefined));
const listenSpy = vi.hoisted(() => vi.fn(async () => () => {}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeSpy }));
vi.mock("@tauri-apps/api/event", () => ({ listen: listenSpy }));

function makeDeps(overrides: Partial<UseDynamicIslandDeps> = {}): UseDynamicIslandDeps {
  return {
    islandEnabled: true,
    setIslandEnabled: vi.fn(),
    islandTouchedRef: { current: false },
    hostCall: vi.fn(async () => ({})),
    setCurrentError: vi.fn(),
    isMobile: false,
    store: new ThreadStore(),
    groups: [],
    pinned: [],
    currentId: null,
    activeSlotRef: { current: "local" },
    switchSlotRef: { current: vi.fn(async () => {}) },
    selectThread: vi.fn(async () => undefined),
    ...overrides,
  };
}

/** 冲掉动态 import 与 invoke 的异步微任务，再断言 IPC 是否发出。 */
async function flush() {
  await act(async () => {
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

beforeEach(() => {
  invokeSpy.mockClear();
  listenSpy.mockClear();
});

afterEach(() => {
  restoreTauriHost();
});

describe("useDynamicIsland", () => {
  it("纯浏览器宿主（!isTauriRuntime）即使开关为 true 也不上报 island_report", async () => {
    restoreTauriHost();
    renderHook(() => useDynamicIsland(makeDeps()));
    await flush();
    expect(invokeSpy).not.toHaveBeenCalled();
  });

  it("Tauri 宿主下开关为 true 时会上报 island_report", async () => {
    stubTauriHost();
    renderHook(() => useDynamicIsland(makeDeps()));
    await waitFor(() =>
      expect(invokeSpy).toHaveBeenCalledWith("island_report", expect.anything()),
    );
  });

  it("Windows 上即使开关为 true 也整段不注册（灵动岛是 macOS 专属浮窗）", async () => {
    stubTauriHost();
    const ua = vi
      .spyOn(window.navigator, "userAgent", "get")
      .mockReturnValue("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36");
    try {
      renderHook(() => useDynamicIsland(makeDeps()));
      await flush();
      // 上报不发出，跳转监听也不注册：每帧重试 island_report 只会白烧 IPC。
      expect(invokeSpy).not.toHaveBeenCalled();
      expect(listenSpy).not.toHaveBeenCalled();
    } finally {
      ua.mockRestore();
    }
  });
});
