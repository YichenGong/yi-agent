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
