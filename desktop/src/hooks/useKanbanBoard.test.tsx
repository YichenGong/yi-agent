/** @vitest-environment jsdom */
import { renderHook, waitFor } from "@testing-library/react";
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
});
