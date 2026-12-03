import type { IslandModel } from "./model";

export type IslandPhase = "hidden" | "compact" | "expanding" | "expanded" | "collapsing";

export const HOVER_LEAVE_DEBOUNCE_MS = 250;
export const AUTO_PEEK_DURATION_MS = 4000;
export const COLLAPSE_FALLBACK_MS = 260;

const itemKey = (item: { slot: string; threadId: string }): string =>
  `${item.slot}\0${item.threadId}`;

/**
 * 判断新模型相对旧模型是否出现了需要短暂自动展开（peek）的关键事件：
 * 新增 `awaiting` 条目或新增 `finished` 条目。仅 `running` 变化不触发。
 */
export function detectPeekTrigger(prev: IslandModel, next: IslandModel): boolean {
  const prevAwaiting = new Set(prev.awaiting.map(itemKey));
  for (const item of next.awaiting) {
    if (!prevAwaiting.has(itemKey(item))) return true;
  }

  const prevFinished = new Set(prev.finished.map(itemKey));
  for (const item of next.finished) {
    if (!prevFinished.has(itemKey(item))) return true;
  }

  return false;
}

/**
 * 纯状态转移：根据当前阶段、模型是否为空、期望是否展开与减少动态效果偏好，
 * 计算下一个目标阶段。
 */
export function nextIslandPhase(
  current: IslandPhase,
  isEmpty: boolean,
  wantExpanded: boolean,
  reducedMotion: boolean,
): IslandPhase {
  if (isEmpty) return "hidden";

  if (wantExpanded) {
    if (current === "expanded") return "expanded";
    return reducedMotion ? "expanded" : "expanding";
  }

  if (current === "hidden" || current === "compact") return "compact";
  if (reducedMotion) return "compact";
  return "collapsing";
}
