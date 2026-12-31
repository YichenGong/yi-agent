import type { Slot } from "./slots";

/**
 * 显式槽位绑定的看板目标：同一路径可能同时存在于本机与多台远端服务器上，
 * 用 `{ slot, project }` 作为唯一标识避免跨机器串台。
 */
export interface KanbanTarget {
  slot: Slot;
  project: string;
}

export function isSameKanbanTarget(
  a: KanbanTarget | null,
  b: KanbanTarget | null,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.slot === b.slot && a.project === b.project;
}
