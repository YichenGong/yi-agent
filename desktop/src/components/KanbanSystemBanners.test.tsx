/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KanbanSystemBanners } from "./KanbanSystemBanners";
import { toCards } from "../lib/kanbanColumns";

afterEach(cleanup);

describe("KanbanSystemBanners", () => {
  it("returns null when there are no errors, merge blocks, or system notices", () => {
    const { container } = render(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={null}
        blockedCard={undefined}
        recovering={false}
        onRecover={vi.fn()}
        meta={{ conflicts: [] }}
      />,
    );
    expect(container.childNodes).toHaveLength(0);
  });

  it("renders actionError, uncertain merge block with running choices, launch_blocked, drain, and conflicts", () => {
    const onDismiss = vi.fn();
    const onRecover = vi.fn();
    const [runningCard] = toCards({
      cards: [{ id: "c1", title: "Card One", state: "running" }],
    });

    render(
      <KanbanSystemBanners
        actionError="merge denied"
        onDismissActionError={onDismiss}
        mergeBlock={{ kind: "uncertain", cardId: "c1", actionId: "a1", reason: "restart" }}
        blockedCard={runningCard}
        recovering={false}
        onRecover={onRecover}
        meta={{
          launchBlocked: "missing skill: brainstorming",
          drain: { state: "draining", phase: "waiting_idle" },
          conflicts: [{ name: "brainstorming", paths: ["/a", "/b"] }],
        }}
      />,
    );

    expect(screen.getByRole("alert").textContent).toContain("merge denied");
    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "标为已完成并解锁" }));
    expect(onRecover).toHaveBeenCalledWith(
      { kind: "uncertain", cardId: "c1", actionId: "a1", reason: "restart" },
      "done",
    );

    expect(screen.getByText(/当前暂停派发新任务/)).toBeTruthy();
    expect(screen.getByText(/missing skill: brainstorming/)).toBeTruthy();
    expect(screen.getByText(/队列排空中/)).toBeTruthy();
    expect(screen.getByText(/检测到 1 个 Skill 命名冲突/)).toBeTruthy();
  });

  it("renders corrupt merge block without any recovery or delete button", () => {
    render(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={{ kind: "corrupt", reason: "bad json" }}
        blockedCard={undefined}
        recovering={false}
        onRecover={vi.fn()}
        meta={{ conflicts: [] }}
      />,
    );
    expect(screen.getByText("合并状态异常")).toBeTruthy();
    expect(screen.getByText("bad json")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("non-running uncertain block offers a single 确认并解锁 without a target state", () => {
    const onRecover = vi.fn();
    const [doneCard] = toCards({
      cards: [{ id: "c9", title: "已结束", state: "done" }],
    });

    render(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={{ kind: "uncertain", cardId: "c9", actionId: "a9" }}
        blockedCard={doneCard}
        recovering={false}
        onRecover={onRecover}
        meta={{ conflicts: [] }}
      />,
    );

    expect(screen.queryByRole("button", { name: "转为待处理并解锁" })).toBeNull();
    expect(screen.queryByRole("button", { name: "标为已完成并解锁" })).toBeNull();
    const block = screen.getByRole("status");
    fireEvent.click(screen.getByRole("button", { name: "确认并解锁" }));
    expect(onRecover).toHaveBeenCalledWith(
      { kind: "uncertain", cardId: "c9", actionId: "a9" },
    );
    expect(block.textContent).toContain("合并待确认");
  });

  it("explains an other_plugin drain and stays silent for an idle one", () => {
    const { rerender, container } = render(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={null}
        blockedCard={undefined}
        recovering={false}
        onRecover={vi.fn()}
        meta={{ drain: { state: "other_plugin" }, conflicts: [] }}
      />,
    );
    expect(screen.getByText(/当前由其他插件占用/)).toBeTruthy();

    rerender(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={null}
        blockedCard={undefined}
        recovering={false}
        onRecover={vi.fn()}
        meta={{ drain: { state: "idle" }, conflicts: [] }}
      />,
    );
    expect(container.childNodes).toHaveLength(0);
  });

  it("expands the conflicts details to list each conflicting name and its paths", () => {
    const { container } = render(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={null}
        blockedCard={undefined}
        recovering={false}
        onRecover={vi.fn()}
        meta={{
          conflicts: [
            { name: "brainstorming", paths: ["/a/SKILL.md", "/b/SKILL.md"] },
            { name: "tdd", paths: ["/c/SKILL.md"] },
          ],
        }}
      />,
    );

    const details = container.querySelector("details");
    expect(details).not.toBeNull();
    expect(details!.open).toBe(false);
    expect(details!.querySelector("summary")!.textContent).toContain(
      "检测到 2 个 Skill 命名冲突",
    );
    // 路径默认不铺在版面上，展开后才看得到。
    expect(details!.textContent).toContain("/a/SKILL.md");
    expect(details!.textContent).toContain("/b/SKILL.md");
    expect(details!.textContent).toContain("/c/SKILL.md");
  });
});
