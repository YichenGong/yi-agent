import type { ThreadFsEntry } from "./generated/ThreadFsEntry";

/**
 * 文件树拖放的纯路径/缓存演算（不碰 React、不碰 RPC）。
 *
 * 路径一律按 `thread/fs/list` 的相对路径口径：`/` 分隔，无前导 `/`，
 * 根目录是空串 `""`。
 */

/** 所在目录；根级条目返回 `""`。 */
export function parentDir(path: string): string {
  const idx = path.lastIndexOf("/");
  return idx < 0 ? "" : path.slice(0, idx);
}

/** 悬停命中项的落点目录：命中目录即其自身，命中文件则取其父目录，未命中即根。 */
export function resolveDropTargetDir(hitPath: string | null, hitIsDir: boolean): string {
  if (!hitPath) return "";
  return hitIsDir ? hitPath : parentDir(hitPath);
}

/**
 * 这次拖放是否有意义：同目录（无变化）、自身、以及目录落入自己子树都算无效。
 */
export function isValidMoveTarget(
  sourcePath: string,
  sourceIsDir: boolean,
  targetDir: string,
): boolean {
  if (!sourcePath) return false;
  if (parentDir(sourcePath) === targetDir) return false;
  if (sourceIsDir && (targetDir === sourcePath || targetDir.startsWith(`${sourcePath}/`))) {
    return false;
  }
  return true;
}

function remapPathPrefix(path: string, fromPath: string, toPath: string): string {
  if (path === fromPath) return toPath;
  if (path.startsWith(`${fromPath}/`)) return `${toPath}${path.slice(fromPath.length)}`;
  return path;
}

/** 移动目录后同步已展开目录集合的前缀。 */
export function remapExpandedDirs(
  expanded: ReadonlySet<string>,
  fromPath: string,
  toPath: string,
): Set<string> {
  const next = new Set<string>();
  for (const dir of expanded) {
    next.add(remapPathPrefix(dir, fromPath, toPath));
  }
  return next;
}

/** 移动目录后同步按目录缓存的条目表（键与条目 `path` 一并改前缀）。 */
export function remapEntriesCache(
  entries: Record<string, ThreadFsEntry[]>,
  fromPath: string,
  toPath: string,
): Record<string, ThreadFsEntry[]> {
  const next: Record<string, ThreadFsEntry[]> = {};
  for (const [dir, list] of Object.entries(entries)) {
    const mappedDir = remapPathPrefix(dir, fromPath, toPath);
    next[mappedDir] = list.map((item) => {
      const mappedPath = remapPathPrefix(item.path, fromPath, toPath);
      return mappedPath === item.path ? item : { ...item, path: mappedPath };
    });
  }
  return next;
}

/**
 * 删除条目后同步已展开目录集合：删文件不变；删目录时连它自己与所有后代一起移除。
 */
export function pruneExpandedDirs(
  expanded: ReadonlySet<string>,
  deletedPath: string,
  isDir: boolean,
): Set<string> {
  if (!isDir) return new Set(expanded);
  const prefix = `${deletedPath}/`;
  const next = new Set<string>();
  for (const dir of expanded) {
    if (dir === deletedPath || dir.startsWith(prefix)) continue;
    next.add(dir);
  }
  return next;
}

/**
 * 删除条目后同步按目录缓存的条目表：从父目录列表立即剔除被删项；删目录时同时
 * 丢掉它自己与整棵子树的缓存键（列表里其它目录保持原数组引用）。
 */
export function pruneEntriesCache(
  entries: Record<string, ThreadFsEntry[]>,
  deletedPath: string,
  isDir: boolean,
): Record<string, ThreadFsEntry[]> {
  const prefix = `${deletedPath}/`;
  const parent = parentDir(deletedPath);
  const next: Record<string, ThreadFsEntry[]> = {};
  for (const [dir, list] of Object.entries(entries)) {
    if (isDir && (dir === deletedPath || dir.startsWith(prefix))) continue;
    if (dir === parent) {
      next[dir] = list.filter((item) => item.path !== deletedPath);
    } else {
      next[dir] = list;
    }
  }
  return next;
}
