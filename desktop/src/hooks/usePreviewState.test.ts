/** @vitest-environment jsdom */
/**
 * `usePreviewState` 的还原 LIVE 契约。
 *
 * 关掉实验开关时 `App.tsx` 的迁移效应用 `preview.checkout(null)` 把工作区从历史
 * 快照还原到 LIVE——否则用户的文件永久卡在旧版本，而他连回到 LIVE 的按钮都没了。
 *
 * 这条路径必须在**开关已变假**之后仍然真正发出 `preview/checkout`：后端
 * `checkout_flag_off_rejects_rewind_but_allows_live` 明确「关着也允许回到 LIVE」，
 * 前端若在 `enabled=false` 时把 `checkout(null)` 一并拦掉，还原就静默失效。
 */
import { describe, it, expect, vi, afterEach } from "vitest";
import { renderHook, act, cleanup } from "@testing-library/react";
import { usePreviewState } from "./usePreviewState";
import { resetPreviewSnapshotListeners } from "../lib/previewBus";
import type { RpcClient } from "../lib/rpc";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetPreviewSnapshotListeners();
});

function makeClient() {
  const request = vi.fn().mockResolvedValue({ checkout_step: null });
  return { client: { request } as unknown as RpcClient, request };
}

describe("usePreviewState — 关掉开关时还原 LIVE", () => {
  it("开关变为 false 后，checkout(null) 仍会发出 preview/checkout 还原到 LIVE", async () => {
    const { client, request } = makeClient();
    const { result, rerender } = renderHook(
      ({ enabled }: { enabled: boolean }) =>
        usePreviewState({
          request: () => client,
          threadId: "t1",
          processes: [],
          enabled,
        }),
      { initialProps: { enabled: true } },
    );

    // 开关此刻仍是开着的。
    expect(result.current).toBeTruthy();

    // 模拟 App 的迁移效应：开关先翻假，再调 checkout(null) 还原。
    rerender({ enabled: false });
    await act(async () => {
      await result.current.checkout(null);
    });

    const restoreCalls = request.mock.calls.filter(
      ([method, params]) =>
        method === "preview/checkout" &&
        (params as { step?: number | null }).step === null,
    );
    expect(restoreCalls.length).toBe(1);
  });

  it("开关关着时，倒带到历史步号（step 非 null）仍被拦下", async () => {
    const { client, request } = makeClient();
    const { result } = renderHook(() =>
      usePreviewState({
        request: () => client,
        threadId: "t1",
        processes: [],
        enabled: false,
      }),
    );

    await act(async () => {
      await result.current.checkout(3);
    });

    const rewindCalls = request.mock.calls.filter(
      ([method, params]) =>
        method === "preview/checkout" &&
        (params as { step?: number | null }).step === 3,
    );
    expect(rewindCalls.length).toBe(0);
  });
});
