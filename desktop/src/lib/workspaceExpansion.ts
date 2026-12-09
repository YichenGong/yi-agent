/**
 * 侧栏工作区展开状态的本机持久化。
 *
 * 语义：集合中记录「已展开」的工作区路径。无记录、存储不可用或数据损坏时
 * 统一回落到空集（即所有工作区默认收起），保持侧栏整洁。
 */
import type { StorageLike } from "./remoteConfig";

export const EXPANDED_WORKSPACES_STORAGE_KEY = "yi-agent.expandedWorkspaces";

function defaultStorage(): StorageLike | undefined {
  try {
    return "localStorage" in globalThis
      ? (globalThis.localStorage as StorageLike | undefined)
      : undefined;
  } catch {
    return undefined;
  }
}

export function loadExpandedWorkspaces(
  storage: StorageLike | undefined = defaultStorage(),
): Set<string> {
  if (!storage) return new Set();
  let raw: string | null;
  try {
    raw = storage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY);
  } catch {
    return new Set();
  }
  if (raw === null) return new Set();
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return new Set();
  }
  if (!Array.isArray(parsed)) return new Set();
  const out = new Set<string>();
  for (const item of parsed) {
    if (typeof item === "string" && item.length > 0) {
      out.add(item);
    }
  }
  return out;
}

export function saveExpandedWorkspaces(
  expanded: ReadonlySet<string>,
  storage: StorageLike | undefined = defaultStorage(),
): void {
  if (!storage) return;
  try {
    storage.setItem(
      EXPANDED_WORKSPACES_STORAGE_KEY,
      JSON.stringify(Array.from(expanded)),
    );
  } catch {
    // 隐私模式或存储配额满时静默降级：展开状态只是本地视图偏好。
  }
}

export function removeExpandedWorkspace(
  workspace: string,
  storage: StorageLike | undefined = defaultStorage(),
): void {
  if (!storage) return;
  const current = loadExpandedWorkspaces(storage);
  if (!current.has(workspace)) return;
  current.delete(workspace);
  saveExpandedWorkspaces(current, storage);
}
