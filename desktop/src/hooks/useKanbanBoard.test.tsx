/** @vitest-environment jsdom */
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { useKanbanBoard } from "./useKanbanBoard";

describe("useKanbanBoard", () => {
  // 假定时器必须在每个用例后恢复：若某个用例在中途断言失败，它自己那行
  // `vi.useRealTimers()` 就不会执行，泄漏出去的假定时器会让后面的用例集体超时，
  // 把一条真实失败放大成四条。
  afterEach(() => {
    vi.useRealTimers();
  });

  it("开关关闭时不发任何请求", () => {
    const call = vi.fn().mockResolvedValue({ state: "unavailable", detail: "x" });
    renderHook(() => useKanbanBoard({ enabled: false, call }));
    expect(call).not.toHaveBeenCalled();
  });

  it("开关打开时读一次看板", async () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
    const { result } = renderHook(() => useKanbanBoard({ enabled: true, call }));
    await waitFor(() => expect(result.current.payload).not.toBeNull());
    expect(call).toHaveBeenCalledWith("kanban/board", {});
  });

  it("不可用时照样记录，由组件决定隐藏", async () => {
    const call = vi.fn().mockResolvedValue({ state: "unavailable", detail: "no manifest" });
    const { result } = renderHook(() => useKanbanBoard({ enabled: true, call }));
    await waitFor(() => expect(result.current.payload?.state).toBe("unavailable"));
  });

  it("启用后无需任何展开动作就开始定时重读", async () => {
    vi.useFakeTimers();
    const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
    const { unmount } = renderHook(() =>
      useKanbanBoard({ enabled: true, call, intervalMs: 1000 }),
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(call).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(1000);
    expect(call).toHaveBeenCalledTimes(2);

    unmount();
    await vi.advanceTimersByTimeAsync(5000);
    expect(call).toHaveBeenCalledTimes(2);
    vi.useRealTimers();
  });

  it("开关关掉后停止请求，并清空已读到的板", async () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: {} });
    const { rerender, result } = renderHook(
      ({ enabled }) => useKanbanBoard({ enabled, call, intervalMs: 10 }),
      { initialProps: { enabled: true } },
    );
    await waitFor(() => expect(result.current.payload).not.toBeNull());
    rerender({ enabled: false });
    const count = call.mock.calls.length;
    await new Promise((r) => setTimeout(r, 60));
    expect(call.mock.calls.length).toBe(count);
    // 关闭时必须清空：留着上一次的板会在下次打开时先闪一帧旧数据。
    expect(result.current.payload).toBeNull();
  });

  it("指定项目时把项目带给宿主", async () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
    renderHook(() =>
      useKanbanBoard({ enabled: true, call, project: "/proj/a" }),
    );
    await waitFor(() => expect(call).toHaveBeenCalled());
    expect(call).toHaveBeenCalledWith("kanban/board", { project: "/proj/a" });
  });

  it("换项目会重读，不沿用上一个项目的板", async () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
    const { rerender } = renderHook(
      ({ project }) => useKanbanBoard({ enabled: true, call, project }),
      { initialProps: { project: "/proj/a" } },
    );
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/board", { project: "/proj/a" }),
    );
    rerender({ project: "/proj/b" });
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/board", { project: "/proj/b" }),
    );
  });

  it("冷启动（starting）时 1 秒后就再问一次，恢复后切回常规间隔", async () => {
    vi.useFakeTimers();
    const call = vi
      .fn()
      .mockResolvedValueOnce({ state: "unavailable", reason: "starting", detail: "booting" })
      .mockResolvedValue({ state: "ok", board: { cards: [] } });
    const { result } = renderHook(() =>
      useKanbanBoard({ enabled: true, call, intervalMs: 5000, project: "/proj/a" }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(call).toHaveBeenCalledTimes(1);

    // 常规间隔是 5s，但冷启动要抢在 1s 后就重试，否则用户盯着空白等五秒。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(999);
    });
    expect(call).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(call).toHaveBeenCalledTimes(2);
    expect(result.current.payload?.state).toBe("ok");

    // 恢复后回到常规 5s，不再 1s 一次地白刷。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4999);
    });
    expect(call).toHaveBeenCalledTimes(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(call).toHaveBeenCalledTimes(3);
    vi.useRealTimers();
  });

  it("已有板面时单次 starting / busy 保留旧卡片并给出提示，连续超过两次才退出保底", async () => {
    vi.useFakeTimers();
    const board = { cards: [{ id: "c1", title: "旧卡", state: "queued" }] };
    const call = vi
      .fn()
      .mockResolvedValueOnce({ state: "ok", board })
      .mockResolvedValueOnce({ state: "unavailable", reason: "starting", detail: "booting" })
      .mockResolvedValueOnce({ state: "unavailable", reason: "busy", detail: "slow" })
      .mockResolvedValueOnce({ state: "unavailable", reason: "starting", detail: "booting" });
    const { result } = renderHook(() =>
      useKanbanBoard({ enabled: true, call, intervalMs: 5000, project: "/proj/a" }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.payload?.state).toBe("ok");
    expect(result.current.displayBoard).toEqual(board);
    expect(result.current.syncNotice).toBeNull();

    // 第 1 次不可用：旧卡片必须还在，只给一条轻量提示。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(result.current.payload?.state).toBe("unavailable");
    expect(result.current.displayBoard).toEqual(board);
    expect(result.current.syncNotice).toBe("starting");

    // 第 2 次（busy）：仍在保底窗口内，提示换成同步中。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(result.current.displayBoard).toEqual(board);
    expect(result.current.syncNotice).toBe("busy");

    // 第 3 次：超过阈值，退出保底，切回完整状态视图。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(result.current.syncNotice).toBeNull();
    expect(result.current.displayBoard).toBeNull();
    vi.useRealTimers();
  });

  it("收到 disabled 时立刻退出保底态，不再拿旧卡片顶着", async () => {
    vi.useFakeTimers();
    const board = { cards: [{ id: "c1", title: "旧卡", state: "queued" }] };
    const call = vi
      .fn()
      .mockResolvedValueOnce({ state: "ok", board })
      .mockResolvedValueOnce({ state: "unavailable", reason: "disabled", detail: "switch off" })
      .mockResolvedValueOnce({ state: "unavailable", reason: "starting", detail: "booting" });
    const { result } = renderHook(() =>
      useKanbanBoard({ enabled: true, call, intervalMs: 5000, project: "/proj/a" }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.displayBoard).toEqual(board);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(result.current.syncNotice).toBeNull();
    expect(result.current.displayBoard).toBeNull();

    // 之后即使又读到 starting，也不能把旧项目/旧开关下的卡片翻出来。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(result.current.syncNotice).toBeNull();
    expect(result.current.displayBoard).toBeNull();
    vi.useRealTimers();
  });

  it("切换项目时立即清空已读到的板，不等新项目的应答", async () => {
    let resolveSecond: (value: unknown) => void = () => {};
    const second = new Promise((resolve) => {
      resolveSecond = resolve;
    });
    const call = vi
      .fn()
      .mockResolvedValueOnce({ state: "ok", board: { cards: [{ id: "a1" }] } })
      .mockReturnValueOnce(second);
    const { rerender, result } = renderHook(
      ({ project }) => useKanbanBoard({ enabled: true, call, project }),
      { initialProps: { project: "/proj/a" } },
    );

    await waitFor(() =>
      expect(result.current.displayBoard).toEqual({ cards: [{ id: "a1" }] }),
    );

    rerender({ project: "/proj/b" });
    // 必须同步清空：留着 A 的卡片会让用户在 B 的板上看到别人的任务。
    expect(result.current.payload).toBeNull();
    expect(result.current.displayBoard).toBeNull();
    expect(result.current.syncNotice).toBeNull();

    await act(async () => {
      resolveSecond({ state: "ok", board: { cards: [{ id: "b1" }] } });
    });
    await waitFor(() =>
      expect(result.current.displayBoard).toEqual({ cards: [{ id: "b1" }] }),
    );
  });

  it("refresh 立即发起一次不带 retry: true 的读取，并刷新板面", async () => {
    let resolveRefresh: (value: unknown) => void = () => {};
    const refreshed = new Promise((resolve) => {
      resolveRefresh = resolve;
    });
    const call = vi
      .fn()
      .mockResolvedValueOnce({ state: "ok", board: { cards: [] } })
      .mockReturnValueOnce(refreshed);
    const { result } = renderHook(() =>
      useKanbanBoard({
        enabled: true,
        call,
        project: "/proj/a",
        intervalMs: 50_000,
      }),
    );

    await waitFor(() => expect(result.current.displayBoard).toEqual({ cards: [] }));
    expect(call).toHaveBeenCalledTimes(1);

    act(() => result.current.refresh());
    expect(call).toHaveBeenCalledTimes(2);
    const [method, params] = call.mock.calls[1];
    expect(method).toBe("kanban/board");
    expect(params).toEqual({ project: "/proj/a" });
    // refresh 是普通读取，不能顺手带上 retry 绕过自愈冷却。
    expect(params).not.toHaveProperty("retry");
    // 它也不是「重新连接」动作，不该让按钮进重试态。
    expect(result.current.retrying).toBe(false);

    const fresh = { cards: [{ id: "n1", title: "新卡", state: "queued" }] };
    await act(async () => {
      resolveRefresh({ state: "ok", board: fresh });
    });
    await waitFor(() => expect(result.current.displayBoard).toEqual(fresh));
    expect(result.current.retrying).toBe(false);
  });

  it("refresh 会取消待定定时器并重新计时，不叠加出额外读取", async () => {
    vi.useFakeTimers();
    const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
    const { result } = renderHook(() =>
      useKanbanBoard({
        enabled: true,
        call,
        project: "/proj/a",
        intervalMs: 5000,
      }),
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(call).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    act(() => result.current.refresh());
    expect(call).toHaveBeenCalledTimes(2);

    // 原本排在第 5 秒的那次已被取消，改由 refresh 重新排满 5 秒。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(call).toHaveBeenCalledTimes(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(call).toHaveBeenCalledTimes(3);
    vi.useRealTimers();
  });

  it("开关关闭时 refresh 不发请求", () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
    const { result } = renderHook(() =>
      useKanbanBoard({ enabled: false, call, project: "/proj/a" }),
    );
    act(() => result.current.refresh());
    expect(call).not.toHaveBeenCalled();
  });

  it("retryNow 立即发起一次带 retry: true 的请求，并管理 retrying", async () => {
    let resolveRetry: (value: unknown) => void = () => {};
    const retryResult = new Promise((resolve) => {
      resolveRetry = resolve;
    });
    const call = vi
      .fn()
      .mockResolvedValueOnce({ state: "unavailable", reason: "not_running", detail: "down" })
      .mockReturnValueOnce(retryResult);
    const { result } = renderHook(() =>
      useKanbanBoard({ enabled: true, call, project: "/proj/a" }),
    );

    await waitFor(() => expect(result.current.payload?.state).toBe("unavailable"));
    expect(result.current.retrying).toBe(false);

    act(() => result.current.retryNow());
    expect(call).toHaveBeenLastCalledWith("kanban/board", {
      project: "/proj/a",
      retry: true,
    });
    expect(result.current.retrying).toBe(true);

    await act(async () => {
      resolveRetry({ state: "ok", board: { cards: [] } });
    });
    await waitFor(() => expect(result.current.payload?.state).toBe("ok"));
    expect(result.current.retrying).toBe(false);
  });
});
