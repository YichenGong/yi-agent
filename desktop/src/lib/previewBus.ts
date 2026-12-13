/**
 * `preview/snapshotAdded` 的进程内广播。
 *
 * 为什么用总线而不是给路由再加一个回调：通知路由（`createNotificationRouter`）
 * 是「帧 → 既有 store 方法」的翻译层，它的依赖表已经很长；而预览状态是**每条
 * 会话一个**、随面板开合而生的。把「哪条会话的预览」塞进路由依赖，等于让路由
 * 知道预览的挂载位置。总线只广播事实（`thread_id` + 新节点），订阅方
 * （`usePreviewState`）自己按会话过滤——与 `modelCapabilitiesBus` 同一形态。
 *
 * 只传数据、不缓存：`preview/timeline` 永远是权威快照，这里只负责「来了一条新的」。
 */
import type { PreviewStep } from "./preview";

export interface PreviewSnapshotEvent {
  threadId: string;
  step: PreviewStep;
}

type Listener = (event: PreviewSnapshotEvent) => void;

const listeners = new Set<Listener>();

/** 订阅新快照；返回取消订阅函数。 */
export function onPreviewSnapshotAdded(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 通知所有订阅方。路由收到一帧就调一次。 */
export function notifyPreviewSnapshotAdded(event: PreviewSnapshotEvent): void {
  for (const listener of [...listeners]) {
    try {
      listener(event);
    } catch {
      // 一个订阅方抛错不该掐断其它人：这只是一次「有新节点」的提示。
    }
  }
}

/** 测试用：清空订阅，避免用例之间互相串台。 */
export function resetPreviewSnapshotListeners(): void {
  listeners.clear();
}
