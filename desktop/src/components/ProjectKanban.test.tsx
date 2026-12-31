/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { formatLocalDateKey } from "../lib/kanbanActivity";
import { ProjectKanban } from "./ProjectKanban";

const callWith = (payload: unknown) => vi.fn().mockResolvedValue(payload);

/**
 * 按列取该列的 DOM 容器。新列头把「列名」与「计数胶囊」拆成两个节点，
 * 旧的 `已完成 (12)` 单串断言不再成立，改为在列容器内分别断言。
 */
const kanbanColumn = (column: string) =>
  document.querySelector(`[data-kanban-column="${column}"]`) as HTMLElement | null;


afterEach(() => {
  cleanup();
  // 假定时器必须在每个用例后复位：断言失败时用例内的恢复语句不会执行，
  // 泄漏到后续用例会让 waitFor / findBy* 全部超时，掩盖真正的失败原因。
  vi.useRealTimers();
});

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

  it("explains each unavailable reason instead of leaving a blank region", async () => {
    const cases: Array<{
      name: string;
      reason: string;
      detail: string;
      expected: RegExp;
    }> = [
      {
        name: "starting",
        reason: "starting",
        detail: "spawning daemon",
        expected: /正在启动看板服务/,
      },
      {
        name: "busy",
        reason: "busy",
        detail: "read timed out",
        expected: /看板响应较慢/,
      },
      {
        name: "disabled",
        reason: "disabled",
        detail: "superpowers_kanban switch is off",
        expected: /看板已暂停/,
      },
      {
        name: "not_added",
        reason: "not_added",
        detail: "no manifest and not registered",
        expected: /该项目尚未启用看板/,
      },
    ];

    for (const { name, reason, detail, expected } of cases) {
      cleanup();
      const call = callWith({ state: "unavailable", reason, detail });
      render(<ProjectKanban enabled project="/proj/a" call={call} />);
      expect(await screen.findByText(expected), name).toBeTruthy();
      expect(screen.queryByText(/看板暂时不可用/), name).toBeNull();
    }
    // starting 时也不该出现「立即重试」。
    cleanup();
    const startingCall = callWith({
      state: "unavailable",
      reason: "starting",
      detail: "spawning daemon",
    });
    render(<ProjectKanban enabled project="/proj/a" call={startingCall} />);
    expect(await screen.findByText(/正在启动看板服务/)).toBeTruthy();
    expect(screen.queryByText(/立即重试/)).toBeNull();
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
    // 列头现在是「色点 + 列名 + 独立计数胶囊」，旧的 `排队中 (1)` 单串不存在了。
    // 意图不变：两列都渲染出来，且各自的计数为 1。
    // 列名同时出现在列头与卡片状态徽章里，故用 getAllByText 只验「存在」。
    expect(
      within(kanbanColumn("queued")!).getAllByText("排队中").length,
    ).toBeGreaterThan(0);
    expect(within(kanbanColumn("queued")!).getByText("1")).toBeTruthy();
    expect(
      within(kanbanColumn("doing")!).getAllByText("进行中").length,
    ).toBeGreaterThan(0);
    expect(within(kanbanColumn("doing")!).getByText("1")).toBeTruthy();
  });

  it("空队列时四列框体与「暂无任务」占位都在，不是一片空白", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    const { container } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );

    // 四列标题都在，且每列计数为 0——空队列也要让人看见「板子的形状」。
    for (const [column, title] of [
      ["queued", "排队中"],
      ["doing", "进行中"],
      ["needDecision", "待处理"],
      ["done", "已完成"],
    ] as const) {
      const el = await waitFor(() => {
        const found = kanbanColumn(column);
        expect(found).not.toBeNull();
        return found!;
      });
      expect(within(el).getByText(title)).toBeTruthy();
      expect(within(el).getByText("0")).toBeTruthy();
    }
    // 每列各有自己的占位，四份而不是一份。
    expect(screen.getAllByText("暂无任务")).toHaveLength(4);
    expect(screen.getByText("0 张卡")).toBeTruthy();
    // 每列都有独立框体：用稳定的 `data-kanban-column` 结构钩子断言，而不是
    // 脆弱的 `min-h-36` 类名——后者只是视觉尺寸，将来调整高度时不该让
    // 「四列都渲染了」这条意图失败。
    expect(container.querySelectorAll("[data-kanban-column]")).toHaveLength(4);
  });

  it("点卡片标题打开详情抽屉，抽屉里的「打开执行会话」跳会话；快捷按钮直接跳会话", async () => {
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

    // 意图从「点标题即跳会话」改为「点标题看详情」：抽屉是新的默认行为。
    fireEvent.click(await screen.findByText("可点"));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("可点")).toBeTruthy();
    // 此时还没跳走：详情抽屉是原地展开，不打断看板浏览。
    expect(onOpenThread).not.toHaveBeenCalled();

    fireEvent.click(
      within(dialog).getByRole("button", { name: "打开执行会话" }),
    );
    expect(onOpenThread).toHaveBeenCalledWith("t-9");
  });

  it("卡片右侧快捷「打开会话」按钮一步直达会话", async () => {
    const onOpenThread = vi.fn();
    const call = callWith({
      state: "ok",
      board: {
        cards: [{ id: "a", title: "快捷卡", state: "running", thread_id: "t-7" }],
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
    // 快捷按钮与标题是兄弟节点；它绕过抽屉直接跳会话，保留「一键直达」的老习惯。
    const quick = await screen.findByRole("button", { name: "打开会话" });
    fireEvent.click(quick);
    expect(onOpenThread).toHaveBeenCalledWith("t-7");
    // 直达路径不打开抽屉。
    expect(screen.queryByRole("dialog")).toBeNull();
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

  /**
   * 合并工作流的公共桩：`kanban/board` 一律返回给定卡片，其它方法交给 `action`。
   * 返回的 mock 也用来断言「点了动作之后有没有立刻重读板子」。
   */
  const boardWith = (
    cards: unknown[],
    action?: (method: string, params: Record<string, unknown>) => unknown,
    extraBoard: Record<string, unknown> = {},
  ) =>
    vi
      .fn()
      .mockImplementation(
        async (method: string, params: Record<string, unknown>) => {
          if (method === "kanban/board") {
            return { state: "ok", board: { cards, ...extraBoard } };
          }
          return action ? action(method, params) : { status: "ok" };
        },
      );

  const boardReads = (call: ReturnType<typeof boardWith>) =>
    call.mock.calls.filter(([method]) => method === "kanban/board");
  it("别处没在合并时 awaiting_merge 显示「合并」，点击调用 mergeRequest 并立即重读", async () => {
    const call = boardWith([
      { id: "c1", title: "待合并卡", state: "awaiting_merge" },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    const merge = await screen.findByRole("button", { name: "合并" });
    const before = boardReads(call).length;
    fireEvent.click(merge);

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/mergeRequest", {
        project: "/proj/a",
        cardId: "c1",
      }),
    );
    // 合并请求改变的是板子状态，界面必须自己拉一次，不能等 5 秒轮询。
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
    // 这次重读是普通读取，不带 retry（retry 会绕过自愈冷却）。
    const reads = boardReads(call);
    expect(reads[reads.length - 1][1]).toEqual({ project: "/proj/a" });
  });

  it("shows 加入合并队列 instead of 合并 when another card is merging or queued or a merge is uncertain", async () => {
    const cases: Array<{
      name: string;
      call: ReturnType<typeof boardWith>;
    }> = [
      {
        name: "another card is merging",
        call: boardWith([
          { id: "m1", title: "正在合并", state: "running", merging: true },
          { id: "c1", title: "待合并卡", state: "awaiting_merge" },
        ]),
      },
      {
        name: "another card is in the merge queue",
        call: boardWith([
          { id: "q1", title: "排队卡", state: "merge_queued", merge_queue_position: 1 },
          { id: "c1", title: "待合并卡", state: "awaiting_merge" },
        ]),
      },
      {
        name: "merge is uncertain (mergeBusy)",
        call: boardWith(
          [
            { id: "c1", title: "已完成的卡", state: "done" },
            { id: "c2", title: "待合并卡", state: "awaiting_merge" },
          ],
          undefined,
          uncertainExtra,
        ),
      },
    ];

    for (const { name, call } of cases) {
      cleanup();
      render(<ProjectKanban enabled project="/proj/a" call={call} />);
      expect(
        await screen.findByRole("button", { name: "加入合并队列" }),
        name,
      ).toBeTruthy();
      expect(screen.queryByRole("button", { name: "合并" }), name).toBeNull();
    }
  });

  it("merge_queued 显示 1-based 队列号，取消排队调用 mergeCancel 并重读", async () => {
    const call = boardWith([
      { id: "q1", title: "队首卡", state: "merge_queued", merge_queue_position: 1 },
      { id: "q2", title: "第二张", state: "merge_queued", merge_queue_position: 2 },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("合并队列 #1")).toBeTruthy();
    expect(screen.getByText("合并队列 #2")).toBeTruthy();

    const before = boardReads(call).length;
    const cancels = screen.getAllByRole("button", { name: "取消排队" });
    fireEvent.click(cancels[1]);

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/mergeCancel", {
        project: "/proj/a",
        cardId: "q2",
      }),
    );
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
  });

  it("置顶调用 mergePrioritize 并重读，且只对非队首卡显示", async () => {
    const call = boardWith([
      { id: "q1", title: "队首卡", state: "merge_queued", merge_queue_position: 1 },
      { id: "q2", title: "第二张", state: "merge_queued", merge_queue_position: 2 },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("合并队列 #2")).toBeTruthy();
    const pins = screen.getAllByRole("button", { name: "置顶" });
    expect(pins).toHaveLength(1);

    const before = boardReads(call).length;
    fireEvent.click(pins[0]);

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/mergePrioritize", {
        project: "/proj/a",
        cardId: "q2",
      }),
    );
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
  });

  it("没有队列号时兜底显示「合并排队中」，仍可取消", async () => {
    const call = boardWith([
      { id: "q1", title: "无号卡", state: "merge_queued" },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("合并排队中")).toBeTruthy();
    expect(screen.getByRole("button", { name: "取消排队" })).toBeTruthy();
  });

  it("正在合并的卡显示「合并中」，且不给取消按钮", async () => {
    const call = boardWith([
      { id: "m1", title: "正在合并", state: "running", merging: true },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("合并中")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "取消排队" })).toBeNull();
    expect(screen.queryByRole("button", { name: "合并" })).toBeNull();
  });

  it("mergeRequest 被 denied 时给出局部错误条，可关闭，且顺手重读板子", async () => {
    const call = boardWith(
      [{ id: "c1", title: "待合并卡", state: "awaiting_merge" }],
      () => ({ status: "denied", reason: "card is already running" }),
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    const before = boardReads(call).length;
    fireEvent.click(await screen.findByRole("button", { name: "合并" }));

    expect(await screen.findByText("card is already running")).toBeTruthy();
    // 被拒说明板子上的状态比界面新：必须立刻重读，而不是等下一轮轮询。
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));

    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(screen.queryByText("card is already running")).toBeNull();
  });

  it("mergeRequest 传输出错时把错误信息放进局部错误条，并立刻重读板子", async () => {
    const call = boardWith(
      [{ id: "c1", title: "待合并卡", state: "awaiting_merge" }],
      () => {
        throw new Error("socket closed");
      },
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    const before = boardReads(call).length;
    fireEvent.click(await screen.findByRole("button", { name: "合并" }));
    expect(await screen.findByText("socket closed")).toBeTruthy();

    // 拒绝同样意味着板面比界面新（典型：点取消时 daemon 已拉起合并），
    // 所以必须立刻重读一次，而不是停在旧状态等下一轮轮询。
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
    // 这次重读是普通读取：retry 会绕过后端自愈冷却，只有「立即重试」才该带。
    const reads = boardReads(call);
    expect(reads[reads.length - 1][1]).toEqual({ project: "/proj/a" });
  });

  it("请求进行中显示「提交中…」并挡住重复点击，成功后错误条清空", async () => {
    let resolveRequest: (value: unknown) => void = () => {};
    const pending = new Promise((resolve) => {
      resolveRequest = resolve;
    });
    let attempt = 0;
    const call = vi.fn().mockImplementation(async (method: string) => {
      if (method === "kanban/board") {
        return {
          state: "ok",
          board: {
            cards: [{ id: "c1", title: "待合并卡", state: "awaiting_merge" }],
          },
        };
      }
      attempt += 1;
      if (attempt === 1) return { status: "denied", reason: "先失败一次" };
      return pending;
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    // 先制造一条错误，验证成功路径会把它清掉。
    fireEvent.click(await screen.findByRole("button", { name: "合并" }));
    expect(await screen.findByText("先失败一次")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "合并" }));
    const submitting = await screen.findByRole("button", { name: "提交中…" });
    expect((submitting as HTMLButtonElement).disabled).toBe(true);

    // 提交中再点一次也不该发出第二个请求。
    fireEvent.click(submitting);
    expect(
      call.mock.calls.filter(([method]) => method === "kanban/mergeRequest").length,
    ).toBe(2);

    await act(async () => {
      resolveRequest({ status: "ok" });
    });
    await waitFor(() => expect(screen.queryByText("先失败一次")).toBeNull());
    expect(screen.getByRole("button", { name: "合并" })).toBeTruthy();
  });

  it("切换项目时清掉上一个项目残留的错误条", async () => {
    const call = boardWith(
      [{ id: "c1", title: "待合并卡", state: "awaiting_merge" }],
      () => ({ status: "denied", reason: "旧项目的错误" }),
    );
    const { rerender } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );

    fireEvent.click(await screen.findByRole("button", { name: "合并" }));
    expect(await screen.findByText("旧项目的错误")).toBeTruthy();

    rerender(<ProjectKanban enabled project="/proj/b" call={call} />);
    expect(screen.queryByText("旧项目的错误")).toBeNull();
  });

  it("打开失联卡的抽屉并点「恢复并继续」：调用 resumeStale 并立刻重读板面", async () => {
    const call = boardWith([
      {
        id: "s1",
        title: "失联卡",
        state: "running",
        kind: "implementation",
        stale: true,
        thread_id: "t-stale",
      },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("失联卡"));
    const dialog = await screen.findByRole("dialog");
    const before = boardReads(call).length;
    fireEvent.click(within(dialog).getByRole("button", { name: "恢复并继续" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/resumeStale", {
        project: "/proj/a",
        cardId: "s1",
      }),
    );
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
  });

  it("resumeStale 被 denied 时给出局部错误条，可关闭，并重读板面", async () => {
    const call = boardWith(
      [
        {
          id: "s1",
          title: "失联卡",
          state: "running",
          kind: "implementation",
          stale: true,
          thread_id: "t-stale",
        },
      ],
      () => ({ status: "denied", reason: "card session is not stale" }),
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("失联卡"));
    const dialog = await screen.findByRole("dialog");
    const before = boardReads(call).length;
    fireEvent.click(within(dialog).getByRole("button", { name: "恢复并继续" }));

    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("card session is not stale")).toBeTruthy();
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));

    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(screen.queryByText("card session is not stale")).toBeNull();
  });

  it("resumeStale 传输出错时把错误放进局部错误条，并立刻重读板面", async () => {
    const call = boardWith(
      [
        {
          id: "s1",
          title: "失联卡",
          state: "running",
          kind: "implementation",
          stale: true,
          thread_id: "t-stale",
        },
      ],
      () => {
        throw new Error("socket closed");
      },
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("失联卡"));
    const dialog = await screen.findByRole("dialog");
    const before = boardReads(call).length;
    fireEvent.click(within(dialog).getByRole("button", { name: "恢复并继续" }));

    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText("socket closed")).toBeTruthy();
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
  });

  it("打开非终态卡抽屉并点「取消任务」→「确认取消」：调用 cancelCard 并立刻重读板面", async () => {
    const call = boardWith(
      [{ id: "c-cancel-1", title: "待取消的卡", state: "running" }],
      (method) => {
        if (method === "kanban/cancelCard") {
          return { status: "cancelled", sessionInterrupted: true };
        }
        return { status: "ok" };
      },
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("待取消的卡"));
    const dialog = await screen.findByRole("dialog");
    const before = boardReads(call).length;
    fireEvent.click(within(dialog).getByRole("button", { name: "取消任务" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "确认取消" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/cancelCard", {
        project: "/proj/a",
        cardId: "c-cancel-1",
      }),
    );
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
  });

  it("cancelCard 被 denied 时给出局部错误条，可关闭，并重读板面", async () => {
    const call = boardWith(
      [{ id: "c-cancel-2", title: "已被抢跑的卡", state: "queued" }],
      (method) => {
        if (method === "kanban/cancelCard") {
          return {
            status: "denied",
            reason: "card c-cancel-2 is already Done and cannot be cancelled",
          };
        }
        return { status: "ok" };
      },
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("已被抢跑的卡"));
    const dialog = await screen.findByRole("dialog");
    const before = boardReads(call).length;
    fireEvent.click(within(dialog).getByRole("button", { name: "取消任务" }));
    fireEvent.click(within(dialog).getByRole("button", { name: "确认取消" }));

    const alert = await screen.findByRole("alert");
    expect(
      within(alert).getByText(
        "card c-cancel-2 is already Done and cannot be cancelled",
      ),
    ).toBeTruthy();
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));

    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(
      screen.queryByText("card c-cancel-2 is already Done and cannot be cancelled"),
    ).toBeNull();
  });

  /**
   * 一次重启后卡住的合并：卡已 `done`、`merging` 为 false，顶层带着 `uncertain`
   * 的记录。这正是「明明已完成却顶着合并中标签、且队列全停」的那种状态。
   */
  const uncertainExtra = {
    merge_attempt: {
      phase: "uncertain",
      card_id: "c1",
      action_id: "act-1",
      thread_id: "t-1",
      reason: "merge session unloaded while main repo still has MERGE_HEAD",
    },
  };

  it("uncertain + 卡已 done：不显示「合并中」，顶部给出原因与「确认并解锁」", async () => {
    const call = boardWith(
      [{ id: "c1", title: "已完成的卡", state: "done", thread_id: "t-1" }],
      undefined,
      uncertainExtra,
    );
    const onOpenThread = vi.fn();
    render(
      <ProjectKanban
        enabled
        project="/proj/a"
        call={call}
        onOpenThread={onOpenThread}
      />,
    );

    expect(await screen.findByText("合并待确认")).toBeTruthy();
    expect(
      screen.getByText(
        /merge session unloaded while main repo still has MERGE_HEAD/,
      ),
    ).toBeTruthy();
    // 卡已收尾：只给「确认并解锁」，不该再让用户替它选结局。
    expect(screen.getByRole("button", { name: "确认并解锁" })).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "标为已完成并解锁" }),
    ).toBeNull();
    // 卡上不再出现误导性的「合并中」。
    expect(screen.queryByText("合并中")).toBeNull();

    // 提示条自己也带「打开会话」；卡片现在也有一个快捷入口，两个同名按钮。
    // 这里要验证的是**提示条**的入口，所以在 status 提示条内取按钮。
    const banner = screen.getByRole("status");
    fireEvent.click(within(banner).getByRole("button", { name: "打开会话" }));
    expect(onOpenThread).toHaveBeenCalledWith("t-1");

    const before = boardReads(call).length;
    fireEvent.click(screen.getByRole("button", { name: "确认并解锁" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/mergeRecover", {
        project: "/proj/a",
        cardId: "c1",
        actionId: "act-1",
      }),
    );
    // 解锁后必须立刻重读，不能等下一轮轮询才让提示条消失。
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
  });


  it("uncertain + 卡仍 running：两个带结论的解锁按钮各自带上 targetState", async () => {
    const call = boardWith(
      [{ id: "c1", title: "还在跑的卡", state: "running", merging: false }],
      undefined,
      uncertainExtra,
    );
    const { unmount } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );

    expect(await screen.findByText("合并待确认")).toBeTruthy();
    // 卡还在跑就不能给「确认并解锁」：那等于替它编一个结局。
    expect(screen.queryByRole("button", { name: "确认并解锁" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /标为已完成并解锁/ }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/mergeRecover", {
        project: "/proj/a",
        cardId: "c1",
        actionId: "act-1",
        targetState: "done",
      }),
    );
    unmount();

    const call2 = boardWith(
      [{ id: "c1", title: "还在跑的卡", state: "running", merging: false }],
      undefined,
      uncertainExtra,
    );
    render(<ProjectKanban enabled project="/proj/a" call={call2} />);
    expect(await screen.findByText("合并待确认")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /转为待处理并解锁/ }));
    await waitFor(() =>
      expect(call2).toHaveBeenCalledWith("kanban/mergeRecover", {
        project: "/proj/a",
        cardId: "c1",
        actionId: "act-1",
        targetState: "needs_you",
      }),
    );
  });

  it("mergeRecover 被拒时把后端原因放进错误条，并顺手重读", async () => {
    const call = boardWith(
      [{ id: "c1", title: "已完成的卡", state: "done" }],
      () => {
        throw new Error(
          "main repository still has in-progress git state (MERGE_HEAD); finish or abort that git operation first",
        );
      },
      uncertainExtra,
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    const before = boardReads(call).length;
    fireEvent.click(await screen.findByRole("button", { name: "确认并解锁" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("MERGE_HEAD");
    await waitFor(() => expect(boardReads(call).length).toBe(before + 1));
    // 失败时提示条还在：解锁没有成功，界面不能假装它消失了。
    expect(screen.getByText("合并待确认")).toBeTruthy();
  });

  it("merge_blocked_reason 存在时给出「合并状态异常」，且没有任何解锁按钮", async () => {
    const call = boardWith([], undefined, {
      merge_blocked_reason: "the merge attempt record is corrupt",
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("合并状态异常")).toBeTruthy();
    expect(
      screen.getByText(/the merge attempt record is corrupt/),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "确认并解锁" })).toBeNull();
    expect(
      screen.queryByRole("button", { name: "标为已完成并解锁" }),
    ).toBeNull();
    expect(
      screen.queryByRole("button", { name: "转为待处理并解锁" }),
    ).toBeNull();
  });

  it("已完成列超过 10 张时默认只展示最新 10 张，可展开全部并收起", async () => {
    // 故意按旧到新顺序传入，验证界面展示的是最新完成的 10 张（#12..#3）。
    const doneCards = Array.from({ length: 12 }, (_, i) => {
      const n = i + 1;
      const minute = String(n).padStart(2, "0");
      return {
        id: `d-${n}`,
        title: `已完成卡 #${n}`,
        state: "done",
        terminal_at: `2026-11-29T10:${minute}:00+08:00`,
      };
    });
    const call = boardWith(doneCards);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    // 列头与顶部计数始终反映总数 12。列头把名字与计数拆开，这里在「已完成」
    // 列内断言计数胶囊为 12（意图不变：折叠只影响画几张，不改总数）。
    await screen.findByText("已完成卡 #12");
    expect(
      within(kanbanColumn("done")!).getAllByText("已完成").length,
    ).toBeGreaterThan(0);
    expect(within(kanbanColumn("done")!).getByText("12")).toBeTruthy();
    expect(screen.getByText("12 张卡")).toBeTruthy();

    // 默认展示最新 10 张（#12 到 #3），最早的 #1、#2 被折叠。
    expect(screen.getByText("已完成卡 #12")).toBeTruthy();
    expect(screen.getByText("已完成卡 #3")).toBeTruthy();
    expect(screen.queryByText("已完成卡 #2")).toBeNull();
    expect(screen.queryByText("已完成卡 #1")).toBeNull();

    // 点击展开其余 2 张 → 全部 12 张可见，按钮变为「收起」。
    fireEvent.click(screen.getByRole("button", { name: "展开其余 2 张" }));
    expect(screen.getByText("已完成卡 #2")).toBeTruthy();
    expect(screen.getByText("已完成卡 #1")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /展开其余/ })).toBeNull();

    // 再次点击「收起」→ 回到最新 10 张。
    fireEvent.click(screen.getByRole("button", { name: "收起" }));
    expect(screen.getByText("已完成卡 #12")).toBeTruthy();
    expect(screen.queryByText("已完成卡 #1")).toBeNull();
    expect(screen.getByRole("button", { name: "展开其余 2 张" })).toBeTruthy();
  });

  it("已完成列不超过 10 张时不显示展开/收起按钮", async () => {
    const doneCards = Array.from({ length: 10 }, (_, i) => ({
      id: `d-${i + 1}`,
      title: `已完成卡 #${i + 1}`,
      state: "done",
    }));
    const call = boardWith(doneCards);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    await screen.findByText("已完成卡 #10");
    expect(
      within(kanbanColumn("done")!).getAllByText("已完成").length,
    ).toBeGreaterThan(0);
    expect(within(kanbanColumn("done")!).getByText("10")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /展开其余/ })).toBeNull();
    expect(screen.queryByRole("button", { name: "收起" })).toBeNull();
  });

  it("切换项目后已完成列重置为折叠态", async () => {
    const makeDone = (prefix: string) =>
      Array.from({ length: 11 }, (_, i) => ({
        id: `${prefix}-${i + 1}`,
        title: `${prefix} 卡 #${i + 1}`,
        state: "done",
        terminal_at: `2026-11-29T10:${String(i + 1).padStart(2, "0")}:00+08:00`,
      }));
    const call = vi
      .fn()
      .mockImplementation(async (_method: string, params: unknown) => {
        const project = (params as { project?: string })?.project;
        return {
          state: "ok",
          board: { cards: makeDone(project === "/proj/b" ? "B" : "A") },
        };
      });

    const { rerender } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "展开其余 1 张" }));
    expect(screen.getByText("A 卡 #1")).toBeTruthy();

    rerender(<ProjectKanban enabled project="/proj/b" call={call} />);
    expect(await screen.findByText("B 卡 #11")).toBeTruthy();
    expect(screen.queryByText("B 卡 #1")).toBeNull();
    expect(screen.getByRole("button", { name: "展开其余 1 张" })).toBeTruthy();
  });

  it("关闭并重新打开看板后已完成列重置为折叠态", async () => {
    const doneCards = Array.from({ length: 11 }, (_, i) => ({
      id: `d-${i + 1}`,
      title: `已完成卡 #${i + 1}`,
      state: "done",
      terminal_at: `2026-11-29T10:${String(i + 1).padStart(2, "0")}:00+08:00`,
    }));
    const call = boardWith(doneCards);

    const { rerender } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "展开其余 1 张" }));
    expect(screen.getByText("已完成卡 #1")).toBeTruthy();

    rerender(<ProjectKanban enabled={false} project="/proj/a" call={call} />);
    rerender(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("已完成卡 #11")).toBeTruthy();
    expect(screen.queryByText("已完成卡 #1")).toBeNull();
    expect(screen.getByRole("button", { name: "展开其余 1 张" })).toBeTruthy();
  });

  it("已完成列缩容至不超过 10 张再增至超过 10 张时回到折叠态", async () => {
    vi.useFakeTimers();
    const makeDone = (count: number) =>
      Array.from({ length: count }, (_, i) => ({
        id: `d-${i + 1}`,
        title: `已完成卡 #${i + 1}`,
        state: "done",
        terminal_at: `2026-11-29T10:${String(i + 1).padStart(2, "0")}:00+08:00`,
      }));
    let currentCount = 11;
    const call = vi.fn().mockImplementation(async () => ({
      state: "ok",
      board: { cards: makeDone(currentCount) },
    }));

    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    fireEvent.click(screen.getByRole("button", { name: "展开其余 1 张" }));
    expect(screen.getByText("已完成卡 #1")).toBeTruthy();

    // 缩容到 5 张后下一轮轮询：按钮消失，展开态自动重置。
    currentCount = 5;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(within(kanbanColumn("done")!).getByText("5")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "收起" })).toBeNull();

    // 再次增至 11 张后下一轮轮询：应回到默认折叠态。
    currentCount = 11;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(within(kanbanColumn("done")!).getByText("11")).toBeTruthy();
    expect(screen.queryByText("已完成卡 #1")).toBeNull();
    expect(screen.getByRole("button", { name: "展开其余 1 张" })).toBeTruthy();
  });
  it("传入 onOpenGuide 时在顶栏显示「使用说明」按钮并触发回调", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    const onOpenGuide = vi.fn();
    render(
      <ProjectKanban
        enabled
        project="/proj/a"
        call={call}
        onOpenGuide={onOpenGuide}
      />,
    );
    await waitFor(() => expect(call).toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: "使用说明" }));
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });

  it("not_added 空态且传入 onOpenGuide 时提供「查看看板使用说明」按钮", async () => {
    const call = callWith({
      state: "unavailable",
      reason: "not_added",
      detail: "not registered",
    });
    const onOpenGuide = vi.fn();
    render(
      <ProjectKanban
        enabled
        project="/proj/a"
        call={call}
        onOpenGuide={onOpenGuide}
      />,
    );
    const btn = await screen.findByRole("button", { name: "查看看板使用说明" });
    fireEvent.click(btn);
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });

  it("搜索过滤卡片，顶栏计数切换为 可见 / 总数", async () => {
    const call = boardWith([
      { id: "c1", title: "修复登录超时", state: "queued" },
      { id: "c2", title: "重构看板布局", state: "running" },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    // 初始：两张都在，顶栏只报总数。
    expect(await screen.findByText("修复登录超时")).toBeTruthy();
    expect(screen.getByText("重构看板布局")).toBeTruthy();
    expect(screen.getByText("2 张卡")).toBeTruthy();

    fireEvent.change(screen.getByLabelText("筛选卡片"), {
      target: { value: "登录" },
    });

    // 只剩匹配的一张；顶栏改为 `1 / 2 张卡`，让用户知道被筛掉了一张。
    expect(screen.getByText("修复登录超时")).toBeTruthy();
    expect(screen.queryByText("重构看板布局")).toBeNull();
    expect(screen.getByText("1 / 2 张卡")).toBeTruthy();

    // 清空搜索后恢复全量。
    fireEvent.click(screen.getByRole("button", { name: "清除筛选" }));
    expect(screen.getByText("重构看板布局")).toBeTruthy();
    expect(screen.getByText("2 张卡")).toBeTruthy();
  });

  it("「需关注」开关只保留失败 / 待合并 / 需要处理 / 失联的卡", async () => {
    const call = boardWith([
      { id: "run", title: "正常运行中", state: "running" },
      { id: "fail", title: "失败的任务", state: "failed" },
      { id: "await", title: "等待合并的任务", state: "awaiting_merge" },
      { id: "need", title: "需要人工处理", state: "needs_you" },
      { id: "stale", title: "失联的运行卡", state: "running", stale: true },
      { id: "ok", title: "已完成的任务", state: "done" },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("正常运行中")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /需关注/ }));

    expect(screen.getByText("失败的任务")).toBeTruthy();
    expect(screen.getByText("等待合并的任务")).toBeTruthy();
    expect(screen.getByText("需要人工处理")).toBeTruthy();
    expect(screen.getByText("失联的运行卡")).toBeTruthy();
    // 正常完成 / 正常运行的卡被筛掉。
    expect(screen.queryByText("正常运行中")).toBeNull();
    expect(screen.queryByText("已完成的任务")).toBeNull();
  });

  it("launch_blocked / drain / conflicts 渲染在系统提示区", async () => {
    const call = boardWith(
      [{ id: "c1", title: "随便一张卡", state: "queued" }],
      undefined,
      {
        launch_blocked: "main repository has in-progress git operation",
        drain: { state: "draining", phase: "等待会话结束" },
        conflicts: [{ name: "brainstorming", paths: ["/a/skills", "/b/skills"] }],
      },
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("当前暂停派发新任务")).toBeTruthy();
    expect(
      screen.getByText(/main repository has in-progress git operation/),
    ).toBeTruthy();
    expect(screen.getByText(/队列排空中（等待会话结束）/)).toBeTruthy();
    expect(screen.getByText(/检测到 1 个 Skill 命名冲突/)).toBeTruthy();
    // 冲突详情收在折叠条里，展开后才看到路径。
    fireEvent.click(screen.getByText(/检测到 1 个 Skill 命名冲突/));
    expect(screen.getByText("/a/skills")).toBeTruthy();
    expect(screen.getByText("/b/skills")).toBeTruthy();
  });

  it("点卡片打开抽屉并展示 detail 全文，Esc 关闭", async () => {
    const call = boardWith([
      {
        id: "c1",
        title: "失败详情的卡",
        state: "failed",
        detail: "构建在 42 秒时因 OOM 退出，请调高内存上限后重试。",
      },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("失败详情的卡"));
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText(/构建在 42 秒时因 OOM 退出/),
    ).toBeTruthy();

    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("选中的卡从板面消失时抽屉关闭（而不是留一个指向已删卡的抽屉）", async () => {
    let cards: unknown[] = [
      { id: "gone", title: "会被归档的卡", state: "awaiting_merge" },
      { id: "stay", title: "留下的卡", state: "running" },
    ];
    const call = vi.fn().mockImplementation(async (method: string) => {
      if (method === "kanban/board") {
        return { state: "ok", board: { cards } };
      }
      return { status: "ok" };
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("会被归档的卡"));
    expect(await screen.findByRole("dialog")).toBeTruthy();

    // 下一轮轮询里这张卡已经不在了（合并成功后被归档）。点刷新触发一次真实重读。
    cards = [{ id: "stay", title: "留下的卡", state: "running" }];
    fireEvent.click(screen.getByRole("button", { name: "刷新看板" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("卡消失后同 id 的卡再出现，抽屉不会自己弹回来", async () => {
    // 只把 `selectedCard` 算成 null 是不够的：残留的 `selectedCardId` 会让这张
    // 同 id 的卡重新出现时抽屉自动打开，看起来像界面自己点了用户。
    let cards: unknown[] = [
      { id: "flappy", title: "会先消失的卡", state: "awaiting_merge" },
    ];
    const call = vi.fn().mockImplementation(async (method: string) => {
      if (method === "kanban/board") {
        return { state: "ok", board: { cards } };
      }
      return { status: "ok" };
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByText("会先消失的卡"));
    expect(await screen.findByRole("dialog")).toBeTruthy();

    cards = [];
    fireEvent.click(screen.getByRole("button", { name: "刷新看板" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // 同 id 重新出现在板面上。
    cards = [{ id: "flappy", title: "会先消失的卡", state: "awaiting_merge" }];
    fireEvent.click(screen.getByRole("button", { name: "刷新看板" }));

    expect(await screen.findByText("会先消失的卡")).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("桌面端筛选筛空时给出一键清除筛选，而不是四列各说「无匹配卡片」", async () => {
    const call = boardWith([
      { id: "run", title: "正常运行中", state: "running" },
      { id: "ok", title: "已完成的任务", state: "done" },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("正常运行中")).toBeTruthy();
    // 两张都不是「需关注」，点开后面板一张不剩。
    fireEvent.click(screen.getByRole("button", { name: /需关注/ }));

    expect(screen.getByText("没有匹配的卡片")).toBeTruthy();
    // 四列骨架仍在（不是塌成一块）；两张卡分别落在「进行中」「已完成」，
    // 因此是这两列各自说「无匹配卡片」，另外两列本来就空，仍是「暂无任务」。
    expect(kanbanColumn("queued")).toBeTruthy();
    expect(kanbanColumn("done")).toBeTruthy();
    expect(screen.getAllByText("无匹配卡片")).toHaveLength(2);
    expect(screen.getAllByText("暂无任务")).toHaveLength(2);

    fireEvent.click(screen.getByRole("button", { name: "清除筛选" }));

    expect(screen.getByText("正常运行中")).toBeTruthy();
    expect(screen.getByText("已完成的任务")).toBeTruthy();
    expect(screen.queryByText("没有匹配的卡片")).toBeNull();
  });

  it("顶栏的「关闭看板」回调经容器转发出去", async () => {
    const onClose = vi.fn();
    const call = boardWith([{ id: "c1", title: "随便一张卡", state: "queued" }]);
    render(
      <ProjectKanban
        enabled
        project="/proj/a"
        call={call}
        onClose={onClose}
      />,
    );

    // 容器必须把 `onClose` 一直传到 `KanbanHeader`：漏传就只剩一个点了没反应的
    // 按钮（`App.tsx` 已把旧的关闭入口整段删掉，这里是唯一出口）。
    fireEvent.click(
      await screen.findByRole("button", { name: "关闭看板" }),
    );
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("板子本来就空时不给「清除筛选」——那是四列「暂无任务」", async () => {
    const call = boardWith([]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findAllByText("暂无任务")).toHaveLength(4);
    expect(screen.queryByText("没有匹配的卡片")).toBeNull();
    expect(screen.queryByRole("button", { name: "清除筛选" })).toBeNull();
  });
});

describe("ProjectKanban server badge", () => {
  it("forwards serverLabel to KanbanHeader and renders the badge", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    render(
      <ProjectKanban
        enabled
        project="/srv/app"
        serverLabel="gpu-box"
        call={call}
      />,
    );
    await waitFor(() => expect(call).toHaveBeenCalled());
    const badge = document.querySelector("[data-kanban-server-badge]");
    expect(badge).not.toBeNull();
    expect(badge?.textContent).toBe("gpu-box");
  });
});

describe("ProjectKanban (mobile)", () => {
  it("isMobile=true 时渲染手机单列视图而非四列网格，标题完整换行且状态可见", async () => {
    const call = callWith({
      state: "ok",
      board: {
        cards: [
          {
            id: "c1",
            title: "手机端长标题卡片确认不会被截断成两三个字",
            state: "awaiting_merge",
            thread_id: "t-1",
          },
          { id: "c2", title: "已完成的历史卡", state: "done", thread_id: "t-2" },
        ],
      },
    });
    const onOpenThread = vi.fn();
    const { container } = render(
      <ProjectKanban
        enabled
        isMobile
        project="/proj/a"
        call={call}
        onOpenThread={onOpenThread}
      />,
    );

    const cardBtn = await screen.findByRole("button", {
      name: /手机端长标题卡片确认不会被截断成两三个字/,
    });
    expect(container.querySelector("[data-mobile-kanban]")).not.toBeNull();
    expect(cardBtn.className).not.toContain("truncate");
    expect(screen.getByText("待合并")).toBeTruthy();
    // 已完成默认折叠
    expect(screen.queryByText("已完成的历史卡")).toBeNull();

    // 手机端也接入了抽屉：点标题看详情，再从抽屉里进会话。
    fireEvent.click(cardBtn);
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "打开执行会话" }));
    expect(onOpenThread).toHaveBeenCalledWith("t-1");
  });

  it("isMobile=true 时合并操作与 MergeBlockBanner 均正常工作且标题不截断", async () => {
    const call = vi.fn().mockImplementation((method: string) => {
      if (method === "kanban/board") {
        return Promise.resolve({
          state: "ok",
          board: {
            cards: [
              {
                id: "c1",
                title: "一张需要解锁的长名称卡片",
                state: "running",
                thread_id: "t-1",
              },
            ],
            merge_attempt: {
              phase: "uncertain",
              card_id: "c1",
              action_id: "act-1",
              thread_id: "t-1",
              reason: "restart interrupted merge",
            },
          },
        });
      }
      return Promise.resolve({ status: "ok" });
    });

    render(<ProjectKanban enabled isMobile project="/proj/a" call={call} />);

    // 卡片列表与顶部提示条会同时显示这张卡的标题，所以先按 role 定位提示条本身。
    const banner = await screen.findByRole("status");
    const bannerTitle = within(banner).getByText("一张需要解锁的长名称卡片");
    const bannerHeading = bannerTitle.closest("p")!;
    expect(bannerHeading.className).not.toContain("truncate");
    expect(bannerHeading.className).toContain("min-w-0");
    expect(bannerHeading.className).toContain("break-words");

    fireEvent.click(screen.getByRole("button", { name: "标为已完成并解锁" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/mergeRecover", {
        project: "/proj/a",
        cardId: "c1",
        actionId: "act-1",
        targetState: "done",
      }),
    );
  });
});

describe("ProjectKanban dependency relation highlight", () => {
  /** 这个 describe 独立于上面的合并工作流桩，故自带一份最小板子返回器。 */
  const localBoardWith = (cards: unknown[]) =>
    vi.fn().mockResolvedValue({ state: "ok", board: { cards } });

  const dependencyBoard = () =>
    localBoardWith([
      {
        id: "a",
        title: "上游卡 A",
        state: "running",
        dependents: [{ id: "b", title: "选中卡 B", state: "queued" }],
      },
      {
        id: "b",
        title: "选中卡 B",
        state: "queued",
        depends_on: ["a", "c"],
        dependency_items: [
          { id: "a", title: "上游卡 A", state: "running", archived: false, status: "waiting" },
          { id: "c", title: "上游卡 C", state: "running", archived: false, status: "waiting" },
        ],
        blocked_by: [
          { id: "a", title: "上游卡 A", state: "running", reason: "waiting" },
          { id: "c", title: "上游卡 C", state: "running", reason: "waiting" },
        ],
        dependents: [{ id: "d", title: "下游卡 D", state: "queued" }],
      },
      { id: "c", title: "上游卡 C", state: "running" },
      { id: "d", title: "下游卡 D", state: "queued", depends_on: ["b"] },
      { id: "e", title: "无关卡 E", state: "running" },
    ]);

  it("高亮选中卡的直接上游与直接下游，且不误伤间接或无关联的卡", async () => {
    const call = dependencyBoard();
    const { container } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );
    // 打开选中卡 B 的详情抽屉（点标题）。
    fireEvent.click(await screen.findByText("选中卡 B"));
    await screen.findByRole("dialog");

    const relatedOf = (title: string) => {
      const heading = screen.getAllByText(title)[0];
      const item = heading.closest("[data-card-id]") as HTMLElement | null;
      expect(item).not.toBeNull();
      return item!.getAttribute("data-related");
    };

    expect(relatedOf("上游卡 A")).toBe("upstream");
    expect(relatedOf("上游卡 C")).toBe("upstream");
    expect(relatedOf("下游卡 D")).toBe("downstream");
    // 无关联的卡（E）与选中卡自身都不加高亮。
    expect(relatedOf("无关卡 E")).toBeNull();
    expect(container.querySelectorAll('[data-related="upstream"]')).toHaveLength(2);
    expect(container.querySelectorAll('[data-related="downstream"]')).toHaveLength(1);
  });

  it("关闭抽屉后关联高亮消失", async () => {
    const call = dependencyBoard();
    const { container } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );
    fireEvent.click(await screen.findByText("选中卡 B"));
    const dialog = await screen.findByRole("dialog");
    expect(container.querySelectorAll("[data-related]").length).toBeGreaterThan(0);

    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() =>
      expect(screen.queryByRole("dialog")).toBeNull(),
    );
    expect(container.querySelectorAll("[data-related]")).toHaveLength(0);
  });
});

describe("ProjectKanban dependency editing", () => {
  const editableBoard = () =>
    vi.fn().mockImplementation(async (method: string) => {
      if (method === "kanban/setDeps") {
        return { state: "ok", id: "target", depends_on: ["candidate"] };
      }
      return {
        state: "ok",
        board: {
          cards: [
            {
              id: "target",
              title: "目标卡",
              state: "queued",
              kind: "implementation",
              depends_on: ["waiter"],
              dependency_items: [
                { id: "waiter", title: "等待中的前置", state: "running", archived: false, status: "waiting" },
              ],
              blocked_by: [
                { id: "waiter", title: "等待中的前置", state: "running", reason: "waiting" },
              ],
            },
            { id: "waiter", title: "等待中的前置", state: "running" },
            { id: "candidate", title: "可选的无关卡", state: "queued" },
          ],
        },
      };
    });

  const openTargetDrawer = async () => {
    fireEvent.click(await screen.findByText("目标卡"));
    return screen.findByRole("dialog");
  };

  it("添加前置时调用 kanban/setDeps 并带上项目与整份列表，随后重读板面", async () => {
    const call = editableBoard();
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    await openTargetDrawer();

    const section = screen.getByRole("region", { name: "依赖关系" });
    fireEvent.click(within(section).getByRole("button", { name: /可选的无关卡/ }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/setDeps", {
        project: "/proj/a",
        card_id: "target",
        depends_on: ["waiter", "candidate"],
      }),
    );
    // 成功后必须重读板面，否则抽屉里还挂着旧依赖。
    await waitFor(() => {
      const boardReads = call.mock.calls.filter(
        ([method]) => method !== "kanban/setDeps",
      );
      expect(boardReads.length).toBeGreaterThan(1);
    });
  });

  it("setDeps 被拒时把错误留在抽屉里，并重读板面", async () => {
    const call = vi.fn().mockImplementation(async (method: string) => {
      if (method === "kanban/setDeps") {
        throw new Error("card target is no longer queued (state: running)");
      }
      return {
        state: "ok",
        board: {
          cards: [
            {
              id: "target",
              title: "目标卡",
              state: "queued",
              kind: "implementation",
              depends_on: ["waiter"],
              dependency_items: [
                { id: "waiter", title: "等待中的前置", state: "running", archived: false, status: "waiting" },
              ],
            },
            { id: "waiter", title: "等待中的前置", state: "running" },
            { id: "candidate", title: "可选的无关卡", state: "queued" },
          ],
        },
      };
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);
    await openTargetDrawer();

    const section = screen.getByRole("region", { name: "依赖关系" });
    fireEvent.click(within(section).getByRole("button", { name: /可选的无关卡/ }));

    expect(await within(section).findByRole("alert")).toBeTruthy();
    expect(
      within(section).getByText(/no longer queued/),
    ).toBeTruthy();
    await waitFor(() => {
      const boardReads = call.mock.calls.filter(
        ([method]) => method !== "kanban/setDeps",
      );
      expect(boardReads.length).toBeGreaterThan(1);
    });
  });
});

describe("ProjectKanban 年度活跃度热力图", () => {
  it("点击活跃度打开弹窗，并展示 board.activity.days 的提交计数", async () => {
    const todayKey = formatLocalDateKey(new Date());
    const call = callWith({
      state: "ok",
      board: {
        cards: [],
        activity: { days: { [todayKey]: 3 } },
      },
    });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    fireEvent.click(await screen.findByRole("button", { name: "活跃度" }));

    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("年度提交活跃度")).toBeTruthy();
    expect(within(dialog).getByText("3 张")).toBeTruthy();
    expect(
      within(dialog)
        .getByTestId(`heatmap-cell-${todayKey}`)
        .getAttribute("data-level"),
    ).toBe("3");
  });

  it("切换项目时自动关闭已打开的活跃度弹窗", async () => {
    const todayKey = formatLocalDateKey(new Date());
    const call = callWith({
      state: "ok",
      board: { cards: [], activity: { days: { [todayKey]: 1 } } },
    });
    const { rerender } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );

    fireEvent.click(await screen.findByRole("button", { name: "活跃度" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();

    rerender(<ProjectKanban enabled project="/proj/b" call={call} />);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("板面不可用时不展示活跃度入口", async () => {
    const call = callWith({ state: "unavailable", detail: "no manifest" });
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText(/看板暂时不可用/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "活跃度" })).toBeNull();
  });

  it("板面掉线时关闭活跃度弹窗，且恢复后不会自动重新弹出", async () => {
    vi.useFakeTimers();
    const todayKey = formatLocalDateKey(new Date());
    const okBoard = {
      state: "ok",
      board: { cards: [], activity: { days: { [todayKey]: 2 } } },
    };
    const call = vi
      .fn()
      .mockResolvedValueOnce(okBoard)
      .mockResolvedValueOnce({
        state: "unavailable",
        reason: "disabled",
        detail: "paused",
      })
      .mockResolvedValue(okBoard);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    fireEvent.click(screen.getByRole("button", { name: "活跃度" }));
    expect(screen.getByRole("dialog")).toBeTruthy();

    // 下一轮轮询 daemon 报 disabled：板面不可用，弹窗必须关掉。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(screen.queryByRole("dialog")).toBeNull();

    // 再下一轮恢复 ok：板面重新可用，但用户没点，弹窗不该自己弹回来。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(screen.getByRole("button", { name: "活跃度" })).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    vi.useRealTimers();
  });
});
