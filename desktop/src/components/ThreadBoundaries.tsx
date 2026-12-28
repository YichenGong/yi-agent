/**
 * 薄订阅边界：把 `ThreadStore` 的细粒度频道收敛到真正需要它们的子树。
 *
 * `App` 只订阅摘要频道，因此当前会话的流式内容与输入草稿变化都不会触发整棵
 * `App → MainLayout` 重渲染。这两个小组件各自订阅一个按会话隔离的频道，并在
 * 回调里读取 store 当帧的视图，把最新数据交给 `ChatView` / `MessageInput`。
 *
 * - `ThreadContentBoundary` → `useThreadVersion`（正文：items / textVersion /
 *   structuralVersion / activeReasoningId 等）。
 * - `ThreadDraftBoundary` → `useThreadDraftVersion`（draft / draftLinks）。
 *
 * `threadId === null` 时不订阅、不读视图（与 hook 的协议一致）。
 */
import type { ReactNode } from "react";
import type { DraftInlineLink } from "../lib/inlineLinks";
import type { ThreadStore, ThreadView } from "../lib/threadStore";
import { useThreadDraftVersion, useThreadVersion } from "../hooks/useThreadStore";

export function ThreadContentBoundary({
  store,
  threadId,
  children,
}: {
  store: ThreadStore;
  threadId: string | null;
  children: (view: ThreadView | undefined) => ReactNode;
}) {
  useThreadVersion(store, threadId);
  const view = threadId ? store.peek(threadId) : undefined;
  return <>{children(view)}</>;
}

export function ThreadDraftBoundary({
  store,
  threadId,
  children,
}: {
  store: ThreadStore;
  threadId: string | null;
  children: (
    draft: string | undefined,
    draftLinks: DraftInlineLink[] | undefined,
  ) => ReactNode;
}) {
  useThreadDraftVersion(store, threadId);
  const view = threadId ? store.peek(threadId) : undefined;
  return <>{children(view?.draft, view?.draftLinks)}</>;
}
