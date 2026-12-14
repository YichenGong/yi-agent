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

/**
 * `turn/started` 的进程内广播：本会话又开始了新一轮。
 *
 * 为什么预览需要知道「起轮」：轮次运行期间后端拒绝倒带（`cannot rewind preview
 * while a turn is running`）。若前端仍停在历史步号并继续自动回放，就会撞上一串
 * `invalid_params`，画面却一动不动。收到这条事实后，状态机主动退回 LIVE。
 *
 * 与 `preview/snapshotAdded` 同一形态：只广播事实（哪条会话起轮了），由
 * `usePreviewState` 按会话过滤。路由不需要知道预览挂在哪。
 */
export interface PreviewTurnStartedEvent {
  threadId: string;
}

type TurnStartedListener = (event: PreviewTurnStartedEvent) => void;

const turnStartedListeners = new Set<TurnStartedListener>();

/** 订阅「起轮」；返回取消订阅函数。 */
export function onPreviewTurnStarted(listener: TurnStartedListener): () => void {
  turnStartedListeners.add(listener);
  return () => {
    turnStartedListeners.delete(listener);
  };
}

/** 通知所有订阅方。路由收到 `turn/started` 就调一次。 */
export function notifyPreviewTurnStarted(event: PreviewTurnStartedEvent): void {
  for (const listener of [...turnStartedListeners]) {
    try {
      listener(event);
    } catch {
      // 一个订阅方抛错不该掐断其它人：这只是一次「起轮了」的提示。
    }
  }
}

/** 测试用：清空订阅，避免用例之间互相串台。 */
export function resetPreviewTurnStartedListeners(): void {
  turnStartedListeners.clear();
}
