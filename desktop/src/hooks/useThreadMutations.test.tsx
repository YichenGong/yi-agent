/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { RpcClient } from "../lib/rpc";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { ThreadSummary } from "../lib/protocol";
import { ThreadStore } from "../lib/threadStore";
import { TranscriptResidencyTracker } from "../lib/transcriptEviction";
import { ClientRegistry } from "../lib/clientRegistry";
import { SubscriptionWindow } from "../lib/subscriptionWindow";
import { useThreadMutations, type ThreadMutationsDeps } from "./useThreadMutations";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";
import { REMOTE_STORAGE_KEY } from "../lib/remoteConfig";
import { resetNewThreadDefaultsCache } from "../lib/newThreadDefaults";
import { open as pluginDialogOpen } from "@tauri-apps/plugin-dialog";

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

/**
 * `useThreadMutations` 的四条契约（brief 里的 1–4）。
 *
 * 与 `useThreadSelection.test.tsx` 同口径：跑**真** `ThreadStore`，只把
 * `RpcClient.request` 换成记录器。语义都在 store 的写入、列表刷新与错误位上，
 * 假 store 只会把断言变成「我调用了我自己」。
 */

function makeDeps(
  overrides: Partial<ThreadMutationsDeps> & { store?: ThreadStore } = {},
): ThreadMutationsDeps {
  const store = overrides.store ?? new ThreadStore();
  const request = vi.fn();
  const client = { request } as unknown as RpcClient;
  const deps: ThreadMutationsDeps = {
    activeSlotRef: { current: "local" as Slot },
    bumpNavRev: vi.fn(),
    cachedAt: { current: new Map<string, number>() },
    captureTranscriptRef: { current: null },
    clientRef: { current: client },
    deleteCachedContent: vi.fn(),
    dismissedApprovals: { current: new Set<string>() },
    evictedTranscripts: { current: new Set<string>() },
    modeForThread: () => null,
    offline: false,
    listSyncedRef: { current: true },
    ensureRuntimeActive: vi.fn(async () => true),
    persistTimers: { current: new Map<string, number>() },
    registryRef: { current: new ClientRegistry<RpcClient>() },
    revealNonce: { current: 0 },
    residencyRef: { current: new TranscriptResidencyTracker() },
    sess: {
      currentId: null,
      groupsRef: { current: [] },
      pinnedRef: { current: [] },
      pinned: [],
      setCurrentId: vi.fn(),
      setGroups: vi.fn(),
      setPinned: vi.fn(),
      setPanelOpen: vi.fn(),
      refreshThreads: vi.fn(async () => null),
      refreshWorkspaces: vi.fn(async () => undefined),
      refreshSubagents: vi.fn(async () => undefined),
      forgetView: vi.fn(),
    },
    serverBindingGeneration: () => 0,
    setCurrentError: vi.fn(),
    setKanbanProject: vi.fn(),
    setRemotePickerOpen: vi.fn(),
    setRemotePickerSlot: vi.fn(),
    setRevealRequest: vi.fn(),
    sideSession: { closeSide: vi.fn() },
    store,
    subWindow: { current: new SubscriptionWindow() },
    syncWatchdogs: { current: new Map() },
    tr: (key) => String(key),
    trace: { controller: { close: vi.fn(), dropThread: vi.fn() } as never },
    warm: { current: new Set<string>() },
    ...overrides,
  };
  return deps;
}

/** 最小可用的 `ThreadSummary`（`seed` 要的是完整行，不是只有 id）。 */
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

function requestSpy(deps: ThreadMutationsDeps): ReturnType<typeof vi.fn> {
  return (deps.clientRef.current as unknown as { request: ReturnType<typeof vi.fn> })
    .request;
}

beforeEach(() => {
  // 夹具覆盖 Tauri 桌面路径（本地侧车，无配对配置）。
  stubTauriHost();
  vi.mocked(pluginDialogOpen).mockClear();
});

afterEach(() => {
  localStorage.clear();
  resetNewThreadDefaultsCache();
  restoreTauriHost();
});

describe("useThreadMutations", () => {
  it("newThread 发起 thread/start 后写入 store 并选中新会话", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    const listener = vi.fn();
    store.subscribe(listener);
    requestSpy(deps).mockResolvedValueOnce({
      thread_id: "t-new",
      cwd: "/tmp/p",
      model: "gpt-5",
      permission_mode: "yolo",
      reasoning_effort: "high",
    });
    const { result } = renderHook(() => useThreadMutations(deps));

    let id: string | null = null;
    await act(async () => {
      id = await result.current.newThread("/tmp/p");
    });

    expect(id).toBe("t-new");
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "thread/start",
      expect.objectContaining({ cwd: "/tmp/p" }),
    );
    // 视图必须落地：运行环境免激活、模型/permission/effort 以回包为准。
    const view = store.peek("t-new");
    expect(view?.runtimeState).toBe("active");
    expect(view?.info?.model).toBe("gpt-5");
    expect(view?.mode).toBe("yolo");
    expect(view?.reasoningEffort).toBe("high");
    // 选中 + 通知 + 记住选中项，缺一不可（否则重连或冷启会回到旧会话）。
    expect(store.currentId).toBe("t-new");
    expect(deps.sess.setCurrentId).toHaveBeenCalledWith("t-new");
    expect(listener).toHaveBeenCalled();
    expect(localStorage.getItem("yi-agent.selectedThread")).toBe("t-new");
    // 新建也是导航：看板让位、侧栏揭示新行。
    expect(deps.setKanbanProject).toHaveBeenCalledWith(null);
    expect(deps.setRevealRequest).toHaveBeenCalled();
  });

  it("newThread resolves before refreshThreads settles (no blocking on listAll)", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    let releaseRefresh!: (value: unknown) => void;
    (deps.sess.refreshThreads as ReturnType<typeof vi.fn>).mockImplementation(
      () => new Promise((resolve) => { releaseRefresh = resolve; }),
    );
    requestSpy(deps).mockResolvedValueOnce({
      thread_id: "t-new",
      cwd: "/tmp/p",
      model: "gpt-5",
    });
    const { result } = renderHook(() => useThreadMutations(deps));

    let id: string | null = null;
    await act(async () => {
      id = await result.current.newThread("/tmp/p");
    });
    // 列表刷新还挂着，newThread 已返回新会话 id，用户可立刻发首条消息。
    expect(id).toBe("t-new");
    expect(store.currentId).toBe("t-new");
    // 揭示要等列表刷新落定之后再触发（否则侧栏拿不到新分组）。
    expect(deps.setRevealRequest).not.toHaveBeenCalled();

    await act(async () => {
      releaseRefresh([]);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(deps.setRevealRequest).toHaveBeenCalledWith(
      expect.objectContaining({ threadId: "t-new" }),
    );
  });

  it("newThread 在 thread/start 挂起期间切槽位后，仍按发包前的 targetSlot 刷新列表", async () => {
    const store = new ThreadStore();
    const activeSlotRef: { current: Slot } = { current: "srv-1" };
    const deps = makeDeps({ store, activeSlotRef });
    let resolveStart!: (value: unknown) => void;
    requestSpy(deps).mockImplementationOnce(
      () => new Promise((resolve) => { resolveStart = resolve; }),
    );
    const { result } = renderHook(() => useThreadMutations(deps));

    let pending: Promise<string | null> | null = null;
    await act(async () => {
      pending = result.current.newThread("/srv/proj");
      await Promise.resolve();
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "thread/start",
      expect.objectContaining({ cwd: "/srv/proj" }),
    );

    // RPC 飞行期间用户切回本机：刷新必须仍指向发包时的远端槽位。
    activeSlotRef.current = "local";
    await act(async () => {
      resolveStart({ thread_id: "t-new", cwd: "/srv/proj", model: "gpt-5" });
      await pending;
    });

    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("srv-1");
    expect(deps.sess.refreshThreads).not.toHaveBeenCalledWith("local");
    expect(deps.sess.refreshThreads).not.toHaveBeenCalledWith();
  });

  it("newThread 请求失败时写错误位并返回 null", async () => {
    const deps = makeDeps();
    requestSpy(deps).mockRejectedValueOnce(new Error("boom"));
    const { result } = renderHook(() => useThreadMutations(deps));

    let id: string | null = "sentinel";
    await act(async () => {
      id = await result.current.newThread("/tmp/p");
    });

    expect(id).toBeNull();
    expect(deps.setCurrentError).toHaveBeenCalledWith("boom");
  });

  it("setThreadMode 成功后写入 store.setMode，失败时只报错不改本地状态", async () => {
    const store = new ThreadStore();
    store.seed([summary("t1")]);
    store.select("t1");
    const deps = makeDeps({ store });
    const { result } = renderHook(() => useThreadMutations(deps));

    requestSpy(deps).mockResolvedValueOnce({});
    await act(async () => {
      await result.current.setThreadMode("normal");
    });
    expect(store.peek("t1")?.mode).toBe("normal");
    expect(deps.setCurrentError).not.toHaveBeenCalled();

    requestSpy(deps).mockRejectedValueOnce(new Error("denied"));
    await act(async () => {
      await result.current.setThreadMode("yolo");
    });
    // 服务端拒绝就不该把本地切过去——否则 UI 会显示成"已生效"。
    expect(store.peek("t1")?.mode).toBe("normal");
    expect(deps.setCurrentError).toHaveBeenCalledWith("denied");
  });

  it("onTogglePin 成功后重拉列表，失败时报错并同样重拉", async () => {
    const deps = makeDeps();
    const { result } = renderHook(() => useThreadMutations(deps));

    requestSpy(deps).mockResolvedValueOnce({});
    await act(async () => {
      await result.current.onTogglePin("t1", true);
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/setPinned", {
      threadId: "t1",
      pinned: true,
    });
    expect(deps.sess.refreshThreads).toHaveBeenCalled();

    vi.mocked(deps.sess.refreshThreads).mockClear();
    requestSpy(deps).mockRejectedValueOnce(new Error("nope"));
    await act(async () => {
      await result.current.onTogglePin("t1", false);
    });
    expect(deps.setCurrentError).toHaveBeenCalledWith("nope");
    // 本地不做乐观更新，失败也必须靠重拉把「看起来置顶了」纠正回来。
    expect(deps.sess.refreshThreads).toHaveBeenCalled();
  });

  it("handleSetLeadAvatar 乐观写入，RPC 失败时回滚到点击前的快照", async () => {
    const prevGroups = [
      { workspace: "/w", threads: [{ thread_id: "t1", avatar: "🦊" }] },
    ] as never;
    const prevPinned: never[] = [];
    const deps = makeDeps({
      sess: {
        ...makeDeps().sess,
        groupsRef: { current: prevGroups },
        pinnedRef: { current: prevPinned },
      },
    });
    const { result } = renderHook(() => useThreadMutations(deps));

    requestSpy(deps).mockRejectedValueOnce(new Error("bad avatar"));
    await act(async () => {
      await result.current.handleSetLeadAvatar("t1", "🐼");
    });

    // 先乐观改掉，再回滚成同一份旧快照（不是"改回旧头像"：这期间别处可能已改）。
    expect(deps.sess.setGroups).toHaveBeenNthCalledWith(
      1,
      expect.objectContaining({}),
    );
    expect(deps.sess.setGroups).toHaveBeenLastCalledWith(prevGroups);
    expect(deps.sess.setPinned).toHaveBeenLastCalledWith(prevPinned);
    // 提示文案走 i18n（`app.avatarFailed`），错误原文作为插值进去；测试里的
    // `tr` 是恒等桩，所以只断言"有报错"与回滚，不去匹配具体语种文案。
    expect(deps.setCurrentError).toHaveBeenCalledTimes(1);
  });

  it("deleteThread 成功后 drop 视图并刷新列表", async () => {
    const store = new ThreadStore();
    store.seed([summary("t1")]);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.deleteThread("t1");
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/delete", {
      threadId: "t1",
    });
    expect(store.peek("t1")).toBeUndefined();
    expect(deps.sess.refreshThreads).toHaveBeenCalled();
    // 本地清理必须走完：看门狗、warm 集、内容缓存登记、轨迹记录。
    expect(deps.warm.current.has("t1")).toBe(false);
    expect(deps.cachedAt.current.has("t1")).toBe(false);
    expect(deps.persistTimers.current.has("t1")).toBe(false);
    expect(deps.deleteCachedContent).toHaveBeenCalledWith("t1");
    expect(deps.trace.controller.dropThread).toHaveBeenCalled();
  });

  it("deleteThread 成功后清掉该会话的跨端熔断计数（spec §6.4）", async () => {
    const store = new ThreadStore();
    store.seed([summary("t1")]);
    const onPeerRelayThreadReset = vi.fn();
    const deps = makeDeps({ store, onPeerRelayThreadReset });
    requestSpy(deps).mockResolvedValueOnce({});
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.deleteThread("t1");
    });
    // 带上真正被删的那个槽位——删的是哪台机器上的会话，清的就是哪一份计数。
    expect(onPeerRelayThreadReset).toHaveBeenCalledWith("t1", "local");
  });

  it("deleteThread 在确认框上取消时什么都不删", async () => {
    const store = new ThreadStore();
    store.seed([summary("t1")]);
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({
      status: "needs_confirmation",
      active_children: 2,
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.deleteThread("t1");
    });

    expect(confirm).toHaveBeenCalled();
    expect(store.peek("t1")).toBeDefined();
    expect(deps.sess.refreshThreads).not.toHaveBeenCalled();
    confirm.mockRestore();
  });

  it("maybePrewarmRuntime 只在远端冷会话且连接就绪时触发激活", async () => {
    const store = new ThreadStore();
    store.seed([summary("cold")]);
    const deps = makeDeps({ store });
    const { result } = renderHook(() => useThreadMutations(deps));

    // 本地模式（非远端）永远不动手：激活只对远端冷会话有意义。
    result.current.maybePrewarmRuntime("cold");
    expect(deps.ensureRuntimeActive).not.toHaveBeenCalled();
  });

  it("onBrowse 在浏览器宿主（!isTauriRuntime）且本地槽位下改开 RemoteDirPicker", async () => {
    restoreTauriHost();
    const deps = makeDeps({ activeSlotRef: { current: LOCAL_SLOT } });
    // 上一次「关联文件夹」残留的待关联主根不能让浏览新建走错分支。
    const { result } = renderHook(() => useThreadMutations(deps));
    await act(async () => {
      await result.current.linkFolder("/proj");
    });
    vi.mocked(deps.setRemotePickerOpen).mockClear();
    requestSpy(deps).mockClear();

    await act(async () => {
      await result.current.browseWorkspace();
    });

    expect(deps.setRemotePickerOpen).toHaveBeenCalledWith(true);
    expect(pluginDialogOpen).not.toHaveBeenCalled();

    // 确认选择走「加入最近目录 + 新建会话」，不再当作关联文件夹。
    requestSpy(deps).mockResolvedValueOnce({
      thread_id: "t-picked",
      cwd: "/picked",
      model: "gpt-5",
    });
    await act(async () => {
      await result.current.selectRemoteDir("/picked");
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/add", { path: "/picked" });
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("workspace/link", expect.anything());
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "thread/start",
      expect.objectContaining({ cwd: "/picked" }),
    );
  });

  it("linkFolder 在浏览器宿主下改开 RemoteDirPicker，确认后走 workspace/link", async () => {
    restoreTauriHost();
    const deps = makeDeps();
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.linkFolder("/proj");
    });

    expect(deps.setRemotePickerOpen).toHaveBeenCalledWith(true);
    expect(pluginDialogOpen).not.toHaveBeenCalled();
    expect(requestSpy(deps)).not.toHaveBeenCalledWith(
      "workspace/link",
      expect.anything(),
    );

    requestSpy(deps).mockResolvedValueOnce({ ok: true });
    await act(async () => {
      await result.current.selectRemoteDir("/proj/docs");
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/link", {
      primary: "/proj",
      child: "/proj/docs",
    });
    expect(deps.sess.refreshThreads).toHaveBeenCalled();
    expect(deps.sess.refreshWorkspaces).toHaveBeenCalled();
  });

  it("pickDirectory 在 Tauri 但已配对远端（isRemoteClient）时不弹本机对话框", async () => {
    // Tauri 宿主 + 持久化的中继绑定：isTauriRuntime() 为真，但目录语义属于远端。
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example/ws", token: "yia_x" }),
    );
    const deps = makeDeps({ activeSlotRef: { current: LOCAL_SLOT } });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.browseWorkspace();
    });

    expect(pluginDialogOpen).not.toHaveBeenCalled();
  });

  it("selectRemoteDir 在 workspace/link 被拒后保留待关联主根，重试仍走 workspace/link", async () => {
    restoreTauriHost();
    const deps = makeDeps();
    const { result } = renderHook(() => useThreadMutations(deps));
    await act(async () => {
      await result.current.linkFolder("/proj");
    });
    requestSpy(deps).mockClear();

    // 第一次确认被拒（RemoteDirPicker 会内联报错并留在弹窗里）。
    requestSpy(deps).mockRejectedValueOnce(new Error("link denied"));
    await act(async () => {
      await expect(result.current.selectRemoteDir("/proj/docs")).rejects.toThrow(
        "link denied",
      );
    });

    // 用户重试：必须仍带着同一个主根走 workspace/link，而不是退化成 add + 新会话。
    requestSpy(deps).mockResolvedValueOnce({ ok: true });
    await act(async () => {
      await result.current.selectRemoteDir("/proj/docs");
    });
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("workspace/add", expect.anything());
    expect(requestSpy(deps)).toHaveBeenLastCalledWith("workspace/link", {
      primary: "/proj",
      child: "/proj/docs",
    });
  });

  it("closeRemotePicker 清掉待关联主根并关闭弹窗", async () => {
    restoreTauriHost();
    const deps = makeDeps();
    const { result } = renderHook(() => useThreadMutations(deps));
    await act(async () => {
      await result.current.linkFolder("/proj");
    });
    vi.mocked(deps.setRemotePickerOpen).mockClear();
    requestSpy(deps).mockClear();

    act(() => {
      result.current.closeRemotePicker();
    });
    expect(deps.setRemotePickerOpen).toHaveBeenCalledWith(false);

    // 关掉之后的下一次目录选择应是普通浏览，不会意外关联到 /proj。
    await act(async () => {
      await result.current.selectRemoteDir("/other");
    });
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("workspace/link", expect.anything());
    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/add", { path: "/other" });
  });
});

describe("useThreadMutations draft entry & real-time defaults", () => {
  const DEFAULTS_KEY = "yi-agent.newThreadDefaults:local";

  const defaults = () =>
    JSON.parse(localStorage.getItem(DEFAULTS_KEY) ?? "{}") as Record<string, unknown>;

  it("newThread 接受 ThreadStartOptions 并把回包的 model_ref/effort 落到视图", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({
      thread_id: "t-opt",
      cwd: "/tmp/p",
      model: "gpt-5",
      model_ref: "B",
      permission_mode: "yolo",
      reasoning_effort: "high",
    });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.newThread({
        cwd: "/tmp/p",
        permissionMode: "yolo",
        modelRef: "B",
        reasoningEffort: "high",
      });
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/start", {
      cwd: "/tmp/p",
      permissionMode: "yolo",
      modelRef: "B",
      reasoningEffort: "high",
    });
    const view = store.peek("t-opt");
    expect(view?.info?.model_ref).toBe("B");
    expect(view?.mode).toBe("yolo");
    expect(view?.reasoningEffort).toBe("high");
  });

  it("setThreadMode / changeThreadModel / changeThreadEffort 成功后写入槽位记忆", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValueOnce({});
    store.seed([summary("t1")]);
    store.select("t1");
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.setThreadMode("yolo");
    });
    expect(defaults().mode).toBe("yolo");

    act(() => {
      result.current.changeThreadModel("t1", "B", "model-b");
    });
    expect(defaults().modelRef).toBe("B");

    act(() => {
      result.current.changeThreadEffort("t1", "high");
    });
    expect(defaults().reasoningEffort).toBe("high");
  });

  it("onNew 有 onEnterDraft 时进入草稿而不建会话", async () => {
    const deps = makeDeps({ onEnterDraft: vi.fn() });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.onNew();
    });
    expect(deps.onEnterDraft).toHaveBeenCalledWith(undefined);
    await act(async () => {
      await result.current.onNew("/w");
    });
    expect(deps.onEnterDraft).toHaveBeenCalledWith("/w");
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("thread/start", expect.anything());
  });

  it("onBrowse 本机选中目录后进入草稿预选该目录并加入工作区", async () => {
    vi.mocked(pluginDialogOpen).mockResolvedValueOnce("/picked");
    const onEnterDraft = vi.fn();
    const deps = makeDeps({ onEnterDraft });
    requestSpy(deps).mockResolvedValue({ ok: true });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.browseWorkspace();
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/add", { path: "/picked" });
    expect(onEnterDraft).toHaveBeenCalledWith("/picked", LOCAL_SLOT);
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("thread/start", expect.anything());
  });

  it("onBrowse 与 selectRemoteDir 优先调用 onWorkspaceBrowsed 而非 onEnterDraft，onNew(cwd) 仍走 onEnterDraft", async () => {
    vi.mocked(pluginDialogOpen).mockResolvedValueOnce("/picked");
    const onEnterDraft = vi.fn();
    const onWorkspaceBrowsed = vi.fn();
    const deps = makeDeps({ onEnterDraft, onWorkspaceBrowsed });
    requestSpy(deps).mockResolvedValue({ ok: true });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.browseWorkspace();
    });
    expect(onWorkspaceBrowsed).toHaveBeenCalledWith("/picked", LOCAL_SLOT);
    expect(onEnterDraft).not.toHaveBeenCalled();

    onWorkspaceBrowsed.mockClear();
    await act(async () => {
      await result.current.selectRemoteDir("/remote/picked");
    });
    expect(onWorkspaceBrowsed).toHaveBeenCalledWith("/remote/picked");
    expect(onEnterDraft).not.toHaveBeenCalled();

    onWorkspaceBrowsed.mockClear();
    await act(async () => {
      await result.current.onNew("/w");
    });
    expect(onEnterDraft).toHaveBeenCalledWith("/w");
    expect(onWorkspaceBrowsed).not.toHaveBeenCalled();
  });

  it("ensureDraftCwd 远端路径等待 RemoteDirPicker 选择；取消返回 null 且结束等待", async () => {
    restoreTauriHost();
    const deps = makeDeps({ activeSlotRef: { current: LOCAL_SLOT } });
    requestSpy(deps).mockResolvedValue({ ok: true });
    const { result } = renderHook(() => useThreadMutations(deps));

    let pending: Promise<string | null> | null = null;
    act(() => {
      pending = result.current.ensureDraftCwd();
    });
    expect(deps.setRemotePickerOpen).toHaveBeenCalledWith(true);

    await act(async () => {
      await result.current.selectRemoteDir("/remote/dir");
    });
    await expect(pending).resolves.toBe("/remote/dir");
    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/add", { path: "/remote/dir" });

    // 取消：以 null 结束等待，不触发 add/thread/start。
    requestSpy(deps).mockClear();
    let cancelled: Promise<string | null> | null = null;
    act(() => {
      cancelled = result.current.ensureDraftCwd();
    });
    act(() => {
      result.current.closeRemotePicker();
    });
    await expect(cancelled).resolves.toBeNull();
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("workspace/add", expect.anything());
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("thread/start", expect.anything());
  });
});

describe("useThreadMutations remote slot routing (Task 6)", () => {
  function fakeClient(requests: Array<{ method: string; params: unknown }>) {
    return {
      request: vi.fn(async (method: string, params: unknown) => {
        requests.push({ method, params });
        return { ok: true };
      }),
      dispose: vi.fn(),
    };
  }

  it("selectRemoteDir routes workspace/add to the remotePickerSlot client and wires remote bookkeeping", async () => {
    const registry = new ClientRegistry<RpcClient & { dispose: () => void }>();
    const remoteRequests: Array<{ method: string; params: unknown }> = [];
    const remoteClient = fakeClient(remoteRequests);
    registry.put("gpu-1", remoteClient as unknown as RpcClient & { dispose: () => void });
    const onRemoteWorkspaceAdded = vi.fn();
    const onExpandWorkspace = vi.fn();
    const focusSlot = vi.fn();
    const onWorkspaceBrowsed = vi.fn();
    const onEnterDraft = vi.fn();
    const deps = makeDeps({
      remotePickerSlotRef: { current: "gpu-1" },
      onRemoteWorkspaceAdded,
      onExpandWorkspace,
      focusSlot,
      onWorkspaceBrowsed,
      onEnterDraft,
    });
    deps.registryRef.current = registry as unknown as ClientRegistry<RpcClient>;
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.selectRemoteDir("/srv/picked");
    });

    expect(remoteRequests).toEqual([
      { method: "workspace/add", params: { path: "/srv/picked" } },
    ]);
    // 本机连接不得收到这条 workspace/add。
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("workspace/add", expect.anything());
    expect(onRemoteWorkspaceAdded).toHaveBeenCalledWith("gpu-1", "/srv/picked");
    expect(onExpandWorkspace).toHaveBeenCalledWith("remote:gpu-1:/srv/picked");
    expect(focusSlot).toHaveBeenCalledWith("gpu-1");
    expect(onWorkspaceBrowsed).toHaveBeenCalledWith("/srv/picked", "gpu-1");
    expect(onEnterDraft).not.toHaveBeenCalled();
    expect(deps.sess.refreshWorkspaces).toHaveBeenCalledWith("gpu-1");
    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("gpu-1");
  });

  it("selectRemoteDir ensures the remote slot is connected when its client is missing", async () => {
    const remoteRequests: Array<{ method: string; params: unknown }> = [];
    const remoteClient = fakeClient(remoteRequests);
    const registry = new ClientRegistry<RpcClient & { dispose: () => void }>();
    const ensureSlotConnected = vi.fn(async (slot: Slot) => {
      registry.put(slot, remoteClient as unknown as RpcClient & { dispose: () => void });
      return remoteClient;
    });
    const deps = makeDeps({
      remotePickerSlotRef: { current: "gpu-1" },
      ensureSlotConnected,
    });
    deps.registryRef.current = registry as unknown as ClientRegistry<RpcClient>;
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.selectRemoteDir("/srv/late");
    });

    expect(ensureSlotConnected).toHaveBeenCalledWith("gpu-1");
    expect(remoteRequests).toEqual([
      { method: "workspace/add", params: { path: "/srv/late" } },
    ]);
  });

  it("local picker path keeps using the active client and never calls remote bookkeeping", async () => {
    const onRemoteWorkspaceAdded = vi.fn();
    const onExpandWorkspace = vi.fn();
    const deps = makeDeps({
      remotePickerSlotRef: { current: LOCAL_SLOT },
      onRemoteWorkspaceAdded,
      onExpandWorkspace,
    });
    requestSpy(deps).mockResolvedValueOnce({ ok: true });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.selectRemoteDir("/local/picked");
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/add", { path: "/local/picked" });
    expect(onRemoteWorkspaceAdded).not.toHaveBeenCalled();
    expect(onExpandWorkspace).not.toHaveBeenCalled();
  });

  it("browseRemoteServer binds remotePickerSlot, awaits ensureSlotConnected, then opens the picker", async () => {
    const ensureSlotConnected = vi.fn(async () => null);
    const deps = makeDeps({ ensureSlotConnected });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.browseRemoteServer("gpu-1");
    });

    expect(deps.setRemotePickerSlot).toHaveBeenCalledWith("gpu-1");
    expect(ensureSlotConnected).toHaveBeenCalledWith("gpu-1");
    expect(deps.setRemotePickerOpen).toHaveBeenCalledWith(true);
  });

  it("onNew forwards the slot to the draft entry", async () => {
    const onEnterDraft = vi.fn();
    const deps = makeDeps({ onEnterDraft });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.onNew("/srv/proj", "gpu-1");
    });

    expect(onEnterDraft).toHaveBeenCalledWith("/srv/proj", "gpu-1");
  });
});

describe("useThreadMutations thread action slot routing", () => {
  function remoteDeps() {
    const remote = {
      request: vi.fn(async () => ({})),
      dispose: vi.fn(),
    };
    const registry = new ClientRegistry<RpcClient>();
    registry.put("gpu-1", remote as unknown as RpcClient);
    const deps = makeDeps({ activeSlotRef: { current: LOCAL_SLOT } });
    deps.registryRef.current = registry;
    registry.put(LOCAL_SLOT, deps.clientRef.current as RpcClient);
    return { deps, remote };
  }

  it("renameThread with a slot sends thread/rename to that slot's client and refreshes it", async () => {
    const { deps, remote } = remoteDeps();
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.renameThread("t1", "new title", "gpu-1");
    });

    expect(remote.request).toHaveBeenCalledWith("thread/rename", {
      threadId: "t1",
      title: "new title",
    });
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("gpu-1");
  });

  it("forkThread with a slot sends thread/fork to that slot's client and refreshes it", async () => {
    const { deps, remote } = remoteDeps();
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.forkThread("t1", "gpu-1");
    });

    expect(remote.request).toHaveBeenCalledWith("thread/fork", {
      threadId: "t1",
    });
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("gpu-1");
  });

  it("deleteThread with a slot sends thread/delete to that slot's client and refreshes it", async () => {
    const store = new ThreadStore();
    store.seed([summary("t1")]);
    const { deps, remote } = remoteDeps();
    deps.store = store;
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.deleteThread("t1", "gpu-1");
    });

    expect(remote.request).toHaveBeenCalledWith("thread/delete", {
      threadId: "t1",
    });
    expect(requestSpy(deps)).not.toHaveBeenCalled();
    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("gpu-1");
  });

  it("deleteThreadInternal with a slot reports the slot to trace cleanup", async () => {
    const { deps, remote } = remoteDeps();
    const dropThread = vi.fn();
    deps.trace = { controller: { close: vi.fn(), dropThread } as never };
    deps.serverBindingGeneration = (slot) => (slot === "gpu-1" ? 4 : 0);
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.deleteThreadInternal("t1", "gpu-1");
    });

    expect(remote.request).toHaveBeenCalledWith("thread/delete", {
      threadId: "t1",
    });
    expect(dropThread).toHaveBeenCalledWith("gpu-1", 4, "t1");
  });

  it("onTogglePin with a slot sends thread/setPinned to that slot's client and refreshes it", async () => {
    const { deps, remote } = remoteDeps();
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.onTogglePin("t1", true, "gpu-1");
    });

    expect(remote.request).toHaveBeenCalledWith("thread/setPinned", {
      threadId: "t1",
      pinned: true,
    });
    expect(deps.sess.refreshThreads).toHaveBeenCalledWith("gpu-1");
  });

  it("without a slot keeps targeting the active client", async () => {
    const { deps, remote } = remoteDeps();
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.renameThread("t1", "new title");
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/rename", {
      threadId: "t1",
      title: "new title",
    });
    expect(remote.request).not.toHaveBeenCalled();
    expect(deps.sess.refreshThreads).toHaveBeenCalled();
  });
});

describe("useThreadMutations slot routing fixes", () => {
  it("aborts selectRemoteDir when the remote slot cannot connect", async () => {
    const ensureSlotConnected = vi.fn(async () => null);
    const onRemoteWorkspaceAdded = vi.fn();
    const onExpandWorkspace = vi.fn();
    const focusSlot = vi.fn();
    const deps = makeDeps({
      remotePickerSlotRef: { current: "gpu-1" },
      ensureSlotConnected,
      onRemoteWorkspaceAdded,
      onExpandWorkspace,
      focusSlot,
    });
    const { result } = renderHook(() => useThreadMutations(deps));

    await expect(result.current.selectRemoteDir("/srv/late")).rejects.toThrow();

    expect(ensureSlotConnected).toHaveBeenCalledWith("gpu-1");
    expect(requestSpy(deps)).not.toHaveBeenCalledWith("workspace/add", expect.anything());
    expect(onRemoteWorkspaceAdded).not.toHaveBeenCalled();
    expect(onExpandWorkspace).not.toHaveBeenCalled();
    expect(focusSlot).not.toHaveBeenCalled();
    expect(deps.sess.refreshWorkspaces).not.toHaveBeenCalled();
  });

  it("routes local browse/remove/link to LOCAL_SLOT while a remote slot is active", async () => {
    const remoteRequests: Array<{ method: string; params: unknown }> = [];
    const remoteClient = {
      request: vi.fn(async (method: string, params: unknown) => {
        remoteRequests.push({ method, params });
        return { ok: true };
      }),
      dispose: vi.fn(),
    };
    const registry = new ClientRegistry<RpcClient & { dispose: () => void }>();
    registry.put("gpu-1", remoteClient as unknown as RpcClient & { dispose: () => void });
    const onEnterDraft = vi.fn();
    const onWorkspaceBrowsed = vi.fn();
    const deps = makeDeps({
      activeSlotRef: { current: "gpu-1" },
      onEnterDraft,
      onWorkspaceBrowsed,
    });
    deps.registryRef.current = registry as unknown as ClientRegistry<RpcClient>;
    registry.put(
      LOCAL_SLOT,
      deps.clientRef.current as unknown as RpcClient & { dispose: () => void },
    );
    const { result } = renderHook(() => useThreadMutations(deps));

    vi.mocked(pluginDialogOpen).mockResolvedValueOnce("/local/picked");
    await act(async () => {
      await result.current.browseWorkspace();
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/add", {
      path: "/local/picked",
    });
    expect(onWorkspaceBrowsed).toHaveBeenCalledWith("/local/picked", LOCAL_SLOT);

    requestSpy(deps).mockClear();
    await act(async () => {
      await result.current.removeWorkspace("/local/proj", LOCAL_SLOT);
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/remove", {
      path: "/local/proj",
    });
    expect(deps.sess.refreshThreads).toHaveBeenCalledWith(LOCAL_SLOT);
    expect(deps.sess.refreshWorkspaces).toHaveBeenCalledWith(LOCAL_SLOT);

    vi.mocked(pluginDialogOpen).mockResolvedValueOnce("/local/child");
    await act(async () => {
      await result.current.linkFolder("/local/proj", LOCAL_SLOT);
    });
    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/link", {
      primary: "/local/proj",
      child: "/local/child",
    });
    expect(remoteRequests).toEqual([]);
  });

  it("passes LOCAL_SLOT to onWorkspaceBrowsed when the local picker confirms while a remote slot is active", async () => {
    const registry = new ClientRegistry<RpcClient>();
    const onWorkspaceBrowsed = vi.fn();
    const deps = makeDeps({
      activeSlotRef: { current: "gpu-1" },
      remotePickerSlotRef: { current: LOCAL_SLOT },
      onWorkspaceBrowsed,
    });
    deps.registryRef.current = registry;
    registry.put(LOCAL_SLOT, deps.clientRef.current as RpcClient);
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.selectRemoteDir("/local/picked");
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith("workspace/add", {
      path: "/local/picked",
    });
    expect(deps.sess.refreshWorkspaces).toHaveBeenCalledWith(LOCAL_SLOT);
    expect(onWorkspaceBrowsed).toHaveBeenCalledWith("/local/picked", LOCAL_SLOT);
  });
});
