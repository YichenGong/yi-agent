/**
 * `App.tsx` 的「正文本地缓存」关注点。
 *
 * 从 `App` 原样搬出：内容缓存的 store 句柄与开关（`contentStoreRef`/
 * `getContentStore`/`canCacheContent`/`cacheLocal`）、内存镜像（`cacheMetaRef`/
 * `persistedFp`/`cachedAt`/`syncPlanRef`/`confirmedHistory`/`evictedTranscripts`）、
 * 冷启 IDB 遍历、以及预填 / 去抖落盘 / flush / 删除 / resume hints 构建。
 * 搬迁是**逐字**的——这批状态连着 LRU 淘汰、世代作废与冷启 hints 的同步索引，
 * 任何"顺手整理"都容易踩到不变量，故函数体一个字符不改。
 *
 * 依赖保持极简（`activeSlotRef` / `store` / `clientRef`）：其余依赖都是模块级
 * 纯函数或本 hook 自己的 ref，无需注入。`cacheMetaRef`/`persistedFp`/`cachedAt`/
 * `syncPlanRef`/`confirmedHistory`/`evictedTranscripts` 与 `initialContentMeta`
 * 的 ref 身份在 hook 生命周期内不变，调用方（`useThreadSelection`、连接生命周期、
 * 重连重置）直接读写同一份。
 *
 * `canCacheContent`/`cacheLocal` 保持搬移前的 `useCallback(..., [])` 稳定引用；
 * 其余闭包逐字保留（它们读的是 ref，不依赖渲染快照）。
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { isRemoteClient } from "../lib/platform";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { RpcClient } from "../lib/rpc";
import type { Session } from "../lib/session";
import type { ThreadStore } from "../lib/threadStore";
import {
  contentFingerprintOf,
  createContentStore,
  persistContent,
  type AsyncContentStore,
  type PersistOptions,
  type PersistOutcome,
} from "../lib/contentStore";
import {
  contentMetaKeyFor,
  readContentMetaIndex,
  toContentMetaItem,
  writeContentMetaIndex,
  type ContentMetaItem,
} from "../lib/contentMetaIndex";
import type { SyncAction } from "../lib/syncPlan";

/** 内容去抖落盘窗口（毫秒）。导出让独立单测能钉住防抖时长而不靠魔法数。 */
export const CONTENT_PERSIST_DEBOUNCE_MS = 800;

export interface UseContentCacheDeps {
  /** 当前活动槽位；判据一律读 `current`，不捕获渲染期快照。 */
  activeSlotRef: { current: Slot };
  /** 会话存储：预填与落盘都从它取正文。 */
  store: ThreadStore;
  /** 取当前的 RPC 客户端；`markThreadRead` 未连接时静默跳过。 */
  clientRef: { current: RpcClient | null };
}

export function useContentCache({
  activeSlotRef,
  store,
  clientRef,
}: UseContentCacheDeps) {
  // 正文快照：本地 desktop 与配对 remote 分库。非 local 槽位不缓存。
  const contentStoreRef = useRef<AsyncContentStore | null>(null);
  const getContentStore = (): AsyncContentStore =>
    (contentStoreRef.current ??= createContentStore({ desktop: !isRemoteClient() }));
  const canCacheContent = useCallback(
    () => isRemoteClient() || activeSlotRef.current === LOCAL_SLOT,
    [],
  );
  const cacheLocal = useCallback(() => activeSlotRef.current === LOCAL_SLOT, []);
  // 防抖落盘定时器，按 thread 隔离：一个会话的写入不能被另一个的盖掉。
  const persistTimers = useRef(new Map<string, number>());
  // 内容来自缓存、尚未被服务端覆盖的会话 → 其 `savedAt`（供离线提示）。
  const cachedAt = useRef(new Map<string, number>());
  /**
   * 每个会话的缓存元数据（epoch / 游标 / 是否被裁剪），用于组装 hints 与裁决。
   *
   * 值类型是 `ContentMetaItem`（hints 真正需要的五个字段），不是整条
   * `ContentEntry`：它同时是 `localStorage` 同步索引的镜像，两边必须同形。
   *
   * **挂载时同步读 `localStorage`**：首次 `initialize` 的 `resumeHints` 必须与建连
   * 在同一拍带上，而下面的 IDB 遍历是异步的。借 `useState` 惰性初始化保证只在
   * 挂载时解析一次（直接写在 `useRef(...)` 参数里会在每次渲染都重跑 JSON.parse）。
   * 读不到就退回空表（见 contentMetaIndex）。
   */
  const [initialContentMeta] = useState(() => {
    const seeded = new Map<string, ContentMetaItem>();
    if (isRemoteClient() || activeSlotRef.current === LOCAL_SLOT) {
      for (const m of readContentMetaIndex(
        localStorage,
        contentMetaKeyFor(!isRemoteClient()),
      )) {
        seeded.set(m.threadId, m);
      }
    }
    return seeded;
  });
  const cacheMetaRef = useRef(initialContentMeta);

  /**
   * 把内存镜像整份写回同步索引。
   *
   * 每次内存镜像变化后都必须调用：漏掉一处，冷启的 `resumeHints` 就会少一条，
   * 那条会话退化为全量 `thread/resume`（缓存快路径失效，但不会出错）。
   */
  const syncMetaIndex = () => {
    writeContentMetaIndex(
      localStorage,
      cacheMetaRef.current.values(),
      contentMetaKeyFor(!isRemoteClient()),
    );
  };
  // Once authority has spoken, even an empty transcript beats a late disk read.
  const confirmedHistory = useRef(new WeakSet<Session>());
  /**
   * 正文被 LRU 回收过、还没重新加载的会话。
   *
   * `evictTranscript` 留下的是一条「空正文 + 盘上有缓存」的会话，光看内存分不清
   * 它和「服务端真的没有内容」。远端 plan 判 `none` 时会把 `lastServerItemId`
   * 当作续读起点发差量读，而锚点之前的历史已经不在内存里；这个集合让那次判读
   * 降级成完整的尾部读。确认重新加载成功后即摘除。
   */
  const evictedTranscripts = useRef(new Set<string>());
  /**
   * 这条会话是否「正文因 LRU 被清空、且仍未重新加载」。
   *
   * 标记只是提示，内存为空才是事实：标记可能在磁盘预填把它填回来之后仍然留着，
   * 那时它已经不成立。判据合并两者，标记就**自愈**——任何一次把正文补回来的读
   * 都让它自动失效，不必依赖每条成功/失败路径各自记得摘除。
   */
  const isEvictedAndEmpty = (id: string): boolean =>
    evictedTranscripts.current.has(id) &&
    (store.peek(id)?.session.items.length ?? 0) === 0;
  /**
   * 「盘上是什么」的内存镜像：threadId → 内容指纹。
   *
   * 与 `cacheMetaRef`（盘上条目的元数据，供 hints 用）职责不同，不要合并。
   * **只能在写成功之后更新**：先记指纹再写，一次 IndexedDB 失败就会把该会话
   * 永久标记为「已落盘」，此后 flushAll 都判「没变」而不再重试——静默永久丢缓存。
   */
  const persistedFp = useRef(new Map<string, string>());
  /** 本连接的 syncPlan（`initialize` 的响应），按 threadId 索引。 */
  const syncPlanRef = useRef(
    new Map<string, { action: SyncAction; epoch: number }>(),
  );

  /**
   * 从内容缓存预填某会话的对话。服务端 item 到达后按 id 就地替换，
   * 所以这里的旧内容只会短暂停留；若服务端已先填好了内容则整段跳过。
   *
   * 预填**不**置 warm：那会让连上后的 `thread/resume` 被跳过，服务端历史
   * 永远合不进来。缓存（cachedAt）与 warm 是两套东西，必须分开。
   */
  const prefillFromCache = (id: string) => {
    if (!canCacheContent()) return;
    const slot = activeSlotRef.current;
    const session = store.peek(id)?.session;
    const store0 = getContentStore();
    void store0
      .read(id)
      .then((entry) => {
        if (!entry || entry.items.length === 0 || slot !== activeSlotRef.current ||
            store.peek(id)?.session !== session ||
            (session && confirmedHistory.current.has(session))) return;
        // 记下元数据供 hints 与裁决使用（即使本次不注入内容）。
        // 投影成 `ContentMetaItem`（不带 items/bytes），并同步回写索引：下一次
        // 冷启的首帧 hints 就靠这份同步镜像。
        cacheMetaRef.current.set(entry.threadId, toContentMetaItem(entry));
        syncMetaIndex();
        const v = store.peek(id);
        if (!v) return;
        // 已被判过过期（世代变化）⇒ 绝不把旧内容注回（spec §6.4）。
        if (v.session.epochInvalidated) return;
        if (v.session.items.length > 0) return; // 服务端已经填过
        cachedAt.current.set(id, entry.savedAt);
        // 内容与分页状态一起落在一次 `mutateThread` 里：两者同属「缓存预填」这一
        // 次变更，分两次通知会让首帧多渲染一遍。
        store.mutateThread(id, (view) => {
          view.session.upsertItems(entry.items);
          view.session.lastServerItemId =
            view.session.lastServerItemId ?? entry.lastServerItemId;
          // 从一条被裁过的缓存恢复：头部缺口是分页的事，与「缓存是否过期」无关。
          // 这里也置一次（不只是 `none` 裁决路径），因为增量补齐的会话不会经过那一支；
          // 冷开在 readItems 回来后会按服务端 `hasOlder` 覆盖它（spec §3.2 第 2 点）。
          if (entry.trimmed) {
            view.hasOlder = true;
            view.oldestItemId = view.oldestItemId ?? view.session.firstServerItemId();
          }
        });
      })
      .catch(() => {
        // 预填是附加能力：读失败保留空态，由 resume 兜底。
      });
  };

  /**
   * Declare what this client holds, on the very first frame (spec §4.1).
   * Only remote clients send it; the desktop path stays byte-identical.
   */
  const buildResumeHints = () => {
    const metas = [...cacheMetaRef.current.values()];
    return metas
      .sort((a, b) => b.savedAt - a.savedAt)
      .slice(0, 20)
      .map((e) => ({
        threadId: e.threadId,
        contentEpoch: e.contentEpoch ?? 0,
        lastItemId: e.lastServerItemId,
        cachedAt: e.savedAt,
      }));
  };

  // 冷启首帧：把缓存里已有的条目读进内存元数据，供首次 initialize 的 hints 使用。
  // `contentStore.keys()` 已存在；读失败静默跳过（hints 是优化，不能挡住握手）。
  useEffect(() => {
    if (!canCacheContent()) return;
    const cs = getContentStore();
    // 快照挂载时从 `localStorage` 播种进来的条目引用：遍历完 IDB 后，若某条在
    // IDB 中已不存在、且遍历期间没有被新的写入替换掉，说明是僵尸条目，必须剪掉。
    const seededAtMount = new Map(cacheMetaRef.current);
    void (async () => {
      try {
        const seenInIdb = new Set<string>();
        for (const id of await cs.keys()) {
          const entry = await cs.read(id);
          if (entry) {
            seenInIdb.add(entry.threadId);
            cacheMetaRef.current.set(entry.threadId, toContentMetaItem(entry));
            // 用盘上条目反算指纹，而不是留空。留空的话冷启后第一次 flushAll
            // 会把每个有缓存的会话都重写一遍、savedAt 全部抬到当下，又一次
            // 抹平 LRU。entry.items 已是归一化后的写入结果，与写入时记下的
            // 指纹天然同源。
            persistedFp.current.set(
              entry.threadId,
              contentFingerprintOf(entry.items, entry.lastServerItemId, entry.contentEpoch),
            );
          }
        }
        // IDB 是权威、索引只是镜像：删掉只在旧索引里残留、IDB 已不存在且未被本轮
        // 新写入覆盖的僵尸条目，再整份写回 `localStorage`。
        for (const [id, seededItem] of seededAtMount) {
          if (!seenInIdb.has(id) && cacheMetaRef.current.get(id) === seededItem) {
            cacheMetaRef.current.delete(id);
          }
        }
        syncMetaIndex();
      } catch {
        /* hints 是优化：读失败就按"没有缓存"声明 */
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  /**
   * 把「这个会话已读到最新」上报给服务端（共享已读水位）。
   *
   * 未读由服务端两个水位派生（`last_completed_at > last_read_at`），所以「清本地
   * 蓝点」和「让别的端也不再亮」是两件事：前者是 `store.select()`，后者必须走这个
   * RPC。服务端推进水位后会向**所有**客户端广播 `thread/readStateChanged`，桌面与
   * 手机的蓝点因此同时消失。
   *
   * 刻意 fire-and-forget：已读是幂等的收敛动作，失败最坏让蓝点多留一会儿，不该
   * 阻塞切会话或让 UI 报错。
   */
  const markThreadRead = (id: string) => {
    void clientRef.current
      ?.request("thread/markRead", { threadId: id })
      .catch(() => {});
  };

  /** 节流：内容变更后延迟落盘，避免逐字 delta 每次都写 IndexedDB。 */
  const schedulePersist = (id: string) => {
    if (!canCacheContent()) return;
    const timers = persistTimers.current;
    const existing = timers.get(id);
    if (existing !== undefined) window.clearTimeout(existing);
    const slot = activeSlotRef.current;
    const timer = window.setTimeout(() => {
      timers.delete(id);
      if (slot === activeSlotRef.current) void flushContent(id);
    }, CONTENT_PERSIST_DEBOUNCE_MS);
    timers.set(id, timer);
  };
  /**
   * 落盘一条会话，并维护 `persistedFp`。
   *
   * 返回「动了盘上什么」，而不是 boolean：`written` 与 `deleted` 都算「没失败」，
   * 但 `persistedFp` 要做相反的操作（set / delete）。`skipped` 表示盘上没动过。
   * 抛错或前置条件不满足 → 返回 null，表示什么都没记，下次自然重试。
   */
  const flushContent = async (
    id: string,
    options?: PersistOptions,
  ): Promise<PersistOutcome | null> => {
    if (!canCacheContent()) return null;
    const v = store.peek(id);
    if (!v) return null;                      // 会话已不存在（如刚被 drop）
    try {
      // 内存里只持有尾部时也要让条目带上 `trimmed`（见 `PersistOptions.hasOlder`）：
      // 否则下次冷启会误以为头部齐全，永远不显示「加载更早消息」，用户静默看到一段
      // 从中间开始的会话（spec §3.2 第 3 点）。
      const outcome = await persistContent(getContentStore(), id, v.session, {
        ...options,
        hasOlder: v.hasOlder === true,
      });
      // 只有 persistContent 成功返回才更新「盘上是什么」；顺序不可颠倒。
      if (outcome.action === "deleted") {
        persistedFp.current.delete(id);
        cacheMetaRef.current.delete(id);
        syncMetaIndex();
      } else if (outcome.action === "written") {
        persistedFp.current.set(id, outcome.fingerprint);
        // 元数据用 `persistContent` 真正写下去的那份（含它算出的 savedAt 与
        // trimmed）：在这里重新组装必然与盘上不一致，hints 就会与缓存对不上。
        cacheMetaRef.current.set(id, outcome.meta);
        // LRU 被淘汰的会话已从盘上消失，指纹与元数据都必须跟着删。留着的话，
        // `flushAll` 会判「它与盘上一致、没变过」而跳过，它再也写不回来；
        // 而 hints 会为一条盘上并不存在的缓存做声明。
        for (const gone of outcome.evicted) {
          persistedFp.current.delete(gone);
          cacheMetaRef.current.delete(gone);
        }
        syncMetaIndex();
      }
      // skipped：盘上没动过，persistedFp 保持原值。
      return outcome;
    } catch {
      return null;                            // 写失败：不抛给调用方，也不记指纹
    }
  };
  /** 删除当前缓存域中某会话的正文。 */
  const deleteCachedContent = (id: string) => {
    if (!canCacheContent()) return;
    cacheMetaRef.current.delete(id);
    cachedAt.current.delete(id);
    persistedFp.current.delete(id);      // 新增：否则指纹会永久偏旧
    syncMetaIndex();
    void getContentStore().delete(id).catch(() => {});
  };

  return {
    contentStoreRef,
    getContentStore,
    canCacheContent,
    cacheLocal,
    persistTimers,
    cachedAt,
    initialContentMeta,
    cacheMetaRef,
    syncMetaIndex,
    confirmedHistory,
    evictedTranscripts,
    isEvictedAndEmpty,
    persistedFp,
    syncPlanRef,
    prefillFromCache,
    buildResumeHints,
    markThreadRead,
    schedulePersist,
    flushContent,
    deleteCachedContent,
  };
}
