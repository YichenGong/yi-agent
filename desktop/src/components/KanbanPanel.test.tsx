/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { KanbanPanel } from "./KanbanPanel";

const callWith = (payload: unknown) => vi.fn().mockResolvedValue(payload);

// 本 workspace 没有全局 setup 文件，`@testing-library/react` 的自动清理只在
// 存在全局 `afterEach` 时生效。显式清理，否则上一个用例的 DOM 会残留下来
// （表现为 `findByRole` 找到多个同名按钮）。
afterEach(cleanup);

describe("KanbanPanel", () => {
  it("开关关闭时不渲染任何东西，也不发请求", () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    const { container } = render(<KanbanPanel enabled={false} call={call} />);
    // `@testing-library/jest-dom` 不是本 workspace 的依赖，用内置断言。
    expect(container.childNodes).toHaveLength(0);
    expect(call).not.toHaveBeenCalled();
  });

  it("不可用时不渲染任何东西", async () => {
    const call = callWith({ state: "unavailable", detail: "no manifest" });
    const { container } = render(<KanbanPanel enabled call={call} />);
    await waitFor(() => expect(call).toHaveBeenCalled());
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(container.childNodes).toHaveLength(0);
  });

  it("有卡片时出现折叠条，展开后四列各就位", async () => {
    const call = callWith({
      state: "ok",
      board: {
        cards: [
          { id: "a", title: "排队卡", state: "queued" },
          { id: "b", title: "在跑卡", state: "running" },
        ],
      },
    });
    render(<KanbanPanel enabled call={call} />);
    fireEvent.click(await screen.findByRole("button", { name: /看板/ }));

    expect(screen.getByText("排队卡")).toBeTruthy();
    expect(screen.getByText("在跑卡")).toBeTruthy();
    expect(screen.getByText(/待处理/)).toBeTruthy();
    expect(screen.getByText(/已完成/)).toBeTruthy();
  });

  it("空队列时折叠条仍可见", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    render(<KanbanPanel enabled call={call} />);
    expect(await screen.findByRole("button", { name: /看板/ })).toBeTruthy();
  });

  it("卡片有会话时可点开", async () => {
    const onOpenThread = vi.fn();
    const call = callWith({
      state: "ok",
      board: {
        cards: [{ id: "a", title: "可点", state: "running", thread_id: "t-9" }],
      },
    });
    render(<KanbanPanel enabled call={call} onOpenThread={onOpenThread} />);
    fireEvent.click(await screen.findByRole("button", { name: /看板/ }));
    fireEvent.click(screen.getByText("可点"));
    expect(onOpenThread).toHaveBeenCalledWith("t-9");
  });
});
