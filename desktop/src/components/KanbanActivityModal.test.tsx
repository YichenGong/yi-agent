/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { KanbanActivityModal } from "./KanbanActivityModal";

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
