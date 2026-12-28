/**
 * 右栏「文件」标签页的项目目录树（`FileExplorerPane`）。
 *
 * 行为要点：
 * - **懒加载**：首屏只请求 `thread/fs/list` 的根目录（`path: ""`）；点开某个目录才
 *   请求它的直接子项，结果按目录缓存，折叠再展开、切走再切回都不重复请求。
 * - **缓存失效**：`threadId` 或 `includeHidden` 变化、或点刷新时，整棵缓存作废并
 *   只重新拉根目录。
 * - **过滤**：纯客户端、大小写不敏感的子串匹配。目录只要自身命中、或任一已加载
 *   后代命中就保留，过滤期间自动展开命中的目录以便看到匹配项在树里的位置。
 * - **排序**：目录优先、其余按名称不区分大小写升序——与后端 `list_dir_inner`
 *   同口径，但前端再排一次，响应顺序不参与决定展示顺序。
 * - **状态**：空目录、无关联工作区、列举失败（可重试）各有明确文案。
 *
 * 只消费 `RpcCall` 与 `threadFs` 的纯封装，不碰具体传输层；所有界面文案走 i18n，
 * 不新增文案键（复用 `app.files.*` 与既有的 `app.loadFailed` / `chat.retry`）。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listThreadDir, formatFileSize } from "../../lib/threadFs";
import { formatError } from "../../lib/errorMessage";
import { useI18n } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import type { ThreadFsEntry } from "../../lib/protocol";
import { FileIcon, fileIconKindForPath } from "./FileIcons";

export interface FileExplorerPaneProps {
  /** 当前会话 id；`thread/fs/list` 以它的 cwd 为根。 */
  threadId: string;
  /** 与 App 其余部分共用的 RPC 调用签名。 */
  call: RpcCall;
  /** 点文件行时触发；参数是相对线程 cwd、以 `/` 分隔的路径。 */
  onOpenFile: (path: string) => void;
}

/** 排序口径：目录在前，再按小写名称升序（与后端同口径）。 */
function sortEntries(entries: ThreadFsEntry[]): ThreadFsEntry[] {
  return [...entries].sort((a, b) => {
    if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    return a.name.toLowerCase().localeCompare(b.name.toLowerCase());
  });
}

/** 取路径末段作为工作区显示名（`/` 与 `\\` 都按分隔符处理）。 */
function basenameOf(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/).filter((part) => part.length > 0);
  return parts.length > 0 ? parts[parts.length - 1] : path;
}

/** 后端「会话没有可用工作区」的判据：`thread_cwd` 落空时返回 `unknown thread`。 */
function isNoWorkspaceError(error: unknown): boolean {
  return formatError(error).trim().toLowerCase() === "unknown thread";
}

interface TreeRow {
  entry: ThreadFsEntry;
  depth: number;
}

export function FileExplorerPane({ threadId, call, onOpenFile }: FileExplorerPaneProps) {
  const { t } = useI18n();

  // 所有目录项按目录路径缓存；根目录用 `""`。
  const [entriesByDir, setEntriesByDir] = useState<Record<string, ThreadFsEntry[]>>({});
  const [expandedDirs, setExpandedDirs] = useState<Set<string>>(new Set());
  const [loadingDirs, setLoadingDirs] = useState<Set<string>>(new Set());
  const [filter, setFilter] = useState("");
  const [includeHidden, setIncludeHidden] = useState(false);
  const [rootPath, setRootPath] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [noWorkspace, setNoWorkspace] = useState(false);
  /**
   * 每次整棵重置（`threadId` / `includeHidden` / 刷新）自增；异步响应回来时若
   * 代数已变就丢弃，避免旧线程 / 旧隐藏开关的结果污染当前树。
   */
  const generationRef = useRef(0);
  /** 正在请求的目录（`代数:路径`）：挡住同一目录的并发重复请求。 */
  const inFlightRef = useRef<Set<string>>(new Set());
  /**
   * 最新 `call` 放 ref：调用方常传一个每次渲染都新建的闭包，若把它放进
   * effect 依赖，父组件每次重渲染都会触发整棵缓存重置（甚至自激循环）。
   */
  const callRef = useRef(call);
  useEffect(() => {
    callRef.current = call;
  });

  const loadDir = useCallback(
    async (path: string, generation: number) => {
      const key = `${generation}:${path}`;
      if (inFlightRef.current.has(key)) return;
      inFlightRef.current.add(key);
      setLoadingDirs((prev) => new Set(prev).add(path));
      try {
        const result = await listThreadDir(callRef.current, threadId, path, includeHidden);
        if (generationRef.current !== generation) return;
        setEntriesByDir((prev) => ({ ...prev, [path]: sortEntries(result.entries) }));
        if (path === "") {
          setRootPath(result.root);
          setError(null);
          setNoWorkspace(false);
        }
      } catch (thrown) {
        if (generationRef.current !== generation) return;
        // 只有根目录失败才替换整棵树；子目录失败时把该目录收起——用户再点一次
        // 就会重新请求（缓存里没有它的条目），不会停在「展开却空白」的状态。
        if (path === "") {
          if (isNoWorkspaceError(thrown)) {
            setNoWorkspace(true);
            setError(null);
          } else {
            setError(formatError(thrown));
            setNoWorkspace(false);
          }
        } else {
          setExpandedDirs((prev) => {
            if (!prev.has(path)) return prev;
            const next = new Set(prev);
            next.delete(path);
            return next;
          });
        }
      } finally {
        inFlightRef.current.delete(key);
        if (generationRef.current === generation) {
          setLoadingDirs((prev) => {
            if (!prev.has(path)) return prev;
            const next = new Set(prev);
            next.delete(path);
            return next;
          });
        }
      }
    },
    [threadId, includeHidden],
  );

  /** 作废当前代数并清空缓存（展开态是否保留由调用方决定）。 */
  const beginReset = useCallback((): number => {
    generationRef.current += 1;
    const generation = generationRef.current;
    setEntriesByDir({});
    setLoadingDirs(new Set());
    setRootPath(null);
    setError(null);
    setNoWorkspace(false);
    return generation;
  }, []);

  // 换线程 / 切隐藏开关：整棵重置回「只展开根目录」的初始态，再拉根目录。
  useEffect(() => {
    const generation = beginReset();
    setExpandedDirs(new Set());
    if (!threadId) {
      setNoWorkspace(true);
      return;
    }
    void loadDir("", generation);
  }, [threadId, includeHidden, beginReset, loadDir]);

  /**
   * 刷新：清空目录缓存，保留展开集合，重拉根目录与所有已展开目录。
   * 也用于错误态的 Retry。
   */
  const refresh = useCallback(() => {
    const generation = beginReset();
    if (!threadId) {
      setNoWorkspace(true);
      return;
    }
    void loadDir("", generation);
    const expanded = Array.from(expandedDirs).sort((a, b) => a.length - b.length);
    for (const dir of expanded) {
      void loadDir(dir, generation);
    }
  }, [beginReset, loadDir, expandedDirs, threadId]);

  const toggleDir = useCallback(
    (path: string) => {
      if (expandedDirs.has(path)) {
        setExpandedDirs((prev) => {
          const next = new Set(prev);
          next.delete(path);
          return next;
        });
        return;
      }
      setExpandedDirs((prev) => new Set(prev).add(path));
      if (entriesByDir[path] === undefined) {
        void loadDir(path, generationRef.current);
      }
    },
    [expandedDirs, entriesByDir, loadDir],
  );

  const handleRowClick = useCallback(
    (entry: ThreadFsEntry) => {
      if (entry.isDir) {
        toggleDir(entry.path);
      } else {
        onOpenFile(entry.path);
      }
    },
    [toggleDir, onOpenFile],
  );

  const normalizedFilter = filter.trim().toLowerCase();
  const filtering = normalizedFilter.length > 0;

  /** 目录自身或任一已加载后代命中过滤；只看已加载的子树。 */
  const matchesFilter = useCallback(
    (entry: ThreadFsEntry): boolean => {
      if (!filtering) return true;
      if (entry.name.toLowerCase().includes(normalizedFilter)) return true;
      if (!entry.isDir) return false;
      const children = entriesByDir[entry.path] ?? [];
      return children.some((child) => matchesFilter(child));
    },
    [filtering, normalizedFilter, entriesByDir],
  );

  const rows = useMemo<TreeRow[]>(() => {
    const out: TreeRow[] = [];
    const walk = (dirPath: string, depth: number) => {
      for (const entry of entriesByDir[dirPath] ?? []) {
        if (!matchesFilter(entry)) continue;
        out.push({ entry, depth });
        // 过滤期间自动展开已加载的目录，匹配项在树里的位置才看得出来。
        const expanded = expandedDirs.has(entry.path) || (filtering && entriesByDir[entry.path] !== undefined);
        if (entry.isDir && expanded) {
          walk(entry.path, depth + 1);
        }
      }
    };
    walk("", 0);
    return out;
  }, [entriesByDir, expandedDirs, filtering, matchesFilter]);

  const rootLoaded = entriesByDir[""] !== undefined;

  return (
    <section aria-label={t("app.detail.tab.files")} className="flex min-h-0 flex-1 flex-col bg-surface">
      <div className="flex items-center gap-1.5 border-b border-line px-2.5 py-1.5">
        <span
          title={rootPath ?? undefined}
          className="min-w-0 max-w-[40%] truncate text-xs font-medium text-fg-muted"
        >
          {rootPath ? basenameOf(rootPath) : ""}
        </span>
        <input
          type="search"
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
          placeholder={t("app.files.filterPlaceholder")}
          aria-label={t("app.files.filterPlaceholder")}
          className="h-6 min-w-0 flex-1 rounded border border-line bg-panel px-1.5 text-xs text-fg placeholder:text-fg-subtle focus:border-line-strong focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
        />
        <button
          type="button"
          aria-pressed={includeHidden}
          aria-label={t("app.files.showHidden")}
          title={t("app.files.showHidden")}
          onClick={() => setIncludeHidden((prev) => !prev)}
          className={`h-6 shrink-0 rounded border px-1.5 text-[11px] transition-colors duration-150 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle motion-reduce:transition-none ${
            includeHidden
              ? "border-accent-border bg-accent-soft text-accent-fg"
              : "border-line bg-panel text-fg-subtle hover:bg-raised hover:text-fg-muted"
          }`}
        >
          .*
        </button>
        <button
          type="button"
          aria-label={t("app.files.refresh")}
          title={t("app.files.refresh")}
          onClick={refresh}
          className="h-6 shrink-0 rounded border border-line bg-panel px-1.5 text-[11px] leading-none text-fg-subtle transition-colors duration-150 hover:bg-raised hover:text-fg-muted focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle motion-reduce:transition-none"
        >
          ⟳
        </button>
      </div>

      <div className="min-h-0 flex-1 overflow-auto py-1">
        {noWorkspace ? (
          <p className="px-3 py-4 text-center text-xs text-fg-subtle">
            {t("app.files.noWorkspace")}
          </p>
        ) : error !== null ? (
          <div role="alert" className="mx-3 my-3 rounded border border-line bg-panel px-3 py-2.5">
            <p className="text-xs font-medium text-fg">{t("app.loadFailed")}</p>
            <p className="mt-1 break-words text-[11px] leading-4 text-fg-subtle">{error}</p>
            <button
              type="button"
              onClick={refresh}
              className="mt-2 rounded border border-line bg-surface px-2 py-0.5 text-[11px] text-fg-muted hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
            >
              {t("chat.retry")}
            </button>
          </div>
        ) : !rootLoaded ? (
          <p
            role="status"
            aria-label={t("app.detail.tab.files")}
            className="flex items-center justify-center px-3 py-4 text-xs text-fg-subtle"
          >
            <span className="h-3 w-3 animate-spin rounded-full border border-line-strong border-t-fg-subtle motion-reduce:animate-none" />
          </p>
        ) : rows.length === 0 ? (
          <p className="px-3 py-4 text-center text-xs text-fg-subtle">{t("app.files.emptyDir")}</p>
        ) : (
          <div>
            {rows.map(({ entry, depth }) => {
              const expanded = expandedDirs.has(entry.path);
              const loading = loadingDirs.has(entry.path);
              const displayExpanded = expanded || (filtering && entriesByDir[entry.path] !== undefined);
              return (
                <button
                  key={entry.path}
                  type="button"
                  aria-expanded={entry.isDir ? displayExpanded : undefined}
                  data-fs-path={entry.path}
                  onClick={() => handleRowClick(entry)}
                  style={{ paddingLeft: depth * 14 + 8 }}
                  className="flex h-6 w-full items-center gap-1.5 pr-2 text-left text-xs text-fg-muted transition-colors duration-150 hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-fg-subtle motion-reduce:transition-none"
                >
                  {entry.isDir ? (
                    <span
                      aria-hidden="true"
                      className="flex w-3 shrink-0 items-center justify-center text-fg-subtle"
                    >
                      {loading ? (
                        <span className="h-2.5 w-2.5 animate-spin rounded-full border border-line-strong border-t-fg-subtle motion-reduce:animate-none" />
                      ) : (
                        <span className="text-[10px] leading-none">{displayExpanded ? "▾" : "▸"}</span>
                      )}
                    </span>
                  ) : (
                    <span aria-hidden="true" className="w-3 shrink-0" />
                  )}
                  <FileIcon
                    kind={entry.isDir ? "folder" : fileIconKindForPath(entry.path)}
                    className="h-3.5 w-3.5 text-fg-subtle"
                  />
                  <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                  {!entry.isDir && entry.size !== null ? (
                    <span className="shrink-0 text-[10px] tabular-nums text-fg-subtle">
                      {formatFileSize(entry.size)}
                    </span>
                  ) : null}
                </button>
              );
            })}
          </div>
        )}
      </div>
    </section>
  );
}
