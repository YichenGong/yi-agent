/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import type { ComponentProps } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { boardColumns, toCards } from "../lib/kanbanColumns";
import { MobileKanbanView } from "./MobileKanbanView";

const origScrollIntoView = Element.prototype.scrollIntoView;

afterEach(() => {
  cleanup();
  Element.prototype.scrollIntoView = origScrollIntoView;
});

function renderView(
  rawCards: Array<Record<string, unknown>>,
  overrides: Partial<ComponentProps<typeof MobileKanbanView>> = {},
) {
  const columns = boardColumns(toCards({ cards: rawCards }));
  return render(
    <MobileKanbanView
      project="/proj/a"
      columns={columns}
      pendingCards={{}}
      mergeBusy={false}
      doneExpanded={false}
      onToggleDoneExpanded={vi.fn()}
      onMergeRequest={vi.fn()}
      onMergeCancel={vi.fn()}
      {...overrides}
    />,
  );
}

describe("MobileKanbanView", () => {
  it("顶部状态概览条按 COLUMN_ORDER 展示四组计数，待处理非零时高亮", () => {
    renderView([
      { id: "c1", title: "排队卡", state: "queued" },
      { id: "c2", title: "进行卡", state: "running" },
      { id: "c3", title: "待合并卡", state: "awaiting_merge" },
      { id: "c4", title: "完成卡", state: "done" },
    ]);

    const summary = screen.getByRole("navigation", { name: "看板状态概览" });
    const buttons = summary.querySelectorAll("button");
    expect(buttons).toHaveLength(4);
    expect(buttons[0].textContent).toContain("排队中");
    expect(buttons[0].textContent).toContain("1");
    expect(buttons[0].getAttribute("data-highlight")).toBeNull();
    expect(buttons[1].textContent).toContain("进行中");
    expect(buttons[1].getAttribute("data-highlight")).toBeNull();
    expect(buttons[2].textContent).toContain("待处理");
    expect(buttons[2].getAttribute("data-highlight")).toBe("true");
    expect(buttons[3].textContent).toContain("已完成");
    expect(buttons[3].getAttribute("data-highlight")).toBeNull();
  });

  it("空分组收成紧凑单行，已完成默认折叠，点击概览条在展开提交后再滚动定位", () => {
    let cardsVisibleWhenScrolled = false;
    const scrollIntoView = vi.fn(() => {
      cardsVisibleWhenScrolled = screen.queryByText("历史完成卡") !== null;
    });
    Element.prototype.scrollIntoView = scrollIntoView;

    renderView([
      { id: "c1", title: "待合并卡", state: "awaiting_merge", thread_id: "t-1" },
      { id: "c2", title: "历史完成卡", state: "done", thread_id: "t-2" },
    ]);

    // 排队中与进行中为空：单行空态，不渲染空的大块占位
    expect(screen.getAllByText("暂无任务")).toHaveLength(2);
    // 已完成默认折叠，卡片标题不可见
    expect(screen.queryByText("历史完成卡")).toBeNull();

    // 点击顶部「已完成」概览胶囊：先展开渲染内容，再调用 scrollIntoView
    const summary = screen.getByRole("navigation", { name: "看板状态概览" });
    const doneJump = Array.from(summary.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("已完成"),
    )!;
    fireEvent.click(doneJump);

    expect(screen.getByText("历史完成卡")).toBeTruthy();
    expect(scrollIntoView).toHaveBeenCalledWith({
      behavior: "smooth",
      block: "start",
    });
    expect(cardsVisibleWhenScrolled).toBe(true);
  });

  it("shows 置顶 on mobile for queued #2 and hides it for #1", () => {
    const onMergePrioritize = vi.fn();
    renderView(
      [
        { id: "q2", title: "排队第二张", state: "merge_queued", merge_queue_position: 2 },
        { id: "q1", title: "排队第一张", state: "merge_queued", merge_queue_position: 1 },
      ],
      { onMergePrioritize },
    );

    fireEvent.click(screen.getByRole("button", { name: "置顶" }));
    expect(onMergePrioritize).toHaveBeenCalledWith("q2");
    expect(screen.getAllByRole("button", { name: "取消排队" })).toHaveLength(2);
  });

  it("全宽卡片标题允许换行不截断，显示状态副标签与独立操作按钮", () => {
    const onOpenThread = vi.fn();
    const onMergeRequest = vi.fn();
    const onMergeCancel = vi.fn();

    renderView(
      [
        {
          id: "c1",
          title: "这是一个非常非常长的移动端看板卡片标题用于验证不会单行截断",
          state: "awaiting_merge",
          thread_id: "t-1",
        },
        {
          id: "c2",
          title: "排队合并中的卡",
          state: "merge_queued",
          merge_queue_position: 1,
          thread_id: "t-2",
        },
      ],
      { onOpenThread, onMergeRequest, onMergeCancel, mergeBusy: true },
    );

    const titleBtn = screen.getByRole("button", {
      name: /这是一个非常非常长的移动端看板卡片标题/,
    });
    expect(titleBtn.className).not.toContain("truncate");
    expect(titleBtn.className).toContain("break-words");
    expect(screen.getByText("待合并")).toBeTruthy();
    expect(screen.getByText("合并队列 #1")).toBeTruthy();

    fireEvent.click(titleBtn);
    expect(onOpenThread).toHaveBeenCalledWith("t-1");

    fireEvent.click(screen.getByRole("button", { name: "加入合并队列" }));
    expect(onMergeRequest).toHaveBeenCalledWith("c1");

    fireEvent.click(screen.getByRole("button", { name: "取消排队" }));
    expect(onMergeCancel).toHaveBeenCalledWith("c2");
  });

  it("切换 project 时重置分组折叠状态", () => {
    const columnsA = boardColumns(
      toCards({ cards: [{ id: "d1", title: "A 完成卡", state: "done" }] }),
    );
    const columnsB = boardColumns(
      toCards({ cards: [{ id: "d2", title: "B 完成卡", state: "done" }] }),
    );
    const { rerender } = render(
      <MobileKanbanView
        project="/proj/a"
        columns={columnsA}
        pendingCards={{}}
        mergeBusy={false}
        doneExpanded={false}
        onToggleDoneExpanded={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: /已完成 \(1\)/ }));
    expect(screen.getByText("A 完成卡")).toBeTruthy();

    rerender(
      <MobileKanbanView
        project="/proj/b"
        columns={columnsB}
        pendingCards={{}}
        mergeBusy={false}
        doneExpanded={false}
        onToggleDoneExpanded={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );
    // 切换项目后「已完成」应回到默认折叠态
    expect(screen.queryByText("B 完成卡")).toBeNull();
  });

  it("merging 卡片只展示状态副标签不渲染操作按钮，topNotices 渲染在滚动区内", () => {
    const { container } = renderView(
      [
        {
          id: "m1",
          title: "正在合并的卡",
          state: "running",
          merging: true,
          thread_id: "t-m1",
        },
      ],
      { topNotices: <div role="alert">合并提示</div> },
    );

    const card = screen.getByRole("button", { name: /正在合并的卡/ }).closest("li")!;
    expect(within(card).getByText("合并中")).toBeTruthy();
    // 只有标题按钮，没有合并/取消操作按钮
    expect(within(card).getAllByRole("button")).toHaveLength(1);

    const scroller = container.querySelector("[data-mobile-kanban] > div")!;
    expect(within(scroller as HTMLElement).getByRole("alert").textContent).toBe(
      "合并提示",
    );
  });

  it("有筛选条件且全板无匹配时显示「没有匹配的卡片」与可用的「清除筛选」", () => {
    const onClearFilters = vi.fn();
    // columns 已经是过滤后的结果（空），totalColumns 保留未过滤的卡：
    // 这正是「有卡但被筛没」的真实输入形状。
    const totalColumns = boardColumns(
      toCards({ cards: [{ id: "c1", title: "被筛掉的卡", state: "queued" }] }),
    );
    const emptyColumns = boardColumns([]);
    render(
      <MobileKanbanView
        project="/proj/a"
        columns={emptyColumns}
        totalColumns={totalColumns}
        isFiltered
        onClearFilters={onClearFilters}
        pendingCards={{}}
        mergeBusy={false}
        doneExpanded={false}
        onToggleDoneExpanded={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );

    expect(screen.getByText("没有匹配的卡片")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "清除筛选" }));
    expect(onClearFilters).toHaveBeenCalledTimes(1);
  });

  it("部分筛选时分组头显示 visible / total，提示有卡被筛掉", () => {
    // 同一列里过滤后还剩 1 张，未过滤总数是 2：分组头应显示 `1 / 2`。
    const totalColumns = boardColumns(
      toCards({
        cards: [
          { id: "c1", title: "命中的卡", state: "queued" },
          { id: "c2", title: "被筛掉的卡", state: "queued" },
        ],
      }),
    );
    const visibleColumns = boardColumns(
      toCards({ cards: [{ id: "c1", title: "命中的卡", state: "queued" }] }),
    );
    render(
      <MobileKanbanView
        project="/proj/a"
        columns={visibleColumns}
        totalColumns={totalColumns}
        isFiltered
        onClearFilters={vi.fn()}
        pendingCards={{}}
        mergeBusy={false}
        doneExpanded={false}
        onToggleDoneExpanded={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );

    // 「排队中」既是概览格也是分组头，两者名字都含它；分组头带 aria-expanded，
    // 概览格没有，以此唯一锁定分组头。
    const header = screen
      .getAllByRole("button", { name: /排队中/ })
      .find((el) => el.hasAttribute("aria-expanded"))!;
    expect(header.textContent).toContain("1 / 2");
    // 只剩一张可见卡；另一张不再渲染。
    expect(screen.getByText("命中的卡")).toBeTruthy();
    expect(screen.queryByText("被筛掉的卡")).toBeNull();
  });

  it("点标题调用 onSelectCard 打开抽屉语义；快捷「打开会话」按钮直接进会话", () => {
    const onSelectCard = vi.fn();
    const onOpenThread = vi.fn();
    renderView(
      [
        {
          id: "c1",
          title: "可选中看详情的卡",
          state: "running",
          thread_id: "t-1",
        },
      ],
      { onSelectCard, onOpenThread },
    );

    // 标题按钮：交给宿主打开抽屉，不再直接跳会话。
    fireEvent.click(
      screen.getByRole("button", { name: /可选中看详情的卡/ }),
    );
    expect(onSelectCard).toHaveBeenCalledWith("c1");
    expect(onOpenThread).not.toHaveBeenCalled();

    // 右上角快捷入口：一步直达会话。
    fireEvent.click(screen.getByRole("button", { name: "打开会话" }));
    expect(onOpenThread).toHaveBeenCalledWith("t-1");
  });
  it("正在合并的卡不给任何合并动作（与桌面卡片同一条判据）", () => {
    const onMergeCancel = vi.fn();
    const onMergeRequest = vi.fn();

    // payload 把 `merging` 与 `awaiting_merge` 同时给出。旧实现只在
    // `merge_queued` 分支上额外判了 `!merging`，`awaiting_merge` 分支没有兜底，
    // 于是合并中的卡会冒出一个「合并」按钮（点了没有语义）。桌面卡片是先判
    // `merging` 直接 return，手机端必须走同一条判据。
    renderView(
      [
        {
          id: "c1",
          title: "正在合并的卡",
          state: "awaiting_merge",
          merging: true,
          thread_id: "t-1",
        },
      ],
      { onMergeCancel, onMergeRequest, mergeBusy: true },
    );

    expect(screen.queryByRole("button", { name: "取消排队" })).toBeNull();
    expect(screen.queryByRole("button", { name: "加入合并队列" })).toBeNull();
    expect(screen.queryByRole("button", { name: "合并" })).toBeNull();
  });

  it("在移动端卡片上渲染依赖摘要、异常高亮、下游角标与关联高亮", () => {
    const waiting = {
      id: "waiting",
      title: "等待卡",
      state: "queued",
      depends_on: ["a"],
      blocked_by: [{ id: "a", title: "前置 A", state: "running", reason: "waiting" }],
    };
    const abnormal = {
      id: "abnormal",
      title: "异常卡",
      state: "queued",
      depends_on: ["x"],
      blocked_by: [{ id: "x", title: "前置 X", state: "failed", reason: "failed" }],
      dependents: [
        { id: "d1", title: "下游一", state: "queued" },
        { id: "d2", title: "下游二", state: "queued" },
      ],
    };
    const { container } = renderView([waiting, abnormal], {
      relatedCardIds: { waiting: "upstream", abnormal: "downstream" },
    });

    expect(screen.getByText("等待前置")).toBeTruthy();
    expect(screen.getByText("前置已失败")).toBeTruthy();

    // 「等待前置」带链条图标；异常卡不带上它。
    expect(
      container
        .querySelector('[data-card-id="waiting"]')!
        .querySelector("[data-waiting-deps]"),
    ).not.toBeNull();
    expect(
      container
        .querySelector('[data-card-id="abnormal"]')!
        .querySelector("[data-waiting-deps]"),
    ).toBeNull();

    const summaries = container.querySelectorAll("[data-dependency-summary]");
    expect(summaries).toHaveLength(2);
    expect(summaries[0].textContent).toBe("等「前置 A」合并");
    expect(summaries[1].textContent).toBe("前置「前置 X」已失败");
    expect(summaries[1].getAttribute("data-abnormal")).toBe("true");

    const badge = container.querySelector("[data-blocking-count]");
    expect(badge?.textContent).toBe("阻塞 2 项");

    // 关联高亮：选中卡的上游/下游各一块。
    expect(
      container.querySelector('[data-related="upstream"]')?.textContent,
    ).toContain("等待卡");
    expect(
      container.querySelector('[data-related="downstream"]')?.textContent,
    ).toContain("异常卡");
    // 普通卡没有任何额外视觉噪音。
    expect(container.querySelectorAll("[data-dependency-summary]").length).toBe(2);

    // 关联高亮与普通外框互斥：高亮卡不再带 `border-line`。
    const highlighted = container.querySelector('[data-related="upstream"]')!;
    expect(highlighted.className).toContain("border-trace-info/60");
    expect(highlighted.className).not.toContain("border-line ");
  });

  it("无依赖的普通卡不渲染依赖摘要或角标", () => {
    const { container } = renderView([{ id: "plain", title: "普通卡", state: "queued" }]);
    expect(container.querySelector("[data-dependency-summary]")).toBeNull();
    expect(container.querySelector("[data-blocking-count]")).toBeNull();
    expect(container.querySelector("[data-related]")).toBeNull();
  });
});
