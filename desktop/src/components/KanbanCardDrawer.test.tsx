/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { toCards } from "../lib/kanbanColumns";
import { KanbanCardDrawer } from "./KanbanCardDrawer";

/** jsdom 里 navigator.clipboard 的原始形态，供 afterEach 还原。 */
const originalClipboard = Object.getOwnPropertyDescriptor(
  navigator,
  "clipboard",
)?.value ?? null;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  // 恢复被 `Object.defineProperty` 覆盖的 clipboard：jsdom 的 navigator 在同一
  // worker 内跨用例复用，留着桩会让后续用例读到假的 writeText。
  if (originalClipboard !== null) {
    Object.defineProperty(navigator, "clipboard", {
      value: originalClipboard,
      configurable: true,
    });
  }
});

describe("KanbanCardDrawer", () => {
  it("returns null when card is null", () => {
    const { container } = render(
      <KanbanCardDrawer
        card={null}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );
    expect(container.childNodes).toHaveLength(0);
  });

  it("displays full card details, triggers thread & merge callbacks, and closes on Escape", () => {
    const onClose = vi.fn();
    const onOpenThread = vi.fn();
    const onMergeRequest = vi.fn();
    const [card] = toCards({
      cards: [
        {
          id: "card-42",
          title: "Full detail card",
          state: "awaiting_merge",
          kind: "implementation",
          thread_id: "t-exec",
          origin_thread_id: "t-origin",
          spec_path: "docs/spec.md",
          plan_path: "docs/plan.md",
          workdir: "/repo/.worktrees/kanban/card-42",
          detail: "All tests green",
          enqueued_at: "2026-12-04T09:00:00Z",
          session_observation: "not_loaded",
          stale: true,
        },
      ],
    });

    render(
      <KanbanCardDrawer
        card={card}
        mergeBusy={false}
        onClose={onClose}
        onOpenThread={onOpenThread}
        onMergeRequest={onMergeRequest}
        onMergeCancel={vi.fn()}
      />,
    );

    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByText("Full detail card")).toBeTruthy();
    expect(screen.getByText("card-42")).toBeTruthy();
    expect(screen.getByText("All tests green")).toBeTruthy();
    expect(screen.getByText("docs/spec.md")).toBeTruthy();
    expect(screen.getByText("docs/plan.md")).toBeTruthy();
    expect(screen.getByText("/repo/.worktrees/kanban/card-42")).toBeTruthy();
    expect(screen.getByText(/当前宿主未加载/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "打开执行会话" }));
    expect(onOpenThread).toHaveBeenCalledWith("t-exec");

    fireEvent.click(screen.getByRole("button", { name: "打开来源讨论" }));
    expect(onOpenThread).toHaveBeenCalledWith("t-origin");

    fireEvent.click(screen.getByRole("button", { name: "合并" }));
    expect(onMergeRequest).toHaveBeenCalledWith("card-42");

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("shows merge queue position with a cancel button, and no cancel while merging", () => {
    const onMergeCancel = vi.fn();
    const [queued, merging] = toCards({
      cards: [
        { id: "q1", title: "Queued merge", state: "merge_queued", merge_queue_position: 2 },
        { id: "m1", title: "Merging card", state: "running", merging: true },
      ],
    });

    const { rerender } = render(
      <KanbanCardDrawer
        card={queued}
        mergeBusy
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={onMergeCancel}
      />,
    );
    expect(screen.getByText("合并队列 #2")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "取消排队" }));
    expect(onMergeCancel).toHaveBeenCalledWith("q1");

    rerender(
      <KanbanCardDrawer
        card={merging}
        mergeBusy
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={onMergeCancel}
      />,
    );
    expect(screen.getByText("合并中")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /取消/ })).toBeNull();
  });

  it("closes when the backdrop is clicked and on the close button", () => {
    const onClose = vi.fn();
    const [card] = toCards({ cards: [{ id: "c1", title: "Backdrop card", state: "queued" }] });
    const { container } = render(
      <KanbanCardDrawer
        card={card}
        mergeBusy={false}
        onClose={onClose}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "关闭详情" }));
    expect(onClose).toHaveBeenCalledTimes(1);

    // 点抽屉本体不关闭，点遮罩本身才关闭。
    const dialog = screen.getByRole("dialog");
    fireEvent.click(dialog);
    expect(onClose).toHaveBeenCalledTimes(1);
    fireEvent.click(container.firstElementChild as Element);
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("copies a path and shows 已复制 feedback", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    const [card] = toCards({
      cards: [{ id: "c1", title: "Copy card", state: "done", workdir: "/repo/wt" }],
    });
    render(
      <KanbanCardDrawer
        card={card}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "复制工作目录" }));
    expect(writeText).toHaveBeenCalledWith("/repo/wt");
    await waitFor(() => expect(screen.getByText("已复制")).toBeTruthy());
  });
  it("正在合并的卡不给任何合并动作，也不留空操作条", () => {
    const onMergeCancel = vi.fn();
    const onMergeRequest = vi.fn();

    // payload 把 `merging` 与 `awaiting_merge` 同时给出：卡片本体与手机端都
    // 先判 `merging` 就 return，抽屉必须同一条判据，否则会冒出一个卡片上
    // 根本没有的「合并」按钮。
    const [awaiting] = toCards({
      cards: [
        {
          id: "c-merge",
          title: "正在合并",
          state: "awaiting_merge",
          kind: "implementation",
          merging: true,
        },
      ],
    });
    const { unmount } = render(
      <KanbanCardDrawer
        card={awaiting}
        mergeBusy
        onClose={vi.fn()}
        onMergeRequest={onMergeRequest}
        onMergeCancel={onMergeCancel}
      />,
    );
    expect(screen.queryByRole("button", { name: "合并" })).toBeNull();
    expect(screen.queryByRole("button", { name: "加入合并队列" })).toBeNull();
    unmount();

    // 队列中的卡同时标了 `merging`：取消按钮同样不该出现，操作条也不该
    // 留下一条只有边框、里面什么按钮都没有的空条。
    const [queued] = toCards({
      cards: [
        {
          id: "c-queued",
          title: "排队中又在合并",
          state: "merge_queued",
          kind: "implementation",
          merging: true,
          merge_queue_position: 1,
        },
      ],
    });
    render(
      <KanbanCardDrawer
        card={queued}
        mergeBusy
        onClose={vi.fn()}
        onMergeRequest={onMergeRequest}
        onMergeCancel={onMergeCancel}
      />,
    );
    expect(screen.queryByRole("button", { name: "取消排队" })).toBeNull();
    // 操作条本身（px-4 py-2）不该只剩一条空边框；顶部 header 是 px-4 py-3，
    // 必须用 py-2 精确区分，否则这条断言会误伤 header。
    expect(
      screen.getByRole("dialog").querySelector("div.py-2.border-b.border-line"),
    ).toBeNull();
  });
});
