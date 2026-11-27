/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
    // 旧后端不带 `reason`，也要给出可读的原因，而不是一片空白。
    const call = callWith({ state: "unavailable", detail: "no manifest" });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    // 项目级视图是一整块区域，空白会让人以为界面坏了；折叠面板可以静默，
    // 这里必须给出「没有板 / 看板进程没起来」的说明。
    expect(await screen.findByText(/看板暂时不可用/)).toBeTruthy();
  });

  it("starting 时展示中性启动文案，不出现「看板不可用」", async () => {
    const call = callWith({
      state: "unavailable",
      reason: "starting",
      detail: "spawning daemon",
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    expect(await screen.findByText(/正在启动看板服务/)).toBeTruthy();
    expect(screen.queryByText(/看板暂时不可用/)).toBeNull();
    expect(screen.queryByText(/立即重试/)).toBeNull();
  });

  it("busy 时展示「看板响应较慢」", async () => {
    const call = callWith({
      state: "unavailable",
      reason: "busy",
      detail: "read timed out",
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    expect(await screen.findByText(/看板响应较慢/)).toBeTruthy();
    expect(screen.queryByText(/看板暂时不可用/)).toBeNull();
  });

  it("disabled 时展示「看板已暂停」", async () => {
    const call = callWith({
      state: "unavailable",
      reason: "disabled",
      detail: "superpowers_kanban switch is off",
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    expect(await screen.findByText(/看板已暂停/)).toBeTruthy();
    expect(screen.queryByText(/看板暂时不可用/)).toBeNull();
  });

  it("not_added 时说明该项目尚未启用看板", async () => {
    const call = callWith({
      state: "unavailable",
      reason: "not_added",
      detail: "no manifest and not registered",
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    expect(await screen.findByText(/该项目尚未启用看板/)).toBeTruthy();
    expect(screen.queryByText(/看板暂时不可用/)).toBeNull();
  });

  it.each([
    ["not_running"],
    ["error"],
    [undefined],
  ])(
    "reason=%s 时展示「看板暂时不可用」+ 立即重试 + 折叠诊断",
    async (reason) => {
      const call = callWith({
        state: "unavailable",
        reason,
        detail: "connect refused: /tmp/x.sock",
      });
      render(<ProjectKanban enabled project="/proj/a" call={call} />);
      expect(await screen.findByText(/看板暂时不可用/)).toBeTruthy();

      // 原始 detail 不该直接摊在界面上，只在折叠的诊断里出现。
      const details = document.querySelector("details");
      expect(details).not.toBeNull();
      expect(details!.open).toBe(false);
      expect(details!.textContent).toContain("查看诊断信息");
      expect(details!.textContent).toContain("connect refused: /tmp/x.sock");

      // 「立即重试」带上 retry: true，且点名当前项目。
      const retry = screen.getByRole("button", { name: /立即重试/ });
      fireEvent.click(retry);
      await waitFor(() =>
        expect(call).toHaveBeenCalledWith("kanban/board", {
          project: "/proj/a",
          retry: true,
        }),
      );
    },
  );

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

  it("已有卡片时遇到单次 starting / busy：卡片不消失，顶部出现轻量提示", async () => {
    vi.useFakeTimers();
    const board = { cards: [{ id: "c1", title: "撑着不倒的卡", state: "running" }] };
    const call = vi
      .fn()
      .mockResolvedValueOnce({ state: "ok", board })
      .mockResolvedValue({
        state: "unavailable",
        reason: "starting",
        detail: "booting",
      });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByText("撑着不倒的卡")).toBeTruthy();

    // 后台转成 starting 后，旧卡片必须留着，只多一行轻量提示。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(screen.getByText(/服务启动中/)).toBeTruthy();
    expect(screen.getByText("撑着不倒的卡")).toBeTruthy();
    expect(screen.queryByText(/正在启动看板服务/)).toBeNull();
    vi.useRealTimers();
  });
});
