/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ProjectKanban } from "./ProjectKanban";

const callWith = (payload: unknown) => vi.fn().mockResolvedValue(payload);

afterEach(cleanup);

describe("ProjectKanban", () => {
  it("关闭时什么都不渲染，也不发请求", () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    const { container } = render(
      <ProjectKanban enabled={false} project="/proj/a" call={call} />,
    );
    expect(container.childNodes).toHaveLength(0);
    expect(call).not.toHaveBeenCalled();
  });

  it("读的是被指定的那个项目", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    await waitFor(() => expect(call).toHaveBeenCalled());
    expect(call).toHaveBeenCalledWith("kanban/board", { project: "/proj/a" });
  });

  it("不可用时要说明原因，而不是留一片空白", async () => {
    const call = callWith({ state: "unavailable", detail: "no manifest" });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    // 项目级视图是一整块区域，空白会让人以为界面坏了；折叠面板可以静默，
    // 这里必须给出「没有板 / 看板进程没起来」的说明。
    expect(await screen.findByText(/看板不可用/)).toBeTruthy();
  });

  it("四列常驻展开，并显示计数", async () => {
    const call = callWith({
      state: "ok",
      board: {
        cards: [
          { id: "a", title: "排队卡", state: "queued" },
          { id: "b", title: "在跑卡", state: "running" },
        ],
      },
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("排队卡")).toBeTruthy();
    expect(screen.getByText("在跑卡")).toBeTruthy();
    expect(screen.getByText(/排队中 \(1\)/)).toBeTruthy();
    expect(screen.getByText(/进行中 \(1\)/)).toBeTruthy();
  });

  it("空队列时给出「暂无任务」而不是空四列", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    expect(await screen.findByText(/暂无任务/)).toBeTruthy();
  });

  it("卡片有会话时可点开", async () => {
    const onOpenThread = vi.fn();
    const call = callWith({
      state: "ok",
      board: {
        cards: [{ id: "a", title: "可点", state: "running", thread_id: "t-9" }],
      },
    });
    render(
      <ProjectKanban
        enabled
        project="/proj/a"
        call={call}
        onOpenThread={onOpenThread}
      />,
    );
    fireEvent.click(await screen.findByText("可点"));
    expect(onOpenThread).toHaveBeenCalledWith("t-9");
  });

  it("切换项目后显示的是新项目的卡片", async () => {
    const call = vi
      .fn()
      .mockImplementation(async (_method: string, params: unknown) => {
        const project = (params as { project?: string })?.project;
        return {
          state: "ok",
          board: {
            cards:
              project === "/proj/b"
                ? [{ id: "b1", title: "B 项目的卡", state: "queued" }]
                : [{ id: "a1", title: "A 项目的卡", state: "queued" }],
          },
        };
      });

    const { rerender } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );
    expect(await screen.findByText("A 项目的卡")).toBeTruthy();

    rerender(<ProjectKanban enabled project="/proj/b" call={call} />);
    expect(await screen.findByText("B 项目的卡")).toBeTruthy();
    expect(screen.queryByText("A 项目的卡")).toBeNull();
  });
});
