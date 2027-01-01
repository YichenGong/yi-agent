/** @vitest-environment jsdom */
import { resetNewThreadDefaultsCache } from "../lib/newThreadDefaults";
import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ThreadStore } from "../lib/threadStore";
import { REMOTE_STORAGE_KEY } from "../lib/remoteConfig";
import type { ThreadSummary } from "../lib/protocol";
import type { RpcClient } from "../lib/rpc";
import type { Slot } from "../lib/slots";
import type { PendingAttachment } from "../lib/attachmentLimits";
import type { PendingQuote } from "../lib/textQuoteAnchor";
import { DRAFT_ATTACHMENT_KEY, type DraftThread } from "../lib/draftThread";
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
    pendingQuotes: {},
    setPendingQuotes: vi.fn(),
    sess: { refreshThreads: vi.fn(async () => null) },
    newThread: vi.fn(async () => "t-new"),
    kanbanProject: null,
    current: null,
    markKanbanGuideSeen: vi.fn(),
    setKanbanGuideOpen: vi.fn(),
    rpcCall: vi.fn() as never,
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
  resetNewThreadDefaultsCache();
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

  it("send 在 RPC 挂起期间切槽位后，仍按发包前的 targetSlot 刷新列表", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const activeSlotRef: { current: Slot } = { current: "srv-1" };
    const deps = makeDeps({ store, activeSlotRef });
    const pending = deferred<unknown>();
    requestSpy(deps).mockImplementationOnce(() => pending.promise);
    const { result } = renderHook(() => useComposerActions(deps));

    let sendPromise: Promise<boolean> | null = null;
    await act(async () => {
      sendPromise = result.current.send("hello");
      await Promise.resolve();
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("turn/start", expect.anything());

    // RPC 飞行期间用户切回本机：刷新必须仍指向发包时的远端槽位。
    activeSlotRef.current = "local";
    await act(async () => {
      pending.resolve({});
      await sendPromise;
    });

    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("srv-1");
    expect(deps.sess.refreshThreads).not.toHaveBeenCalledWith("local");
    expect(deps.sess.refreshThreads).not.toHaveBeenCalledWith();
  });

  it("/fork 在 RPC 挂起期间切槽位后，仍按发包前的 targetSlot 刷新列表", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const activeSlotRef: { current: Slot } = { current: "srv-1" };
    const deps = makeDeps({ store, activeSlotRef });
    const pending = deferred<unknown>();
    requestSpy(deps).mockImplementationOnce(() => pending.promise);
    const { result } = renderHook(() => useComposerActions(deps));

    let commandPromise: Promise<boolean> | null = null;
    await act(async () => {
      commandPromise = result.current.onSlashCommand("fork", null);
      await Promise.resolve();
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/fork", { threadId: "t1" });

    activeSlotRef.current = "local";
    await act(async () => {
      pending.resolve({ thread_id: "t-fork" });
      await commandPromise;
    });

    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("srv-1");
    expect(deps.sess.refreshThreads).not.toHaveBeenCalledWith("local");
    expect(deps.sess.refreshThreads).not.toHaveBeenCalledWith();
  });

  it("send 成功后清掉该会话的跨端熔断计数（用户手工介入，spec §6.4）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const onPeerRelayThreadReset = vi.fn();
    const deps = makeDeps({ store, onPeerRelayThreadReset });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("hello");
    });
    expect(onPeerRelayThreadReset).toHaveBeenCalledWith("t1");

    // 发送失败（方法无法自愈）不算用户接手：不得清计数。
    onPeerRelayThreadReset.mockClear();
    seedIdle(store, "t2");
    requestSpy(deps).mockRejectedValueOnce(new Error("boom"));
    await act(async () => {
      await result.current.send("hello again");
    });
    expect(onPeerRelayThreadReset).not.toHaveBeenCalled();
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

describe("useComposerActions optimistic draft clearing", () => {
  const draftLink = {
    id: "l1",
    start: 3,
    end: 6,
    label: "文档",
    url: "https://example.com/docs",
  };

  it("clears draft, draftLinks, and pending attachments synchronously before turn/start resolves", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const file: PendingAttachment = {
      path: "/tmp/a.txt",
      name: "a.txt",
      size: 12,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = { t1: [file] };
    const setPending = vi.fn(
      (updater: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) => {
        pendingState = updater(pendingState);
      },
    );
    let resolveRpc!: (v: unknown) => void;
    const deps = makeDeps({ store, pending: pendingState, setPending });
    requestSpy(deps).mockImplementationOnce(
      () => new Promise((resolve) => { resolveRpc = resolve; }),
    );
    const { result } = renderHook(() => useComposerActions(deps));

    let sendPromise!: Promise<boolean>;
    act(() => {
      sendPromise = result.current.send("请看 @文档 吧");
    });

    // Before RPC resolves: bubble is present AND draft/links/attachments are already cleared.
    const view = store.peek("t1")!;
    expect(view.session.items.some((i) => i.type === "userMessage")).toBe(true);
    expect(view.draft).toBe("");
    expect(view.draftLinks).toEqual([]);
    expect(pendingState.t1).toEqual([]);

    await act(async () => {
      resolveRpc({});
      const ok = await sendPromise;
      expect(ok).toBe(true);
    });
    expect(store.peek("t1")?.draft).toBe("");
  });

  it("restores draft, draftLinks, and pending attachments when turn/start fails and draft is still empty", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const file: PendingAttachment = {
      path: "/tmp/a.txt",
      name: "a.txt",
      size: 12,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = { t1: [file] };
    const setPending = vi.fn(
      (updater: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) => {
        pendingState = updater(pendingState);
      },
    );
    let rejectRpc!: (e: unknown) => void;
    const deps = makeDeps({ store, pending: pendingState, setPending });
    requestSpy(deps).mockImplementationOnce(
      () => new Promise((_, reject) => { rejectRpc = reject; }),
    );
    const { result } = renderHook(() => useComposerActions(deps));

    let sendPromise!: Promise<boolean>;
    act(() => {
      sendPromise = result.current.send("请看 @文档 吧");
    });

    expect(store.peek("t1")?.draft).toBe("");
    expect(pendingState.t1).toEqual([]);

    await act(async () => {
      rejectRpc({ code: -32000, message: "boom" });
      const ok = await sendPromise;
      expect(ok).toBe(false);
    });

    expect(store.peek("t1")?.session.items.some((i) => i.type === "userMessage")).toBe(false);
    expect(store.peek("t1")?.draft).toBe("请看 @文档 吧");
    expect(store.peek("t1")?.draftLinks).toEqual([draftLink]);
    expect(pendingState.t1).toEqual([file]);
  });

  it("does not overwrite new draft typed while turn/start is in flight on success or failure", async () => {
    // Success case
    const storeOk = new ThreadStore();
    seedIdle(storeOk);
    storeOk.setDraft("t1", "first");
    let resolveRpc!: (v: unknown) => void;
    const depsOk = makeDeps({ store: storeOk });
    requestSpy(depsOk).mockImplementationOnce(
      () => new Promise((resolve) => { resolveRpc = resolve; }),
    );
    const { result: resOk } = renderHook(() => useComposerActions(depsOk));

    let pOk!: Promise<boolean>;
    act(() => {
      pOk = resOk.current.send("first");
    });
    expect(storeOk.peek("t1")?.draft).toBe("");
    act(() => {
      storeOk.setDraft("t1", "second");
    });
    await act(async () => {
      resolveRpc({});
      await pOk;
    });
    expect(storeOk.peek("t1")?.draft).toBe("second");

    // Failure case
    const storeErr = new ThreadStore();
    seedIdle(storeErr);
    storeErr.setDraft("t1", "first");
    let rejectRpc!: (e: unknown) => void;
    const depsErr = makeDeps({ store: storeErr });
    requestSpy(depsErr).mockImplementationOnce(
      () => new Promise((_, reject) => { rejectRpc = reject; }),
    );
    const { result: resErr } = renderHook(() => useComposerActions(depsErr));

    let pErr!: Promise<boolean>;
    act(() => {
      pErr = resErr.current.send("first");
    });
    expect(storeErr.peek("t1")?.draft).toBe("");
    act(() => {
      storeErr.setDraft("t1", "second");
    });
    await act(async () => {
      rejectRpc({ code: -32000, message: "boom" });
      await pErr;
    });
    expect(storeErr.peek("t1")?.session.items.some((i) => i.type === "userMessage")).toBe(false);
    expect(storeErr.peek("t1")?.draft).toBe("second");
  });

  it("keeps draft, links and pending attachments intact when pre-send guards reject", async () => {
    // Offline guard: draft and pending attachments never flicker/clear.
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const file: PendingAttachment = {
      path: "/tmp/a.txt",
      name: "a.txt",
      size: 12,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = { t1: [file] };
    const setPending = vi.fn(
      (updater: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) => {
        pendingState = updater(pendingState);
      },
    );
    const deps = makeDeps({ store, pending: pendingState, setPending, offline: true });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.send("请看 @文档 吧");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(store.peek("t1")?.draft).toBe("请看 @文档 吧");
    expect(store.peek("t1")?.draftLinks).toEqual([draftLink]);
    expect(pendingState.t1).toEqual([file]);
    expect(store.peek("t1")?.session.items.some((i) => i.type === "userMessage")).toBe(false);
  });

  it("does not overwrite draftLinks or pending attachments added while turn/start is in flight on failure", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const file: PendingAttachment = {
      path: "/tmp/a.txt",
      name: "a.txt",
      size: 12,
      kind: "document",
    };
    const addedFile: PendingAttachment = {
      path: "/tmp/b.txt",
      name: "b.txt",
      size: 20,
      kind: "document",
    };
    const addedLink = {
      id: "l2",
      start: 3,
      end: 6,
      label: "新链",
      url: "https://example.com/new",
    };
    let pendingState: Record<string, PendingAttachment[]> = { t1: [file] };
    const setPending = vi.fn(
      (updater: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) => {
        pendingState = updater(pendingState);
      },
    );
    let rejectRpc!: (e: unknown) => void;
    const deps = makeDeps({ store, pending: pendingState, setPending });
    requestSpy(deps).mockImplementationOnce(
      () => new Promise((_, reject) => { rejectRpc = reject; }),
    );
    const { result } = renderHook(() => useComposerActions(deps));

    let sendPromise!: Promise<boolean>;
    act(() => {
      sendPromise = result.current.send("请看 @文档 吧");
    });

    // Cleared synchronously before the RPC settles.
    expect(store.peek("t1")?.draftLinks).toEqual([]);
    expect(pendingState.t1).toEqual([]);

    // User adds a new link and a new attachment while the send is in flight.
    act(() => {
      store.setDraftState("t1", "请看 @新链 吧", [addedLink]);
      pendingState = { ...pendingState, t1: [addedFile] };
    });

    await act(async () => {
      rejectRpc({ code: -32000, message: "boom" });
      expect(await sendPromise).toBe(false);
    });

    // The rollback guards keep the user's new content instead of restoring the sent draft.
    expect(store.peek("t1")?.session.items.some((i) => i.type === "userMessage")).toBe(false);
    expect(store.peek("t1")?.draft).toBe("请看 @新链 吧");
    expect(store.peek("t1")?.draftLinks).toEqual([addedLink]);
    expect(pendingState.t1).toEqual([addedFile]);
  });

  it("rolls back optimistic clear and restores draft on stale_context (remote client)", async () => {
    // 远端客户端：在 Tauri 宿主上写入中继绑定，`isRemoteClient()` 才为真，从而
    // 走到 `stale_context` 分支（需要锚点）。
    const originalTauri = (window as unknown as { __TAURI_INTERNALS__?: unknown })
      .__TAURI_INTERNALS__;
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example/ws", token: "yia_x" }),
    );
    try {
      const store = new ThreadStore();
      seedIdle(store);
      store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
      const file: PendingAttachment = {
        path: "/tmp/a.txt",
        name: "a.txt",
        size: 12,
        kind: "document",
      };
      let pendingState: Record<string, PendingAttachment[]> = { t1: [file] };
      const setPending = vi.fn(
        (updater: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) => {
          pendingState = updater(pendingState);
        },
      );
      let rejectRpc!: (e: unknown) => void;
      const deps = makeDeps({ store, pending: pendingState, setPending });
      requestSpy(deps).mockImplementationOnce(
        () => new Promise((_, reject) => { rejectRpc = reject; }),
      );
      const { result } = renderHook(() => useComposerActions(deps));

      let sendPromise!: Promise<boolean>;
      act(() => {
        sendPromise = result.current.send("请看 @文档 吧");
      });

      // Optimistic clear happened before the RPC settled.
      expect(store.peek("t1")?.draft).toBe("");
      expect(store.peek("t1")?.draftLinks).toEqual([]);
      expect(pendingState.t1).toEqual([]);

      await act(async () => {
        rejectRpc({
          code: -32000,
          message: "stale context",
          data: { code: "stale_context" },
        });
        expect(await sendPromise).toBe(false);
      });

      // RPC was a real turn/start (not a method-mismatch retry).
      expect(requestSpy(deps)).toHaveBeenCalledTimes(1);
      expect(requestSpy(deps)).toHaveBeenCalledWith(
        "turn/start",
        expect.objectContaining({ threadId: "t1" }),
      );
      // Optimistic bubble dropped; draft/links/attachments restored.
      expect(store.peek("t1")?.session.items.some((i) => i.type === "userMessage")).toBe(false);
      expect(store.peek("t1")?.draft).toBe("请看 @文档 吧");
      expect(store.peek("t1")?.draftLinks).toEqual([draftLink]);
      expect(pendingState.t1).toEqual([file]);
    } finally {
      if (originalTauri === undefined) {
        delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
      } else {
        (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ =
          originalTauri;
      }
    }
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

  it("creates the thread with all draft options, clears __draft__ and starts the turn without flashing stale state", async () => {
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
    // __draft__ 附件被清空；新会话不预写 pending/草稿（避免新会话输入框闪回旧
    // 文本与附件）；只有失败时才回滚（见 "draft-thread optimistic clearing"）。
    const setPending = deps.setPending as unknown as ReturnType<typeof vi.fn>;
    const clearer = setPending.mock.calls[0]?.[0] as
      | ((p: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>)
      | undefined;
    const cleared = clearer?.({ __draft__: [attachment] });
    expect(cleared?.__draft__).toEqual([]);
    expect(cleared?.["t-new"]).toBeUndefined();
    expect(store.peek("t-new")?.draft ?? "").toBe("");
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
    expect(deps.rpcCall).not.toHaveBeenCalled();
  });
});

describe("useComposerActions draft-thread optimistic clearing", () => {
  const makeFile = (name: string, size = 10): PendingAttachment => ({
    path: `/tmp/${name}`,
    name,
    size,
    kind: "document",
  });

  function makeDraftHarness(
    init: {
      text?: string;
      files?: PendingAttachment[];
      quotes?: PendingQuote[];
      offline?: boolean;
      newThread?: (input: unknown) => Promise<string | null>;
    } = {},
  ) {
    const store = new ThreadStore();
    store.clearSelection();
    let draftState: DraftThread = {
      cwd: "/repo",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: init.text ?? "",
      links: [],
    };
    let pendingState: Record<string, PendingAttachment[]> = init.files
      ? { [DRAFT_ATTACHMENT_KEY]: init.files }
      : {};
    let pendingQuotesState: Record<string, PendingQuote[]> = init.quotes
      ? { [DRAFT_ATTACHMENT_KEY]: init.quotes }
      : {};
    const setDraftError = vi.fn();
    const setPendingQuotes = vi.fn(
      (
        updater: (
          prev: Record<string, PendingQuote[]>,
        ) => Record<string, PendingQuote[]>,
      ) => {
        pendingQuotesState = updater(pendingQuotesState);
      },
    );
    const deps = makeDeps({
      store,
      pending: pendingState,
      setPending: vi.fn((updater) => {
        pendingState = updater(pendingState);
      }),
      pendingQuotes: pendingQuotesState,
      setPendingQuotes,
      draftThread: draftState,
      updateDraft: vi.fn((updater) => {
        draftState = updater(draftState);
      }),
      persistNewThreadDefaults: vi.fn(),
      // 真实 `clearDraft` 会同时清文本、`__draft__` 附件与草稿桶引用。
      clearDraft: vi.fn(() => {
        draftState = { ...draftState, text: "", links: [] };
        pendingState = { ...pendingState, [DRAFT_ATTACHMENT_KEY]: [] };
        pendingQuotesState = { ...pendingQuotesState, [DRAFT_ATTACHMENT_KEY]: [] };
      }),
      setDraftError,
      ...(init.offline ? { offline: true } : {}),
      ...(init.newThread ? { newThread: vi.fn(init.newThread) } : {}),
    });
    const { result } = renderHook(() => useComposerActions(deps));
    return {
      store,
      deps,
      result,
      setDraftError,
      draft: () => draftState,
      pending: () => pendingState,
      pendingQuotes: () => pendingQuotesState,
      setPendingRaw: (next: Record<string, PendingAttachment[]>) => {
        pendingState = next;
      },
      setPendingQuotesRaw: (next: Record<string, PendingQuote[]>) => {
        pendingQuotesState = next;
      },
    };
  }

  it("clears draft text, __draft__ attachments and draft quotes before listModels/newThread resolves", async () => {
    const file = makeFile("doc.md");
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      textOffset: 0,
    };
    let resolveNewThread!: (id: string | null) => void;
    const h = makeDraftHarness({
      text: "hello draft",
      files: [file],
      quotes: [quote],
      newThread: () => new Promise<string | null>((r) => { resolveNewThread = r; }),
    });
    requestSpy(h.deps).mockResolvedValueOnce({ models: [] }).mockResolvedValueOnce({});
    let p!: Promise<boolean>;
    act(() => {
      p = h.result.current.send("hello draft");
    });

    // Cleared synchronously before newThread resolves
    expect(h.draft().text).toBe("");
    expect(h.draft().links).toEqual([]);
    expect(h.pending()[DRAFT_ATTACHMENT_KEY]).toEqual([]);
    expect(h.pendingQuotes()[DRAFT_ATTACHMENT_KEY]).toEqual([]);

    // Let `await listModels(...)` settle so `newThread` is actually invoked.
    await act(async () => {
      await Promise.resolve();
    });
    expect(typeof resolveNewThread).toBe("function");

    await act(async () => {
      resolveNewThread("t-new");
      expect(await p).toBe(true);
    });
  });

  it("restores draft text and __draft__ attachments when newThread returns null", async () => {
    const file = makeFile("doc.md");
    const h = makeDraftHarness({
      text: "keep draft",
      files: [file],
      newThread: async () => null,
    });
    requestSpy(h.deps).mockResolvedValueOnce({ models: [] });

    await act(async () => {
      expect(await h.result.current.send("keep draft")).toBe(false);
    });

    expect(h.draft().text).toBe("keep draft");
    expect(h.pending()[DRAFT_ATTACHMENT_KEY]).toEqual([file]);
  });

  it("restores text and attachments to the newly created thread if turn/start fails", async () => {
    const file = makeFile("doc.md");
    const h = makeDraftHarness({ text: "first turn", files: [file] });
    requestSpy(h.deps)
      .mockResolvedValueOnce({ models: [] })
      .mockRejectedValueOnce({ code: -32000, message: "failed" });

    await act(async () => {
      expect(await h.result.current.send("first turn")).toBe(false);
    });

    expect(h.store.peek("t-new")?.draft).toBe("first turn");
    expect(h.pending()["t-new"]).toEqual([file]);
  });

  it("does not clear the draft when a pre-send guard rejects (offline)", async () => {
    const file = makeFile("doc.md");
    const h = makeDraftHarness({ text: "guard me", files: [file], offline: true });

    await act(async () => {
      expect(await h.result.current.send("guard me")).toBe(false);
    });

    expect(h.setDraftError).toHaveBeenLastCalledWith("app.connectingWait");
    expect(h.draft().text).toBe("guard me");
    expect(h.pending()[DRAFT_ATTACHMENT_KEY]).toEqual([file]);
    expect(h.deps.newThread).not.toHaveBeenCalled();
    expect(requestSpy(h.deps)).not.toHaveBeenCalled();
  });

  it("does not overwrite new draft text typed while newThread is in flight when it fails", async () => {
    let resolveNewThread!: (id: string | null) => void;
    const h = makeDraftHarness({
      text: "first",
      newThread: () => new Promise<string | null>((r) => { resolveNewThread = r; }),
    });
    requestSpy(h.deps).mockResolvedValueOnce({ models: [] });
    let p!: Promise<boolean>;
    act(() => {
      p = h.result.current.send("first");
    });
    // Cleared synchronously before newThread is even invoked.
    expect(h.draft().text).toBe("");

    await act(async () => {
      await Promise.resolve();
    });
    // User types new content while newThread is pending.
    h.draft().text = "second";

    await act(async () => {
      resolveNewThread(null);
      expect(await p).toBe(false);
    });

    // The new text must survive the failure rollback.
    expect(h.draft().text).toBe("second");
  });

  it("carries draft quotes into the first turn/start and clears the draft bucket", async () => {
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      comment: "explain",
      prefix: "pre",
      suffix: "post",
      textOffset: 3,
    };
    const h = makeDraftHarness({ text: "first turn", quotes: [quote] });
    requestSpy(h.deps)
      .mockResolvedValueOnce({ models: [] })
      .mockResolvedValueOnce({});

    await act(async () => {
      expect(await h.result.current.send("first turn")).toBe(true);
    });

    expect(requestSpy(h.deps)).toHaveBeenCalledWith(
      "turn/start",
      expect.objectContaining({
        threadId: "t-new",
        input: [
          {
            type: "quote",
            id: "q1",
            itemId: "a1",
            text: "quoted excerpt",
            comment: "explain",
            prefix: "pre",
            suffix: "post",
          },
          { type: "text", text: "first turn" },
        ],
      }),
    );
    expect(h.pendingQuotes()[DRAFT_ATTACHMENT_KEY]).toEqual([]);
    expect(h.pendingQuotes()["t-new"]).toBeUndefined();
  });

  it("allows sending a draft quote-only message with empty text", async () => {
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      textOffset: 0,
    };
    const h = makeDraftHarness({ quotes: [quote] });
    requestSpy(h.deps)
      .mockResolvedValueOnce({ models: [] })
      .mockResolvedValueOnce({});

    await act(async () => {
      expect(await h.result.current.send("")).toBe(true);
    });

    expect(requestSpy(h.deps)).toHaveBeenCalledWith(
      "turn/start",
      expect.objectContaining({
        threadId: "t-new",
        input: [
          { type: "quote", id: "q1", itemId: "a1", text: "quoted excerpt" },
          { type: "text", text: "" },
        ],
      }),
    );
    expect(h.pendingQuotes()[DRAFT_ATTACHMENT_KEY]).toEqual([]);
  });

  it("keeps draft quotes when newThread returns null", async () => {
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      textOffset: 0,
    };
    const h = makeDraftHarness({
      text: "keep quotes",
      quotes: [quote],
      newThread: async () => null,
    });
    requestSpy(h.deps).mockResolvedValueOnce({ models: [] });

    await act(async () => {
      expect(await h.result.current.send("keep quotes")).toBe(false);
    });

    expect(h.draft().text).toBe("keep quotes");
    expect(h.pendingQuotes()[DRAFT_ATTACHMENT_KEY]).toEqual([quote]);
  });

  it("restores draft quotes onto the new thread if turn/start fails", async () => {
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      textOffset: 0,
    };
    const h = makeDraftHarness({ text: "first turn", quotes: [quote] });
    requestSpy(h.deps)
      .mockResolvedValueOnce({ models: [] })
      .mockRejectedValueOnce({ code: -32000, message: "failed" });

    await act(async () => {
      expect(await h.result.current.send("first turn")).toBe(false);
    });

    // 草稿桶已随建会话清空；引用恢复到新线程桶，与新会话草稿一起可重试。
    expect(h.pendingQuotes()[DRAFT_ATTACHMENT_KEY]).toEqual([]);
    expect(h.pendingQuotes()["t-new"]).toEqual([quote]);
  });

  it("does not overwrite a newly added attachment while newThread is in flight when it fails", async () => {
    const file = makeFile("doc.md", 10);
    const newFile = makeFile("other.md", 20);
    let resolveNewThread!: (id: string | null) => void;
    const h = makeDraftHarness({
      text: "first",
      files: [file],
      newThread: () => new Promise<string | null>((r) => { resolveNewThread = r; }),
    });
    requestSpy(h.deps).mockResolvedValueOnce({ models: [] });
    let p!: Promise<boolean>;
    act(() => {
      p = h.result.current.send("first");
    });
    expect(h.pending()[DRAFT_ATTACHMENT_KEY]).toEqual([]);

    await act(async () => {
      await Promise.resolve();
    });
    // User attaches another file while newThread is pending.
    h.setPendingRaw({ ...h.pending(), [DRAFT_ATTACHMENT_KEY]: [newFile] });

    await act(async () => {
      resolveNewThread(null);
      expect(await p).toBe(false);
    });

    // The newly added attachment must survive the failure rollback.
    expect(h.pending()[DRAFT_ATTACHMENT_KEY]).toEqual([newFile]);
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

  it("移动端整页旁支会话里拒绝受理（旁支没有自己的持久模式）", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({
      store,
      isMobile: true,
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

  it("桌面端右侧旁支面板开启时，主输入框的 /persistent 仍对主会话生效", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const deps = makeDeps({
      store,
      isMobile: false,
      sideSessionRef: { current: { active: { id: "side-1" } } } as never,
    });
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
    expect(store.peek("t1")?.persistentMode).toBe(true);
  });

  it("远端冷会话执行 /persistent 前先轻量激活运行环境，未就绪则取消", async () => {
    const originalTauri = (window as unknown as { __TAURI_INTERNALS__?: unknown })
      .__TAURI_INTERNALS__;
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example/ws", token: "yia_x" }),
    );
    try {
      const store = new ThreadStore();
      seedIdle(store);
      store.setRuntimeState("t1", "cold", null);
      const activate = vi.fn(async () => false);
      const deps = makeDeps({
        store,
        ensureRuntimeActiveRef: { current: activate },
      });
      const { result } = renderHook(() => useComposerActions(deps));

      let ok = true;
      await act(async () => {
        ok = await result.current.onSlashCommand("persistent", "on");
      });

      expect(activate).toHaveBeenCalledWith("t1");
      expect(ok).toBe(false);
      expect(requestSpy(deps)).not.toHaveBeenCalled();
      expect(noticeTexts(store)).toContain("app.persistentNotReady");

      activate.mockResolvedValueOnce(true);
      requestSpy(deps).mockResolvedValueOnce({ enabled: true });
      await act(async () => {
        ok = await result.current.onSlashCommand("persistent", "on");
      });
      expect(ok).toBe(true);
      expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
        threadId: "t1",
        enabled: true,
      });
    } finally {
      (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ =
        originalTauri;
    }
  });

  it("草稿态下 /persistent 可切换（无参 / on / off），并在首条消息建会话后下发 RPC", async () => {
    const store = new ThreadStore();
    let draftState: DraftThread = {
      cwd: "/tmp/ws",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "/persistent",
      links: [],
      persistentMode: false,
    };
    const setDraftError = vi.fn();
    const updateDraft = vi.fn((updater: (d: DraftThread) => DraftThread) => {
      draftState = updater(draftState);
    });
    const newThread = vi.fn(async () => {
      store.seed([summary("t-new")]);
      store.select("t-new");
      store.setSyncState("t-new", "synced");
      store.setRuntimeState("t-new", "active", null);
      return "t-new";
    });
    const deps = makeDeps({
      store,
      draftThread: draftState,
      updateDraft,
      setDraftError,
      clearDraft: vi.fn(),
      newThread,
    });
    const { result, rerender } = renderHook((d: ComposerActionsDeps) => useComposerActions(d), {
      initialProps: deps,
    });

    let ok = false;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", null);
    });
    expect(ok).toBe(true);
    expect(draftState.persistentMode).toBe(true);
    expect(setDraftError).toHaveBeenLastCalledWith(null);

    rerender({ ...deps, draftThread: draftState });
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "off");
    });
    expect(ok).toBe(true);
    expect(draftState.persistentMode).toBe(false);

    rerender({ ...deps, draftThread: draftState });
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });
    expect(ok).toBe(true);
    expect(draftState.persistentMode).toBe(true);

    rerender({ ...deps, draftThread: { ...draftState, text: "start long task" } });
    requestSpy(deps)
      .mockResolvedValueOnce({ models: [] })
      .mockResolvedValueOnce({ enabled: true })
      .mockResolvedValueOnce({});

    let sent = false;
    await act(async () => {
      sent = await result.current.send("start long task");
    });
    expect(sent).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPersistentMode", {
      threadId: "t-new",
      enabled: true,
    });
    expect(store.peek("t-new")?.persistentMode).toBe(true);
    const methods = requestSpy(deps).mock.calls.map((call) => call[0]);
    expect(methods.indexOf("thread/setPersistentMode")).toBeGreaterThan(-1);
    expect(methods.indexOf("thread/setPersistentMode")).toBeLessThan(
      methods.indexOf("turn/start"),
    );
  });

  it("草稿态下 /persistent 在实验开关关闭或参数非法时通过 setDraftError 给出提示", async () => {
    const store = new ThreadStore();
    const draftState: DraftThread = {
      cwd: "/tmp/ws",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "/persistent",
      links: [],
      persistentMode: false,
    };
    const setDraftError = vi.fn();
    const depsOff = makeDeps({
      store,
      draftThread: draftState,
      setDraftError,
      persistentModeFlagEnabled: false,
    });
    const { result, rerender } = renderHook((d: ComposerActionsDeps) => useComposerActions(d), {
      initialProps: depsOff,
    });

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "on");
    });
    expect(ok).toBe(false);
    expect(setDraftError).toHaveBeenCalledWith("app.persistentFlagOff");

    rerender({ ...depsOff, persistentModeFlagEnabled: true });
    await act(async () => {
      ok = await result.current.onSlashCommand("persistent", "bogus");
    });
    expect(ok).toBe(false);
    expect(setDraftError).toHaveBeenLastCalledWith("app.persistentInvalidArg");
  });

  it("草稿态下输入其它 slash 命令给出可见提示而不是静默无反应", async () => {
    const store = new ThreadStore();
    const draftState: DraftThread = {
      cwd: "/tmp/ws",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "/usage",
      links: [],
    };
    const setDraftError = vi.fn();
    const deps = makeDeps({
      store,
      draftThread: draftState,
      setDraftError,
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.onSlashCommand("usage", null);
    });
    expect(ok).toBe(false);
    expect(setDraftError).toHaveBeenCalledWith("app.draftSlashNeedsMessage");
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

describe("useComposerActions quote attachments", () => {
  function statefulQuotes(initial: Record<string, PendingQuote[]>) {
    let current = initial;
    const setPendingQuotes = vi.fn(
      (update: (prev: Record<string, PendingQuote[]>) => Record<string, PendingQuote[]>) => {
        current = update(current);
      },
    );
    return {
      setPendingQuotes,
      get current() {
        return current;
      },
    };
  }

  it("sends quote blocks before the text block and omits textOffset", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      comment: "tighten this",
      prefix: "before ",
      suffix: " after",
      textOffset: 12,
    };
    const quotes = statefulQuotes({ t1: [quote] });
    const deps = makeDeps({
      store,
      pendingQuotes: quotes.current,
      setPendingQuotes: quotes.setPendingQuotes,
    });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.send("please fix it");
    });

    expect(ok).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "turn/start",
      expect.objectContaining({
        threadId: "t1",
        input: [
          {
            type: "quote",
            id: "q1",
            itemId: "a1",
            text: "quoted excerpt",
            comment: "tighten this",
            prefix: "before ",
            suffix: " after",
          },
          { type: "text", text: "please fix it" },
        ],
      }),
    );
    expect(quotes.current.t1).toEqual([]);
  });

  it("allows a quote-only send with empty text", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      textOffset: 0,
    };
    const quotes = statefulQuotes({ t1: [quote] });
    const deps = makeDeps({
      store,
      pendingQuotes: quotes.current,
      setPendingQuotes: quotes.setPendingQuotes,
    });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.send("");
    });

    expect(ok).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "turn/start",
      expect.objectContaining({
        threadId: "t1",
        input: [
          { type: "quote", id: "q1", itemId: "a1", text: "quoted excerpt" },
          { type: "text", text: "" },
        ],
      }),
    );
    expect(quotes.current.t1).toEqual([]);
  });

  it("restores pendingQuotes when turn/start is rejected", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      textOffset: 4,
    };
    const quotes = statefulQuotes({ t1: [quote] });
    const deps = makeDeps({
      store,
      pendingQuotes: quotes.current,
      setPendingQuotes: quotes.setPendingQuotes,
    });
    const pending = deferred<unknown>();
    requestSpy(deps).mockReturnValue(pending.promise);
    const { result } = renderHook(() => useComposerActions(deps));

    let pendingSend!: Promise<boolean>;
    act(() => {
      pendingSend = result.current.send("will fail");
    });
    // Optimistically cleared while the RPC is in flight.
    expect(quotes.current.t1).toEqual([]);

    await act(async () => {
      pending.reject(new Error("server down"));
      await pendingSend;
    });
    expect(quotes.current.t1).toEqual([quote]);
    expect(store.peek("t1")?.session.lastError).toContain("server down");
  });

  it("blocks a running turn with pending quotes instead of silently interjecting", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setStatus("t1", "running");
    store.mutateSession("t1", (s) => {
      s.turnActive = true;
    });
    const quote: PendingQuote = {
      id: "q1",
      itemId: "a1",
      text: "quoted excerpt",
      textOffset: 0,
    };
    const quotes = statefulQuotes({ t1: [quote] });
    const deps = makeDeps({
      store,
      pendingQuotes: quotes.current,
      setPendingQuotes: quotes.setPendingQuotes,
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.send("with quote");
    });

    expect(ok).toBe(false);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(store.peek("t1")?.session.lastError).toBe("app.sendBlockedAttachment");
    expect(quotes.current.t1).toEqual([quote]);
  });
});

describe("useComposerActions remote draft submit", () => {
  const remoteDraft = () => ({
    slot: "remote-a" as const,
    cwd: "/srv/app",
    mode: "normal" as const,
    modelRef: null,
    reasoningEffort: null,
    text: "",
    links: [],
  });

  it("awaits the slot connection before submitting a remote draft", async () => {
    const store = new ThreadStore();
    store.clearSelection();
    const remoteRequest = vi.fn().mockResolvedValueOnce({}).mockResolvedValueOnce({});
    const clientRef: { current: RpcClient | null } = { current: null };
    const ensureSlotConnected = vi.fn(async (slot: Slot) => {
      expect(slot).toBe("remote-a");
      clientRef.current = { request: remoteRequest } as unknown as RpcClient;
      return clientRef.current;
    });
    const newThread = vi.fn(async () => "t-new");
    const deps = makeDeps({
      store,
      clientRef,
      draftThread: remoteDraft(),
      ensureSlotConnected,
      newThread,
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = false;
    await act(async () => {
      ok = await result.current.send("hello remote");
    });

    expect(ensureSlotConnected).toHaveBeenCalledWith("remote-a");
    expect(ok).toBe(true);
    expect(newThread).toHaveBeenCalledWith(expect.objectContaining({ cwd: "/srv/app" }));
    expect(remoteRequest).toHaveBeenCalledWith("turn/start", expect.anything());
  });

  it("surfaces an inline draft error when the remote slot cannot connect", async () => {
    const store = new ThreadStore();
    store.clearSelection();
    const newThread = vi.fn(async () => "t-new");
    const setDraftError = vi.fn();
    const deps = makeDeps({
      store,
      clientRef: { current: null },
      draftThread: remoteDraft(),
      ensureSlotConnected: vi.fn(async () => null),
      newThread,
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError,
    });
    const { result } = renderHook(() => useComposerActions(deps));

    let ok = true;
    await act(async () => {
      ok = await result.current.send("hello remote");
    });

    expect(ok).toBe(false);
    expect(setDraftError).toHaveBeenCalledWith("app.remoteDraftOffline");
    expect(newThread).not.toHaveBeenCalled();
  });

  it("passes the draft slot to ensureDraftCwd when cwd is missing", async () => {
    const store = new ThreadStore();
    store.clearSelection();
    const ensureDraftCwd = vi.fn(async () => null);
    const deps = makeDeps({
      store,
      draftThread: { ...remoteDraft(), cwd: null },
      ensureDraftCwd,
      newThread: vi.fn(async () => "t-new"),
      updateDraft: vi.fn(),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
    });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      await result.current.send("hello");
    });

    expect(ensureDraftCwd).toHaveBeenCalledWith("remote-a");
  });
});
