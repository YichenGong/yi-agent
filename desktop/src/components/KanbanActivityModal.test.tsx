/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { buildActivityHeatmap } from "../lib/kanbanActivity";
import { KanbanActivityModal } from "./KanbanActivityModal";

vi.mock("../lib/kanbanActivity", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/kanbanActivity")>();
  return {
    ...actual,
    buildActivityHeatmap: vi.fn(actual.buildActivityHeatmap),
  };
});

afterEach(cleanup);

describe("KanbanActivityModal", () => {
  const fixedToday = new Date(2026, 11, 28, 12, 0, 0);

  it("renders nothing when closed", () => {
    const { container } = render(
      <KanbanActivityModal
        open={false}
        project="/repo/yi-agent"
        days={{}}
        onClose={() => {}}
        today={fixedToday}
      />,
    );
    expect(container.firstChild).toBeNull();
  });

  it("renders summary metrics, heatmap cells, and hover/focus tooltip", () => {
    render(
      <KanbanActivityModal
        open={true}
        project="/repo/yi-agent"
        days={{
          "2026-12-27": 1,
          "2026-12-28": 3,
        }}
        onClose={() => {}}
        today={fixedToday}
      />,
    );

    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByText("4 张")).toBeTruthy();
    expect(screen.getAllByText("2 天").length).toBeGreaterThanOrEqual(2);

    const activeCell = screen.getByTestId("heatmap-cell-2026-12-28");
    expect(activeCell.getAttribute("data-level")).toBe("3");

    fireEvent.mouseEnter(activeCell);
    expect(screen.getByRole("tooltip").textContent).toContain("2026-12-28");
    expect(screen.getByRole("tooltip").textContent).toContain("3");

    const emptyCell = screen.getByTestId("heatmap-cell-2026-12-26");
    expect(emptyCell.getAttribute("data-level")).toBe("0");
    fireEvent.focus(emptyCell);
    expect(screen.getByRole("tooltip").textContent).toContain("2026-12-26");
    expect(screen.getByRole("tooltip").textContent).toContain("无提交");
  });

  it("关闭时不计算热力图，打开后再计算一次", () => {
    const spy = vi.mocked(buildActivityHeatmap);
    spy.mockClear();
    const props = {
      project: "/repo/yi-agent",
      days: { "2026-12-27": 1 },
      onClose: () => {},
      today: fixedToday,
    };
    const { rerender } = render(
      <KanbanActivityModal open={false} {...props} />,
    );
    expect(spy).not.toHaveBeenCalled();

    rerender(<KanbanActivityModal open={true} {...props} />);
    expect(spy).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("dialog")).toBeTruthy();
  });

  it("弹窗宽度足以完整容纳 53 周网格，不出现常驻横向滚动", () => {
    render(
      <KanbanActivityModal
        open={true}
        project="/repo/yi-agent"
        days={{}}
        onClose={() => {}}
        today={fixedToday}
      />,
    );

    // 53 周网格需要 22（星期列宽）+ 8（gap-2）+ (53 * 14 - 3)（格子）= 769px。
    // 面板 max-w-[820px] 减去自身 border(2) + p-5(40) 以及网格卡 border(2) +
    // p-3.5(28) 后只剩 748px < 769px，会常驻横向滚动条；max-w-[860px] 给出
    // 788px >= 769px，桌面端一屏能看到全部 53 周。
    expect(screen.getByRole("dialog").className).toContain("max-w-[860px]");
  });

  it("reserves top space so the Sunday-row (row 0) tooltip is not clipped by the scroll container", () => {
    render(
      <KanbanActivityModal
        open={true}
        project="/repo/yi-agent"
        days={{}}
        onClose={() => {}}
        today={fixedToday}
      />,
    );

    // 2026-12-27 是 2026-12-28 所在周（最后一周）的周日，即 row 0。
    const sundayCell = screen.getByTestId("heatmap-cell-2026-12-27");
    fireEvent.mouseEnter(sundayCell);

    const tooltip = screen.getByRole("tooltip");
    // 第 0 行的 tooltip 以 -translate-y-full 向上弹出，top 相对网格为 -8px。
    expect(tooltip.style.top).toBe("-8px");

    // overflow-x-auto 会连带把 overflow-y 变成 auto，因此滚动容器必须预留
    // 顶部空间：pt-5 (20px) + 月份头 (16px + mb 4px) + (-8px) = 32px >= 0，
    // 再减去 tooltip 自身高度 (~21px) 后仍不会被裁切。
    const scroller = tooltip.closest(".overflow-x-auto");
    expect(scroller).not.toBeNull();
    expect(scroller?.className).toContain("pt-5");
    const tooltipTopInScroller =
      20 /* pt-5 */ + 20 /* 月份头 h-[16px] + mb-[4px] */ +
      Number.parseFloat(tooltip.style.top);
    expect(tooltipTopInScroller).toBeGreaterThanOrEqual(0);
  });

  it("closes on Escape key, backdrop click, and close button", () => {
    const onClose = vi.fn();
    render(
      <KanbanActivityModal
        open={true}
        project="/repo/yi-agent"
        days={{}}
        onClose={onClose}
        today={fixedToday}
      />,
    );

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByTestId("kanban-activity-backdrop"));
    expect(onClose).toHaveBeenCalledTimes(2);

    fireEvent.click(screen.getByLabelText("关闭活跃度弹窗"));
    expect(onClose).toHaveBeenCalledTimes(3);
  });
});
