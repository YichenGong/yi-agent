import { describe, it, expect, vi } from "vitest";
import { ThreadStore } from "./threadStore";
import type { ApprovalRequest, Notification, ThreadSummary } from "./protocol";

const summary = (id: string, status?: ThreadSummary["status"]): ThreadSummary => ({
  thread_id: id,
  cwd: "/w",
  model: "m",
  created_at: 0,
  updated_at: 0,
  title: null,
  status,
});

const approval = (id: string, threadId: string): ApprovalRequest => ({
  id,
  params: {
    thread_id: threadId,
    turn_id: "u1",
    request_id: 1,
    tool_name: "bash",
    tool_input: {},
    prefix_suggestion: null,
    kind: "Normal",
  },
});

describe("applyNotification render signal", () => {
  it("reports no visible change for tool-output deltas", () => {
    // 调用方（App）只在 true 时 `force()`。bash 的流式输出每 4 KiB 一帧，
    // 基线 UI 不渲染它；这条返回 false 就是「别为看不见的字节重绘整棵树」。
    const s = new ThreadStore();
    s.applyNotification({
      method: "item/started",
      params: {
        thread_id: "t",
        item: {
          type: "toolCall",
          id: "i1",
          call_id: "c1",
          name: "bash",
          input: {},
          status: "running",
        },
      },
    });
    expect(
      s.applyNotification({
        method: "item/delta",
        params: { thread_id: "t", item_id: "i1", delta: "build log line" },
      }),
    ).toBe(false);
    expect(
      s.applyNotification({
        method: "item/delta",
        params: { thread_id: "t", item_id: "a1", delta: "answer" },
      }),
    ).toBe(true);
  });
});

describe("ThreadStore", () => {
  it("routes notifications to the matching thread only", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "item/started",
      params: { thread_id: "a", item: { type: "agentMessage", id: "x", text: "" } },
    });
    s.applyNotification({
      method: "item/delta",
      params: { thread_id: "b", item_id: "y", delta: "hi" },
    });
    expect(s.view("a").session.items).toHaveLength(1);
    expect(s.view("b").session.items).toHaveLength(1);
    expect(s.view("a").session.items[0]).toMatchObject({ id: "x" });
    expect(s.view("b").session.items[0]).toMatchObject({ id: "y" });
  });

  it("marks unread on turn/completed for a non-current thread, not the current one", () => {
    const s = new ThreadStore();
    s.select("a");
    const done = (t: string): Notification => ({
      method: "turn/completed",
      params: { thread_id: t, turn_id: "u1", status: "completed" },
    });
    s.applyNotification(done("a"));
    s.applyNotification(done("b"));
    expect(s.view("a").unread).toBe(false);
    expect(s.view("b").unread).toBe(true);
    expect(s.view("b").session.lastStatus).toBe("completed");
  });

  it("clears unread when the thread is selected", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "turn/completed",
      params: { thread_id: "b", turn_id: "u1", status: "failed" },
    });
    expect(s.view("b").unread).toBe(true);
    s.select("b");
    expect(s.view("b").unread).toBe(false);
  });

  it("clears turnActive when an interrupt reports there was nothing running", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "turn/started",
      params: { thread_id: "a", turn_id: "u1" },
    });
    expect(s.view("a").session.turnActive).toBe(true);
    // 服务端明确回答「本来就没在跑」：本地的 Stop 是过期状态，就地纠正。
    s.view("a").session.clearTurn();
    expect(s.view("a").session.turnActive).toBe(false);
  });

  it("drops a stale turnActive when the server says the thread is idle", () => {
    const s = new ThreadStore();
    // 一轮开始：turn/started 把按钮切成 Stop。
    s.applyNotification({
      method: "turn/started",
      params: { thread_id: "a", turn_id: "u1" },
    });
    expect(s.view("a").session.turnActive).toBe(true);
    // 队列被逐字流灌满时 turn/completed 可能被丢弃；但状态推送仍然到达：
    // 「thread 已 idle」是更权威的事实，必须能纠正卡住的 Stop。
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "idle" },
    });
    expect(s.view("a").status).toBe("idle");
    expect(s.view("a").session.turnActive).toBe(false);
  });

  it("keeps turnActive while the server still reports the thread as running", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "turn/started",
      params: { thread_id: "a", turn_id: "u1" },
    });
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "running" },
    });
    expect(s.view("a").session.turnActive).toBe(true);
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "awaiting_approval" },
    });
    // 等审批仍是同一轮的延续：Stop 必须保持可用（它正是取消审批轮的手段）。
    expect(s.view("a").session.turnActive).toBe(true);
  });

  it("applies thread/status/updated and clears approval once it leaves awaiting", () => {
    const s = new ThreadStore();
    s.setApproval(approval("perm-1", "a"));
    expect(s.view("a").approval).not.toBeNull();
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "awaiting_approval" },
    });
    expect(s.view("a").status).toBe("awaiting_approval");
    expect(s.view("a").approval).not.toBeNull();
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "running" },
    });
    expect(s.view("a").status).toBe("running");
    expect(s.view("a").approval).toBeNull();
  });

  it("seeds status and cwd/model from a listing snapshot", () => {
    const s = new ThreadStore();
    s.seed([summary("a", "running"), summary("b")]);
    expect(s.view("a").status).toBe("running");
    expect(s.view("b").status).toBe("idle");
    expect(s.view("a").info).toEqual({ cwd: "/w", model: "m", model_ref: null });
  });

  it("seeds the permission mode from a listing snapshot, without inventing one", () => {
    const s = new ThreadStore();
    s.seed([
      { ...summary("a"), permission_mode: "yolo" },
      { ...summary("b") },
    ]);
    // Present in the snapshot → adopt the authoritative value.
    expect(s.view("a").mode).toBe("yolo");
    // Absent from the snapshot → unknown, never fabricated as "normal".
    expect(s.view("b").mode).toBeNull();
  });

  it("never lets a listing snapshot clobber a known or push-written mode", () => {
    const s = new ThreadStore();
    // The push stream is authoritative and just said YOLO.
    s.applyNotification({
      method: "thread/permissionModeChanged",
      params: { thread_id: "a", mode: "yolo" },
    });
    // A snapshot that omits the field (older server) must not erase it.
    s.seed([summary("a")]);
    expect(s.view("a").mode).toBe("yolo");
    // Nor may a snapshot for a thread it no longer lists.
    s.seed([summary("b")]);
    expect(s.view("a").mode).toBe("yolo");
  });

  it("does not let a stale listing snapshot roll back a live status", () => {
    const s = new ThreadStore();
    s.seed([summary("a", "running")]);
    // The push stream is authoritative and says the turn just finished.
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "idle" },
    });
    expect(s.view("a").status).toBe("idle");

    // A listing read *before* the driver flipped to idle arrives late.
    s.seed([summary("a", "running")]);
    expect(s.view("a").status).toBe("idle");
  });

  it("still seeds the status of a thread it has not seen before", () => {
    const s = new ThreadStore();
    s.seed([summary("b", "running")]);
    expect(s.view("b").status).toBe("running");
  });

  it("seeds the status of a view that exists but never heard from the push stream", () => {
    const s = new ThreadStore();
    // Selecting a thread creates its view with a default "idle" before any
    // status notification arrives; the listing is then the first real source.
    s.select("a");
    expect(s.view("a").status).toBe("idle");
    s.seed([summary("a", "running")]);
    expect(s.view("a").status).toBe("running");
  });

  it("seeds again after a thread is dropped and re-listed", () => {
    const s = new ThreadStore();
    s.seed([summary("a", "running")]);
    s.drop("a");
    s.seed([summary("a", "running")]);
    expect(s.view("a").status).toBe("running");
  });

  it("reports pending approvals for threads other than the current one", () => {
    const s = new ThreadStore();
    s.select("a");
    s.setApproval(approval("perm-1", "a"));
    s.setApproval(approval("perm-2", "b"));
    expect(s.pendingApprovalsElsewhere().map((r) => r.id)).toEqual(["perm-2"]);
  });

  it("routes a thread-less error to the current session", () => {
    const s = new ThreadStore();
    s.select("a");
    s.applyNotification({ method: "error", params: { message: "boom" } });
    expect(s.view("a").session.lastError).toBe("boom");
  });

  it("drop removes all state for a thread", () => {
    const s = new ThreadStore();
    s.select("a");
    s.setApproval(approval("perm-1", "a"));
    s.drop("a");
    expect(s.currentId).toBeNull();
    expect(s.peek("a")).toBeUndefined();
  });

  it("forgetPushStatuses lets a fresh listing re-seed a stale running status", () => {
    const s = new ThreadStore();
    // A turn was running: the push stream marked the status authoritative.
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "running" },
    });
    // The sidecar crashes; the new process reports the thread as idle. Without
    // forgetting the push, `seed` would refuse to overwrite the stale `running`.
    s.seed([summary("a", "idle")]);
    expect(s.view("a").status).toBe("running");

    s.forgetPushStatuses();
    s.seed([summary("a", "idle")]);
    expect(s.view("a").status).toBe("idle");
  });

  it("drops a pending approval when the push stream is forgotten", () => {
    const s = new ThreadStore();
    s.setApproval(approval("perm-1", "a"));
    expect(s.peek("a")!.awaitingSince).not.toBeNull();

    // 审批请求是一次性反向阻塞推送：sidecar 崩溃重启后新进程既不会重放它，
    // 也没有内存 agent 会用状态帧把会话带离 awaiting_approval。留着这条，
    // 岛上就永久挂一条点进去没有审批框的「待审批」。
    s.forgetPushStatuses();

    expect(s.peek("a")!.approval).toBeNull();
    expect(s.peek("a")!.awaitingSince).toBeNull();
  });

  it("forgets approvals on every thread, not just the selected one", () => {
    const s = new ThreadStore();
    s.setApproval(approval("perm-1", "a"));
    s.setApproval(approval("perm-2", "b"));
    s.select("a");

    s.forgetPushStatuses();

    // 崩溃重启让所有会话的审批一起失效，与「当前选中哪一个」无关。
    expect(s.peek("a")!.approval).toBeNull();
    expect(s.peek("b")!.approval).toBeNull();
    expect(s.peek("b")!.awaitingSince).toBeNull();
  });

  it("keeps an unsent draft per thread and returns it on switch-back", () => {
    const s = new ThreadStore();
    s.select("a");
    s.setDraft("a", "half-typed");
    // Switching to another thread must not expose a's draft there.
    s.select("b");
    expect(s.view("b").draft).toBe("");
    // Switching back restores exactly what a was left holding.
    s.select("a");
    expect(s.view("a").draft).toBe("half-typed");
  });

  it("drops a thread's draft together with the thread", () => {
    const s = new ThreadStore();
    s.setDraft("a", "half-typed");
    s.drop("a");
    expect(s.peek("a")).toBeUndefined();
  });

  it("updates the target thread's effective model on thread/modelChanged, keyed by thread_id", () => {
    const s = new ThreadStore();
    s.seed([summary("a"), summary("b")]);
    s.applyNotification({
      method: "thread/modelChanged",
      params: { thread_id: "b", model: "model-b" },
    });
    // 只动被点名的那个 thread。
    expect(s.view("b").info?.model).toBe("model-b");
    expect(s.view("a").info?.model).toBe("m");
  });

  it("leaves model_ref untouched on thread/modelChanged (the notification carries no ref)", () => {
    const s = new ThreadStore();
    // 会话当前有覆盖：ref A，生效 model-a。
    s.seed([{ ...summary("a"), model: "model-a", model_ref: "A" }]);
    expect(s.view("a").info?.model_ref).toBe("A");
    s.applyNotification({
      method: "thread/modelChanged",
      params: { thread_id: "a", model: "model-b" },
    });
    // 生效模型跟随通知，引用由下拉写入方自己落笔，通知不越俎代庖。
    expect(s.view("a").info?.model).toBe("model-b");
    expect(s.view("a").info?.model_ref).toBe("A");
  });

  it("ignores thread/modelChanged for a thread with no info yet", () => {
    const s = new ThreadStore();
    // 只有会话内容、还没拿到身份信息：不能凭空造一个 info。
    s.applyNotification({
      method: "thread/modelChanged",
      params: { thread_id: "a", model: "model-b" },
    });
    expect(s.view("a").info).toBeNull();
  });

  it("writes the target thread's mode on thread/permissionModeChanged", () => {
    const s = new ThreadStore();
    s.seed([summary("a"), summary("b")]);
    s.applyNotification({
      method: "thread/permissionModeChanged",
      params: { thread_id: "a", mode: "yolo" },
    });
    // 只动被点名的那个。
    expect(s.view("a").mode).toBe("yolo");
    expect(s.view("b").mode).toBeNull();
  });

  it("applies thread/permissionModeChanged even for a thread with no prior view", () => {
    const s = new ThreadStore();
    // 远程客户端未订阅该会话时也可能收到（列表层恒推）：写入即建视图，不崩。
    s.applyNotification({
      method: "thread/permissionModeChanged",
      params: { thread_id: "ghost", mode: "normal" },
    });
    expect(s.view("ghost").mode).toBe("normal");
  });

  it("does not mark a background thread unread on synthetic crashed turn replay", () => {
    const store = new ThreadStore();
    store.select("current-thread");
    store.setStatus("bg-thread", "running");

    // 即使旧服务端附带 completed_at，crashed 回放标记也不得推进未读水位。
    store.applyNotification({
      method: "turn/completed",
      params: {
        thread_id: "bg-thread",
        turn_id: "crashed",
        status: "interrupted",
        error: "Turn interrupted: server restarted before completion",
        completed_at: 1_700_000_000_000,
      },
    });

    const v = store.view("bg-thread");
    expect(v.status).toBe("idle");
    expect(v.lastCompletedAt).toBe(0);
    expect(v.unread).toBe(false);
    expect(v.session.lastInterruptedReason).toBe("crashed");

    // 正常回合结束仍照常推进水位并标记未读。
    store.applyNotification({
      method: "turn/completed",
      params: {
        thread_id: "bg-thread",
        turn_id: "turn-normal",
        status: "completed",
        completed_at: 1_700_000_005_000,
      },
    });
    expect(v.lastCompletedAt).toBe(1_700_000_005_000);
    expect(v.unread).toBe(true);
  });
});

describe("threadStore reasoning effort", () => {
  it("records thread/reasoningEffortChanged and defaults to no override", () => {
    const s = new ThreadStore();
    expect(s.view("a").reasoningEffort).toBeNull();
    s.applyNotification({
      method: "thread/reasoningEffortChanged",
      params: { thread_id: "a", effort: "high" },
    });
    expect(s.view("a").reasoningEffort).toBe("high");
    // 只动被点名的那个。
    expect(s.view("b").reasoningEffort).toBeNull();
  });

  it("clears the override when effort is omitted", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "thread/reasoningEffortChanged",
      params: { thread_id: "a", effort: "high" },
    });
    s.applyNotification({ method: "thread/reasoningEffortChanged", params: { thread_id: "a" } });
    expect(s.view("a").reasoningEffort).toBeNull();
  });

  it("defaults syncState to synced so the desktop path is unchanged", () => {
    const s = new ThreadStore();
    expect(s.view("t1").syncState).toBe("synced");
  });

  it("carries a failure reason alongside the failed state", () => {
    const s = new ThreadStore();
    const v = s.view("t1");
    v.syncState = "failed";
    v.syncError = "unknown thread";
    expect(s.peek("t1")?.syncState).toBe("failed");
    expect(s.peek("t1")?.syncError).toBe("unknown thread");
  });

  it("leaves syncError absent on a healthy view", () => {
    const s = new ThreadStore();
    expect(s.view("t1").syncError).toBeUndefined();
  });

  it("records a delegation warning per thread and clears it when ready", () => {
    const s = new ThreadStore();
    const warn = {
      method: "thread/delegationStatus/updated",
      params: {
        thread_id: "t1",
        turn_id: "turn-1",
        ready: false,
        failure: { code: "session_closed", reason: "session closed" },
      },
    } as const;
    expect(s.applyNotification(warn as Notification)).toBe(true);
    expect(s.view("t1").delegationWarning).toEqual({
      code: "session_closed",
      message: "当前会话已关闭，无法委派子 agent",
      detail: "session_closed: session closed",
    });

    const ok = { ...warn, params: { ...warn.params, ready: true, failure: null } };
    expect(s.applyNotification(ok as Notification)).toBe(true);
    expect(s.view("t1").delegationWarning).toBeNull();
  });

  it("leaves other threads untouched by a delegation warning", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "thread/delegationStatus/updated",
      params: {
        thread_id: "t1",
        turn_id: "turn-1",
        ready: false,
        failure: { code: "unavailable", reason: "daemon offline" },
      },
    });
    expect(s.view("t1").delegationWarning).toEqual({
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable: daemon offline",
    });
    expect(s.view("t2").delegationWarning).toBeNull();
  });
});

describe("awaitingSince", () => {
  it("records when an approval request arrives", () => {
    const s = new ThreadStore();
    const before = Date.now();
    s.setApproval(approval("perm-1", "a"));
    const since = s.peek("a")?.awaitingSince;
    expect(since).not.toBeNull();
    expect(since as number).toBeGreaterThanOrEqual(before);
  });

  it("clears awaitingSince when the status frame leaves awaiting_approval", () => {
    const s = new ThreadStore();
    s.setApproval(approval("perm-1", "a"));
    s.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "a", status: "idle" },
    });
    expect(s.peek("a")?.awaitingSince).toBeNull();
  });

  it("clears awaitingSince when the approval is explicitly cleared", () => {
    const s = new ThreadStore();
    s.setApproval(approval("perm-1", "a"));
    s.clearApproval("a");
    expect(s.peek("a")?.awaitingSince).toBeNull();
  });
});

describe("ThreadView pagination and runtime state", () => {
  it("initialises the new fields with desktop-safe defaults", () => {
    const s = new ThreadStore();
    const v = s.view("t1");
    // Default "active": the desktop build has no cold-open path and must never
    // show an activation prompt for a thread it can always resume.
    expect(v.runtimeState).toBe("active");
    expect(v.hasOlder).toBe(false);
    expect(v.oldestItemId).toBeNull();
    expect(v.loadingOlder).toBe(false);
    expect(v.olderError).toBeNull();
  });

  it("initialises views with the configured defaultRuntimeState for remote clients", () => {
    const s = new ThreadStore("cold");
    expect(s.view("t1").runtimeState).toBe("cold");
  });

  it("resetPagination clears the window state but leaves content alone", () => {
    const s = new ThreadStore();
    const v = s.view("t1");
    v.session.upsertItems([{ type: "userMessage", id: "i-1", text: "one" }]);
    v.hasOlder = true;
    v.oldestItemId = "i-1";
    v.loadingOlder = true;
    v.olderError = "boom";

    s.resetPagination("t1");

    const after = s.view("t1");
    expect(after.hasOlder).toBe(false);
    expect(after.oldestItemId).toBeNull();
    expect(after.loadingOlder).toBe(false);
    expect(after.olderError).toBeNull();
    // Resetting the paging cursor must not throw away what the user is reading.
    expect(after.session.items.map((i) => i.id)).toEqual(["i-1"]);
  });

  it("resetPagination is a no-op for an unknown thread", () => {
    const s = new ThreadStore();
    // Must not create a view as a side effect of a reset.
    s.resetPagination("never-seen");
    expect(s.peek("never-seen")).toBeUndefined();
  });

  it("resetAllRuntimeStates demotes every remote view to cold on reconnect", () => {
    const s = new ThreadStore();
    const a = s.view("a");
    const b = s.view("b");
    a.runtimeState = "active";
    b.runtimeState = "activating";

    s.resetAllRuntimeStates("cold");

    expect(s.view("a").runtimeState).toBe("cold");
    expect(s.view("b").runtimeState).toBe("cold");
  });

  it("resetAllRuntimeStates leaves pagination and content untouched", () => {
    const s = new ThreadStore();
    const v = s.view("a");
    v.hasOlder = true;
    v.oldestItemId = "i-9";
    s.resetAllRuntimeStates("active");
    expect(s.view("a").runtimeState).toBe("active");
    expect(s.view("a").hasOlder).toBe(true);
    expect(s.view("a").oldestItemId).toBe("i-9");
  });

  it("resetAllRuntimeStates clears stale activationError on reconnect", () => {
    const s = new ThreadStore();
    const a = s.view("a");
    a.runtimeState = "cold";
    a.activationError = "激活超时";

    s.resetAllRuntimeStates("cold");

    expect(s.view("a").runtimeState).toBe("cold");
    expect(s.view("a").activationError).toBeNull();
  });
});

describe("applyNotification: list-level notifications without a thread_id", () => {
  it("swallows thread/listChanged instead of falling through to the current view", () => {
    // 服务端在删除/分叉/置顶/重排/工作区增删之后广播这条帧，它**不带** thread_id
    // （改的是整份列表的结构）。App 另有分支重拉 `thread/listAll`；store 只负责
    // 别把它漏进下面的兜底分支——那里会按 `n.params.thread_id` 取会话，而这个
    // 变体没有该字段，等于往 `undefined` 这个假会话里写正文。
    const s = new ThreadStore();
    s.view("t1");

    const changed = s.applyNotification({
      method: "thread/listChanged",
      params: {},
    } as Notification);

    expect(changed).toBe(false);
    // 关键判据：兜底分支会 `this.view(undefined)` **凭空造出一个会话**。它一旦
    // 出现在 `ids()` 里，App 的列表/切会话逻辑就会面对一个 id 为 undefined 的
    // 幽灵行。返回值 false 两种实现都满足，故必须断言这一点才抓得住漏写。
    expect(s.ids()).toEqual(["t1"]);
  });
});

describe("ThreadStore reactivity", () => {
  it("keeps legacy global version/subscribe on drafts but isolates thread and summary channels", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    const t2Spy = vi.fn();
    const summarySpy = vi.fn();
    const draftSpy = vi.fn();

    const unsubGlobal = store.subscribe(globalSpy);
    const unsubT1 = store.subscribeThread("t1", t1Spy);
    const unsubT2 = store.subscribeThread("t2", t2Spy);
    store.subscribeSummary(summarySpy);
    store.subscribeDraft("t1", draftSpy);

    const v0 = store.getVersion();
    const s0 = store.getSummaryVersion();
    const t1v0 = store.getThreadVersion("t1");
    const d1v0 = store.getDraftVersion("t1");

    store.setDraft("t1", "hello");
    // Backward compatibility: the legacy global channel still fires on every write.
    expect(store.getVersion()).toBe(v0 + 1);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    // The fine-grained channels: only the target thread's draft channel moved.
    expect(store.getThreadVersion("t1")).toBe(t1v0);
    expect(store.getSummaryVersion()).toBe(s0);
    expect(store.getDraftVersion("t1")).toBe(d1v0 + 1);
    expect(draftSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(0);
    expect(t2Spy).toHaveBeenCalledTimes(0);
    expect(summarySpy).toHaveBeenCalledTimes(0);

    // A status/structural mutation is a summary-scope change: it bumps the
    // target thread's content version too, so existing thread subscribers see it.
    store.setStatus("t1", "running");
    expect(store.getThreadVersion("t1")).toBe(t1v0 + 1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
    expect(store.getSummaryVersion()).toBe(s0 + 1);
    expect(summarySpy).toHaveBeenCalledTimes(1);

    unsubGlobal();
    unsubT1();
    unsubT2();
    store.setDraft("t1", "world");
    expect(globalSpy).toHaveBeenCalledTimes(2);
    expect(t1Spy).toHaveBeenCalledTimes(1);
    expect(draftSpy).toHaveBeenCalledTimes(2);
  });

  it("coalesces notifications inside nested batch()", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    store.subscribe(globalSpy);
    store.subscribeThread("t1", t1Spy);

    const ret = store.batch(() => {
      store.setStatus("t1", "running");
      store.batch(() => {
        store.setStatus("t1", "idle");
        store.setStatus("t2", "running");
      });
      expect(globalSpy).toHaveBeenCalledTimes(0);
      expect(t1Spy).toHaveBeenCalledTimes(0);
      return 42;
    });

    expect(ret).toBe(42);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
  });

  it("notifies global and thread listeners on select, seed, drop, reset", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    store.subscribe(globalSpy);
    store.subscribeThread("t1", t1Spy);

    store.seed([
      {
        thread_id: "t1",
        cwd: "/tmp",
        model: "m",
        title: "T1",
        created_at: 1,
        updated_at: 1,
        status: "idle",
      } as never,
    ]);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);

    store.select("t1");
    expect(globalSpy).toHaveBeenCalledTimes(2);
    expect(t1Spy).toHaveBeenCalledTimes(2);

    store.drop("t1");
    expect(globalSpy).toHaveBeenCalledTimes(3);
    expect(t1Spy).toHaveBeenCalledTimes(3);

    store.reset();
    expect(globalSpy).toHaveBeenCalledTimes(4);
  });
});

describe("ThreadStore explicit mutation methods", () => {
  it("markThreadsInterrupted adds ids, is idempotent, and notifies only new ones", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    store.subscribe(globalSpy);
    store.subscribeThread("t1", t1Spy);

    store.markThreadsInterrupted(["t1", "t2"]);
    expect(store.isClientInterrupted("t1")).toBe(true);
    expect(store.isClientInterrupted("t2")).toBe(true);
    expect(store.getClientInterruptedIds().size).toBe(2);
    expect(t1Spy).toHaveBeenCalledTimes(1);
    expect(globalSpy).toHaveBeenCalledTimes(1);

    // Re-marking the same ids (or an empty list) is a no-op.
    store.markThreadsInterrupted(["t1", "t2"]);
    store.markThreadsInterrupted([]);
    expect(t1Spy).toHaveBeenCalledTimes(1);
    expect(globalSpy).toHaveBeenCalledTimes(1);
  });

  it("clearThreadInterrupted clears one id and is a no-op when absent", () => {
    const store = new ThreadStore();
    store.markThreadsInterrupted(["t1", "t2"]);
    const globalSpy = vi.fn();
    store.subscribe(globalSpy);

    store.clearThreadInterrupted("t1");
    expect(store.isClientInterrupted("t1")).toBe(false);
    expect(store.isClientInterrupted("t2")).toBe(true);
    expect(globalSpy).toHaveBeenCalledTimes(1);

    store.clearThreadInterrupted("t1");
    expect(globalSpy).toHaveBeenCalledTimes(1);
  });

  it("clears the client-side interrupted mark on select and on a new turn", () => {
    const store = new ThreadStore();
    store.markThreadsInterrupted(["t1", "t2"]);

    // Opening the thread acknowledges the interruption.
    store.select("t1");
    expect(store.isClientInterrupted("t1")).toBe(false);
    expect(store.isClientInterrupted("t2")).toBe(true);

    // A fresh turn/started supersedes the previous interruption.
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t2", turn_id: "u1" },
    });
    expect(store.isClientInterrupted("t2")).toBe(false);
  });

  it("drop and reset clear the client-side interrupted marks", () => {
    const store = new ThreadStore();
    store.markThreadsInterrupted(["t1", "t2"]);
    store.drop("t1");
    expect(store.isClientInterrupted("t1")).toBe(false);
    expect(store.isClientInterrupted("t2")).toBe(true);
    store.reset();
    expect(store.getClientInterruptedIds().size).toBe(0);
  });

  it("forgetPushStatuses keeps the client-side interrupted marks", () => {
    // The router marks affected threads before calling forgetPushStatuses;
    // that call must not wipe the marks it just recorded.
    const store = new ThreadStore();
    store.view("t1").status = "running";
    store.markThreadsInterrupted(["t1"]);
    store.forgetPushStatuses();
    expect(store.isClientInterrupted("t1")).toBe(true);
  });

  it("clears the client-side interrupted mark and stale banner when seed reports an active status", () => {
    const store = new ThreadStore();
    store.markThreadsInterrupted(["t1", "t2", "t3"]);
    for (const id of ["t1", "t2", "t3"]) {
      store.mutateSession(id, (session) => {
        session.lastStatus = "interrupted";
        session.lastInterruptedReason = "sidecar_exited";
      });
    }
    // t3 走 crashed 分支：crashed 路径还会把原始英文 error 写进 lastError，
    // 活跃快照必须把它一并清掉，否则横幅会退回红色 error 文案。
    store.mutateSession("t3", (session) => {
      session.lastInterruptedReason = "crashed";
      session.lastError = "Turn interrupted: server restarted before completion";
    });

    // 重连后服务端 auto_resume 成功：t1 跑起来、t3 在等审批，t2 仍是 idle。
    store.seed([
      summary("t1", "running"),
      summary("t2", "idle"),
      summary("t3", "awaiting_approval"),
    ]);

    // 活跃态 = 服务端确认这一轮还活着：红点与旧中断横幅一起退役。
    expect(store.isClientInterrupted("t1")).toBe(false);
    expect(store.view("t1").session.lastInterruptedReason).toBeNull();
    expect(store.view("t1").session.lastStatus).toBeNull();
    expect(store.view("t1").session.turnActive).toBe(true);
    expect(store.isClientInterrupted("t3")).toBe(false);
    expect(store.view("t3").session.lastInterruptedReason).toBeNull();
    expect(store.view("t3").session.lastStatus).toBeNull();
    expect(store.view("t3").session.lastError).toBeNull();
    expect(store.view("t3").session.turnActive).toBe(true);

    // 没续跑（idle）：红点与横幅保持，用户依然明确感知中断。
    expect(store.isClientInterrupted("t2")).toBe(true);
    expect(store.view("t2").session.lastInterruptedReason).toBe("sidecar_exited");
    expect(store.view("t2").session.lastStatus).toBe("interrupted");
    expect(store.view("t2").session.turnActive).toBe(false);
  });

  it("clears the client-side interrupted mark from a snapshot even when push set the status live", () => {
    const store = new ThreadStore();
    store.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });
    store.markThreadsInterrupted(["t1"]);
    store.seed([summary("t1", "running")]);
    expect(store.isClientInterrupted("t1")).toBe(false);
  });

  it("clears the client-side interrupted mark when the push stream reports an active status", () => {
    const store = new ThreadStore();
    store.markThreadsInterrupted(["t1", "t2"]);
    store.mutateSession("t1", (session) => {
      session.lastStatus = "interrupted";
      session.lastInterruptedReason = "sidecar_exited";
    });
    const spy = vi.fn();
    store.subscribeThread("t1", spy);

    store.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "awaiting_approval" },
    });

    expect(store.isClientInterrupted("t1")).toBe(false);
    expect(store.isClientInterrupted("t2")).toBe(true);
    expect(store.view("t1").session.lastInterruptedReason).toBeNull();
    expect(store.view("t1").session.lastStatus).toBeNull();
    expect(store.view("t1").session.turnActive).toBe(true);
    // emit 仍要发生：侧栏红点与横幅的消失靠这一帧刷新。
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it("keeps the client-side interrupted mark when the push stream reports idle", () => {
    const store = new ThreadStore();
    store.markThreadsInterrupted(["t1"]);
    store.mutateSession("t1", (session) => {
      session.lastStatus = "interrupted";
      session.lastInterruptedReason = "sidecar_exited";
    });

    store.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "idle" },
    });

    expect(store.isClientInterrupted("t1")).toBe(true);
    expect(store.view("t1").session.lastInterruptedReason).toBe("sidecar_exited");
    expect(store.view("t1").session.lastStatus).toBe("interrupted");
  });

  it("setSyncState writes syncState and syncError and notifies", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    store.subscribe(globalSpy);
    store.subscribeThread("t1", t1Spy);

    store.setSyncState("t1", "failed", "boom");

    expect(store.view("t1").syncState).toBe("failed");
    expect(store.view("t1").syncError).toBe("boom");
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
  });

  it("each field setter writes its field and notifies its thread", () => {
    const store = new ThreadStore();
    const t1Spy = vi.fn();
    store.subscribeThread("t1", t1Spy);

    store.setRuntimeState("t1", "cold", "act failed");
    expect(store.view("t1").runtimeState).toBe("cold");
    expect(store.view("t1").activationError).toBe("act failed");

    store.setCompacting("t1", true);
    expect(store.view("t1").compacting).toBe(true);

    store.setInfo("t1", { cwd: "/w", model: "m", model_ref: null });
    expect(store.view("t1").info).toEqual({ cwd: "/w", model: "m", model_ref: null });

    store.setMode("t1", "yolo");
    expect(store.view("t1").mode).toBe("yolo");

    store.setReasoningEffort("t1", "high");
    expect(store.view("t1").reasoningEffort).toBe("high");

    const warning = { code: "no_delegate", message: "no delegation", detail: "" };
    store.setDelegationWarning("t1", warning);
    expect(store.view("t1").delegationWarning).toBe(warning);

    store.setStatus("t1", "running");
    expect(store.view("t1").status).toBe("running");

    store.setOlderError("t1", "older failed");
    expect(store.view("t1").olderError).toBe("older failed");

    store.setSessionError("t1", "session failed");
    expect(store.view("t1").session.lastError).toBe("session failed");

    expect(t1Spy).toHaveBeenCalledTimes(9);
  });

  it("setSessionError clears a stale interruption reason when writing or dismissing", () => {
    const store = new ThreadStore();
    store.view("t1").session.lastInterruptedReason = "crashed";
    store.view("t1").session.lastError = "Turn interrupted: server restarted before completion";

    // 写入新的普通错误：原因码必须清掉，否则横幅仍按 crashed 的本地化文案渲染。
    store.setSessionError("t1", "a newer failure");
    expect(store.view("t1").session.lastError).toBe("a newer failure");
    expect(store.view("t1").session.lastInterruptedReason).toBeNull();

    // 关闭横幅（传 null）：原因码与错误都清掉。
    store.view("t1").session.lastInterruptedReason = "sidecar_exited";
    store.setSessionError("t1", null);
    expect(store.view("t1").session.lastError).toBeNull();
    expect(store.view("t1").session.lastInterruptedReason).toBeNull();
  });

  it("no-op setters do not notify", () => {
    const store = new ThreadStore();
    const t1Spy = vi.fn();
    store.subscribeThread("t1", t1Spy);

    store.setCompacting("t1", false);
    store.setMode("t1", null);
    store.setReasoningEffort("t1", null);

    expect(t1Spy).toHaveBeenCalledTimes(0);
  });

  it("clearConnectionErrors notifies once only when something was cleared", () => {
    const store = new ThreadStore();
    store.view("t1").session.lastError = "old";
    store.view("t2").session.lastError = "old";
    const globalSpy = vi.fn();
    store.subscribe(globalSpy);

    const cleanedNone = store.clearConnectionErrors(() => false);
    expect(cleanedNone).toBe(false);
    expect(globalSpy).toHaveBeenCalledTimes(0);

    const cleaned = store.clearConnectionErrors((s) => {
      if (s.lastError === null) return false;
      s.lastError = null;
      return true;
    });
    expect(cleaned).toBe(true);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(store.view("t1").session.lastError).toBeNull();
    expect(store.view("t2").session.lastError).toBeNull();
  });

  it("mutateThread and mutateSession notify unless the callback returns false", () => {
    const store = new ThreadStore();
    const t1Spy = vi.fn();
    store.subscribeThread("t1", t1Spy);

    store.mutateThread("t1", (v) => {
      v.loadingOlder = true;
    });
    expect(t1Spy).toHaveBeenCalledTimes(1);

    store.mutateThread("t1", () => false);
    expect(t1Spy).toHaveBeenCalledTimes(1);

    store.mutateSession("t1", (s) => {
      s.lastError = "x";
    });
    expect(t1Spy).toHaveBeenCalledTimes(2);

    store.mutateSession("t1", () => false);
    expect(t1Spy).toHaveBeenCalledTimes(2);
  });
});

describe("draft inline links", () => {
  const link = (id: string, start: number, end: number, label: string) => ({
    id,
    start,
    end,
    label,
    url: "https://example.com/" + id,
  });

  it("starts every thread with no draft links", () => {
    const store = new ThreadStore();
    expect(store.view("t1").draftLinks).toEqual([]);
  });

  it("setDraftState isolates draft links per thread", () => {
    const store = new ThreadStore();
    const t1Text = "请看 @文档 吧";
    const t1Link = link("l1", 3, 6, "文档");
    store.setDraftState("t1", t1Text, [t1Link]);
    store.setDraftState("t2", "去看 @新闻", [link("l2", 3, 6, "新闻")]);

    store.select("t1");
    expect(store.view("t1").draft).toBe(t1Text);
    expect(store.view("t1").draftLinks).toEqual([t1Link]);
    store.select("t2");
    expect(store.view("t2").draft).toBe("去看 @新闻");
    expect(store.view("t2").draftLinks).toEqual([link("l2", 3, 6, "新闻")]);
  });

  it("setDraftState ignores unchanged values without emitting", () => {
    const store = new ThreadStore();
    const l = link("l1", 3, 6, "文档");
    store.setDraftState("t1", "请看 @文档 吧", [l]);
    const spy = vi.fn();
    store.subscribeDraft("t1", spy);
    store.setDraftState("t1", "请看 @文档 吧", [{ ...l }]);
    expect(spy).toHaveBeenCalledTimes(0);
  });

  it("setDraftState emits when only the links change", () => {
    const store = new ThreadStore();
    const text = "请看 @文档 吧";
    store.setDraftState("t1", text, [link("l1", 3, 6, "文档")]);
    const spy = vi.fn();
    store.subscribeDraft("t1", spy);
    store.setDraftState("t1", text, []);
    expect(spy).toHaveBeenCalledTimes(1);
    expect(store.view("t1").draftLinks).toEqual([]);
  });

  it("setDraftState with empty text drops links", () => {
    const store = new ThreadStore();
    store.setDraftState("t1", "请看 @文档 吧", [link("l1", 3, 6, "文档")]);
    store.setDraftState("t1", "", []);
    expect(store.view("t1").draft).toBe("");
    expect(store.view("t1").draftLinks).toEqual([]);
  });

  it("setDraft reconciles link offsets and drops edited links", () => {
    const cases: Array<[string, string, ReturnType<typeof link>[]]> = [
      [
        "setDraft reconciles link offsets when text is inserted before them",
        "a请看 @文档 吧",
        [link("l1", 4, 7, "文档")],
      ],
      ["setDraft shifts links backward when text before them is removed", "请 @文档 吧", [link("l1", 2, 5, "文档")]],
      ["setDraft drops links whose token was edited away", "请看 @文X档 吧", []],
      ["setDraft with empty text clears draft links", "", []],
    ];
    for (const [label, next, expected] of cases) {
      const store = new ThreadStore();
      store.setDraftState("t1", "请看 @文档 吧", [link("l1", 3, 6, "文档")]);
      store.setDraft("t1", next);
      expect(store.view("t1").draft, label).toBe(next);
      expect(store.view("t1").draftLinks, label).toEqual(expected);
    }
  });

  it("setDraft still emits once and skips unchanged writes with links present", () => {
    const store = new ThreadStore();
    const text = "请看 @文档 吧";
    store.setDraftState("t1", text, [link("l1", 3, 6, "文档")]);
    const spy = vi.fn();
    store.subscribeDraft("t1", spy);
    store.setDraft("t1", text);
    expect(spy).toHaveBeenCalledTimes(0);
  });
});

describe("activationErrorKind", () => {
  it("setRuntimeState stores activationErrorKind and clears it when activationError is cleared", () => {
    const s = new ThreadStore("cold");
    s.setRuntimeState("a", "cold", "busy notice", "thread_busy");
    expect(s.view("a").activationError).toBe("busy notice");
    expect(s.view("a").activationErrorKind).toBe("thread_busy");

    s.setRuntimeState("a", "activating", null);
    expect(s.view("a").activationError).toBeNull();
    expect(s.view("a").activationErrorKind).toBeNull();
  });

  it("resetAllRuntimeStates clears stale activationErrorKind on reconnect", () => {
    const s = new ThreadStore("cold");
    s.setRuntimeState("a", "cold", "busy notice", "thread_busy");
    s.resetAllRuntimeStates("cold");
    expect(s.view("a").activationError).toBeNull();
    expect(s.view("a").activationErrorKind).toBeNull();
  });
});

/**
 * 长跑持久模式：会话态与休眠展示（spec §3.5.1）。
 *
 * 三条通知各管一件事，且清理必须有多条路径：`sleep` 被异常中断时
 * `turn/sleepEnded` 可能收不到，所以 `turn/completed` 与 `status === "idle"`
 * 也必须清掉 `sleeping`，否则状态栏会一直挂着 `∞ Sleeping`。
 */
describe("persistent mode session state", () => {
  it("defaults to off with no sleeping state", () => {
    const s = new ThreadStore();
    const v = s.view("a");
    expect(v.persistentMode).toBe(false);
    expect(v.sleeping).toBeNull();
  });

  it("tracks thread/persistentModeChanged and emits a change", () => {
    const s = new ThreadStore();
    const spy = vi.fn();
    s.subscribeThread("a", spy);
    s.applyNotification({
      method: "thread/persistentModeChanged",
      params: { threadId: "a", enabled: true },
    });
    expect(s.view("a").persistentMode).toBe(true);
    expect(spy).toHaveBeenCalledTimes(1);

    s.applyNotification({
      method: "thread/persistentModeChanged",
      params: { threadId: "a", enabled: false },
    });
    expect(s.view("a").persistentMode).toBe(false);
    expect(spy).toHaveBeenCalledTimes(2);
  });

  it("records sleeping details from turn/sleepStarted, with optional reason", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "thread/persistentModeChanged",
      params: { threadId: "a", enabled: true },
    });
    const before = Date.now();
    s.applyNotification({
      method: "turn/sleepStarted",
      params: { threadId: "a", turnId: "u1", seconds: 30, reason: "wait for build" },
    });
    const sleeping = s.view("a").sleeping;
    expect(sleeping).not.toBeNull();
    expect(sleeping!.seconds).toBe(30);
    expect(sleeping!.reason).toBe("wait for build");
    // 本地到达时刻只用于 tooltip，不必精确相等。
    expect(sleeping!.startedAt).toBeGreaterThanOrEqual(before);
    expect(sleeping!.startedAt).toBeLessThanOrEqual(Date.now());

    // 不带 reason 也是合法形态（`reason` 在协议里可缺省）。
    s.applyNotification({
      method: "turn/sleepStarted",
      params: { threadId: "a", turnId: "u1", seconds: 5 },
    });
    const bare = s.view("a").sleeping;
    expect(bare).not.toBeNull();
    expect(bare!.seconds).toBe(5);
    expect("reason" in bare!).toBe(false);
  });

  it("clears sleeping on sleep end, persistent off, idle, or completion", () => {
    type Setup = { label: string; persistent: boolean; end?: Notification; alsoAssertPersistent?: boolean };
    const cases: Setup[] = [
      {
        label: "clears sleeping on turn/sleepEnded",
        persistent: false,
        end: {
          method: "turn/sleepEnded",
          params: { threadId: "a", turnId: "u1", elapsedSeconds: 12, wokenByUser: true },
        } as Notification,
      },
      {
        label: "clears sleeping when persistent mode is turned off",
        persistent: true,
        end: {
          method: "thread/persistentModeChanged",
          params: { threadId: "a", enabled: false },
        } as Notification,
      },
      {
        label: "clears sleeping when the thread goes idle",
        persistent: true,
        end: {
          method: "thread/status/updated",
          params: { thread_id: "a", status: "idle" },
        } as Notification,
        // `turn/sleepEnded` 可能被丢弃：idle 是「已经不在睡」的更强证据。
        // 持久模式本身仍是会话态，不因 idle 清掉。
        alsoAssertPersistent: true,
      },
      {
        label: "clears sleeping on turn/completed",
        persistent: true,
        end: {
          method: "turn/completed",
          params: { thread_id: "a", turn_id: "u1", status: "completed" },
        } as Notification,
        alsoAssertPersistent: true,
      },
    ];
    for (const { label, persistent, end, alsoAssertPersistent } of cases) {
      const s = new ThreadStore();
      if (persistent) {
        s.applyNotification({
          method: "thread/persistentModeChanged",
          params: { threadId: "a", enabled: true },
        });
      }
      s.applyNotification({
        method: "turn/sleepStarted",
        params: { threadId: "a", turnId: "u1", seconds: 30 },
      });
      expect(s.view("a").sleeping, label).not.toBeNull();
      s.applyNotification(end!);
      expect(s.view("a").sleeping, label).toBeNull();
      if (alsoAssertPersistent) expect(s.view("a").persistentMode, label).toBe(true);
    }
  });

  it("keeps sleeping while the thread is still running or awaiting approval", () => {
    const s = new ThreadStore();
    s.applyNotification({
      method: "thread/persistentModeChanged",
      params: { threadId: "a", enabled: true },
    });
    s.applyNotification({
      method: "turn/sleepStarted",
      params: { threadId: "a", turnId: "u1", seconds: 30 },
    });
    for (const status of ["running", "awaiting_approval"] as const) {
      s.applyNotification({
        method: "thread/status/updated",
        params: { thread_id: "a", status },
      });
      expect(s.view("a").sleeping).not.toBeNull();
    }
  });
});

describe("seed clears sleeping badge restored from snapshot", () => {
  it("seed clears sleeping badge when snapshot transitions thread back to idle", () => {
    const store = new ThreadStore();
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });
    store.applyNotification({
      method: "turn/sleepStarted",
      params: { threadId: "t1", turnId: "turn-1", seconds: 60, reason: "waiting" },
    });
    expect(store.peek("t1")?.sleeping).not.toBeNull();

    store.forgetPushStatuses();
    store.seed([summary("t1", "idle")]);

    expect(store.peek("t1")?.status).toBe("idle");
    expect(store.peek("t1")?.session.turnActive).toBe(false);
    expect(store.peek("t1")?.sleeping).toBeNull();
  });
});

describe("status-driven Session.turnActive sync", () => {
  it("syncs session.turnActive when seeding threads after reconnect", () => {
    const store = new ThreadStore();
    store.seed([
      summary("t-run", "running"),
      summary("t-idle", "idle"),
    ]);
    expect(store.view("t-run").session.turnActive).toBe(true);
    expect(store.view("t-idle").session.turnActive).toBe(false);

    // Re-seed idle after forgetPushStatuses clears stale turnActive.
    store.forgetPushStatuses();
    store.seed([summary("t-run", "idle")]);
    expect(store.view("t-run").session.turnActive).toBe(false);
  });

  it("activates session.turnActive on thread/status/updated running", () => {
    const store = new ThreadStore();
    store.seed([summary("t1", "idle")]);
    store.applyNotification({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });
    expect(store.view("t1").session.turnActive).toBe(true);
  });
});

describe("live turn notifications protect status from stale snapshots", () => {
  it("keeps turnActive and running status across a stale idle list snapshot after turn/started", () => {
    const store = new ThreadStore();
    store.seed([summary("t1", "idle")]);
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "u1" },
    });
    expect(store.view("t1").session.turnActive).toBe(true);
    expect(store.view("t1").status).toBe("running");

    // A listAll issued while the turn was starting can still report idle.
    store.seed([summary("t1", "idle")]);
    expect(store.view("t1").session.turnActive).toBe(true);
    expect(store.view("t1").status).toBe("running");
  });

  it("marks the thread idle on a matching turn/completed and ignores a stale running snapshot", () => {
    const store = new ThreadStore();
    store.seed([summary("t1", "idle")]);
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "u1" },
    });
    store.applyNotification({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "u1", status: "completed" },
    });
    expect(store.view("t1").session.turnActive).toBe(false);
    expect(store.view("t1").status).toBe("idle");

    store.seed([summary("t1", "running")]);
    expect(store.view("t1").status).toBe("idle");
  });
});

/**
 * Tiered subscription channels (spec §2.1): the summary channel powers App's
 * list/badge/status reads, the per-thread channel powers ChatView, and the draft
 * channel powers the composer. High-frequency text/draft writes must not leak
 * into the summary channel; content deltas must not leak into the summary
 * channel either.
 */
describe("ThreadStore tiered channels", () => {
  const delta = (id: string, itemId: string, text: string): Notification => ({
    method: "item/delta",
    params: { thread_id: id, item_id: itemId, delta: text },
  });
  const reasoningDelta = (id: string, text: string): Notification => ({
    method: "thread/reasoningDelta",
    params: { thread_id: id, text, kind: "Content" },
  });

  it("does not bump summaryVersion on item/reasoning deltas or drafts", () => {
    const store = new ThreadStore();
    const summarySpy = vi.fn();
    const summaryUnsub = store.subscribeSummary(summarySpy);
    store.view("t1");
    const v0 = store.getSummaryVersion();

    store.applyNotification(delta("t1", "a1", "hello"));
    store.applyNotification(reasoningDelta("t1", "thinking"));
    store.setDraft("t1", "typing");
    store.setDraftState("t1", "typing more", []);

    expect(store.getSummaryVersion()).toBe(v0);
    expect(summarySpy).toHaveBeenCalledTimes(0);
    summaryUnsub();
  });

  it("bumps summaryVersion on status, selection, and turn completion", () => {
    const store = new ThreadStore();
    const summarySpy = vi.fn();
    store.subscribeSummary(summarySpy);
    const v0 = store.getSummaryVersion();

    store.setStatus("t1", "running");
    expect(store.getSummaryVersion()).toBe(v0 + 1);
    expect(summarySpy).toHaveBeenCalledTimes(1);

    store.select("t1");
    expect(store.getSummaryVersion()).toBe(v0 + 2);
    expect(summarySpy).toHaveBeenCalledTimes(2);

    store.applyNotification({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "u1", status: "completed" },
    });
    expect(store.getSummaryVersion()).toBe(v0 + 3);
    expect(summarySpy).toHaveBeenCalledTimes(3);
  });

  it("emits delta as content scope: thread listeners fire, summary does not", () => {
    const store = new ThreadStore();
    const summarySpy = vi.fn();
    const threadSpy = vi.fn();
    store.subscribeSummary(summarySpy);
    store.subscribeThread("t1", threadSpy);
    store.view("t1");

    const s0 = store.getSummaryVersion();
    const t0 = store.getThreadVersion("t1");
    store.applyNotification(delta("t1", "a1", "hello"));
    expect(threadSpy).toHaveBeenCalledTimes(1);
    expect(store.getThreadVersion("t1")).toBe(t0 + 1);
    expect(store.getSummaryVersion()).toBe(s0);
    expect(summarySpy).toHaveBeenCalledTimes(0);

    store.applyNotification(reasoningDelta("t1", "think"));
    expect(threadSpy).toHaveBeenCalledTimes(2);
    expect(store.getThreadVersion("t1")).toBe(t0 + 2);
    expect(store.getSummaryVersion()).toBe(s0);
    expect(summarySpy).toHaveBeenCalledTimes(0);
  });

  it("draft listener only notifies the target thread and leaves thread version untouched", () => {
    const store = new ThreadStore();
    const summarySpy = vi.fn();
    const t1DraftSpy = vi.fn();
    const t2DraftSpy = vi.fn();
    const t1ThreadSpy = vi.fn();
    store.subscribeSummary(summarySpy);
    store.subscribeDraft("t1", t1DraftSpy);
    store.subscribeDraft("t2", t2DraftSpy);
    store.subscribeThread("t1", t1ThreadSpy);

    const s0 = store.getSummaryVersion();
    const t1v0 = store.getThreadVersion("t1");
    const d1v0 = store.getDraftVersion("t1");

    store.setDraft("t1", "hello");
    expect(t1DraftSpy).toHaveBeenCalledTimes(1);
    expect(t2DraftSpy).toHaveBeenCalledTimes(0);
    expect(store.getDraftVersion("t1")).toBe(d1v0 + 1);
    expect(store.getThreadVersion("t1")).toBe(t1v0);
    expect(t1ThreadSpy).toHaveBeenCalledTimes(0);
    expect(store.getSummaryVersion()).toBe(s0);
    expect(summarySpy).toHaveBeenCalledTimes(0);

    store.setDraftState("t2", "other", []);
    expect(t1DraftSpy).toHaveBeenCalledTimes(1);
    expect(t2DraftSpy).toHaveBeenCalledTimes(1);
    expect(store.getDraftVersion("t1")).toBe(d1v0 + 1);
  });

  it("batch flushes summary and draft channels once and keeps delta content-only", () => {
    const store = new ThreadStore();
    const summarySpy = vi.fn();
    const t1ThreadSpy = vi.fn();
    const t1DraftSpy = vi.fn();
    store.subscribeSummary(summarySpy);
    store.subscribeThread("t1", t1ThreadSpy);
    store.subscribeDraft("t1", t1DraftSpy);
    store.view("t1");

    const s0 = store.getSummaryVersion();
    const t0 = store.getThreadVersion("t1");
    const d0 = store.getDraftVersion("t1");
    store.batch(() => {
      store.applyNotification(delta("t1", "a1", "a"));
      store.applyNotification(delta("t1", "a1", "b"));
      store.setDraft("t1", "typed");
      store.setDraft("t1", "typed!");
      store.setStatus("t1", "running");
    });

    expect(summarySpy).toHaveBeenCalledTimes(1);
    expect(store.getSummaryVersion()).toBe(s0 + 1);
    expect(t1ThreadSpy).toHaveBeenCalledTimes(1);
    expect(store.getThreadVersion("t1")).toBe(t0 + 1);
    expect(t1DraftSpy).toHaveBeenCalledTimes(1);
    expect(store.getDraftVersion("t1")).toBe(d0 + 1);
  });
});
