import type { ThreadSummary } from "./protocol";
import { isValidTagId, type TagId } from "./threadTags";

export interface ThreadMenuPinAction {
  nextPinned: boolean;
  /** 实际需要发 RPC 的 id（置顶时只含未置顶条目，取消置顶时含全部可操作条目）。 */
  targetIds: string[];
  /** 菜单文案里展示的可操作条目数（已剔除多选中的 lead）。 */
  displayCount: number;
}

export interface ThreadMenuState {
  isMulti: boolean;
  count: number;
  targetIds: string[];
  /** 全同色时为该 TagId，全无标签时为 "none"，混合态（或空目标）为 null。 */
  checkedTag: TagId | "none" | null;
  canRename: boolean;
  pinAction: ThreadMenuPinAction | null;
  deleteTargetIds: string[];
  forkTargetIds: string[];
}

/**
 * 解析右键/键盘触发会话菜单时的目标集合，以及是否应清空既有选择态。
 *
 * 规则与 macOS Finder / VS Code 一致：
 * - 多选态（`selected.size >= 2`）下右键**已选**行：操作整批已选会话（按渲染序去重）。
 * - 右键**未选**行：清空原选择态，仅针对该行弹出单会话菜单。
 */
export function resolveContextMenuTargets(
  clickedId: string,
  selected: ReadonlySet<string>,
  visibleThreadIds: readonly string[],
): { targetIds: string[]; clearSelection: boolean } {
  if (selected.size >= 2 && selected.has(clickedId)) {
    const ordered: string[] = [];
    const seen = new Set<string>();
    for (const id of visibleThreadIds) {
      if (selected.has(id) && !seen.has(id)) {
        seen.add(id);
        ordered.push(id);
      }
    }
    for (const id of selected) {
      if (!seen.has(id)) {
        seen.add(id);
        ordered.push(id);
      }
    }
    return { targetIds: ordered, clearSelection: false };
  }
  const clearSelection = selected.size > 0 && !selected.has(clickedId);
  return { targetIds: [clickedId], clearSelection };
}

export function buildThreadMenuState(params: {
  targetIds: readonly string[];
  threadsById: ReadonlyMap<string, ThreadSummary>;
  leadIds: ReadonlySet<string>;
}): ThreadMenuState {
  const { threadsById, leadIds } = params;
  const targets: ThreadSummary[] = [];
  const seen = new Set<string>();
  for (const id of params.targetIds) {
    if (seen.has(id)) continue;
    const t = threadsById.get(id);
    if (!t) continue;
    seen.add(id);
    targets.push(t);
  }

  const targetIds = targets.map((t) => t.thread_id);
  const count = targetIds.length;
  const isMulti = count >= 2;

  let checkedTag: TagId | "none" | null = null;
  if (count > 0) {
    const first: TagId | "none" = isValidTagId(targets[0].tag) ? targets[0].tag : "none";
    const allSame = targets.every((t) => (isValidTagId(t.tag) ? t.tag : "none") === first);
    checkedTag = allSame ? first : null;
  }

  // 多选时跳过 lead 会话的置顶与删除；单选保持既有行为。
  const eligible = isMulti ? targets.filter((t) => !leadIds.has(t.thread_id)) : targets;
  let pinAction: ThreadMenuPinAction | null = null;
  if (eligible.length > 0) {
    const allPinned = eligible.every((t) => t.pinned === true);
    if (allPinned) {
      pinAction = {
        nextPinned: false,
        targetIds: eligible.map((t) => t.thread_id),
        displayCount: eligible.length,
      };
    } else {
      pinAction = {
        nextPinned: true,
        targetIds: eligible.filter((t) => !t.pinned).map((t) => t.thread_id),
        displayCount: eligible.length,
      };
    }
  }

  return {
    isMulti,
    count,
    targetIds,
    checkedTag,
    canRename: !isMulti && count === 1,
    pinAction,
    deleteTargetIds: eligible.map((t) => t.thread_id),
    forkTargetIds: targetIds,
  };
}
