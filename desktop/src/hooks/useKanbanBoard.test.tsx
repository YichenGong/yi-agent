/** @vitest-environment jsdom */
import { act, renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { useKanbanBoard } from "./useKanbanBoard";

describe("useKanbanBoard", () => {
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

  it("默认折叠；toggle 能展开", () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: {} });
    const { result } = renderHook(() => useKanbanBoard({ enabled: true, call }));
    expect(result.current.expanded).toBe(false);
    act(() => result.current.toggle());
    expect(result.current.expanded).toBe(true);
  });

  it("开关关掉后停止请求", async () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: {} });
    const { rerender } = renderHook(
      ({ enabled }) => useKanbanBoard({ enabled, call, intervalMs: 10 }),
      { initialProps: { enabled: true } },
    );
    await waitFor(() => expect(call).toHaveBeenCalled());
    rerender({ enabled: false });
    const count = call.mock.calls.length;
    await new Promise((r) => setTimeout(r, 60));
    expect(call.mock.calls.length).toBe(count);
  });
});
