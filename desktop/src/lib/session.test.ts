import { describe, it, expect } from "vitest";
import { Session } from "./session";
import type { Item, Notification } from "./protocol";
import { adoptReadItems } from "./adoptReadItems";
import { ThreadStore } from "./threadStore";

describe("Session", () => {
  it("appends a user message locally", () => {
    const s = new Session();
    s.addUserMessage("hi");
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({ type: "userMessage", text: "hi" });
    // 没有附件时不得凭空多一个 `attachments` 字段：服务端项是权威，本地回声
    // 的字段形状必须与它一致，否则同一条消息会有两种渲染。
    expect((s.items[0] as { attachments?: unknown }).attachments).toBeUndefined();
  });

  it("keeps attachments on the optimistic user bubble", () => {
    const s = new Session();
    s.addUserMessage("总结一下", [
      { name: "报告.pdf", path: ".yi-agent/attachments/t1/a1b2-报告.pdf", size: 10 },
    ]);
    expect(s.items[0]).toMatchObject({
      type: "userMessage",
      text: "总结一下",
      attachments: [{ name: "报告.pdf" }],
    });
  });

  it("appends streamed agent text into one item", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "Hel" } });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "lo" } });
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({ type: "agentMessage", text: "Hello" });
  });

  it("updates a tool call item in place on item/completed", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "toolCall", id: "i1", call_id: "c1", name: "bash", input: {}, status: "running" },
      },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "i1",
          call_id: "c1",
          name: "bash",
          input: {},
          status: "completed",
          result: "ok",
        },
      },
    });
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({ type: "toolCall", status: "completed", result: "ok" });
  });

  it("updates a streaming tool call item in place across progress notifications", () => {
    const s = new Session();
    // 流式生成入参：先到一条同名、尚无摘要、估算 token 为 0 的占位……
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "i1",
          call_id: "c1",
          name: "write",
          input: {},
          status: "running",
          generating_tokens: 0,
        },
      },
    });
    // ……随后同 id 的进度帧带回部分入参与当前累计 token 数……
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "i1",
          call_id: "c1",
          name: "write",
          input: { path: "src/app.rs" },
          status: "running",
          generating_tokens: 420,
        },
      },
    });
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({
      type: "toolCall",
      input: { path: "src/app.rs" },
      generating_tokens: 420,
    });

    // ……入参生成完毕、进入实际执行（`generating_tokens` 字段随之消失）……
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "i1",
          call_id: "c1",
          name: "write",
          input: { path: "src/app.rs", content: "hello" },
          status: "running",
        },
      },
    });
    expect(s.items).toHaveLength(1);
    expect((s.items[0] as { generating_tokens?: number }).generating_tokens).toBeUndefined();

    // ……最后是终态。
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "i1",
          call_id: "c1",
          name: "write",
          input: { path: "src/app.rs", content: "hello" },
          status: "completed",
          result: "ok",
        },
      },
    });
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({
      type: "toolCall",
      input: { path: "src/app.rs", content: "hello" },
      status: "completed",
      result: "ok",
    });
  });

  it("ignores deltas targeting a non-agent item", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "toolCall", id: "i1", call_id: "c1", name: "bash", input: {}, status: "running" },
      },
    });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "i1", delta: "stdout" } });
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({ type: "toolCall", status: "running" });
  });

  it("reports that a tool-output delta changed nothing visible", () => {
    // bash 每 4 KiB 输出就推一帧 `item/delta`（还伴随一次 `force()`）。基线 UI
    // 不渲染工具流式输出，这些帧对转录没有任何可见影响，却曾逐帧触发整棵树
    // 重渲染——长命令（构建日志、`cat` 大文件）会把主线程拖到点不动。
    // `apply` 因此报告「有没有可见变化」，由调用方决定要不要重渲染。
    const s = new Session();
    expect(
      s.apply({
        method: "item/started",
        params: {
          thread_id: "t",
          item: { type: "toolCall", id: "i1", call_id: "c1", name: "bash", input: {}, status: "running" },
        },
      }),
    ).toBe(true);
    expect(
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "i1", delta: "stdout" } }),
    ).toBe(false);
    // 助手正文的 delta 是可见的，必须继续报告变化。
    expect(
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "hi" } }),
    ).toBe(true);
  });

  it("creates an agent message when a delta arrives with no prior item", () => {
    const s = new Session();
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a9", delta: "hi" } });
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({ type: "agentMessage", id: "a9", text: "hi" });
  });

  it("tracks turn lifecycle", () => {
    const s = new Session();
    expect(s.turnActive).toBe(false);
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    expect(s.turnActive).toBe(true);
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "completed" },
    });
    expect(s.turnActive).toBe(false);
    expect(s.lastStatus).toBe("completed");
  });

  it("ignores stale turn/completed for an older turn when a newer turn is active", () => {
    const s = new Session();
    s.apply({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-2", started_at: 2000 },
    });
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t1",
        turn_id: "turn-1",
        status: "completed",
        completed_at: 1500,
      },
    });
    expect(s.turnActive).toBe(true);
    expect(s.activeTurnId).toBe("turn-2");
  });

  it("syncTurnActiveFromStatus activates turnActive for running/awaiting_approval and clears for idle", () => {
    const s = new Session();
    s.syncTurnActiveFromStatus("running");
    expect(s.turnActive).toBe(true);
    s.syncTurnActiveFromStatus("idle");
    expect(s.turnActive).toBe(false);
    s.syncTurnActiveFromStatus("awaiting_approval");
    expect(s.turnActive).toBe(true);
  });

  it("clears stale sidecar_exited and crashed interruption state when status becomes active", () => {
    const s = new Session();
    s.lastStatus = "interrupted";
    s.lastInterruptedReason = "sidecar_exited";
    s.lastError = "Turn interrupted: client disconnected";
    s.syncTurnActiveFromStatus("running");
    expect(s.turnActive).toBe(true);
    expect(s.lastInterruptedReason).toBeNull();
    expect(s.lastStatus).toBeNull();
    expect(s.lastError).toBeNull();

    // 服务端已确认在等审批 = 这一轮还活着，crashed 横幅同样是过期状态。
    // crashed 分支还会写入原始英文 error，留在 lastError 会让 MainLayout 退回
    // 红色 error 横幅（本地化提示没了、裸串复活），必须一并清掉。
    s.lastStatus = "interrupted";
    s.lastInterruptedReason = "crashed";
    s.lastError = "Turn interrupted: server restarted before completion";
    s.syncTurnActiveFromStatus("awaiting_approval");
    expect(s.lastInterruptedReason).toBeNull();
    expect(s.lastStatus).toBeNull();
    expect(s.lastError).toBeNull();
  });

  it("preserves sidecar_exited interruption state when status stays idle", () => {
    const s = new Session();
    s.lastStatus = "interrupted";
    s.lastInterruptedReason = "sidecar_exited";
    s.syncTurnActiveFromStatus("idle");
    expect(s.lastInterruptedReason).toBe("sidecar_exited");
    expect(s.lastStatus).toBe("interrupted");
  });

  it("records token usage", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 10,
        output_tokens: 3,
        cache_creation_input_tokens: 100,
        cache_read_input_tokens: 200,
        prompt_total_tokens: 310,
        total_input_tokens: 0,
        total_output_tokens: 0,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 0,
        subagent_input_tokens: 0,
        subagent_output_tokens: 0,
        subagent_cache_read_tokens: 0,
      },
    });
    expect(s.usage).toEqual({
      model: "m",
      input: 10,
      output: 3,
      cacheWrite: 100,
      cacheRead: 200,
      promptTotal: 310,
    });
  });

  it("adopts persisted subagentTotals when no live tokenUsage has arrived", () => {
    const s = new Session();
    s.adoptPersistedSubagentTotals({ input: 300, output: 50, cacheRead: 20 });
    expect(s.subagentTotals).toEqual({ input: 300, output: 50, cacheRead: 20 });
  });

  it("does not let persisted subagentTotals overwrite live tokenUsage updates", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t1",
        model: "claude-sonnet-4",
        input_tokens: 100,
        output_tokens: 20,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: 100,
        total_input_tokens: 100,
        total_output_tokens: 20,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 0,
        subagent_input_tokens: 900,
        subagent_output_tokens: 150,
        subagent_cache_read_tokens: 60,
      },
    } as never);

    s.adoptPersistedSubagentTotals({ input: 300, output: 50, cacheRead: 20 });
    expect(s.subagentTotals).toEqual({ input: 900, output: 150, cacheRead: 60 });
  });

  it("adopts persisted subagentTotals only until a zero-set has been filled", () => {
    const s = new Session();
    // An older snapshot must not replace a local non-zero value either.
    s.adoptPersistedSubagentTotals({ input: 10, output: 1, cacheRead: 0 });
    s.adoptPersistedSubagentTotals({ input: 20, output: 2, cacheRead: 0 });
    expect(s.subagentTotals).toEqual({ input: 10, output: 1, cacheRead: 0 });
  });

  it("adopts persisted usage only when no live snapshot exists", () => {
    const s = new Session();
    s.adoptPersistedUsage({ model: "m", input: 10, output: 1, cacheRead: 0, cacheWrite: 0 });
    expect(s.usage).toEqual({ model: "m", input: 10, output: 1, cacheRead: 0, cacheWrite: 0 });

    // 持久化值只是一轮的落盘快照；live 通知代表「当前这一轮」，绝不能反过来
    // 被上一轮的旧数据覆盖。
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m2",
        input_tokens: 99,
        output_tokens: 3,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: 99,
        total_input_tokens: 0,
        total_output_tokens: 0,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 0,
        subagent_input_tokens: 0,
        subagent_output_tokens: 0,
        subagent_cache_read_tokens: 0,
      },
    });
    s.adoptPersistedUsage({ model: "old", input: 1, output: 1, cacheRead: 0, cacheWrite: 0 });
    expect(s.usage).toEqual({
      model: "m2",
      input: 99,
      output: 3,
      cacheRead: 0,
      cacheWrite: 0,
      promptTotal: 99,
    });
  });

  it("ignores a null persisted usage", () => {
    const s = new Session();
    s.adoptPersistedUsage(null);
    expect(s.usage).toBeNull();
  });

  it("defaults cache tokens to zero when absent", () => {
    // 服务端现在恒发这两个 cache 字段，生成出来的线类型因此把二者标为必需。
    // 本用例的**全部意义**就是「它们缺席时折叠层仍然容错」，所以这里刻意按
    // 改码前的（cache 可选）形状构造载荷，在调用点断言成通知类型。
    const legacyUsage = {
      thread_id: "t",
      model: "m",
      input_tokens: 1,
      output_tokens: 2,
    };
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: legacyUsage,
    } as unknown as Notification);
    expect(s.usage).toEqual({
      model: "m",
      input: 1,
      output: 2,
      cacheRead: 0,
      cacheWrite: 0,
    });
  });

  it("maps prompt_total_tokens from the live usage notification", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 100,
        output_tokens: 5,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 900,
        prompt_total_tokens: 1000,
        total_input_tokens: 100,
        total_output_tokens: 5,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 900,
        subagent_input_tokens: 0,
        subagent_output_tokens: 0,
        subagent_cache_read_tokens: 0,
      },
    } as unknown as Notification);
    expect(s.usage?.promptTotal).toBe(1000);
    expect(s.usage?.input).toBe(100);
  });

  it("keeps the latest cumulative usage snapshot", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: { thread_id: "t", model: "m", input_tokens: 100, output_tokens: 0, cache_creation_input_tokens: 0, prompt_total_tokens: 109, cache_read_input_tokens: 9, total_input_tokens: 100, total_output_tokens: 2, total_cache_creation_input_tokens: 0, total_cache_read_input_tokens: 9, subagent_input_tokens: 0, subagent_output_tokens: 0, subagent_cache_read_tokens: 0 },
    });
    s.apply({
      method: "thread/tokenUsage/updated",
      params: { thread_id: "t", model: "m", input_tokens: 100, output_tokens: 42, cache_creation_input_tokens: 0, prompt_total_tokens: 109, cache_read_input_tokens: 9, total_input_tokens: 100, total_output_tokens: 42, total_cache_creation_input_tokens: 0, total_cache_read_input_tokens: 9, subagent_input_tokens: 0, subagent_output_tokens: 0, subagent_cache_read_tokens: 0 },
    });
    expect(s.usage).toEqual({
      model: "m",
      input: 100,
      output: 42,
      cacheRead: 9,
      cacheWrite: 0,
      promptTotal: 109,
    });
  });

  it("keeps cumulative totals from the usage notification", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 10,
        output_tokens: 2,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 5,
        prompt_total_tokens: 15,
        total_input_tokens: 100,
        total_output_tokens: 20,
        total_cache_creation_input_tokens: 1,
        total_cache_read_input_tokens: 50,
        subagent_input_tokens: 0,
        subagent_output_tokens: 0,
        subagent_cache_read_tokens: 0,
      },
    });
    // 快照与累计是两套数：前者算上下文占用，后者是 `/usage` 与状态栏的主体。
    expect(s.usage).toEqual({
      model: "m",
      input: 10,
      output: 2,
      cacheRead: 5,
      cacheWrite: 0,
      promptTotal: 15,
    });
    expect(s.usageTotals).toEqual({ input: 100, output: 20, cacheRead: 50, cacheWrite: 1 });
  });

  it("does not overwrite live totals with the persisted baseline", () => {
    const s = new Session();
    s.adoptPersistedTotals({ input: 7, output: 1, cacheRead: 0, cacheWrite: 0 });
    expect(s.usageTotals?.input).toBe(7);
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 1,
        output_tokens: 1,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: 1,
        total_input_tokens: 8,
        total_output_tokens: 2,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 0,
        subagent_input_tokens: 0,
        subagent_output_tokens: 0,
        subagent_cache_read_tokens: 0,
      },
    });
    // live 通知比落盘值新，绝不能被它覆盖回 7。
    s.adoptPersistedTotals({ input: 7, output: 1, cacheRead: 0, cacheWrite: 0 });
    expect(s.usageTotals).toEqual({ input: 8, output: 2, cacheRead: 0, cacheWrite: 0 });
  });

  it("keeps subagent totals separate from the session totals", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 10,
        output_tokens: 2,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 5,
        prompt_total_tokens: 15,
        total_input_tokens: 100,
        total_output_tokens: 20,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 50,
        subagent_input_tokens: 900,
        subagent_output_tokens: 90,
        subagent_cache_read_tokens: 8000,
      },
    });
    // 两组数分开存：主会话 100/20/50，子 agent 900/90/8000。
    expect(s.usageTotals).toEqual({ input: 100, output: 20, cacheRead: 50, cacheWrite: 0 });
    expect(s.subagentTotals).toEqual({ input: 900, output: 90, cacheRead: 8000 });
  });

  it("defaults subagent totals to zero when the server omits them", () => {
    const s = new Session();
    // 初始就是全零，不是 null：客户端因此只有「有值」一种状态。
    expect(s.subagentTotals).toEqual({ input: 0, output: 0, cacheRead: 0 });

    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 1,
        output_tokens: 1,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: 1,
        total_input_tokens: 1,
        total_output_tokens: 1,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 0,
      } as never,
    });
    // 老服务端缺字段：保持全零，不能变成 NaN。
    expect(s.subagentTotals).toEqual({ input: 0, output: 0, cacheRead: 0 });
  });

  it("clears subagent totals on reset", () => {
    const s = new Session();
    s.apply({
      method: "thread/tokenUsage/updated",
      params: {
        thread_id: "t",
        model: "m",
        input_tokens: 1,
        output_tokens: 1,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        prompt_total_tokens: 1,
        total_input_tokens: 1,
        total_output_tokens: 1,
        total_cache_creation_input_tokens: 0,
        total_cache_read_input_tokens: 0,
        subagent_input_tokens: 500,
        subagent_output_tokens: 50,
        subagent_cache_read_tokens: 5000,
      },
    });
    expect(s.subagentTotals.input).toBe(500);
    s.reset();
    expect(s.subagentTotals).toEqual({ input: 0, output: 0, cacheRead: 0 });
  });

  it("ignores a null persisted totals", () => {
    const s = new Session();
    s.adoptPersistedTotals(null);
    expect(s.usageTotals).toBeNull();
  });

  it("records an error notification", () => {
    const s = new Session();
    s.apply({ method: "error", params: { message: "boom" } });
    expect(s.lastError).toBe("boom");
  });

  it("clears a previous interruption reason when an error notification arrives", () => {
    const s = new Session();
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "crashed",
        status: "interrupted",
        error: "Turn interrupted: server restarted before completion",
      },
    });
    expect(s.lastInterruptedReason).toBe("crashed");

    // 新错误到来但尚无新回合：旧的 crashed 文案必须让位给这条服务端错误。
    s.apply({ method: "error", params: { message: "provider 500" } });
    expect(s.lastError).toBe("provider 500");
    expect(s.lastInterruptedReason).toBeNull();
  });

  it("records the error from a failed turn", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "failed", error: "kaboom" },
    });
    expect(s.turnActive).toBe(false);
    expect(s.lastStatus).toBe("failed");
    expect(s.lastError).toBe("kaboom");
  });

  it("flags a crashed resume replay as an unexpected interruption", () => {
    const s = new Session();
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "crashed",
        status: "interrupted",
        error: "Turn interrupted: server restarted before completion",
      },
    });
    expect(s.lastStatus).toBe("interrupted");
    expect(s.lastInterruptedReason).toBe("crashed");
    expect(s.lastError).not.toBeNull();
  });

  it("records a non-empty error on an interrupted turn", () => {
    const s = new Session();
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        status: "interrupted",
        error: "Turn interrupted: client disconnected while awaiting approval",
      },
    });
    expect(s.lastStatus).toBe("interrupted");
    expect(s.lastError).toBe("Turn interrupted: client disconnected while awaiting approval");
    expect(s.lastInterruptedReason).toBeNull();
  });

  it("does not raise an interruption banner on a user-initiated stop", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "interrupted" },
    });
    expect(s.lastStatus).toBe("interrupted");
    expect(s.lastError).toBeNull();
    expect(s.lastInterruptedReason).toBeNull();
  });

  it("clears a previous interruption reason when a new turn starts", () => {
    const s = new Session();
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "crashed",
        status: "interrupted",
        error: "Turn interrupted: server restarted before completion",
      },
    });
    expect(s.lastInterruptedReason).toBe("crashed");
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u2" } });
    expect(s.lastInterruptedReason).toBeNull();
    expect(s.lastError).toBeNull();
  });

  it("clears lastError when a new turn starts", () => {
    const s = new Session();
    s.apply({ method: "error", params: { message: "boom" } });
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    expect(s.lastError).toBeNull();
  });

  it("records a retry notice and clears it when text resumes", () => {
    const s = new Session();
    s.apply({
      method: "turn/retry",
      params: {
        thread_id: "t",
        turn_id: "u1",
        attempt: 1,
        max: 3,
        cause: "request_timeout",
      },
    });
    // The cause is carried through so the notice can name the failure mode.
    expect(s.retrying).toEqual({ attempt: 1, max: 3, cause: "request_timeout" });

    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "hi" } });
    expect(s.retrying).toBeNull();
  });

  it("falls back to a labelled cause when the server reports an unknown one", () => {
    // `cause` 在线形状里是 `string`：服务端将来新增一个原因而前端还没跟上时，
    // 收窄必须给出一个**有文案**的成员，否则 `RETRY_CAUSE_LABELS[cause]` 会渲染
    // 成空标签。`network_error` 是这里的兜底。
    const s = new Session();
    s.apply({
      method: "turn/retry",
      params: { thread_id: "t", turn_id: "u1", attempt: 1, max: 3, cause: "brand_new_cause" },
    });
    expect(s.retrying).toEqual({ attempt: 1, max: 3, cause: "network_error" });
  });

  it("clears a retry notice when the turn completes", () => {
    const s = new Session();
    s.apply({
      method: "turn/retry",
      params: { thread_id: "t", turn_id: "u1", attempt: 2, max: 3, cause: "idle_stall" },
    });
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "completed" },
    });
    expect(s.retrying).toBeNull();
  });

  it("renders a mid-turn interjection as its own user bubble", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        turn_id: "u1",
        item: { type: "userInterjection", id: "interject-u1-1", text: "also do X" },
      },
    } as never);

    const texts = s.items
      .filter((i) => i.type === "userMessage")
      .map((i) => (i as { text: string }).text);
    expect(texts).toContain("also do X");
    expect(s.items).toHaveLength(1);
  });

  it("keeps item/completed from duplicating an interjection bubble", () => {
    // Both `item/started` and `item/completed` carry the same id, so the second
    // must replace rather than append (the shared item path handles this).
    const s = new Session();
    const params = {
      thread_id: "t",
      item: { type: "userInterjection", id: "interject-u1-1", text: "also do X" },
    };
    s.apply({ method: "item/started", params } as never);
    s.apply({ method: "item/completed", params } as never);
    expect(s.items).toHaveLength(1);
  });

  it("restores returned interjections to the pending input", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "turn/interjectionsReturned",
      params: { thread_id: "t", turn_id: "u1", items: ["interject-u1-1"] },
    } as never);

    expect(s.returnedInterjections).toEqual(["interject-u1-1"]);
  });

  it("records an empty return list as nothing pending", () => {
    const s = new Session();
    s.returnedInterjections = ["stale"];
    s.apply({
      method: "turn/interjectionsReturned",
      params: { thread_id: "t", turn_id: "u1", items: [] },
    } as never);
    expect(s.returnedInterjections).toEqual([]);
  });

  it("renders an optimistic user bubble on turn/interjectionQueued without advancing lastServerItemId", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        item: { type: "userMessage", id: "u1-user", text: "first" },
      },
    } as never);
    s.apply({
      method: "turn/interjectionQueued",
      params: {
        thread_id: "t",
        turn_id: "u1",
        interjection_id: "interject-u1-1",
        text: "[来自项目组长] 补充约束",
      },
    } as never);

    expect(s.items).toHaveLength(2);
    expect(s.items[1].type).toBe("userMessage");
    expect((s.items[1] as { text: string }).text).toBe("[来自项目组长] 补充约束");

    // 随后到来的当前轮 agent 正文仍锚定在上一条服务端项之后，不会越过乐观气泡错序
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        turn_id: "u1",
        item: { type: "agentMessage", id: "a1", text: "replying" },
      },
    } as never);
    expect(s.items.map((i) => i.type)).toEqual(["userMessage", "agentMessage", "userMessage"]);
  });

  it("claims the optimistic bubble when UserInterjection arrives without duplication", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "turn/interjectionQueued",
      params: {
        thread_id: "t",
        turn_id: "u1",
        interjection_id: "interject-u1-1",
        text: "[来自项目组长] 补充约束",
      },
    } as never);
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        item: {
          type: "userInterjection",
          id: "interject-u1-1",
          text: "[来自项目组长] 补充约束",
        },
      },
    } as never);

    expect(s.items).toHaveLength(1);
    expect(s.items[0].id).toBe("interject-u1-1");
    expect(s.items[0].type).toBe("userMessage");
  });

  it("claims the optimistic bubble when fallback starts a new turn with UserMessage", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "turn/interjectionQueued",
      params: {
        thread_id: "t",
        turn_id: "u1",
        interjection_id: "interject-u1-1",
        text: "[来自项目组长] 补充约束",
      },
    } as never);
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "cancelled" },
    } as never);
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u2" } });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        turn_id: "u2",
        item: {
          type: "userMessage",
          id: "u2-user",
          text: "[来自项目组长] 补充约束",
        },
      },
    } as never);

    expect(s.items).toHaveLength(1);
    expect(s.items[0].id).toBe("u2-user");
  });

  it("reset clears all state and starts a fresh items array", () => {
    const s = new Session();
    const before = s.items;
    s.addUserMessage("hi");
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "thread/tokenUsage/updated",
      params: { thread_id: "t", model: "m", input_tokens: 1, output_tokens: 2, cache_creation_input_tokens: 0, prompt_total_tokens: 1, cache_read_input_tokens: 0, total_input_tokens: 1, total_output_tokens: 2, total_cache_creation_input_tokens: 0, total_cache_read_input_tokens: 0, subagent_input_tokens: 0, subagent_output_tokens: 0, subagent_cache_read_tokens: 0 },
    });
    s.apply({ method: "error", params: { message: "boom" } });
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "completed" },
    });
    expect(s.lastStatus).not.toBeNull();

    s.reset();

    expect(s.items).not.toBe(before);
    expect(s.items).toHaveLength(0);
    expect(s.turnActive).toBe(false);
    expect(s.lastStatus).toBeNull();
    expect(s.lastError).toBeNull();
    expect(s.usage).toBeNull();
    expect(s.returnedInterjections).toEqual([]);
  });

  describe("notices", () => {
    it("appends a notice that is not an agent message", () => {
      const s = new Session();
      s.notice("对话已清空");
      expect(s.items).toHaveLength(1);
      const item = s.items[0];
      expect(item.type).toBe("notice");
      expect((item as { text: string }).text).toBe("对话已清空");
    });

    it("gives each notice a distinct id", () => {
      const s = new Session();
      s.notice("a");
      s.notice("b");
      const ids = s.items.map((i) => i.id);
      expect(new Set(ids).size).toBe(2);
    });

    it("drops notices on reset", () => {
      const s = new Session();
      s.notice("x");
      s.reset();
      expect(s.items).toHaveLength(0);
    });

    it("carries a structured config payload on a notice", () => {
      const s = new Session();
      s.noticeBody({ kind: "config", data: { model: "m" }, error: null });
      const item = s.items[0] as {
        type: string;
        text: string;
        body?: { kind: string; data?: unknown; error?: unknown };
      };
      expect(item.type).toBe("notice");
      expect(item.text).toBe("");
      expect(item.body?.kind).toBe("config");
      expect(item.body?.data).toEqual({ model: "m" });
      expect(item.body?.error).toBeNull();
    });

    it("carries a config read error", () => {
      const s = new Session();
      s.noticeBody({ kind: "config", data: null, error: "boom" });
      const item = s.items[0] as {
        body?: { kind: string; data?: unknown; error?: unknown };
      };
      expect(item.body?.kind).toBe("config");
      expect(item.body?.data).toBeNull();
      expect(item.body?.error).toBe("boom");
    });

    it("carries a help payload with no target", () => {
      const s = new Session();
      s.noticeBody({ kind: "help", target: null, error: null });
      const item = s.items[0] as {
        text: string;
        body?: { kind: string; target?: unknown; error?: unknown };
      };
      // 卡片就是呈现：`text` 保持空串，没有别的消费者读它。
      expect(item.text).toBe("");
      expect(item.body?.kind).toBe("help");
      expect(item.body?.target).toBeNull();
      expect(item.body?.error).toBeNull();
    });

    it("carries a help error line", () => {
      const s = new Session();
      s.noticeBody({ kind: "help", target: null, error: "未知命令: /nope" });
      const item = s.items[0] as { body?: { error?: unknown } };
      expect(item.body?.error).toBe("未知命令: /nope");
    });

    it("updates a structured notice body in place and bumps structuralVersion", () => {
      const s = new Session();
      const id = s.noticeBody({
        kind: "compact",
        phase: "running",
        startedAt: 1000,
      });
      const beforeRef = s.items[0];
      const beforeVer = s.structuralVersion;

      const updated = s.updateNoticeBody(id, {
        kind: "compact",
        phase: "compacted",
        startedAt: 1000,
        finishedAt: 4200,
        stats: {
          beforeMessages: 20,
          afterMessages: 4,
          beforeTokens: 12000,
          afterTokens: 3000,
        },
      });

      expect(updated).toBe(true);
      expect(s.items).toHaveLength(1);
      expect(s.items[0]).not.toBe(beforeRef);
      expect(s.items[0].id).toBe(id);
      expect(s.structuralVersion).toBe(beforeVer + 1);
      expect(
        s.items[0].type === "notice" &&
          s.items[0].body?.kind === "compact" &&
          s.items[0].body.phase,
      ).toBe("compacted");
    });

    it("returns false when updateNoticeBody targets a missing notice id", () => {
      const s = new Session();
      const beforeVer = s.structuralVersion;
      expect(
        s.updateNoticeBody("local-missing", {
          kind: "compact",
          phase: "not_reduced",
          startedAt: 1000,
          finishedAt: 1200,
        }),
      ).toBe(false);
      expect(s.structuralVersion).toBe(beforeVer);
    });
  });

  describe("reasoning stream", () => {
    it("merges consecutive reasoning deltas into one block, concatenating the text", () => {
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "first ", kind: "Content" },
      });
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "second", kind: "Content" },
      });
      // CoT 是一块，不是一 token 一块——与 TUI 的单 `Reasoning` cell 同契约。
      const blocks = s.items.filter((i) => i.type === "reasoning");
      expect(blocks).toHaveLength(1);
      expect((blocks[0] as { text: string }).text).toBe("first second");
    });

    it("starts a new block when non-reasoning content lands in between", () => {
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "think", kind: "Content" },
      });
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "more", kind: "Summary" },
      });
      expect(s.items.filter((i) => i.type === "reasoning")).toHaveLength(2);
    });

    it("never lets reasoning text leak into the agent message", () => {
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "private", kind: "Content" },
      });
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "answer" } });
      const agent = s.items.find((i) => i.type === "agentMessage") as { text: string };
      expect(agent.text).toBe("answer");
    });

    it("keeps the block before the answer when the send path opens with a user item", () => {
      // 真实发送路径：本地回声 → 服务端开启项(user) → CoT 增量 → 开启项(agent) → 正文
      // 增量。上面那条「无先行服务端项」的用例里块恰好落在末尾，看不出锚点问题；
      // 这里块必须停在用户气泡之后、**正文之前**（design §6.1「位于正文之前」），
      // 而不是被随后到达的 agent 项甩到转录末尾。
      const s = new Session();
      s.addUserMessage("q1");
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "userMessage", id: "user-t1", text: "q1" } },
      });
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "T1a", kind: "Content" },
      });
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "T1b", kind: "Content" },
      });
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "A1" } });

      expect(s.items.map((i) => i.type)).toEqual(["userMessage", "reasoning", "agentMessage"]);
      expect(s.items.map((i) => i.id)).toEqual(["user-t1", expect.stringMatching(/^local-/), "a1"]);
      // 连续 delta 仍是一块。
      expect((s.items[1] as { text: string }).text).toBe("T1aT1b");
      expect((s.items[2] as { text: string }).text).toBe("A1");
    });

    it("starts a separate block per turn instead of stranding one merged block at the tail", () => {
      // 两轮：每轮的 CoT 各自成块，且都落在自己那一轮的答案之前
      // （reasoning[T1] | agentMessage[A1] | reasoning[T2] | agentMessage[A2]）。
      const s = new Session();
      s.addUserMessage("q1");
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "userMessage", id: "user-t1", text: "q1" } },
      });
      for (const text of ["T1a", "T1b"]) {
        s.apply({ method: "thread/reasoningDelta", params: { thread_id: "t", text, kind: "Content" } });
      }
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "A1" } });
      s.apply({
        method: "item/completed",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "A1" } },
      });

      s.addUserMessage("q2");
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "userMessage", id: "user-t2", text: "q2" } },
      });
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "T2a", kind: "Content" },
      });
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a2", text: "" } },
      });
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a2", delta: "A2" } });

      expect(s.items.map((i) => i.type)).toEqual([
        "userMessage",
        "reasoning",
        "agentMessage",
        "userMessage",
        "reasoning",
        "agentMessage",
      ]);
      expect(s.items.map((i) => (i.type === "reasoning" ? (i as { text: string }).text : i.id))).toEqual([
        "user-t1",
        "T1aT1b",
        "a1",
        "user-t2",
        "T2a",
        "a2",
      ]);
    });

    it("hands the open local block over to the server's thinking item in place", () => {
      // 服务端 thinking item 是权威：实时期间本地推理块只保留流式手感，item 一到
      // 就**就地接管**（位置不变、记服务端 id），其后 delta 不再并入它。
      const s = new Session();
      s.addUserMessage("q1");
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "userMessage", id: "user-t1", text: "q1" } },
      });
      for (const text of ["T1a", "T1b"]) {
        s.apply({ method: "thread/reasoningDelta", params: { thread_id: "t", text, kind: "Content" } });
      }
      expect(s.items.map((i) => i.type)).toEqual(["userMessage", "reasoning"]);

      s.apply({
        method: "item/started",
        params: {
          thread_id: "t",
          item: { type: "thinking", id: "item-turn1-2", text: "T1aT1b", redacted: false },
        },
      });
      // 就地在原推理块的位置换成服务端项——不是新起一块、也不是丢到末尾。
      expect(s.items.map((i) => i.type)).toEqual(["userMessage", "thinking"]);
      expect(s.items.map((i) => i.id)).toEqual(["user-t1", "item-turn1-2"]);
      expect(s.items[1]).toMatchObject({ type: "thinking", text: "T1aT1b", redacted: false });

      // 之后的 delta 不再并入已接管的块：另起一块本地推理块。
      s.apply({ method: "thread/reasoningDelta", params: { thread_id: "t", text: "T2", kind: "Content" } });
      expect(s.items.map((i) => i.type)).toEqual(["userMessage", "thinking", "reasoning"]);
    });

    it("does not take over a fresh local block on the paired item/completed", () => {
      // 防御：started 已接管并断开运行；若其后（completed 之前）又来了 delta，
      // 会新起一个本地块 B2。completed 绝不能把 B2 也误当作「当前打开的块」接管
      // ——否则同一服务端 id 会重复，且 B2 的内容被吞。
      const s = new Session();
      s.apply({ method: "thread/reasoningDelta", params: { thread_id: "t", text: "T1", kind: "Content" } });
      const started = { type: "thinking", id: "item-turn1-1", text: "T1", redacted: false } as const;
      s.apply({ method: "item/started", params: { thread_id: "t", item: started } });
      // completed 之前到达的新 delta：另起本地块。
      s.apply({ method: "thread/reasoningDelta", params: { thread_id: "t", text: "T2", kind: "Content" } });
      expect(s.items.map((i) => i.type)).toEqual(["thinking", "reasoning"]);
      // 配对的 completed 只能按 id 就地替换已接管的服务端项，不碰 B2。
      s.apply({ method: "item/completed", params: { thread_id: "t", item: started } });
      expect(s.items.map((i) => i.type)).toEqual(["thinking", "reasoning"]);
      expect(s.items.filter((i) => i.type === "thinking")).toHaveLength(1);
      expect((s.items[1] as { text: string }).text).toBe("T2");
    });

    it("keeps the streamed summary when the server thinking item arrives empty", () => {
      // 服务端块级条目不携带明文（摘要走 reasoningDelta 旁路）。用它整体替换
      // 本地块会把已收到的摘要清空——这正是「思考块点开空白」的成因。
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "SUMMARY", kind: "Summary" },
      });
      s.apply({
        method: "item/started",
        params: {
          thread_id: "t",
          item: { type: "thinking", id: "item-1", text: "", redacted: false },
        },
      });
      expect(s.items).toHaveLength(1);
      expect(s.items[0]).toMatchObject({ type: "thinking", id: "item-1", text: "SUMMARY" });
    });

    it("does not clear the summary again on the paired item/completed", () => {
      // 配对帧携带同一个空 text，走「按 id 就地替换」那条分支。只守卫接管处
      // 不足以修好：这里复现第二次清空。
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "SUMMARY", kind: "Summary" },
      });
      const item = { type: "thinking", id: "item-1", text: "", redacted: false } as const;
      s.apply({ method: "item/started", params: { thread_id: "t", item: { ...item } } });
      s.apply({ method: "item/completed", params: { thread_id: "t", item: { ...item } } });
      expect(s.items).toHaveLength(1);
      expect((s.items[0] as { text: string }).text).toBe("SUMMARY");
    });

    it("prefers the server's text when it carries one", () => {
      // 服务端有明文时是权威（GPT 修复后走这条），本地旧文本必须让位。
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "LOCAL", kind: "Content" },
      });
      s.apply({
        method: "item/started",
        params: {
          thread_id: "t",
          item: { type: "thinking", id: "item-1", text: "SERVER", redacted: false },
        },
      });
      expect((s.items[0] as { text: string }).text).toBe("SERVER");
    });

    it("never keeps plaintext once a block is marked redacted", () => {
      // 安全边界：后到帧把块标记为 redacted 时，沿用旧明文等于把本应无明文的
      // 占位变成明文泄漏。
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "SECRET", kind: "Content" },
      });
      s.apply({
        method: "item/started",
        params: {
          thread_id: "t",
          item: { type: "thinking", id: "item-1", text: "", redacted: true },
        },
      });
      expect(s.items[0]).toMatchObject({ type: "thinking", redacted: true, text: "" });
    });

    it("does not clear existing text when upserting an empty thinking item", () => {
      // `upsertItems` 是回放/补齐的入口，按 id 就地替换。它同样不得用空文本
      // 覆盖已有内容。
      const s = new Session();
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "SUMMARY", kind: "Summary" },
      });
      s.apply({
        method: "item/started",
        params: {
          thread_id: "t",
          item: { type: "thinking", id: "item-1", text: "", redacted: false },
        },
      });
      s.upsertItems([{ type: "thinking", id: "item-1", text: "", redacted: false }]);
      expect((s.items[0] as { text: string }).text).toBe("SUMMARY");
    });

    it("replaces the taken-over item on the paired item/completed without duplicating", () => {
      const s = new Session();
      s.apply({ method: "thread/reasoningDelta", params: { thread_id: "t", text: "cot", kind: "Content" } });
      const item = { type: "thinking", id: "item-turn1-1", text: "cot", redacted: false } as const;
      s.apply({ method: "item/started", params: { thread_id: "t", item } });
      s.apply({ method: "item/completed", params: { thread_id: "t", item } });
      const thinking = s.items.filter((i) => i.type === "thinking");
      expect(thinking).toHaveLength(1);
      expect(thinking[0].id).toBe("item-turn1-1");
    });

    it("replays a thinking item on a cold resume", () => {
      // 回放期没有打开的本地块：thinking item 走常规服务端项路径落到转录里，
      // 使历史会话的思考卡片可被渲染（design §6.1）。
      const s = new Session();
      s.upsertItems([
        { type: "userMessage", id: "user-t1", text: "q1" },
        { type: "thinking", id: "item-turn1-2", text: "历史思考", redacted: false },
        { type: "agentMessage", id: "a1", text: "A1" },
      ]);
      expect(s.items.map((i) => i.type)).toEqual(["userMessage", "thinking", "agentMessage"]);
      expect(s.items[1]).toMatchObject({ type: "thinking", text: "历史思考" });
      expect(s.lastServerItemId).toBe("a1");
    });
  });

  describe("server notices", () => {
    it("pushes a notice carrying its level", () => {
      const s = new Session();
      s.apply({
        method: "thread/notice",
        params: { thread_id: "t", level: "Warn", text: "该模型不支持所配推理档，已忽略" },
      });
      expect(s.items).toHaveLength(1);
      expect(s.items[0]).toMatchObject({
        type: "notice",
        text: "该模型不支持所配推理档，已忽略",
        level: "Warn",
      });
    });
  });

  describe("effort state", () => {
    it("does not keep a session-level override (the live state is ThreadView.reasoningEffort)", () => {
      // `thread/reasoningEffortChanged` 由 `ThreadStore.applyNotification` 在到达
      // `Session.apply` 之前截走（见 threadStore.ts），会话元数据住在
      // `ThreadView.reasoningEffort`。这里曾经有一个同名 Session 字段，但它在本
      // 应用的调用路径上永远到不了，读起来像「活的覆盖」其实是死的——删掉以免
      // 误以为有覆盖。此用例钉住「Session 不再是该状态的持有者」。
      const s = new Session();
      s.apply({
        method: "thread/reasoningEffortChanged",
        params: { thread_id: "t", effort: "high" },
      });
      expect((s as unknown as { reasoningEffort?: unknown }).reasoningEffort).toBeUndefined();
    });

    it("ignores the effort notification without disturbing the transcript", () => {
      const s = new Session();
      s.notice("before");
      s.apply({ method: "thread/reasoningEffortChanged", params: { thread_id: "t" } });
      expect(s.items).toHaveLength(1);
    });
  });


  describe("lastServerItemId", () => {
    it("tracks the id of the newest server item", () => {
      const s = new Session();
      expect(s.lastServerItemId).toBeNull();
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      expect(s.lastServerItemId).toBe("a1");
      s.apply({
        method: "item/completed",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "hi" } },
      });
      expect(s.lastServerItemId).toBe("a1");
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "toolCall", id: "i2", call_id: "c2", name: "bash", input: {}, status: "running" } },
      });
      expect(s.lastServerItemId).toBe("i2");
    });

    it("tracks deltas keyed by item_id and clears on reset", () => {
      const s = new Session();
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a9", delta: "x" } });
      expect(s.lastServerItemId).toBe("a9");
      s.reset();
      expect(s.lastServerItemId).toBeNull();
    });

    it("ignores locally minted ids (user message / notice)", () => {
      const s = new Session();
      s.addUserMessage("hi");
      s.notice("out");
      expect(s.lastServerItemId).toBeNull();
    });
  });

  describe("upsertItems", () => {
    it("appends unseen items and replaces seen ones by id", () => {
      const s = new Session();
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      s.upsertItems([
        { type: "agentMessage", id: "a1", text: "hello" },
        { type: "agentMessage", id: "a2", text: "world" },
      ]);
      expect(s.items).toHaveLength(2);
      expect(s.items[0]).toMatchObject({ id: "a1", text: "hello" });
      expect(s.items[1]).toMatchObject({ id: "a2", text: "world" });
      // 去重：重复 id 不新增。
      s.upsertItems([{ type: "agentMessage", id: "a2", text: "world again" }]);
      expect(s.items).toHaveLength(2);
      expect(s.items[1]).toMatchObject({ id: "a2", text: "world again" });
    });

    it("advances lastServerItemId to the last incoming id", () => {
      const s = new Session();
      s.upsertItems([
        { type: "agentMessage", id: "a1", text: "1" },
        { type: "toolCall", id: "i2", call_id: "c2", name: "bash", input: {}, status: "running" },
      ]);
      expect(s.lastServerItemId).toBe("i2");
    });

    it("is a no-op for an empty list", () => {
      const s = new Session();
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      s.upsertItems([]);
      expect(s.items).toHaveLength(1);
      expect(s.lastServerItemId).toBe("a1");
    });
  });

  describe("batched items/completed replay", () => {
    it("merges a batched items/completed replay", () => {
      const s = new Session();
      s.apply({
        method: "items/completed",
        params: {
          thread_id: "t1",
          items: [
            { type: "userMessage", id: "user-1", text: "hi" },
            { type: "agentMessage", id: "item-1", text: "hello" },
          ],
        },
      } as never);
      expect(s.items.map((i) => i.id)).toEqual(["user-1", "item-1"]);
    });

    it("batched replay does not duplicate an already-seen item", () => {
      const s = new Session();
      s.apply({
        method: "item/completed",
        params: { thread_id: "t1", item: { type: "agentMessage", id: "item-1", text: "a" } },
      } as never);
      s.apply({
        method: "items/completed",
        params: {
          thread_id: "t1",
          items: [
            { type: "agentMessage", id: "item-1", text: "a" },
            { type: "agentMessage", id: "item-2", text: "b" },
          ],
        },
      } as never);
      expect(s.items.filter((i) => i.id === "item-1")).toHaveLength(1);
      expect(s.items.map((i) => i.id)).toEqual(["item-1", "item-2"]);
    });
  });

  describe("opening user item ordering", () => {
    it("keeps the opening user item ahead of agent items on a cold-open replay", () => {
      const s = new Session();
      // A cold thread the user typed into while it was actually running: only the
      // local echo exists until the full replay lands.
      s.addUserMessage("Implement the plan");
      // The replay is in server order: opener first, then the agent's output.
      s.upsertItems([
        { type: "userMessage", id: "user-t1", text: "Implement the plan" },
        { type: "agentMessage", id: "a1", text: "working" },
      ]);
      expect(s.items.map((i) => i.id)).toEqual(["user-t1", "a1"]);
    });

    it("appends the opener and following items in server order on an empty view", () => {
      const s = new Session();
      s.upsertItems([
        { type: "userMessage", id: "user-t1", text: "Implement the plan" },
        { type: "agentMessage", id: "a1", text: "working" },
      ]);
      expect(s.items.map((i) => i.id)).toEqual(["user-t1", "a1"]);
    });

    it("reconciles the local echo with the replayed opening item instead of duplicating it", () => {
      const s = new Session();
      s.addUserMessage("hello");
      s.upsertItems([{ type: "userMessage", id: "user-t1", text: "hello" }]);
      expect(s.items).toHaveLength(1);
      expect(s.items[0]).toMatchObject({ type: "userMessage", id: "user-t1", text: "hello" });
    });

    it("reconciles the local echo when the opening item arrives live", () => {
      const s = new Session();
      s.addUserMessage("hello");
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "userMessage", id: "user-t1", text: "hello" } },
      });
      expect(s.items).toHaveLength(1);
      expect(s.items[0].id).toBe("user-t1");
    });

    it("keeps agent text after the opening user item when both arrive live", () => {
      const s = new Session();
      s.addUserMessage("hello");
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "userMessage", id: "user-t1", text: "hello" } },
      });
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "hi" } });
      expect(s.items.map((i) => i.id)).toEqual(["user-t1", "a1"]);
    });

    it("drops a duplicate local echo once the server item is present", () => {
      const s = new Session();
      s.addUserMessage("dup");
      s.addUserMessage("dup");
      s.upsertItems([{ type: "userMessage", id: "user-t1", text: "dup" }]);
      expect(s.items).toHaveLength(1);
      expect(s.items[0].id).toBe("user-t1");
    });
  });

  describe("dropLocalUserMessage", () => {
    it("removes the matching local echo", () => {
      const s = new Session();
      s.addUserMessage("hi");
      s.dropLocalUserMessage("hi");
      expect(s.items).toHaveLength(0);
    });

    it("never removes a server item", () => {
      const s = new Session();
      s.upsertItems([{ type: "userMessage", id: "user-t1", text: "hi" }]);
      s.dropLocalUserMessage("hi");
      expect(s.items).toHaveLength(1);
      expect(s.items[0].id).toBe("user-t1");
    });
  });

  describe("Session replay reconciliation", () => {
    const serverItem = (id: string, text: string) => ({
      method: "item/completed",
      params: { item: { type: "agentMessage", id, text } },
    });

    it("collects server ids during a replay and drops non-replayed ones", () => {
      const s = new Session();
      // Prime the session with a stale cache: A, B, C plus a local echo + a notice.
      s.upsertItems([
        { type: "agentMessage", id: "A", text: "a" },
        { type: "agentMessage", id: "B", text: "b" },
        { type: "agentMessage", id: "C", text: "c" },
      ]);
      s.notice("cmd");
      s.addUserMessage("hello");
      const notices = s.items.filter((i) => i.type === "notice");
      const localEchoes = s.items.filter((i) => i.id.startsWith("local-") && i.type === "userMessage");

      s.beginReplay();
      s.apply(serverItem("A", "a") as never);
      s.apply(serverItem("C", "c") as never);
      const ids = s.endReplay();
      expect(ids).toEqual(new Set(["A", "C"]));

      s.dropStale(ids!);
      expect(s.items.filter((i) => i.type !== "notice" && !i.id.startsWith("local-")).map((i) => i.id))
        .toEqual(["A", "C"]);
      // Local echoes and notices survive reconciliation.
      expect(s.items.filter((i) => i.type === "notice")).toHaveLength(notices.length);
      expect(s.items.filter((i) => i.id.startsWith("local-") && i.type === "userMessage"))
        .toHaveLength(localEchoes.length);
    });

    it("endReplay is null when no replay was started, and dropStale drops a server item absent from the replay", () => {
      const s = new Session();
      s.upsertItems([{ type: "agentMessage", id: "A", text: "a" }]);
      expect(s.endReplay()).toBeNull();
      // An empty replay set cannot be a no-op: `dropStale` is only ever reached
      // with the completed set after a *successful* full replay, and a cached
      // server item the server did not re-send is a ghost. The sibling test
      // "clears lastServerItemId when nothing server-authored survives" pins the
      // same rule for the cursor, so the two cannot disagree here.
      s.dropStale(new Set());
      expect(s.items.map((i) => i.id)).toEqual([]);
    });

    it("does not collect ids outside a replay", () => {
      const s = new Session();
      s.apply(serverItem("X", "x") as never);
      expect(s.endReplay()).toBeNull();
    });

    it("recomputes lastServerItemId from the surviving items", () => {
      const s = new Session();
      s.upsertItems([
        { type: "agentMessage", id: "A", text: "a" },
        { type: "agentMessage", id: "B", text: "b" },
      ]);
      s.dropStale(new Set(["A"]));
      expect(s.lastServerItemId).toBe("A");
    });

    const serverIds = (s: Session) =>
      s.items.filter((i) => !i.id.startsWith("local-") && i.type !== "notice").map((i) => i.id);

    it("puts a batched full replay ahead of a cached tail and keeps the tail until it replays", () => {
      // Desktop snapshots keep only the tail, so the cache holds [C, D] while the
      // server replays the whole history [A, B, C, D].
      const s = new Session();
      s.upsertItems([
        { type: "agentMessage", id: "C", text: "c" },
        { type: "agentMessage", id: "D", text: "d" },
      ]);
      s.notice("cached notice");
      s.beginReplay();
      s.apply({
        method: "items/completed",
        params: {
          thread_id: "t",
          items: [
            { type: "agentMessage", id: "A", text: "a" },
            { type: "agentMessage", id: "B", text: "b" },
          ],
        },
      } as never);
      // Older rows arrive first and must read above the not-yet-replayed tail;
      // the tail itself must stay on screen instead of blanking.
      expect(serverIds(s)).toEqual(["A", "B", "C", "D"]);
      s.apply({
        method: "items/completed",
        params: {
          thread_id: "t",
          items: [
            { type: "agentMessage", id: "C", text: "c" },
            { type: "agentMessage", id: "D", text: "d" },
          ],
        },
      } as never);
      s.endReplay();
      expect(serverIds(s)).toEqual(["A", "B", "C", "D"]);
      expect(s.lastServerItemId).toBe("D");
      expect(s.items.filter((i) => i.type === "notice")).toHaveLength(1);
    });

    it("puts per-item replay frames ahead of the cached tail without dropStale", () => {
      const s = new Session();
      s.upsertItems([
        { type: "agentMessage", id: "C", text: "c" },
        { type: "agentMessage", id: "D", text: "d" },
      ]);
      s.beginReplay();
      s.apply(serverItem("A", "a") as never);
      s.apply(serverItem("B", "b") as never);
      s.apply(serverItem("C", "c") as never);
      s.apply(serverItem("D", "d") as never);
      // `endReplay` alone must leave a correct order: the readItems catch-up path
      // deliberately skips `dropStale` so in-flight live items survive.
      s.endReplay();
      expect(serverIds(s)).toEqual(["A", "B", "C", "D"]);
      expect(s.lastServerItemId).toBe("D");
    });

    it("keeps local notices and echoes in their slots while replaying order moves", () => {
      const s = new Session();
      s.upsertItems([
        { type: "agentMessage", id: "C", text: "c" },
        { type: "agentMessage", id: "D", text: "d" },
      ]);
      s.addUserMessage("pending prompt");
      s.notice("local notice");
      const isLocal = (id: string) => id.startsWith("local-");
      const localBefore = s.items.filter((i) => isLocal(i.id)).map((i) => i.id);
      s.beginReplay();
      s.apply(serverItem("A", "a") as never);
      s.apply(serverItem("B", "b") as never);
      s.apply(serverItem("C", "c") as never);
      s.endReplay();
      // Server rows are ordered, and nothing local was dropped or reordered.
      expect(serverIds(s)).toEqual(["A", "B", "C", "D"]);
      expect(s.items.filter((i) => isLocal(i.id)).map((i) => i.id)).toEqual(localBefore);
      expect(s.items.filter((i) => i.type === "notice")).toHaveLength(1);
    });

    it("leaves unseen server items in their existing relative order during replay", () => {
      const s = new Session();
      s.upsertItems([
        { type: "agentMessage", id: "X", text: "x" },
        { type: "agentMessage", id: "Y", text: "y" },
      ]);
      s.beginReplay();
      s.apply(serverItem("A", "a") as never);
      expect(serverIds(s)).toEqual(["A", "X", "Y"]);
      s.endReplay();
    });

    it("orders a thinking item that takes over a local reasoning block", () => {
      const s = new Session();
      // A local CoT block is already on screen when the replay starts.
      s.apply({
        method: "thread/reasoningDelta",
        params: { thread_id: "t", text: "thinking", kind: "Content" },
      } as never);
      s.beginReplay();
      // The server's own thinking item takes the block over in place…
      s.apply({
        method: "item/started",
        params: { thread_id: "t", item: { type: "thinking", id: "T", text: "", redacted: false } },
      } as never);
      // …and a later batch lands behind it.
      s.apply({
        method: "items/completed",
        params: { thread_id: "t", items: [{ type: "agentMessage", id: "A", text: "a" }] },
      } as never);
      s.endReplay();
      // The takeover is a server item too: it keeps its arrival slot ahead of A.
      expect(serverIds(s)).toEqual(["T", "A"]);
    });

    it("keeps the plain upsert append order outside a replay", () => {
      const s = new Session();
      s.upsertItems([
        { type: "agentMessage", id: "C", text: "c" },
        { type: "agentMessage", id: "D", text: "d" },
      ]);
      s.upsertItems([
        { type: "agentMessage", id: "A", text: "a" },
        { type: "agentMessage", id: "B", text: "b" },
      ]);
      // Catch-up windows are append-only by contract; reordering only exists to
      // repair a full replay, so a plain upsert must stay byte-identical.
      expect(serverIds(s)).toEqual(["C", "D", "A", "B"]);
    });

    it("clears lastServerItemId when nothing server-authored survives", () => {
      const s = new Session();
      s.upsertItems([{ type: "agentMessage", id: "B", text: "b" }]);
      s.dropStale(new Set());
      expect(s.lastServerItemId).toBeNull();
    });
  });
});

describe("Session.adoptEpoch", () => {
  it("drops the whole transcript when the epoch changed", () => {
    const s = new Session();
    s.adoptEpoch(1, "item-1");
    s.items.push({ type: "agentMessage", id: "item-1", text: "old" });
    s.lastServerItemId = "item-1";

    const invalidated = s.adoptEpoch(2, null);

    expect(invalidated).toBe(true);
    expect(s.items).toEqual([]);
    expect(s.lastServerItemId).toBeNull();
    expect(s.contentEpoch).toBe(2);
  });

  it("only advances the cursor when the epoch matches", () => {
    const s = new Session();
    s.adoptEpoch(1, "item-1");
    s.items.push({ type: "agentMessage", id: "item-1", text: "keep" });

    const invalidated = s.adoptEpoch(1, "item-2");

    expect(invalidated).toBe(false);
    expect(s.items).toHaveLength(1);
    expect(s.lastServerItemId).toBe("item-2");
  });

  it("records the epoch without invalidating on the first sighting", () => {
    const s = new Session();
    s.items.push({ type: "agentMessage", id: "item-1", text: "live" });

    const invalidated = s.adoptEpoch(3, "item-1");

    expect(invalidated).toBe(false);
    expect(s.items).toHaveLength(1);
    expect(s.contentEpoch).toBe(3);
  });

  it("sets epochInvalidated so a late cache read cannot re-inject stale items", () => {
    const s = new Session();
    s.adoptEpoch(1, "item-1");
    s.adoptEpoch(2, null);
    expect(s.epochInvalidated).toBe(true);
  });

  it("clears epochInvalidated on reset", () => {
    const s = new Session();
    s.adoptEpoch(1, "item-1");
    s.adoptEpoch(2, null);
    s.reset();
    expect(s.epochInvalidated).toBe(false);
  });
});

describe("Session textVersion", () => {
  it("starts at zero and resets to zero", () => {
    const s = new Session();
    expect(s.textVersion).toBe(0);
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "x" } });
    expect(s.textVersion).toBeGreaterThan(0);
    s.reset();
    expect(s.textVersion).toBe(0);
  });

  it("counts a delta appended to the trailing reply", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    const before = s.textVersion;
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "x" } });
    // 尾部正文的就地追加不改变结构，但它**必须**让「跟随内容增长」的宿主知道
    // 可见文本变了：仅靠 `structuralVersion` 与尾部文本是覆盖不到非尾部场景的。
    expect(s.textVersion).toBeGreaterThan(before);
  });

  it("counts a delta appended to a reply that is no longer the tail", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "first " } });
    // CoT 块落到尾部，仍在流式的回答被顶到 `length - 2`。
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "hmm", kind: "Content" },
    });
    const before = s.textVersion;
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "second " } });
    expect(s.textVersion).toBeGreaterThan(before);
  });

  it("counts reasoning text growth in both a new and an open block", () => {
    const s = new Session();
    const before = s.textVersion;
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "first", kind: "Content" },
    });
    // 新建块也是「可见文本变长了」：CoT 块就长在尾部时，用户同样要看到它。
    expect(s.textVersion).toBeGreaterThan(before);
    const afterNew = s.textVersion;
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: " more", kind: "Content" },
    });
    expect(s.textVersion).toBeGreaterThan(afterNew);
  });

  it("does not move when a delta is ignored (streamed tool output)", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "tc1",
          call_id: "c1",
          name: "bash",
          input: {},
          status: "running",
        },
      },
    });
    const before = s.textVersion;
    // bash 每 4 KiB 一帧，界面不渲染工具输出增量；这类帧不能把整棵树唤起来。
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "tc1", delta: "4KiB" } });
    expect(s.textVersion).toBe(before);
  });

});

describe("Session structuralVersion", () => {
  it("does not change when streamed text is appended in place", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    const before = s.structuralVersion;
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "x" } });
    // A pure append mutates `item.text` in place: the history prefix above it
    // has not moved, so the frozen subtree must stay frozen.
    expect(s.structuralVersion).toBe(before);
  });

  it("changes when an item is replaced in place on item/completed", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "hi" } },
    });
    const before = s.structuralVersion;
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "hi there" } },
    });
    expect(s.structuralVersion).toBeGreaterThan(before);
  });

  it("changes when a reasoning block is taken over by a server item", () => {
    const s = new Session();
    s.apply({ method: "thread/reasoningDelta", params: { thread_id: "t", text: "think", kind: "Content" } });
    const before = s.structuralVersion;
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "thinking", id: "th1", text: "think", redacted: false } },
    });
    expect(s.structuralVersion).toBeGreaterThan(before);
  });

  it("changes when an in-place delta targets an item that is no longer the tail", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "first " } });
    // The delta above targeted the tail, so the frozen prefix stayed valid.
    expect(s.structuralVersion).toBe(1);
    // CoT resumes: the block lands at the tail and the still-streaming message
    // is displaced to `length - 2`. `ChatView` only lifts the tail item's text
    // out as a prop, so the displaced one needs the prefix rebuilt.
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "hmm", kind: "Content" },
    });
    const afterBlock = s.structuralVersion;
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "second " } });
    expect(s.structuralVersion).toBeGreaterThan(afterBlock);
  });

  it("changes when a locally minted bubble is dropped", () => {
    const s = new Session();
    s.addUserMessage("oops");
    const before = s.structuralVersion;
    s.dropLocalUserMessage("oops");
    expect(s.structuralVersion).toBeGreaterThan(before);
  });
});

describe("Session.prependItems", () => {
  it("prepends older items in chronological order without touching lastServerItemId", () => {
    const s = new Session();
    s.upsertItems([
      { type: "userMessage", id: "i-3", text: "third" },
      { type: "agentMessage", id: "i-4", text: "fourth" },
    ]);
    const prevVersion = s.structuralVersion;
    const inserted = s.prependItems([
      { type: "userMessage", id: "i-1", text: "first" },
      { type: "agentMessage", id: "i-2", text: "second" },
      { type: "userMessage", id: "i-3", text: "dup-third" },
    ]);
    expect(inserted).toBe(2);
    expect(s.items.map((i) => i.id)).toEqual(["i-1", "i-2", "i-3", "i-4"]);
    expect(s.lastServerItemId).toBe("i-4");
    expect(s.firstServerItemId()).toBe("i-1");
    expect(s.structuralVersion).toBeGreaterThan(prevVersion);
  });

  it("normalizes userInterjection when prepending and skips all-duplicate batches", () => {
    const s = new Session();
    s.upsertItems([{ type: "userMessage", id: "i-2", text: "two" }]);
    const inserted = s.prependItems([
      { type: "userInterjection", id: "i-1", text: "one" } as Item,
    ]);
    expect(inserted).toBe(1);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", text: "one" });
    expect(s.prependItems([{ type: "userMessage", id: "i-1", text: "one" }])).toBe(0);
  });
});

describe("Session.firstServerItemId", () => {
  it("skips local echoes, notices and reasoning blocks at the head", () => {
    const s = new Session();
    s.notice("local notice");
    s.addUserMessage("optimistic echo");
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "thinking", kind: "Content" },
    });
    s.upsertItems([{ type: "agentMessage", id: "srv-1", text: "answer" }]);

    // A reasoning block or local item must never become the paging cursor.
    expect(s.firstServerItemId()).toBe("srv-1");
  });

  it("returns null when only local items are present", () => {
    const s = new Session();
    s.notice("just a notice");
    expect(s.firstServerItemId()).toBeNull();
  });
});

describe("Session.replaceItemInPlace", () => {
  it("replaces an older item without rewinding lastServerItemId or breaking a live reasoning run", () => {
    const s = new Session();
    s.upsertItems([
      {
        type: "toolCall",
        id: "t-old",
        call_id: "c1",
        name: "write",
        input: { path: "a.md" },
        status: "completed",
        truncated: true,
      },
      { type: "agentMessage", id: "a-latest", text: "done" },
    ]);
    // 正在流式输出推理块：展开历史工具卡绝不能把它截成两段。
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "part-1 ", kind: "Content" },
    });
    const beforeVersion = s.structuralVersion;

    const replaced = s.replaceItemInPlace({
      type: "toolCall",
      id: "t-old",
      call_id: "c1",
      name: "write",
      input: { path: "a.md", content: "full body" },
      status: "completed",
    });

    expect(replaced).toBe(true);
    expect(s.structuralVersion).toBe(beforeVersion + 1);
    expect(s.items[0]).toMatchObject({
      id: "t-old",
      input: { path: "a.md", content: "full body" },
    });
    expect((s.items[0] as { truncated?: boolean }).truncated).toBeUndefined();
    // 关键：锚点仍停在最新的 a-latest，不能倒退回 t-old。
    expect(s.lastServerItemId).toBe("a-latest");

    // 后续推理 delta 仍续在同一块里。
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "part-2", kind: "Content" },
    });
    const reasoningBlocks = s.items.filter((i) => i.type === "reasoning");
    expect(reasoningBlocks).toHaveLength(1);
    expect((reasoningBlocks[0] as { text: string }).text).toBe("part-1 part-2");
  });

  it("returns false and leaves state untouched when the id is missing", () => {
    const s = new Session();
    s.upsertItems([{ type: "agentMessage", id: "a-1", text: "hi" }]);
    const beforeVersion = s.structuralVersion;

    const replaced = s.replaceItemInPlace({
      type: "agentMessage",
      id: "unknown",
      text: "nope",
    });

    expect(replaced).toBe(false);
    expect(s.items).toHaveLength(1);
    expect(s.structuralVersion).toBe(beforeVersion);
    expect(s.lastServerItemId).toBe("a-1");
  });
});

describe("Session.evictTranscript", () => {
  it("drops the transcript and cursor but keeps metadata and usage", () => {
    const s = new Session();
    s.items.push({ type: "agentMessage", id: "item-1", text: "hello" });
    s.lastServerItemId = "item-1";
    s.contentEpoch = 7;
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "thinking", kind: "Content" },
    });
    s.usage = { model: "m", input: 10, output: 20, cacheRead: 0, cacheWrite: 0 };
    s.usageTotals = { input: 100, output: 200, cacheRead: 0, cacheWrite: 0 };
    s.subagentTotals = { input: 1, output: 2, cacheRead: 3 };
    s.lastError = "boom";
    s.turnActive = true;
    s.textVersion = 9;
    // 上一轮全量回放留下的「已作废」必须随正文一起清掉：留着它，切回时
    // `prefillFromCache` 会拒注盘上快照，被回收的会话就永久白屏。
    s.epochInvalidated = true;
    const beforeVersion = s.structuralVersion;

    expect(s.evictTranscript()).toBe(true);

    expect(s.items).toEqual([]);
    expect(s.lastServerItemId).toBeNull();
    expect(s.contentEpoch).toBeNull();
    expect(s.epochInvalidated).toBe(false);
    expect((s as unknown as { openReasoning: unknown }).openReasoning).toBeNull();
    expect(s.textVersion).toBe(0);
    expect(s.structuralVersion).toBeGreaterThan(beforeVersion);
    // 会话级状态与用量元数据是侧栏/状态栏的依据，回收正文不得牵连它们。
    expect(s.usage).toEqual({ model: "m", input: 10, output: 20, cacheRead: 0, cacheWrite: 0 });
    expect(s.usageTotals).toEqual({ input: 100, output: 200, cacheRead: 0, cacheWrite: 0 });
    expect(s.subagentTotals).toEqual({ input: 1, output: 2, cacheRead: 3 });
    expect(s.lastError).toBe("boom");
    expect(s.turnActive).toBe(true);
  });

  it("returns false and leaves structuralVersion alone for an empty session", () => {
    const s = new Session();
    const beforeVersion = s.structuralVersion;

    expect(s.evictTranscript()).toBe(false);

    expect(s.structuralVersion).toBe(beforeVersion);
    expect(s.items).toEqual([]);
  });

  it("still reports work to do when only a cursor or a replay remains", () => {
    const withCursor = new Session();
    withCursor.lastServerItemId = "item-1";
    expect(withCursor.evictTranscript()).toBe(true);
    expect(withCursor.lastServerItemId).toBeNull();

    const inReplay = new Session();
    inReplay.beginReplay();
    expect(inReplay.evictTranscript()).toBe(true);
    // 回放中途被回收后，残留的收集集合必须在下一帧抵达前清掉。
    expect(inReplay.endReplay()).toBeNull();
  });

  it("accepts fresh content after eviction without stale reasoning or replay state", () => {
    const s = new Session();
    s.beginReplay();
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({ method: "item/delta", params: { thread_id: "t", item_id: "a1", delta: "old" } });
    s.endReplay();

    expect(s.evictTranscript()).toBe(true);

    s.upsertItems([{ type: "agentMessage", id: "a2", text: "new" }]);
    expect(s.items).toHaveLength(1);
    expect(s.items[0]).toMatchObject({ id: "a2", text: "new" });
    expect(s.lastServerItemId).toBe("a2");

    // 新一轮的推理 delta 必须另起一块，不能续进被回收掉的那段思考。
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "fresh", kind: "Content" },
    });
    const reasoning = s.items.filter((i) => i.type === "reasoning");
    expect(reasoning).toHaveLength(1);
    expect((reasoning[0] as { text: string }).text).toBe("fresh");
  });
});

describe("Session activeReasoningId", () => {
  it("tracks the open reasoning block while deltas stream and clears when answered", () => {
    const s = new Session();
    expect(s.activeReasoningId).toBeNull();

    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t1", text: "first thought", kind: "Content" },
    });
    const blockId = s.items[0].id;
    expect(s.activeReasoningId).toBe(blockId);

    s.apply({
      method: "item/delta",
      params: { thread_id: "t1", item_id: "a1", delta: "answer" },
    });
    expect(s.activeReasoningId).toBeNull();
  });

  it("clears activeReasoningId on turn/completed and clearTurn", () => {
    const s = new Session();
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t1", text: "thinking...", kind: "Content" },
    });
    expect(s.activeReasoningId).not.toBeNull();

    s.apply({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "u1", status: "interrupted" },
    });
    expect(s.activeReasoningId).toBeNull();

    // Another turn cleared via clearTurn() (e.g. thread/status/updated: idle)
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t1", text: "more thinking", kind: "Content" },
    });
    expect(s.activeReasoningId).not.toBeNull();

    s.clearTurn();
    expect(s.activeReasoningId).toBeNull();
  });
});

describe("Session inline links", () => {
  const links = [{ start: 6, end: 16, url: "https://example.com/docs" }];

  it("keeps links on the optimistic user bubble", () => {
    const s = new Session();
    s.addUserMessage("请看 @接口文档 吧", [], links);
    expect(s.items[0]).toMatchObject({ type: "userMessage", links });
  });

  it("omits the links field when there are none", () => {
    const s = new Session();
    s.addUserMessage("hi", [], []);
    expect((s.items[0] as { links?: unknown }).links).toBeUndefined();
  });

  it("preserves links when normalising userInterjection in apply()", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "userInterjection", id: "i-1", text: "请看 @接口文档 吧", links },
      },
    } as never);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", links });
  });

  it("preserves links when normalising userInterjection in upsertItems()", () => {
    const s = new Session();
    s.upsertItems([
      { type: "userInterjection", id: "i-1", text: "请看 @接口文档 吧", links },
    ] as Item[]);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", links });
  });

  it("preserves links when normalising userInterjection in replaceItemInPlace()", () => {
    const s = new Session();
    s.upsertItems([{ type: "userInterjection", id: "i-1", text: "请看 @接口文档 吧" }] as Item[]);
    s.replaceItemInPlace({ type: "userInterjection", id: "i-1", text: "请看 @接口文档 吧", links } as Item);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", links });
  });

  it("preserves links when normalising userInterjection in prependItems()", () => {
    const s = new Session();
    s.prependItems([
      { type: "userInterjection", id: "i-1", text: "请看 @接口文档 吧", links },
    ] as Item[]);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", links });
  });
});

describe("Session text quotes", () => {
  const quotes = [{ id: "q-1", itemId: "a1", text: "quoted excerpt", comment: "my note" }];

  it("preserves quotes when normalising userInterjection in apply()", () => {
    const s = new Session();
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "userInterjection", id: "i-1", text: "re: that", quotes },
      },
    } as never);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", quotes });
  });

  it("preserves quotes when normalising userInterjection in upsertItems()", () => {
    const s = new Session();
    s.upsertItems([
      { type: "userInterjection", id: "i-1", text: "re: that", quotes },
    ] as Item[]);
    expect(s.items[0]).toMatchObject({ type: "userMessage", id: "i-1", quotes });
  });

  it("omits the quotes field on an interjection when there are none", () => {
    const s = new Session();
    s.upsertItems([{ type: "userInterjection", id: "i-1", text: "plain" }] as Item[]);
    expect((s.items[0] as { quotes?: unknown }).quotes).toBeUndefined();
  });
});

describe("Session.turnTimings", () => {
  it("records turn timing from turn/started and turn/completed", () => {
    const s = new Session();
    s.apply({
      method: "turn/started",
      params: { thread_id: "t", turn_id: "u1", started_at: 1_700_000_000_000 },
    });
    expect(s.activeTurnId).toBe("u1");
    expect(s.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_700_000_000_000,
    });

    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        status: "completed",
        completed_at: 1_700_000_092_000,
        duration_ms: 92_000,
      },
    });
    expect(s.activeTurnId).toBeNull();
    expect(s.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_700_000_000_000,
      completedAt: 1_700_000_092_000,
      durationMs: 92_000,
    });
  });

  it("falls back to client elapsed duration when server omits duration_ms", () => {
    const s = new Session();
    s.apply({
      method: "turn/started",
      params: { thread_id: "t", turn_id: "u1", started_at: 1_000 },
    });
    // 老服务端：不发 duration_ms，按 completed_at - startedAt 兜底。
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "completed", completed_at: 4_500 },
    });
    expect(s.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_000,
      completedAt: 4_500,
      durationMs: 3_500,
    });
  });

  it("clamps the fallback duration at zero when the wall clock went backwards", () => {
    const s = new Session();
    s.apply({
      method: "turn/started",
      params: { thread_id: "t", turn_id: "u1", started_at: 5_000 },
    });
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "completed", completed_at: 4_000 },
    });
    expect(s.turnTimings.get("u1")?.durationMs).toBe(0);
  });

  it("falls back to the client clock when turn/started omits started_at", () => {
    const s = new Session();
    const before = Date.now();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    const timing = s.turnTimings.get("u1");
    expect(timing?.startedAt).toBeGreaterThanOrEqual(before);
    expect(timing?.startedAt).toBeLessThanOrEqual(Date.now());
  });

  it("records a settled timing from turn/completed alone when the server supplies started_at", () => {
    const s = new Session();
    // 中途加入（从没收到本轮 turn/started）：服务端补了 started_at，仍可还原。
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "u9",
        status: "completed",
        started_at: 2_000,
        completed_at: 5_000,
        duration_ms: 3_000,
      },
    });
    expect(s.turnTimings.get("u9")).toEqual({
      turnId: "u9",
      startedAt: 2_000,
      completedAt: 5_000,
      durationMs: 3_000,
    });
  });

  it("does not fabricate a timing for a turn it never saw start without server timing", () => {
    const s = new Session();
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u9", status: "completed" },
    });
    expect(s.turnTimings.has("u9")).toBe(false);
    expect(s.activeTurnId).toBeNull();
  });

  it("adoptTurnTimings merges historical timings without overwriting settled live timing", () => {
    const s = new Session();
    s.apply({
      method: "turn/started",
      params: { thread_id: "t", turn_id: "u1", started_at: 1_000 },
    });
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        status: "completed",
        completed_at: 2_000,
        duration_ms: 1_000,
      },
    });
    // 本地只有进行中的 live 记录（未收尾），历史快照带了收尾信息：该补全。
    s.apply({
      method: "turn/started",
      params: { thread_id: "t", turn_id: "u3", started_at: 3_000 },
    });

    s.adoptTurnTimings([
      { turnId: "u0", startedAt: 100, completedAt: 400, durationMs: 300 },
      { turnId: "u1", startedAt: 1_000, completedAt: 9_000, durationMs: 8_000 },
      { turnId: "u2", startedAt: 5_000 },
      { turnId: "u3", startedAt: 3_000, completedAt: 4_000, durationMs: 1_000 },
    ]);

    expect(s.turnTimings.get("u0")).toEqual({
      turnId: "u0",
      startedAt: 100,
      completedAt: 400,
      durationMs: 300,
    });
    // 已收尾的 live 记录是权威：旧快照不得覆盖。
    expect(s.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_000,
      completedAt: 2_000,
      durationMs: 1_000,
    });
    // 历史里未收尾的进行中记录照样合入；adopt 不碰 activeTurnId。
    expect(s.turnTimings.get("u2")).toEqual({ turnId: "u2", startedAt: 5_000 });
    expect(s.turnTimings.get("u3")).toEqual({
      turnId: "u3",
      startedAt: 3_000,
      completedAt: 4_000,
      durationMs: 1_000,
    });
    expect(s.activeTurnId).toBe("u3");

    s.reset();
    expect(s.turnTimings.size).toBe(0);
    expect(s.activeTurnId).toBeNull();
  });

  it("evictTranscript drops turn timings along with the transcript", () => {
    const s = new Session();
    s.apply({
      method: "turn/started",
      params: { thread_id: "t", turn_id: "u1", started_at: 1_000 },
    });
    s.apply({
      method: "turn/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        status: "completed",
        completed_at: 2_000,
        duration_ms: 1_000,
      },
    });
    s.items.push({ type: "agentMessage", id: "item-1", text: "hello" });
    s.activeTurnId = "u9";

    expect(s.evictTranscript()).toBe(true);
    expect(s.turnTimings.size).toBe(0);
    expect(s.activeTurnId).toBeNull();
  });
});

describe("adoptReadItems turnTimings wiring", () => {
  it("maps snake_case turnTimings from thread/readItems into Session.turnTimings", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadItems(store, "t", v, "tail", {
      items: [{ type: "userMessage", id: "user-u1", text: "hi" }],
      turnTimings: [
        { turn_id: "u1", started_at: 1_000, completed_at: 2_000, duration_ms: 1_000 },
        { turn_id: "u2", started_at: 3_000, completed_at: null, duration_ms: null },
      ],
    });

    expect(v.session.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_000,
      completedAt: 2_000,
      durationMs: 1_000,
    });
    const inProgress = v.session.turnTimings.get("u2");
    expect(inProgress).toEqual({ turnId: "u2", startedAt: 3_000 });
    expect(inProgress?.completedAt).toBeUndefined();
    expect(inProgress?.durationMs).toBeUndefined();
  });

  it("is a no-op when an old server omits turnTimings", () => {
    const store = new ThreadStore();
    const v = store.view("t");
    adoptReadItems(store, "t", v, "tail", {
      items: [{ type: "userMessage", id: "user-u1", text: "hi" }],
    });
    expect(v.session.turnTimings.size).toBe(0);
  });
});

describe("late thinking ordering", () => {
  it("claims stashed local reasoning block when server thinking arrives after agentMessage", () => {
    const s = new Session();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "hi" } },
    });
    s.apply({
      method: "thread/reasoningDelta",
      params: { thread_id: "t", text: "thinking...", kind: "Content" },
    });
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({
      method: "item/delta",
      params: { thread_id: "t", item_id: "a1", delta: "answer" },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "thinking...", redacted: false },
      },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "thinking...", redacted: false },
      },
    });

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "thinking:th1",
      "agentMessage:a1",
    ]);
  });

  it("places late thinking without deltas before current-step agentMessage and running toolCall", () => {
    const s = new Session();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "check" } },
    });
    s.apply({
      method: "item/started",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "" } },
    });
    s.apply({
      method: "item/delta",
      params: { thread_id: "t", item_id: "a1", delta: "reading..." },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "reading..." } },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "toolCall", id: "tc1", call_id: "c1", name: "read", input: {}, status: "running" },
      },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "plan", redacted: false },
      },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: { type: "thinking", id: "th1", text: "plan", redacted: false },
      },
    });

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "thinking:th1",
      "agentMessage:a1",
      "toolCall:tc1",
    ]);
  });

  it("does not move step-2 late thinking across step-1 completed toolCall", () => {
    const s = new Session();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "multi" } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "thinking", id: "th1", text: "s1", redacted: false } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "step 1" } },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "tc1",
          call_id: "c1",
          name: "read",
          input: {},
          status: "completed",
          result: "ok",
        },
      },
    });
    // Step 2: agentMessage + running toolCall arrive before thinking
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a2", text: "step 2" } },
    });
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        item: { type: "toolCall", id: "tc2", call_id: "c2", name: "grep", input: {}, status: "running" },
      },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "thinking", id: "th2", text: "s2", redacted: false } },
    });

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "thinking:th1",
      "agentMessage:a1",
      "toolCall:tc1",
      "thinking:th2",
      "agentMessage:a2",
      "toolCall:tc2",
    ]);
  });

  it("preserves server order during history replay", () => {
    const s = new Session();
    s.beginReplay();
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "userMessage", id: "u1", text: "old" } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "agentMessage", id: "a1", text: "reply" } },
    });
    s.apply({
      method: "item/completed",
      params: { thread_id: "t", item: { type: "thinking", id: "th1", text: "old cot", redacted: false } },
    });
    s.endReplay();

    expect(s.items.map((i) => `${i.type}:${i.id}`)).toEqual([
      "userMessage:u1",
      "agentMessage:a1",
      "thinking:th1",
    ]);
  });
});
