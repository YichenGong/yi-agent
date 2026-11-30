/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ProjectKanban } from "./ProjectKanban";

const callWith = (payload: unknown) => vi.fn().mockResolvedValue(payload);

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

  it("空队列时四列框体与「暂无任务」占位都在，不是一片空白", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    const { container } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );

    // 四列标题都在，且每列计数为 0——空队列也要让人看见「板子的形状」。
    for (const title of ["排队中", "进行中", "待处理", "已完成"]) {
      expect(await screen.findByText(`${title} (0)`)).toBeTruthy();
    }
    // 每列各有自己的占位，四份而不是一份。
    expect(screen.getAllByText("暂无任务")).toHaveLength(4);
    expect(screen.getByText("0 张卡")).toBeTruthy();
    // 每列都有独立框体（边框 + 最小高度），空态不等于没渲染。
    // 4 个列框 + 卡片区的 1 个分隔线，至少 4 条 .border-line。
    expect(container.querySelectorAll(".border-line").length).toBeGreaterThanOrEqual(4);
    expect(container.querySelectorAll(".min-h-36")).toHaveLength(4);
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

  it("已有卡在合并或已排队时，awaiting_merge 改显示「加入合并队列」", async () => {
    const call = boardWith([
      { id: "m1", title: "正在合并", state: "running", merging: true },
      { id: "c1", title: "待合并卡", state: "awaiting_merge" },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(
      await screen.findByRole("button", { name: "加入合并队列" }),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "合并" })).toBeNull();
  });

  it("排队中的卡在合并队列里时，awaiting_merge 也显示「加入合并队列」", async () => {
    const call = boardWith([
      { id: "q1", title: "排队卡", state: "merge_queued", merge_queue_position: 1 },
      { id: "c1", title: "待合并卡", state: "awaiting_merge" },
    ]);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(
      await screen.findByRole("button", { name: "加入合并队列" }),
    ).toBeTruthy();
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

    fireEvent.click(screen.getByRole("button", { name: "打开会话" }));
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

  it("合并阻塞时别的 awaiting_merge 卡显示「加入合并队列」（mergeBusy）", async () => {
    const call = boardWith(
      [
        { id: "c1", title: "已完成的卡", state: "done" },
        { id: "c2", title: "待合并卡", state: "awaiting_merge" },
      ],
      undefined,
      uncertainExtra,
    );
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(
      await screen.findByRole("button", { name: "加入合并队列" }),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "合并" })).toBeNull();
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

    // 列头与顶部计数始终反映总数 12。
    expect(await screen.findByText("已完成 (12)")).toBeTruthy();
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

    expect(await screen.findByText("已完成 (10)")).toBeTruthy();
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
    expect(screen.getByText("已完成 (5)")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "收起" })).toBeNull();

    // 再次增至 11 张后下一轮轮询：应回到默认折叠态。
    currentCount = 11;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(screen.getByText("已完成 (11)")).toBeTruthy();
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

    fireEvent.click(cardBtn);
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
