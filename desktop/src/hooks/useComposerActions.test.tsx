/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ThreadStore } from "../lib/threadStore";
import type { ThreadSummary } from "../lib/protocol";
import type { RpcClient } from "../lib/rpc";
import type { PendingAttachment } from "../lib/attachmentLimits";
import {
  useComposerActions,
  type ComposerActionsDeps,
} from "./useComposerActions";

/**
 * `useComposerActions` 的四条契约（brief 里的 1–4）。
 *
 * 与兄弟 hook 的测试同口径：跑**真** `ThreadStore`，只把 `RpcClient.request`
 * 换成记录器。断言落在 store 的可观察结果上（会话错误位、compacting、分页游标、
 * 乐观回显），而不是「我调用了我自己」。
 */

function summary(threadId: string): ThreadSummary {
  return {
    thread_id: threadId,
    cwd: "/tmp",
    model: "gpt-5",
    title: threadId,
    created_at: 1767225600,
    updated_at: 1767225600,
  };
}

function makeDeps(
  overrides: Partial<ComposerActionsDeps> & { store?: ThreadStore } = {},
): ComposerActionsDeps {
  const store = overrides.store ?? new ThreadStore();
  const request = vi.fn();
  const client = { request } as unknown as RpcClient;
  const deps: ComposerActionsDeps = {
    clientRef: { current: client },
    store,
    // 桌面端已连上：`connecting` 判据不拦。
    status: "connected",
    offline: false,
    isMobile: false,
    listSyncedRef: { current: true },
    ensureRuntimeActive: vi.fn(async () => true),
    ensureRuntimeActiveRef: { current: vi.fn(async () => true) },
    selectThread: vi.fn(async () => "full_resume"),
    pendingResumes: { current: new Map() },
    selectionRevision: { current: 0 },
    sideSessionRef: { current: { active: null } },
    warm: { current: new Set<string>() },
    inFlightResume: { current: new Set<string>() },
    cachedAt: { current: new Map<string, number>() },
    deleteCachedContent: vi.fn(),
    pending: {},
    setPending: vi.fn(),
    sess: { refreshThreads: vi.fn(async () => null) },
    newThread: vi.fn(async () => "t-new"),
    kanbanProject: null,
    current: null,
    markKanbanGuideSeen: vi.fn(),
    setKanbanGuideOpen: vi.fn(),
    imageCall: vi.fn() as never,
    maybePrewarmRuntime: vi.fn(),
    tr: (key) => String(key),
    persistentModeFlagEnabled: true,
    ...overrides,
  };
  return deps;
}

function requestSpy(deps: ComposerActionsDeps): ReturnType<typeof vi.fn> {
  return (deps.clientRef.current as unknown as { request: ReturnType<typeof vi.fn> })
    .request;
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** 播种一条已同步、已激活的空闲会话并选中它。 */
function seedIdle(store: ThreadStore, id = "t1"): void {
  store.seed([summary(id)]);
  store.select(id);
  store.setSyncState(id, "synced");
  store.setRuntimeState(id, "active", null);
}

afterEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});

describe("useComposerActions", () => {
  it("send 在空闲会话发 turn/start", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.send("hello");
    });

    expect(ok).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "turn/start",
      expect.objectContaining({
        threadId: "t1",
        input: [{ type: "text", text: "hello" }],
      }),
    );
    // 成功才清草稿与待发附件，并重拉列表拿新的侧栏顺序。
    expect(store.peek("t1")?.draft).toBe("");
    expect(deps.sess.refreshThreads).toHaveBeenCalled();
  });

  it("send 在运行中且无附件时发 turn/interject", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setStatus("t1", "running");
    store.mutateSession("t1", (s) => {
      s.turnActive = true;
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("ping");
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "turn/interject",
      expect.objectContaining({ threadId: "t1" }),
    );
  });

  it("send 带附件时即便运行中也只走 turn/start（interject 会丢附件）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setStatus("t1", "running");
    store.mutateSession("t1", (s) => {
      s.turnActive = true;
    });
    const attachment: PendingAttachment = {
      path: "/tmp/a.pdf",
      name: "a.pdf",
      size: 0,
      kind: "document",
    };
    const deps = makeDeps({ store, pending: { t1: [attachment] } });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("see file");
    });

    // 运行中带附件必须被拦下（服务端会丢附件，@ 引用也会失效）。
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(store.peek("t1")?.session.lastError).toBe("app.sendBlockedAttachment");
  });

  it("send 失败时写会话错误、回滚乐观回显且不留下运行中的回合", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    requestSpy(deps).mockRejectedValue(new Error("server down"));
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.send("will fail");
    });

    expect(ok).toBe(false);
    const view = store.peek("t1");
    expect(view?.session.lastError).toContain("server down");
    // 乐观回显的那条必须被摘掉，否则转录里会留下一条「已发出」的幽灵消息。
    expect(view?.session.items.filter((i) => i.type === "userMessage")).toHaveLength(0);
    // 失败不能把会话留在「正在跑」：那会让发送按钮永远显示 Stop。
    expect(view?.status).toBe("idle");
    expect(view?.session.turnActive).toBe(false);
  });

  it("runCompact 在途置 compacting=true，成功后复位并清理分页游标", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    let resolve: (v: unknown) => void = () => {};
    requestSpy(deps).mockImplementationOnce(
      () => new Promise((r) => { resolve = r; }),
    );
    const { result } = renderHook(() => useComposerActions(deps));

    // 分页游标：先放一个「还有更早消息」的锚点，压缩成功后必须被清掉。
    store.mutateThread("t1", (v) => {
      v.oldestItemId = "i-old";
      v.hasOlder = true;
    });

    let pending: Promise<boolean> | null = null;
    await act(async () => {
      pending = result.current.runCompact("t1", { submittedDraft: "d" });
    });
    // 请求还没回包：卡片与按钮的状态必须已经上屏。
    expect(store.peek("t1")?.compacting).toBe(true);

    await act(async () => {
      resolve({ status: "compacted", beforeMessages: 10, afterMessages: 2,
                beforeTokens: 900, afterTokens: 100 });
      await pending;
    });

    expect(store.peek("t1")?.compacting).toBe(false);
    // 压缩重写了历史，旧锚点失效：分页游标必须复位，否则顶部会留一个
    // 指向不存在历史的「加载更早消息」。
    expect(store.peek("t1")?.hasOlder).toBe(false);
    expect(store.peek("t1")?.oldestItemId).toBeNull();
  });

  it("runCompact 在会话正跑回合时拒绝受理且不置 compacting", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setStatus("t1", "running");
    const deps = makeDeps({ store });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.runCompact("t1");
    });

    expect(ok).toBe(false);
    expect(store.peek("t1")?.compacting).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
  });

  it("onSlashCommand('/clear') 清空会话内容与分页", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.mutateSession("t1", (s) => {
      s.addUserMessage("old message", []);
    });
    store.mutateThread("t1", (v) => {
      v.oldestItemId = "i-old";
      v.hasOlder = true;
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.onSlashCommand("clear", null);
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/clear", {
      threadId: "t1",
    });
    // 内容清空，但会追加一条 `app.cleared` 提示（这是原语义，不是残留内容）。
    expect(
      store.peek("t1")?.session.items.filter((i) => i.type === "userMessage"),
    ).toHaveLength(0);
    expect(store.peek("t1")?.hasOlder).toBe(false);
  });

  it("onSlashCommand('/clear') 失败时保留界面内容", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.mutateSession("t1", (s) => {
      s.addUserMessage("keep me", []);
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockRejectedValueOnce(new Error("denied"));
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("clear", null);
    });

    expect(ok).toBe(false);
    // 失败绝不清界面：否则会出现「看着清了、服务端还记得」的假象。
    expect(
      store.peek("t1")?.session.items.filter((i) => i.type === "userMessage"),
    ).toHaveLength(1);
  });

  it("stopTurn 发 turn/interrupt 并在服务端说已空闲时清掉本地 Stop", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({ alreadyIdle: true });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      result.current.stopTurn();
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("turn/interrupt", {
      threadId: "t1",
    });
    expect(store.peek("t1")?.session.turnActive).toBe(false);
  });

  it("stopTurn 在无连接时写入错误提示而不是静默返回", () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store, clientRef: { current: null } });
    const { result } = renderHook(() => useComposerActions(deps));

    act(() => {
      result.current.stopTurn();
    });

    expect(store.peek("t1")?.session.lastError).toBe("input.stopUnavailable");
    expect(result.current.stopping).toBe(false);
  });

  it("stopTurn 在请求在途时置 stopping、忽略重复点击，alreadyIdle 后清除", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.mutateSession("t1", (s) => {
      s.syncTurnActiveFromStatus("running");
    });
    const deps = makeDeps({ store });
    const pending = deferred<{ alreadyIdle?: boolean }>();
    requestSpy(deps).mockReturnValueOnce(pending.promise);
    const { result } = renderHook(() => useComposerActions(deps));

    act(() => {
      result.current.stopTurn();
    });
    expect(result.current.stopping).toBe(true);

    // 在途期间重复点击不应再发一次请求。
    act(() => {
      result.current.stopTurn();
    });
    expect(requestSpy(deps)).toHaveBeenCalledTimes(1);

    await act(async () => {
      pending.resolve({ alreadyIdle: true });
      await pending.promise;
    });

    expect(result.current.stopping).toBe(false);
    expect(store.peek("t1")?.session.turnActive).toBe(false);
  });

  it("stopTurn 请求被拒绝时清除 stopping 并写入错误", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.mutateSession("t1", (s) => {
      s.syncTurnActiveFromStatus("running");
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockRejectedValueOnce(new Error("boom"));
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      result.current.stopTurn();
      await Promise.resolve();
    });

    expect(result.current.stopping).toBe(false);
    expect(store.peek("t1")?.session.lastError).toBe("boom");
  });

  it("stopTurn 超时后清除 stopping 并写入超时错误", async () => {
    vi.useFakeTimers();
    try {
      const store = new ThreadStore();
      seedIdle(store);
      store.mutateSession("t1", (s) => {
        s.syncTurnActiveFromStatus("running");
      });
      const deps = makeDeps({ store });
      requestSpy(deps).mockReturnValueOnce(new Promise(() => {}));
      const { result } = renderHook(() => useComposerActions(deps));

      act(() => {
        result.current.stopTurn();
      });
      expect(result.current.stopping).toBe(true);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(10_000);
      });

      expect(result.current.stopping).toBe(false);
      expect(store.peek("t1")?.session.lastError).toBe("input.stopTimeout");
    } finally {
      vi.useRealTimers();
    }
  });

  it("切走期间另一条会话停下后，切回时清除其 stopping", () => {
    const store = new ThreadStore();
    seedIdle(store, "t1");
    store.seed([summary("t2")]);
    store.select("t2");
    store.setSyncState("t2", "synced");
    store.setRuntimeState("t2", "active", null);
    store.mutateSession("t2", (s) => {
      s.syncTurnActiveFromStatus("running");
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockReturnValueOnce(new Promise(() => {}));
    const { result, rerender } = renderHook(() => useComposerActions(deps));

    act(() => {
      result.current.stopTurn();
    });
    expect(result.current.stopping).toBe(true);

    // 切到空闲的 t1：t2 的 stopping 仍在后台挂着。
    act(() => {
      store.select("t1");
      deps.current = store.peek("t1") ?? null;
      rerender();
    });
    expect(result.current.stopping).toBe(false);

    // t2 在用户看不到它的时候已经停下。
    act(() => {
      store.mutateSession("t2", (s) => {
        s.clearTurn();
      });
    });

    // 切回 t2：stopping 必须已被清掉，否则 Stop 会永久置灰。
    act(() => {
      store.select("t2");
      deps.current = store.peek("t2") ?? null;
      rerender();
    });
    expect(result.current.stopping).toBe(false);
  });

  it("stopTurn 的 stopping 在 turnActive 变为 false 时自动清除", () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.mutateSession("t1", (s) => {
      s.syncTurnActiveFromStatus("running");
    });
    const deps = makeDeps({ store, current: store.peek("t1") ?? null });
    requestSpy(deps).mockReturnValueOnce(new Promise(() => {}));
    const { result, rerender } = renderHook(() => useComposerActions(deps));

    act(() => {
      result.current.stopTurn();
    });
    expect(result.current.stopping).toBe(true);

    act(() => {
      store.mutateSession("t1", (s) => {
        s.clearTurn();
      });
      rerender();
    });
    expect(result.current.stopping).toBe(false);
  });

  it("send 在离线时不发请求，只写等待提示并保留草稿", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraft("t1", "keep");
    const deps = makeDeps({ store, offline: true });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.send("keep");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(store.peek("t1")?.session.lastError).toBe("app.connectingWait");
    expect(store.peek("t1")?.draft).toBe("keep");
  });
});

describe("useComposerActions inline links", () => {
  const draftLink = {
    id: "l1",
    start: 3,
    end: 6,
    label: "文档",
    url: "https://example.com/docs",
  };

  it("send 把草稿里的链接转成 UTF-8 wire links 放进 text block 并做乐观回显", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("请看 @文档 吧");
    });

    const wireLink = { start: 7, end: 14, url: "https://example.com/docs" };
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "turn/start",
      expect.objectContaining({
        threadId: "t1",
        input: [{ type: "text", text: "请看 @文档 吧", links: [wireLink] }],
      }),
    );
    const items = store.peek("t1")!.session.items;
    expect(items[items.length - 1]).toMatchObject({
      type: "userMessage",
      links: [wireLink],
    });
  });

  it("send 在链接编辑中（无文本变化）仍按传入的 draftLinks 发送", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", []);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("请看 @文档 吧", undefined, [draftLink]);
    });

    const wireLink = { start: 7, end: 14, url: "https://example.com/docs" };
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "turn/start",
      expect.objectContaining({
        input: [{ type: "text", text: "请看 @文档 吧", links: [wireLink] }],
      }),
    );
  });

  it("send 成功清稿时同步清空 draftLinks，失败时保留草稿与链接", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const deps = makeDeps({ store });
    requestSpy(deps).mockRejectedValueOnce({ code: -32000 });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("请看 @文档 吧");
    });
    expect(store.peek("t1")?.draft).toBe("请看 @文档 吧");
    expect(store.peek("t1")?.draftLinks).toEqual([draftLink]);

    requestSpy(deps).mockResolvedValueOnce({});
    await act(async () => {
      await result.current.send("请看 @文档 吧");
    });
    expect(store.peek("t1")?.draft).toBe("");
    expect(store.peek("t1")?.draftLinks).toEqual([]);
  });

  it("turn/interject 也携带 text block 的 links", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    store.setStatus("t1", "running");
    store.mutateSession("t1", (s) => {
      s.turnActive = true;
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("请看 @文档 吧");
    });

    const wireLink = { start: 7, end: 14, url: "https://example.com/docs" };
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "turn/interject",
      expect.objectContaining({
        input: [{ type: "text", text: "请看 @文档 吧", links: [wireLink] }],
      }),
    );
  });
});

describe("useComposerActions draft submit", () => {
  const DRAFT_KEY = "__draft__";

  const draft = (overrides: Partial<Parameters<typeof makeDraft>[0]> = {}) =>
    makeDraft(overrides);

  function makeDraft(init: {
    cwd?: string | null;
    mode?: "normal" | "yolo";
    modelRef?: string | null;
    reasoningEffort?: string | null;
  } = {}) {
    return {
      cwd: init.cwd === undefined ? "/w" : init.cwd,
      mode: init.mode ?? "normal",
      modelRef: init.modelRef ?? null,
      reasoningEffort: init.reasoningEffort ?? null,
      text: "",
      links: [],
    };
  }

  const seedStore = () => {
    const store = new ThreadStore();
    store.select("t1");
    store.seed([summary("t1")]);
    store.setSyncState("t1", "synced");
    store.setRuntimeState("t1", "active", null);
    return store;
  };

  const catalog = {
    models: [
      {
        name: "A",
        provider: "anthropic",
        api_url: "u1",
        model: "model-a",
        has_key: true,
        api_key_masked: "••••",
      },
      {
        name: "B",
        provider: "openai",
        api_url: "u2",
        model: "model-b",
        has_key: true,
        api_key_masked: "••••",
        reasoning_capabilities: {
          responses: { supported: ["low", "high"], probed_at: 1 },
        },
      },
    ],
    default_model: "A",
    subagent_model: null,
    effective: null,
  };

  it("creates the thread with all draft options, migrates attachments, clears draft and starts the turn", async () => {
    const store = seedStore();
    // 让 store.currentId 回到 null（草稿态没有选中会话）。
    store.clearSelection();
    const attachment: PendingAttachment = {
      path: "/tmp/doc.txt",
      name: "doc.txt",
      size: 0,
      kind: "document",
    };
    const deps = makeDeps({
      store,
      pending: { __draft__: [attachment] },
      newThread: vi.fn(async () => "t-new"),
      draftThread: draft({
        cwd: "/w",
        mode: "yolo",
        modelRef: "B",
        reasoningEffort: "low",
      }),
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
    });
    requestSpy(deps)
      .mockResolvedValueOnce(catalog) // model/list
      .mockResolvedValueOnce({}); // turn/start
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.send("hello draft");
    });

    expect(ok).toBe(true);
    expect(deps.persistNewThreadDefaults).toHaveBeenCalledWith({
      cwd: "/w",
      mode: "yolo",
      modelRef: "B",
      reasoningEffort: "low",
    });
    expect(deps.newThread).toHaveBeenCalledWith({
      cwd: "/w",
      permissionMode: "yolo",
      modelRef: "B",
      reasoningEffort: "low",
    });
    expect(deps.clearDraft).toHaveBeenCalled();
    // __draft__ 附件迁移到新会话并清空
    const setPending = deps.setPending as unknown as ReturnType<typeof vi.fn>;
    const migrator = setPending.mock.calls[0]?.[0] as
      | ((p: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>)
      | undefined;
    const migrated = migrator?.({ __draft__: [attachment] });
    expect(migrated?.__draft__).toEqual([]);
    expect(migrated?.["t-new"]).toEqual([attachment]);
    // turn/start 带文本（附件 block 在前、文本 block 在后）
    const turn = requestSpy(deps).mock.calls.find(([m]) => m === "turn/start");
    expect(turn?.[1]).toMatchObject({ threadId: "t-new" });
    expect((turn?.[1] as { input: unknown[] }).input).toContainEqual({
      type: "text",
      text: "hello draft",
    });
    expect((turn?.[1] as { input: unknown[] }).input).toContainEqual({
      type: "attachment",
      path: "/tmp/doc.txt",
    });
  });

  it("picks a directory when the draft has no cwd and cancels cleanly without creating a thread", async () => {
    const store = seedStore();
    store.clearSelection();
    const ensureDraftCwd = vi.fn(async () => null);
    const deps = makeDeps({
      store,
      newThread: vi.fn(async () => "t-new"),
      draftThread: draft({ cwd: null }),
      ensureDraftCwd,
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.send("hello");
    });

    expect(ok).toBe(false);
    expect(ensureDraftCwd).toHaveBeenCalledTimes(1);
    expect(deps.newThread).not.toHaveBeenCalled();
    expect(deps.clearDraft).not.toHaveBeenCalled();
  });

  it("keeps the draft, text and attachments when thread/start fails", async () => {
    const store = seedStore();
    store.clearSelection();
    const setDraftError = vi.fn();
    const deps = makeDeps({
      store,
      pending: { __draft__: [] },
      // 真实 `newThread` 在 thread/start 抛错时会 `setCurrentError`（草稿态路由到
      // `setDraftError`）并返回 null；此处模拟同一失败路径。
      newThread: vi.fn(async () => {
        setDraftError("thread/start failed");
        return null;
      }),
      draftThread: draft(),
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError,
    });
    requestSpy(deps).mockResolvedValueOnce(catalog);
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.send("keep me");
    });

    expect(ok).toBe(false);
    expect(deps.clearDraft).not.toHaveBeenCalled();
    expect(setDraftError).toHaveBeenLastCalledWith("thread/start failed");
    // 没有 turn/start
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("turn/start", expect.anything());
  });

  it("degrades a stale modelRef / unsupported effort per the catalog before thread/start", async () => {
    const store = seedStore();
    store.clearSelection();
    const deps = makeDeps({
      store,
      pending: {},
      newThread: vi.fn(async () => "t-new"),
      draftThread: draft({
        modelRef: "B",
        reasoningEffort: "max",
      }),
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
    });
    requestSpy(deps)
      .mockResolvedValueOnce(catalog)
      .mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("hello");
    });

    expect(deps.newThread).toHaveBeenCalledWith(
      expect.objectContaining({ modelRef: "B", reasoningEffort: null }),
    );
  });

  it("degrades a remembered modelRef missing from the catalog to null", async () => {
    const store = seedStore();
    store.clearSelection();
    const deps = makeDeps({
      store,
      pending: {},
      newThread: vi.fn(async () => "t-new"),
      draftThread: draft({ modelRef: "gone-model" }),
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
    });
    requestSpy(deps).mockResolvedValueOnce(catalog).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("hello");
    });

    expect(deps.newThread).toHaveBeenCalledWith(
      expect.objectContaining({ modelRef: null }),
    );
  });

  it("targets the __draft__ key for pending attachments while in draft mode", () => {
    const store = seedStore();
    store.clearSelection();
    const deps = makeDeps({
      store,
      pending: {},
      draftThread: draft(),
    });
    const { result } = renderHook(() => useComposerActions(deps));

    const item: PendingAttachment = {
      path: "/tmp/a.txt",
      name: "a.txt",
      size: 0,
      kind: "document",
    };
    act(() => {
      result.current.addPendingAttachments([item]);
    });
    const setPending = deps.setPending as unknown as ReturnType<typeof vi.fn>;
    const updater = setPending.mock.calls[0]?.[0] as
      | ((p: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>)
      | undefined;
    expect(updater?.({})).toEqual({ [DRAFT_KEY]: [item] });

    act(() => {
      result.current.removePendingAttachment("/tmp/a.txt");
    });
    const remover = setPending.mock.calls[1]?.[0] as
      | ((p: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>)
      | undefined;
    expect(remover?.({ [DRAFT_KEY]: [item] })).toEqual({ [DRAFT_KEY]: [] });
  });

  it("refuses remote image upload in draft mode instead of uploading under a fake thread id", async () => {
    const store = seedStore();
    store.clearSelection();
    const setDraftError = vi.fn();
    const deps = makeDeps({
      store,
      draftThread: draft(),
      setDraftError,
    });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.pickImagesOnRemote();
    });

    expect(setDraftError).toHaveBeenCalledWith("home.draftRemoteImageUnsupported");
    expect(deps.imageCall).not.toHaveBeenCalled();
  });
});

/**
 * `/persistent`：长跑持久模式的会话级开关（spec §3.5.1）。
 *
 * 断言落在 store 的 `persistentMode` 与 notice 文本上：命令本身不碰转录，
 * 唯一可观察的结果就是「发没发 RPC、发的是什么、本地态与提示对不对」。
 */
describe("useComposerActions /persistent", () => {
  const noticeTexts = (store: ThreadStore): string[] =>
    (store.peek("t1")?.session.items ?? [])
      .filter((i) => i.type === "notice")
      .map((i) => (i as { text: string }).text);

  it("无参时切换当前会话的持久模式（默认关 → 开）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({ enabled: true });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", null);
    });

    expect(ok).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
      threadId: "t1",
      enabled: true,
    });
    expect(store.peek("t1")?.persistentMode).toBe(true);
    expect(noticeTexts(store)).toContain("app.persistentEnabled");
  });

  it("无参时再执行一次切换回关，并清掉休眠显示", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.mutateThread("t1", (v) => {
      v.persistentMode = true;
      v.sleeping = { seconds: 30, startedAt: 0 };
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({ enabled: false });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.onSlashCommand("persistent", null);
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
      threadId: "t1",
      enabled: false,
    });
    expect(store.peek("t1")?.persistentMode).toBe(false);
    expect(store.peek("t1")?.sleeping).toBeNull();
    expect(noticeTexts(store)).toContain("app.persistentDisabled");
  });

  it("接受 on / off 显式参数（大小写与空白容错）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({ enabled: true });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.onSlashCommand("persistent", "  ON ");
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
      threadId: "t1",
      enabled: true,
    });
    expect(store.peek("t1")?.persistentMode).toBe(true);

    requestSpy(deps).mockResolvedValueOnce({ enabled: false });
    await act(async () => {
      await result.current.onSlashCommand("persistent", "off");
    });
    expect(requestSpy(deps)).toHaveBeenLastCalledWith("thread/setPersistentMode", {
      threadId: "t1",
      enabled: false,
    });
    expect(store.peek("t1")?.persistentMode).toBe(false);
  });

  it("未知参数拒绝受理并给出用法提示，不发 RPC", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "maybe");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(noticeTexts(store)).toContain("app.persistentInvalidArg");
  });

  it("实验开关关闭时拒绝受理并提示去设置开启，不发 RPC", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store, persistentModeFlagEnabled: false });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(store.peek("t1")?.persistentMode).toBe(false);
    expect(noticeTexts(store)).toContain("app.persistentFlagOff");
  });

  it("开关未知（null，尚未读到 flags/list）同样按关拒绝（fail-closed）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store, persistentModeFlagEnabled: null });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(noticeTexts(store)).toContain("app.persistentFlagOff");
  });

  it("旁支会话里拒绝受理（旁支没有自己的持久模式）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({
      store,
      sideSessionRef: { current: { active: { id: "side-1" } } } as never,
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(noticeTexts(store)).toContain("app.persistentInSide");
  });

  it("RPC 失败时保留原状态并给出错误提示", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    requestSpy(deps).mockRejectedValueOnce(new Error("method not found"));
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });

    expect(ok).toBe(false);
    expect(store.peek("t1")?.persistentMode).toBe(false);
    const notices = noticeTexts(store);
    expect(notices.some((t) => t.startsWith("app.persistentFailed"))).toBe(true);
  });

  it("以服务端回包为权威：回包与请求意图不一致时按回包落状态", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({ store });
    // 例如服务端因总开关被关闭而只允许保持关闭。
    requestSpy(deps).mockResolvedValueOnce({ enabled: false });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.onSlashCommand("persistent", "on");
    });

    expect(store.peek("t1")?.persistentMode).toBe(false);
    expect(noticeTexts(store)).toContain("app.persistentDisabled");
  });

  it("回合进行中也能切换（availableDuringTurn=true，不被 slashBusy 拦下）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setStatus("t1", "running");
    store.mutateSession("t1", (s) => {
      s.turnActive = true;
    });
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({ enabled: true });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });

    expect(ok).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
      threadId: "t1",
      enabled: true,
    });
  });
});
