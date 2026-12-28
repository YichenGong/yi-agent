import { useCallback, useSyncExternalStore } from "react";
import type { ThreadStore } from "../lib/threadStore";
import type { SubagentRailStore } from "../lib/subagents";

/**
 * `useSyncExternalStore` 的稳定空实现。
 *
 * 没有要订阅的东西（如 `threadId === null`）时必须交出一个**引用恒定**的
 * 函数：每渲染新建箭头函数会让 React 认为订阅变了、反复退订重订，甚至陷入
 * 重渲染循环。三个常量在模块级只创建一次。
 */
const NOOP_UNSUBSCRIBE = () => {};
const NOOP_SUBSCRIBE = () => NOOP_UNSUBSCRIBE;
const ZERO_SNAPSHOT = () => 0;
const FALSE_SNAPSHOT = () => false;

/**
 * 订阅 `ThreadStore` 的全局版本：任意会话状态变化时触发重渲染。
 *
 * 返回的版本号本身不是要给用户看的数据，而是「有变化」的信号——调用方读取
 * store 的字段即可（store 是可变实例，读到的永远是当前值）。
 */
export function useThreadStoreVersion(store: ThreadStore): number {
  const subscribe = useCallback((cb: () => void) => store.subscribe(cb), [store]);
  const getSnapshot = useCallback(() => store.getVersion(), [store]);
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/**
 * 订阅 `ThreadStore` 的摘要/列表版本：仅在侧栏、状态徽标、审批等元状态变化
 * 时触发重渲染。流式 delta 与输入草稿不递增它，因此 `App` 不会因打字或流式
 * 输出整树重渲染。
 */
export function useThreadStoreSummaryVersion(store: ThreadStore): number {
  const subscribe = useCallback(
    (cb: () => void) => store.subscribeSummary(cb),
    [store],
  );
  const getSnapshot = useCallback(() => store.getSummaryVersion(), [store]);
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/**
 * 订阅单个会话的版本：仅在该 `threadId` 的内容发生变化时重渲染。
 *
 * `threadId === null`（还没有选中会话）时返回 0 且不订阅——此时没有任何会话
 * 可听，订阅一个假 id 只会让「选中某条会话」这件事悄悄唤醒一个早已失效的
 * 监听者。
 */
export function useThreadVersion(store: ThreadStore, threadId: string | null): number {
  const subscribe = useCallback(
    (cb: () => void) => (threadId ? store.subscribeThread(threadId, cb) : NOOP_UNSUBSCRIBE),
    [store, threadId],
  );
  const getSnapshot = useCallback(
    () => (threadId ? store.getThreadVersion(threadId) : 0),
    [store, threadId],
  );
  return useSyncExternalStore(
    threadId ? subscribe : NOOP_SUBSCRIBE,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
  );
}

/**
 * 订阅单个会话的草稿版本：仅在该 `threadId` 的输入草稿变化时重渲染。
 *
 * 与 `useThreadVersion` 同一协议：`threadId === null` 时不订阅、返回 0。
 */
export function useThreadDraftVersion(
  store: ThreadStore,
  threadId: string | null,
): number {
  const subscribe = useCallback(
    (cb: () => void) => (threadId ? store.subscribeDraft(threadId, cb) : NOOP_UNSUBSCRIBE),
    [store, threadId],
  );
  const getSnapshot = useCallback(
    () => (threadId ? store.getDraftVersion(threadId) : 0),
    [store, threadId],
  );
  return useSyncExternalStore(
    threadId ? subscribe : NOOP_SUBSCRIBE,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
  );
}

/**
 * 订阅某会话「是否有正文」这一布尔量（首页 ↔ 转录布局切换用）。
 *
 * 与 `useThreadVersion` 共用内容频道，但快照是稳定的布尔值：流式 delta 期间
 * `useSyncExternalStore` 读到相同值会跳过重渲染，只有空会话收到第一条内容时
 * 才翻转一次——`App` 因此不必为每个 delta 重渲染也能离开空会话首页。
 */
export function useThreadHasContent(
  store: ThreadStore,
  threadId: string | null,
): boolean {
  const subscribe = useCallback(
    (cb: () => void) =>
      threadId ? store.subscribeThread(threadId, cb) : NOOP_UNSUBSCRIBE,
    [store, threadId],
  );
  const getSnapshot = useCallback(
    () =>
      threadId
        ? (store.peek(threadId)?.session.items.length ?? 0) > 0
        : false,
    [store, threadId],
  );
  return useSyncExternalStore(
    threadId ? subscribe : NOOP_SUBSCRIBE,
    threadId ? getSnapshot : FALSE_SNAPSHOT,
    threadId ? getSnapshot : FALSE_SNAPSHOT,
  );
}

/**
 * 订阅指定会话的 `SubagentRailStore` 版本（子 agent 暂留区）。
 *
 * 与 `useThreadVersion` 同一协议：`threadId === null` 时不订阅、返回 0。
 */
export function useSubagentRailVersion(
  railStore: SubagentRailStore,
  threadId: string | null,
): number {
  const subscribe = useCallback(
    (cb: () => void) => (threadId ? railStore.subscribeThread(threadId, cb) : NOOP_UNSUBSCRIBE),
    [railStore, threadId],
  );
  const getSnapshot = useCallback(
    () => (threadId ? railStore.getThreadVersion(threadId) : 0),
    [railStore, threadId],
  );
  return useSyncExternalStore(
    threadId ? subscribe : NOOP_SUBSCRIBE,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
  );
}
