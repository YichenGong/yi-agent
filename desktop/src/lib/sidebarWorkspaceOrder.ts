/**
 * 左侧会话栏工作区统一排序（纯函数、零副作用）。
 *
 * 将本地工作区（`NestedGroup`）与已连接的远程工作区放在同一列表里，按各自最新
 * 会话输入时间降序混排：
 * - tier 0：本地或已连接远程工作区，且至少有一条会话具备有效时间戳（`recency > 0`），
 *   按 `recency` 降序排列；
 * - tier 1：本地或已连接远程工作区，暂无会话或时间戳均为 0，保持原相对顺序；
 * - tier 2：未连接（`disconnected` / `connecting` / `installing` / `error`）的远程
 *   工作区，保持原相对顺序；连上并拉回会话列表后自动升入 tier 0/1。
 */

import type { ThreadSummary, WorkspaceGroup } from "./protocol";
import type { UnifiedWorkspace } from "./unifiedWorkspace";
import type { NestedGroup } from "./workspaceGroups";

export type RemoteUnifiedWorkspace = Extract<UnifiedWorkspace, { kind: "remote" }>;

export type SidebarWorkspaceItem =
  | { kind: "local"; node: NestedGroup }
  | { kind: "remote"; workspace: RemoteUnifiedWorkspace };

/**
 * 单条会话用于排序的时间戳。
 *
 * 与服务端 `ThreadMeta::sort_key()` 及侧栏 `sidebarAge` 同口径：优先取
 * `last_input_at`，未设置或为 0 时回落 `updated_at`；非正数或非有限数归 0。
 */
export function threadRecency(thread: ThreadSummary): number {
  const raw = thread.last_input_at || thread.updated_at || 0;
  return Number.isFinite(raw) && raw > 0 ? raw : 0;
}

export function maxThreadsRecency(threads: readonly ThreadSummary[]): number {
  let max = 0;
  for (const thread of threads) {
    const recency = threadRecency(thread);
    if (recency > max) max = recency;
  }
  return max;
}

function localNodeRecency(node: NestedGroup): number {
  let max = maxThreadsRecency(node.group.threads);
  for (const child of node.children) {
    const childMax = maxThreadsRecency(child.threads);
    if (childMax > max) max = childMax;
  }
  return max;
}

function remoteWorkspaceRecency(
  workspace: RemoteUnifiedWorkspace,
  groupsBySlot?: Record<string, WorkspaceGroup[]>,
): number {
  const slotGroups = groupsBySlot?.[workspace.serverId];
  if (!slotGroups || slotGroups.length === 0) return 0;
  let max = 0;
  for (const group of slotGroups) {
    if (group.workspace !== workspace.path) continue;
    const groupMax = maxThreadsRecency(group.threads);
    if (groupMax > max) max = groupMax;
  }
  return max;
}

interface RankedItem {
  item: SidebarWorkspaceItem;
  tier: 0 | 1 | 2;
  recency: number;
  originalIndex: number;
}

export function orderSidebarWorkspaces(
  localNodes: readonly NestedGroup[],
  remoteNodes: readonly RemoteUnifiedWorkspace[],
  groupsBySlot?: Record<string, WorkspaceGroup[]>,
): SidebarWorkspaceItem[] {
  const ranked: RankedItem[] = [];
  let index = 0;

  for (const node of localNodes) {
    const recency = localNodeRecency(node);
    ranked.push({
      item: { kind: "local", node },
      tier: recency > 0 ? 0 : 1,
      recency,
      originalIndex: index++,
    });
  }

  for (const workspace of remoteNodes) {
    if (workspace.connectionState !== "connected") {
      ranked.push({
        item: { kind: "remote", workspace },
        tier: 2,
        recency: 0,
        originalIndex: index++,
      });
      continue;
    }
    const recency = remoteWorkspaceRecency(workspace, groupsBySlot);
    ranked.push({
      item: { kind: "remote", workspace },
      tier: recency > 0 ? 0 : 1,
      recency,
      originalIndex: index++,
    });
  }

  ranked.sort((a, b) => {
    if (a.tier !== b.tier) return a.tier - b.tier;
    if (a.tier === 0 && a.recency !== b.recency) return b.recency - a.recency;
    return a.originalIndex - b.originalIndex;
  });

  return ranked.map((entry) => entry.item);
}
