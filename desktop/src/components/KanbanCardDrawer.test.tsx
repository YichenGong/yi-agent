/** @vitest-environment jsdom */
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { type KanbanCard, toCards } from "../lib/kanbanColumns";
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

  it("shows 置顶 in the drawer for queued #2 and hides it for #1", () => {
    const onMergePrioritize = vi.fn();
    const [second, first] = toCards({
      cards: [
        { id: "q2", title: "Second", state: "merge_queued", merge_queue_position: 2 },
        { id: "q1", title: "First", state: "merge_queued", merge_queue_position: 1 },
      ],
    });

    const { rerender } = render(
      <KanbanCardDrawer
        card={second}
        mergeBusy
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onMergePrioritize={onMergePrioritize}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "置顶" }));
    expect(onMergePrioritize).toHaveBeenCalledWith("q2");

    rerender(
      <KanbanCardDrawer
        card={first}
        mergeBusy
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onMergePrioritize={onMergePrioritize}
      />,
    );
    expect(screen.queryByRole("button", { name: "置顶" })).toBeNull();
    expect(screen.getByRole("button", { name: "取消排队" })).toBeTruthy();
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

describe("KanbanCardDrawer dependency section", () => {
  /** 四张前置（等待/已归档已完成/失败/已删除）+ 一张下游，覆盖抽屉的每一档。 */
  const dependencyCards = () =>
    toCards({
      cards: [
        {
          id: "target",
          title: "目标卡",
          state: "queued",
          kind: "implementation",
          depends_on: ["waiter", "archived", "failed-dep", "gone"],
          dependency_items: [
            { id: "waiter", title: "等待中的前置", state: "running", archived: false, status: "waiting" },
            { id: "archived", title: "已归档前置", state: "done", archived: true, status: "satisfied" },
            { id: "failed-dep", title: "失败的前置", state: "failed", archived: false, status: "failed" },
            { id: "gone", title: "被删的前置", state: null, archived: false, status: "missing" },
          ],
          blocked_by: [
            { id: "waiter", title: "等待中的前置", state: "running", reason: "waiting" },
            { id: "failed-dep", title: "失败的前置", state: "failed", reason: "failed" },
            { id: "gone", title: "被删的前置", state: null, reason: "missing" },
          ],
          dependents: [{ id: "child", title: "下游卡", state: "queued" }],
        },
        { id: "waiter", title: "等待中的前置", state: "running" },
        { id: "failed-dep", title: "失败的前置", state: "failed" },
        { id: "child", title: "下游卡", state: "queued", depends_on: ["target"] },
        { id: "candidate", title: "可选的无关卡", state: "queued" },
        { id: "idea", title: "未排期的想法", state: "pre_queued" },
      ],
    });

  it("逐条展示前置（含已归档、失败、已删除）与下游，且给出状态徽章", () => {
    const cards = dependencyCards();
    const target = cards.find((card) => card.id === "target")!;
    render(
      <KanbanCardDrawer
        card={target}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={cards}
        onSelectCard={vi.fn()}
      />,
    );

    const section = screen.getByRole("region", { name: "依赖关系" });
    expect(within(section).getByText("等待中的前置")).toBeTruthy();
    expect(within(section).getByText("已归档前置")).toBeTruthy();
    expect(within(section).getByText("失败的前置")).toBeTruthy();
    expect(within(section).getByText("被删的前置")).toBeTruthy();
    expect(within(section).getByText("下游卡")).toBeTruthy();

    // 语义状态徽章：已满足 / 进行中 / 已失败 / 已删除。
    expect(within(section).getByText("已完成")).toBeTruthy();
    expect(within(section).getByText("执行中")).toBeTruthy();
    expect(within(section).getByText("失败")).toBeTruthy();
    expect(within(section).getAllByText("已删除").length).toBeGreaterThan(0);

    // 归档项与板面上不存在的项要显式标注，不能让人以为漏了。
    expect(within(section).getByText("已归档")).toBeTruthy();
  });

  it("点击板面上存在的前置/下游会切换抽屉，归档与已删除项不可跳转", () => {
    const cards = dependencyCards();
    const target = cards.find((card) => card.id === "target")!;
    const onSelectCard = vi.fn();
    render(
      <KanbanCardDrawer
        card={target}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={cards}
        onSelectCard={onSelectCard}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: /等待中的前置/ }));
    expect(onSelectCard).toHaveBeenLastCalledWith("waiter");
    fireEvent.click(screen.getByRole("button", { name: /下游卡/ }));
    expect(onSelectCard).toHaveBeenLastCalledWith("child");

    // 已归档 / 已删除：不在板面上，没有可跳转的按钮。
    expect(screen.queryByRole("button", { name: /已归档前置/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /被删的前置/ })).toBeNull();
  });

  it("queued + implementation：可移除前置、可从候选里添加，提交整份列表", async () => {
    const cards = dependencyCards();
    const target = cards.find((card) => card.id === "target")!;
    const onSetDeps = vi.fn().mockResolvedValue(undefined);
    render(
      <KanbanCardDrawer
        card={target}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={cards}
        onSelectCard={vi.fn()}
        onSetDeps={onSetDeps}
      />,
    );

    const section = screen.getByRole("region", { name: "依赖关系" });
    fireEvent.click(
      within(section).getByRole("button", { name: "移除前置 等待中的前置" }),
    );
    expect(onSetDeps).toHaveBeenLastCalledWith("target", [
      "archived",
      "failed-dep",
      "gone",
    ]);
    // 提交在途时控件禁用（防重复点击），等它落定再继续下一次编辑。
    await waitFor(() => expect(onSetDeps).toHaveBeenCalledTimes(1));

    // 候选列表：只有板面上存在、非 pre_queued、未被引用、不成环的卡。
    fireEvent.change(
      within(section).getByRole("searchbox", { name: "搜索前置依赖" }),
      { target: { value: "可选" } },
    );
    fireEvent.click(within(section).getByRole("button", { name: /可选的无关卡/ }));
    // 第二次编辑必须基于「刚移除 waiter 之后」的列表：宿主的快照还没刷新，
    // 若仍拿旧 `dependsOn` 拼，被移除的 waiter 会悄悄回魂。
    expect(onSetDeps).toHaveBeenLastCalledWith("target", [
      "archived",
      "failed-dep",
      "gone",
      "candidate",
    ]);
    expect(within(section).queryByText("未排期的想法")).toBeNull();
    await waitFor(() => expect(onSetDeps).toHaveBeenCalledTimes(2));
  });

  it("提交失败时在区块内就地展示错误，且不吞掉异常", async () => {
    const cards = dependencyCards();
    const target = cards.find((card) => card.id === "target")!;
    const onSetDeps = vi.fn().mockRejectedValue(new Error("card is no longer queued"));
    render(
      <KanbanCardDrawer
        card={target}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={cards}
        onSelectCard={vi.fn()}
        onSetDeps={onSetDeps}
      />,
    );

    const section = screen.getByRole("region", { name: "依赖关系" });
    fireEvent.click(
      within(section).getByRole("button", { name: "移除前置 等待中的前置" }),
    );
    expect(await within(section).findByRole("alert")).toBeTruthy();
    expect(within(section).getByText(/card is no longer queued/)).toBeTruthy();
  });

  it("非 queued 或合并卡：只读，不出现添加/移除控件", () => {
    const [running] = toCards({
      cards: [
        {
          id: "run",
          title: "执行中的卡",
          state: "running",
          kind: "implementation",
          depends_on: ["dep"],
          dependency_items: [
            { id: "dep", title: "前置卡", state: "done", archived: false, status: "satisfied" },
          ],
        },
        { id: "dep", title: "前置卡", state: "done" },
      ],
    });
    const { unmount } = render(
      <KanbanCardDrawer
        card={running}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={[running]}
        onSelectCard={vi.fn()}
        onSetDeps={vi.fn()}
      />,
    );
    const section = screen.getByRole("region", { name: "依赖关系" });
    // 前置清单仍保留，供追溯。
    expect(within(section).getByText("前置卡")).toBeTruthy();
    expect(within(section).queryByRole("button", { name: /移除前置/ })).toBeNull();
    expect(within(section).queryByRole("searchbox")).toBeNull();
    unmount();

    // 合并卡同样只读（`kind === "merge"`）。
    const [merge] = toCards({
      cards: [
        {
          id: "mrg",
          title: "合并卡",
          state: "queued",
          kind: "merge",
          depends_on: ["dep"],
          dependency_items: [
            { id: "dep", title: "前置卡", state: "done", archived: false, status: "satisfied" },
          ],
        },
      ],
    });
    render(
      <KanbanCardDrawer
        card={merge}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={[merge]}
        onSelectCard={vi.fn()}
        onSetDeps={vi.fn()}
      />,
    );
    const mergeSection = screen.getByRole("region", { name: "依赖关系" });
    expect(within(mergeSection).queryByRole("button", { name: /移除前置/ })).toBeNull();
    expect(within(mergeSection).queryByRole("searchbox")).toBeNull();
  });

  it("只读态且没有任何依赖时隐藏整个依赖区块", () => {
    const [plain] = toCards({
      cards: [{ id: "plain", title: "没有依赖的卡", state: "done", kind: "implementation" }],
    });
    render(
      <KanbanCardDrawer
        card={plain}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={[plain]}
        onSelectCard={vi.fn()}
        onSetDeps={vi.fn()}
      />,
    );
    expect(screen.queryByRole("region", { name: "依赖关系" })).toBeNull();
  });

  it("可编辑但没有候选时给出空候选提示", () => {
    const cards = toCards({
      cards: [
        {
          id: "solo",
          title: "孤卡",
          state: "queued",
          kind: "implementation",
          depends_on: ["idea"],
          dependency_items: [
            { id: "idea", title: "想法卡", state: "pre_queued", archived: false, status: "waiting" },
          ],
        },
        { id: "idea", title: "想法卡", state: "pre_queued" },
      ],
    });
    const editable = cards.find((card) => card.id === "solo")!;
    render(
      <KanbanCardDrawer
        card={editable}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={cards}
        onSelectCard={vi.fn()}
        onSetDeps={vi.fn()}
      />,
    );
    const section = screen.getByRole("region", { name: "依赖关系" });
    expect(within(section).getByText("没有可添加的前置卡")).toBeTruthy();
  });
});

describe("KanbanCardDrawer dependency section — card switch while a submit is in flight", () => {
  /**
   * 两张都可编辑、各带一条不同前置的卡。
   *
   * 判定方式：换卡后在**乙卡**上再提交一次，看发出去的列表里是否还含乙卡
   * 自己的前置。若甲卡的旧列表串味成乙卡的草稿，乙卡的前置就会丢。
   */
  const switchCards = () =>
    toCards({
      cards: [
        {
          id: "alpha",
          title: "甲卡",
          state: "queued",
          kind: "implementation",
          depends_on: ["dep-a"],
          dependency_items: [
            { id: "dep-a", title: "甲的前置", state: "done", archived: false, status: "satisfied" },
          ],
        },
        { id: "dep-a", title: "甲的前置", state: "done" },
        {
          id: "beta",
          title: "乙卡",
          state: "queued",
          kind: "implementation",
          depends_on: ["dep-b"],
          dependency_items: [
            { id: "dep-b", title: "乙的前置", state: "done", archived: false, status: "satisfied" },
          ],
        },
        { id: "dep-b", title: "乙的前置", state: "done" },
        { id: "spare", title: "备用卡", state: "queued" },
      ],
    });

  const drawer = (
    card: ReturnType<typeof switchCards>[number],
    onSetDeps: (cardId: string, dependsOn: string[]) => Promise<void>,
  ) => {
    const cards = switchCards();
    return (
      <KanbanCardDrawer
        card={cards.find((entry) => entry.id === card.id)!}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        allCards={cards}
        onSelectCard={vi.fn()}
        onSetDeps={onSetDeps}
      />
    );
  };

  it("换卡后旧请求 resolve：旧卡的列表不能变成新卡的草稿", async () => {
    const cards = switchCards();
    const alpha = cards.find((card) => card.id === "alpha")!;
    const beta = cards.find((card) => card.id === "beta")!;
    // 用对象容器持有 resolve/reject：`let x: F | null` 会被 TS 的控制流
    // 收窄成 `never`，取到的句柄就没法调用。
    const pending: { settle?: () => void } = {};
    const onSetDeps = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          pending.settle = resolve;
        }),
    );

    const { rerender } = render(drawer(alpha, onSetDeps));
    const firstSection = screen.getByRole("region", { name: "依赖关系" });
    fireEvent.click(
      within(firstSection).getByRole("button", { name: "移除前置 甲的前置" }),
    );
    await waitFor(() => expect(onSetDeps).toHaveBeenCalledTimes(1));

    // 提交还在途，把抽屉切到乙卡；甲卡的请求随后才落定。
    rerender(drawer(beta, onSetDeps));
    pending.settle?.();
    const secondSection = screen.getByRole("region", { name: "依赖关系" });
    await waitFor(() =>
      expect(within(secondSection).queryByText("提交中…")).toBeNull(),
    );

    // 在乙卡上添加一个候选：发出去的列表必须以乙卡自己的前置打底。
    fireEvent.click(within(secondSection).getByRole("button", { name: /备用卡/ }));
    await waitFor(() => expect(onSetDeps).toHaveBeenCalledTimes(2));
    expect(onSetDeps).toHaveBeenLastCalledWith("beta", ["dep-b", "spare"]);
  });

  it("换卡后旧请求 reject：旧卡的错误不能挂到新卡上", async () => {
    const cards = switchCards();
    const alpha = cards.find((card) => card.id === "alpha")!;
    const beta = cards.find((card) => card.id === "beta")!;
    const pending: { fail?: (error: Error) => void } = {};
    const onSetDeps = vi.fn(
      () =>
        new Promise<void>((_resolve, reject) => {
          pending.fail = reject;
        }),
    );

    const { rerender } = render(drawer(alpha, onSetDeps));
    const firstSection = screen.getByRole("region", { name: "依赖关系" });
    fireEvent.click(
      within(firstSection).getByRole("button", { name: "移除前置 甲的前置" }),
    );
    await waitFor(() => expect(onSetDeps).toHaveBeenCalledTimes(1));

    rerender(drawer(beta, onSetDeps));
    pending.fail?.(new Error("甲卡的更新被拒"));

    // 先让旧请求的 catch/finally 真正跑完（宏任务），再断言「没挂错人」；
    // 否则断言只是抢在微任务之前跑，恒真而没有证明力。
    await new Promise((resolve) => setTimeout(resolve, 0));

    const secondSection = screen.getByRole("region", { name: "依赖关系" });
    expect(within(secondSection).queryByRole("alert")).toBeNull();
    expect(within(secondSection).queryByText(/甲卡的更新被拒/)).toBeNull();

    // 而且乙卡要仍然可用：旧请求的 finally 不能把新卡的忙碌态提前收走，
    // 也不能留下任何挡住下一次编辑的状态。
    fireEvent.click(within(secondSection).getByRole("button", { name: /备用卡/ }));
    await waitFor(() => expect(onSetDeps).toHaveBeenCalledTimes(2));
    expect(onSetDeps).toHaveBeenLastCalledWith("beta", ["dep-b", "spare"]);
  });
});

describe("KanbanCardDrawer resume stale", () => {
  /**
   * 只有「实现卡 + 仍 running + 未合并 + 已失联 + 有原会话」才够格手动恢复。
   * 每一档缺失都要单独验：恢复会往原会话里热追加指令，多给一个按钮就是多在
   * 一条不该续跑的会话上开洞。
   */
  it("失联的 running 实现卡渲染「恢复并继续」，点击回调带上 card.id", () => {
    const onResumeStale = vi.fn();
    const [card] = toCards({
      cards: [
        {
          id: "stale-1",
          title: "失联卡",
          state: "running",
          kind: "implementation",
          stale: true,
          thread_id: "t-stale",
        },
      ],
    });
    render(
      <KanbanCardDrawer
        card={card}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onResumeStale={onResumeStale}
      />,
    );
    const button = screen.getByRole("button", { name: "恢复并继续" });
    expect((button as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(button);
    expect(onResumeStale).toHaveBeenCalledWith("stale-1");
  });

  it.each([
    [
      "非 stale 的 running 卡",
      { id: "c1", title: "在跑", state: "running", kind: "implementation", thread_id: "t-1" },
    ],
    [
      "非 running 的卡",
      {
        id: "c2",
        title: "待合并",
        state: "awaiting_merge",
        kind: "implementation",
        stale: true,
        thread_id: "t-2",
      },
    ],
    [
      "正在合并的卡",
      {
        id: "c3",
        title: "合并中",
        state: "running",
        kind: "implementation",
        stale: true,
        merging: true,
        thread_id: "t-3",
      },
    ],
    [
      "合并任务卡",
      {
        id: "c4",
        title: "合并任务",
        state: "running",
        kind: "merge",
        stale: true,
        thread_id: "t-4",
      },
    ],
    [
      "缺 threadId 的失联卡",
      {
        id: "c5",
        title: "无会话",
        state: "running",
        kind: "implementation",
        stale: true,
      },
    ],
  ])("%s不渲染恢复按钮", (_label, payload) => {
    const [card] = toCards({ cards: [payload] });
    render(
      <KanbanCardDrawer
        card={card}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onResumeStale={vi.fn()}
      />,
    );
    expect(screen.queryByRole("button", { name: /恢复/ })).toBeNull();
  });

  it("未提供 onResumeStale 时不渲染恢复按钮", () => {
    const [card] = toCards({
      cards: [
        {
          id: "stale-1",
          title: "失联卡",
          state: "running",
          kind: "implementation",
          stale: true,
          thread_id: "t-stale",
        },
      ],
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
    expect(screen.queryByRole("button", { name: /恢复/ })).toBeNull();
  });

  const staleResumeCard = () =>
    toCards({
      cards: [
        {
          id: "stale-1",
          title: "失联卡",
          state: "running",
          kind: "implementation",
          stale: true,
          thread_id: "t-stale",
        },
      ],
    })[0];

  it("pendingAction=resume 时按钮禁用并显示「恢复中…」", () => {
    render(
      <KanbanCardDrawer
        card={staleResumeCard()}
        pendingAction="resume"
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onResumeStale={vi.fn()}
      />,
    );
    const button = screen.getByRole("button", { name: "恢复中…" });
    expect((button as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByRole("button", { name: "恢复并继续" })).toBeNull();
  });

  it("card.resumePending 为 true 时按钮同样禁用并显示「恢复中…」", () => {
    const [card] = toCards({
      cards: [
        {
          id: "stale-1",
          title: "失联卡",
          state: "running",
          kind: "implementation",
          stale: true,
          thread_id: "t-stale",
          resume_pending: true,
        },
      ],
    });
    render(
      <KanbanCardDrawer
        card={card}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onResumeStale={vi.fn()}
      />,
    );
    const button = screen.getByRole("button", { name: "恢复中…" });
    expect((button as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("cancel card action", () => {
  /** 用 `toCards` 造卡，保证断言读的是真实转换后的 `KanbanCard` 快照。 */
  function makeCard(
    over: Partial<KanbanCard> & { id: string; state: string },
  ): KanbanCard {
    const { id, state, title, merging, dependents, ...rest } = over;
    const [card] = toCards({
      cards: [
        {
          id,
          state,
          title: title ?? id,
          merging: merging ?? false,
          dependents,
          ...rest,
        },
      ],
    });
    return card;
  }

  it("shows cancel button for all non-terminal states and hides for terminal states", () => {
    const onCancelCard = vi.fn();
    for (const state of [
      "pre_queued",
      "queued",
      "running",
      "needs_you",
      "awaiting_merge",
      "merge_queued",
      "merging",
    ]) {
      const { unmount } = render(
        <KanbanCardDrawer
          card={makeCard({ id: `c-${state}`, state })}
          mergeBusy={false}
          onClose={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
          onCancelCard={onCancelCard}
        />,
      );
      expect(screen.getByRole("button", { name: "取消任务" })).toBeTruthy();
      unmount();
    }

    for (const state of ["done", "failed", "cancelled"]) {
      const { unmount } = render(
        <KanbanCardDrawer
          card={makeCard({ id: `c-${state}`, state })}
          mergeBusy={false}
          onClose={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={vi.fn()}
          onCancelCard={onCancelCard}
        />,
      );
      expect(screen.queryByRole("button", { name: "取消任务" })).toBeNull();
      unmount();
    }
  });

  it("requires inline confirmation before calling onCancelCard and resets on card switch", () => {
    const onCancelCard = vi.fn();
    const { rerender } = render(
      <KanbanCardDrawer
        card={makeCard({ id: "c-1", state: "queued" })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={onCancelCard}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    expect(screen.getByText("取消后不可恢复，卡片将进入已取消状态。")).toBeTruthy();
    expect(onCancelCard).not.toHaveBeenCalled();

    // 暂不取消
    fireEvent.click(screen.getByRole("button", { name: "暂不取消" }));
    expect(screen.queryByText("取消后不可恢复，卡片将进入已取消状态。")).toBeNull();

    // 再次展开并切换卡片应自动收起
    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    rerender(
      <KanbanCardDrawer
        card={makeCard({ id: "c-2", state: "queued" })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={onCancelCard}
      />,
    );
    expect(screen.queryByText("取消后不可恢复，卡片将进入已取消状态。")).toBeNull();

    // 展开并确认取消
    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    fireEvent.click(screen.getByRole("button", { name: "确认取消" }));
    expect(onCancelCard).toHaveBeenCalledWith("c-2");
  });

  it("renders dynamic warnings for running, merging, and active dependents", () => {
    const { rerender } = render(
      <KanbanCardDrawer
        card={makeCard({
          id: "c-run",
          state: "running",
          merging: false,
          dependents: [
            { id: "d1", title: "Dep 1", state: "queued" },
            { id: "d2", title: "Dep 2", state: "running" },
            { id: "d3", title: "Dep 3", state: "done" },
          ],
        })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    expect(
      screen.getByText("将尝试中止当前执行中的会话（worktree 与分支会保留）。"),
    ).toBeTruthy();
    expect(screen.getByText("将阻塞 2 张依赖此任务的下游卡片。")).toBeTruthy();

    rerender(
      <KanbanCardDrawer
        card={makeCard({ id: "c-merge", state: "running", merging: true })}
        mergeBusy={true}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    expect(
      screen.getByText(
        "该任务正在合并，取消将尝试中止合并会话，并在主仓库安全后释放合并锁。",
      ),
    ).toBeTruthy();
    expect(
      screen.queryByText("将尝试中止当前执行中的会话（worktree 与分支会保留）。"),
    ).toBeNull();
  });

  it("collapses the confirmation panel when the card becomes terminal", () => {
    const onCancelCard = vi.fn();
    const { rerender } = render(
      <KanbanCardDrawer
        card={makeCard({ id: "c-done", state: "queued" })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={onCancelCard}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "取消任务" }));
    expect(screen.getByText("取消后不可恢复，卡片将进入已取消状态。")).toBeTruthy();

    rerender(
      <KanbanCardDrawer
        card={makeCard({ id: "c-done", state: "cancelled" })}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={onCancelCard}
      />,
    );
    expect(screen.queryByText("取消后不可恢复，卡片将进入已取消状态。")).toBeNull();
  });

  it("disables cancel while a cancel request is in flight and labels it cancelling", () => {
    render(
      <KanbanCardDrawer
        card={makeCard({ id: "c-inflight", state: "queued" })}
        pendingAction="cancelCard"
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
        onCancelCard={vi.fn()}
      />,
    );
    const button = screen.getByRole("button", { name: "取消中…" });
    expect((button as HTMLButtonElement).disabled).toBe(true);
  });

  it("keeps merge queue cancel separate from task cancel on merge_queued cards", () => {
    const onMergeCancel = vi.fn();
    const onCancelCard = vi.fn();
    render(
      <KanbanCardDrawer
        card={makeCard({ id: "c-mq", state: "merge_queued" })}
        mergeBusy={true}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={onMergeCancel}
        onCancelCard={onCancelCard}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "取消排队" }));
    expect(onMergeCancel).toHaveBeenCalledWith("c-mq");
    expect(onCancelCard).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "取消任务" })).toBeTruthy();
  });
});
