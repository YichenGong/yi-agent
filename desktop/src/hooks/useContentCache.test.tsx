/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import {
  MemoryContentStore,
  type ContentEntry,
  type PersistOutcome,
} from "../lib/contentStore";
import {
  CONTENT_META_INDEX_KEY,
  CONTENT_META_INDEX_VERSION,
} from "../lib/contentMetaIndex";
import type { RpcClient } from "../lib/rpc";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import { ThreadStore } from "../lib/threadStore";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";
import {
  CONTENT_PERSIST_DEBOUNCE_MS,
  useContentCache,
} from "./useContentCache";

// 与 App.test.tsx 同一手法：把内容缓存 store 固定成一份内存实现，用例可预置
// 条目并观察写入次数。hook 自身仍走真实的 `createContentStore({ desktop })` 分支。
const { state } = vi.hoisted(() => ({
  state: {
    store: null as null | import("../lib/contentStore").AsyncContentStore,
  },
}));

vi.mock("../lib/contentStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/contentStore")>();
  return {
    ...actual,
    createContentStore: () => (state.store ??= new actual.MemoryContentStore()),
  };
});

const entry = (over: Partial<ContentEntry> = {}): ContentEntry => ({
  threadId: "t1",
  savedAt: 1_000,
  lastServerItemId: "i1",
  items: [{ type: "agentMessage", id: "i1", text: "cached" }],
  trimmed: false,
  bytes: 1,
  contentEpoch: 1,
  ...over,
});

function seedThread(store: ThreadStore, id = "t1"): void {
  store.seed([
    { thread_id: id, cwd: "/w", model: "m", created_at: 0, updated_at: 0, title: id },
  ]);
}

function mount(
  store: ThreadStore = new ThreadStore(),
  clientRef: { current: RpcClient | null } = { current: null },
  slot: Slot = LOCAL_SLOT,
) {
  const activeSlotRef = { current: slot };
  const utils = renderHook(() =>
    useContentCache({ activeSlotRef, store, clientRef }),
  );
  return { ...utils, store, activeSlotRef, clientRef };
}

/** 让挂载时那条异步 IDB 遍历收尾（纯微任务，不依赖计时器）。 */
async function settle(): Promise<void> {
  await act(async () => {
    for (let i = 0; i < 12; i += 1) await Promise.resolve();
  });
}

beforeEach(() => {
  localStorage.clear();
  state.store = null;
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  restoreTauriHost();
  localStorage.clear();
});

describe("useContentCache", () => {
  it("prefills the transcript from cache and records cachedAt plus the meta mirror", async () => {
    const memory = new MemoryContentStore();
    state.store = memory;
    const store = new ThreadStore();
    seedThread(store);
    const { result } = mount(store);
    await settle();

    // 挂载后再写盘：确保下面观察到的 cachedAt / 元数据只由 prefill 产生。
    await memory.write(
      entry({
        threadId: "t1",
        savedAt: 12_345,
        lastServerItemId: "i1",
        contentEpoch: 3,
      }),
    );

    act(() => result.current.prefillFromCache("t1"));
    await waitFor(() =>
      expect(store.peek("t1")?.session.items.map((i) => i.id)).toEqual(["i1"]),
    );

    expect(result.current.cachedAt.current.get("t1")).toBe(12_345);
    expect(result.current.cacheMetaRef.current.get("t1")).toEqual({
      threadId: "t1",
      savedAt: 12_345,
      lastServerItemId: "i1",
      trimmed: false,
      contentEpoch: 3,
    });
    // 预填把投影后的元数据同步回 localStorage 镜像（冷启首帧 hints 的来源）。
    const stored = JSON.parse(localStorage.getItem(CONTENT_META_INDEX_KEY) ?? "null");
    expect(stored?.entries).toEqual([
      {
        threadId: "t1",
        savedAt: 12_345,
        lastServerItemId: "i1",
        trimmed: false,
        contentEpoch: 3,
      },
    ]);
    // 原语义：预填本身不记盘上指纹（persistedFp 只在写成功或冷启遍历后更新）。
    expect(result.current.persistedFp.current.has("t1")).toBe(false);
  });

  it("backfills persistedFp and cacheMetaRef from disk entries on mount", async () => {
    const memory = new MemoryContentStore();
    await memory.write(
      entry({ threadId: "t-disk", lastServerItemId: "i1", contentEpoch: 3 }),
    );
    state.store = memory;
    const { result } = mount();

    await waitFor(() =>
      expect(result.current.persistedFp.current.get("t-disk")).toBe("1:i1:3"),
    );
    expect(result.current.cacheMetaRef.current.get("t-disk")).toEqual({
      threadId: "t-disk",
      savedAt: 1_000,
      lastServerItemId: "i1",
      trimmed: false,
      contentEpoch: 3,
    });
  });

  it("coalesces rapid schedulePersist calls and writes once after the debounce window", async () => {
    vi.useFakeTimers();
    const memory = new MemoryContentStore();
    state.store = memory;
    const store = new ThreadStore();
    seedThread(store);
    store.peek("t1")!.session.upsertItems([
      { type: "agentMessage", id: "a1", text: "hi" },
    ]);
    const { result } = mount(store);
    await settle();

    act(() => {
      result.current.schedulePersist("t1");
      result.current.schedulePersist("t1");
    });
    expect(result.current.persistTimers.current.has("t1")).toBe(true);

    await act(async () => {
      vi.advanceTimersByTime(CONTENT_PERSIST_DEBOUNCE_MS - 1);
    });
    expect(memory.writes).toBe(0);

    await act(async () => {
      vi.advanceTimersByTime(1);
      for (let i = 0; i < 12; i += 1) await Promise.resolve();
    });

    expect(memory.writes).toBe(1);
    expect(result.current.persistTimers.current.has("t1")).toBe(false);
    expect(result.current.persistedFp.current.get("t1")).toBe("1:a1:");
    expect(result.current.cacheMetaRef.current.get("t1")?.lastServerItemId).toBe("a1");
    const written = await memory.read("t1");
    expect(written?.items.map((i) => i.id)).toEqual(["a1"]);
  });

  it("flushContent writes immediately and records the persisted fingerprint", async () => {
    const memory = new MemoryContentStore();
    state.store = memory;
    const store = new ThreadStore();
    seedThread(store);
    store.peek("t1")!.session.upsertItems([
      { type: "agentMessage", id: "a1", text: "hi" },
    ]);
    const { result } = mount(store);
    await settle();

    let outcome!: PersistOutcome | null;
    await act(async () => {
      outcome = await result.current.flushContent("t1");
    });

    expect(outcome?.action).toBe("written");
    expect(memory.writes).toBe(1);
    expect(result.current.persistedFp.current.get("t1")).toBe("1:a1:");
    expect(result.current.cacheMetaRef.current.get("t1")).toBeDefined();
    expect((await memory.read("t1"))?.items.map((i) => i.id)).toEqual(["a1"]);
  });

  it("flushes a pending debounced thread immediately when flushContent is called", async () => {
    vi.useFakeTimers();
    const memory = new MemoryContentStore();
    state.store = memory;
    const store = new ThreadStore();
    seedThread(store);
    store.peek("t1")!.session.upsertItems([
      { type: "agentMessage", id: "a1", text: "hi" },
    ]);
    const { result } = mount(store);
    await settle();

    act(() => result.current.schedulePersist("t1"));
    await act(async () => {
      await result.current.flushContent("t1");
      for (let i = 0; i < 12; i += 1) await Promise.resolve();
    });
    expect(memory.writes).toBe(1);
    expect((await memory.read("t1"))?.items.map((i) => i.id)).toEqual(["a1"]);

    // 原实现不在这里清 timer：到点后回调自己从 map 摘除（flushAll 才由调用方清）。
    await act(async () => {
      vi.advanceTimersByTime(CONTENT_PERSIST_DEBOUNCE_MS);
      for (let i = 0; i < 12; i += 1) await Promise.resolve();
    });
    expect(result.current.persistTimers.current.has("t1")).toBe(false);
  });

  it("deleteCachedContent drops the cache entry, refs, and the meta index mirror", async () => {
    const memory = new MemoryContentStore();
    await memory.write(entry({ threadId: "t1" }));
    state.store = memory;
    const store = new ThreadStore();
    seedThread(store);
    const { result } = mount(store);

    await waitFor(() =>
      expect(result.current.cacheMetaRef.current.has("t1")).toBe(true),
    );
    expect(result.current.persistedFp.current.has("t1")).toBe(true);

    // 先经 prefill 记下 cachedAt，再验证删除把它一并清掉。
    act(() => result.current.prefillFromCache("t1"));
    await waitFor(() => expect(result.current.cachedAt.current.has("t1")).toBe(true));

    act(() => result.current.deleteCachedContent("t1"));

    expect(result.current.cacheMetaRef.current.has("t1")).toBe(false);
    expect(result.current.cachedAt.current.has("t1")).toBe(false);
    expect(result.current.persistedFp.current.has("t1")).toBe(false);
    await waitFor(async () => expect(await memory.read("t1")).toBeNull());
    expect(JSON.parse(localStorage.getItem(CONTENT_META_INDEX_KEY) ?? "null")).toEqual({
      version: CONTENT_META_INDEX_VERSION,
      entries: [],
    });
  });

  it("buildResumeHints sorts by savedAt desc, caps at 20, and normalizes null epoch/id", async () => {
    const memory = new MemoryContentStore();
    await memory.write(
      entry({
        threadId: "t-special",
        savedAt: 9_000,
        lastServerItemId: null,
        contentEpoch: null,
        items: [],
      }),
    );
    for (let i = 0; i < 22; i += 1) {
      await memory.write(
        entry({
          threadId: `t${i}`,
          savedAt: 1_000 + i,
          lastServerItemId: `i${i}`,
          contentEpoch: i,
          items: [],
        }),
      );
    }
    state.store = memory;
    const { result } = mount();

    await waitFor(() =>
      expect(result.current.cacheMetaRef.current.size).toBe(23),
    );
    const hints = result.current.buildResumeHints();

    expect(hints).toHaveLength(20);
    expect(hints[0]).toEqual({
      threadId: "t-special",
      contentEpoch: 0,
      lastItemId: null,
      cachedAt: 9_000,
    });
    expect(hints[1]).toEqual({
      threadId: "t21",
      contentEpoch: 21,
      lastItemId: "i21",
      cachedAt: 1_021,
    });
    expect(hints[19]).toEqual({
      threadId: "t3",
      contentEpoch: 3,
      lastItemId: "i3",
      cachedAt: 1_003,
    });
    expect(hints.some((h) => h.threadId === "t0")).toBe(false);
  });

  it("seeds cacheMetaRef from the localStorage mirror and prunes zombies after IDB hydration", async () => {
    localStorage.setItem(
      CONTENT_META_INDEX_KEY,
      JSON.stringify({
        version: CONTENT_META_INDEX_VERSION,
        entries: [
          {
            threadId: "t-sync",
            savedAt: 42,
            lastServerItemId: "i9",
            trimmed: false,
            contentEpoch: 7,
          },
        ],
      }),
    );
    state.store = new MemoryContentStore();
    const { result } = mount();

    expect(result.current.initialContentMeta.get("t-sync")?.savedAt).toBe(42);

    await waitFor(() =>
      expect(result.current.cacheMetaRef.current.has("t-sync")).toBe(false),
    );
    expect(JSON.parse(localStorage.getItem(CONTENT_META_INDEX_KEY) ?? "null")).toEqual({
      version: CONTENT_META_INDEX_VERSION,
      entries: [],
    });
  });

  it("marks a thread read over RPC and swallows failures", async () => {
    const request = vi.fn().mockResolvedValue({});
    const clientRef = { current: { request } as unknown as RpcClient };
    const { result } = mount(new ThreadStore(), clientRef);

    act(() => result.current.markThreadRead("t9"));
    expect(request).toHaveBeenCalledWith("thread/markRead", { threadId: "t9" });

    request.mockRejectedValueOnce(new Error("offline"));
    act(() => result.current.markThreadRead("t9"));
    await settle();
  });

  it("only caches on the local slot for desktop clients", async () => {
    stubTauriHost(); // 桌面端（无远端配置）→ isRemoteClient() === false
    const memory = new MemoryContentStore();
    state.store = memory;
    const store = new ThreadStore();
    seedThread(store);
    store.peek("t1")!.session.upsertItems([
      { type: "agentMessage", id: "a1", text: "hi" },
    ]);
    const { result, activeSlotRef } = mount(store);

    expect(result.current.canCacheContent()).toBe(true);
    expect(result.current.cacheLocal()).toBe(true);

    activeSlotRef.current = "remote-1";
    expect(result.current.canCacheContent()).toBe(false);
    expect(result.current.cacheLocal()).toBe(false);

    let outcome!: PersistOutcome | null;
    await act(async () => {
      outcome = await result.current.flushContent("t1");
    });
    expect(outcome).toBeNull();
    expect(memory.writes).toBe(0);

    act(() => result.current.schedulePersist("t1"));
    expect(result.current.persistTimers.current.has("t1")).toBe(false);
  });
});
