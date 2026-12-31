import { useEffect, useRef, useState, type ReactNode } from "react";

import { useI18n } from "../lib/i18n";
import { formatError } from "../lib/errorMessage";
import { Modal } from "../ui/Modal";

/**
 * 远端目录浏览弹窗（可折叠树形选择器 + 行内新建文件夹）。
 *
 * 为什么需要它：远端槽位上的「打开项目」不能调本机文件对话框——那个弹窗列的是
 * **这台机器**的目录，选出来的绝对路径在 SSH 那台机器上根本不存在。所以远端
 * 一律由服务端 `fs/listDir` / `fs/createDir` 操作，这里只做浏览、新建与确认；
 * 「哪条连接」由宿主注入（`client`），组件不碰全局。
 *
 * 契约（`CONTRACTS.md`）：
 * - `fs/listDir` 请求 `{ path?: string, includeHidden?: boolean }`，省略/空串/`~` = `$HOME`；
 *   回应 `{ path, parent, entries: [{ name, path, isDir }] }`，目录在前、服务端已排序。
 * - `fs/createDir` 请求 `{ parent: string, name: string }`；
 *   回应 `{ name, path, isDir: true }`；旧版远端没有此方法会回 JSON-RPC `-32601`。
 *
 * 交互：
 * - 树根默认加载 `$HOME`，只展示 `isDir === true` 的条目，根默认选中。
 * - 左侧箭头 `▸` / `▾` 只切换展开/收起；首次展开懒加载直接子目录，收起不重拉；
 *   空子目录展开后显示淡化「空目录」提示行。
 * - 单击目录行直接选中；双击切换展开/收起（不再需要双击进入才能选）。
 * - 「新建文件夹」在当前选中目录（缺省树根）下方渲染行内输入框（Enter 提交、
 *   Escape 取消）；成功后展开父目录、刷新其子目录、选中并滚动到新目录。
 *
 * 三条硬规则：
 * 1. **迟到响应一律丢弃**：切树根 / 切隐藏开关 / 关闭重开 / 换连接都会递增
 *    `generationRef`，过期响应不得落进新状态。
 * 2. **错误只内联**：列目录、建目录、确认失败都画在弹窗里，绝不往外抛——它是
 *    附属弹窗，抛出去会变成一条没人 catch 的 rejection。
 * 3. **未连接时给一句话**，不是崩：远端刚断开时弹窗可能还开着。
 */

/** 只要求 `request` 的接缝，便于测试注入假客户端。 */
export interface RemoteDirClient {
  request<T = unknown>(method: string, params?: unknown): Promise<T>;
}

export interface RemoteDirEntry {
  name: string;
  path: string;
  isDir: boolean;
}

/** `fs/listDir` 的回应形状（契约原文）。 */
export interface RemoteDirListing {
  path: string;
  parent: string | null;
  entries: RemoteDirEntry[];
}

export interface RemoteDirPickerProps {
  open: boolean;
  /** 当前环境名，显示在标题下，避免用户忘了自己正在哪台机器上选目录。 */
  serverLabel: string;
  /** 活动槽位的 RPC 客户端；`null` = 未连接（内联提示，不崩）。 */
  client: RemoteDirClient | null;
  /** 确认选择：宿主负责 `workspace/add` 并刷新列表。失败会内联显示。 */
  onSelect: (path: string) => Promise<void>;
  onClose: () => void;
}

/** 只保留目录条目（过滤普通文件），并防御服务端返回的非数组/脏条目。 */
function dirsOnly(entries: unknown): RemoteDirEntry[] {
  if (!Array.isArray(entries)) return [];
  return entries.filter(
    (e): e is RemoteDirEntry =>
      e !== null &&
      typeof e === "object" &&
      (e as RemoteDirEntry).isDir === true &&
      typeof (e as RemoteDirEntry).path === "string" &&
      typeof (e as RemoteDirEntry).name === "string",
  );
}

/** 只保留 `keep` 里的键，用于失效缓存（无变化时返回原对象，避免多余重渲染）。 */
function pruneRecord<T>(prev: Record<string, T>, keep: Set<string>): Record<string, T> {
  let changed = false;
  const next: Record<string, T> = {};
  for (const [key, value] of Object.entries(prev)) {
    if (keep.has(key)) next[key] = value;
    else changed = true;
  }
  return changed ? next : prev;
}

/** 目标目录位于树根之下时，返回从树根到其父目录的各级祖先路径。 */
function ancestorPaths(rootPath: string | null, target: string): string[] {
  if (rootPath === null || target === rootPath) return [];
  const prefix = rootPath.endsWith("/") ? rootPath : `${rootPath}/`;
  if (!target.startsWith(prefix)) return [];
  const parts = target.slice(prefix.length).split("/").filter(Boolean);
  const result: string[] = [];
  let current = rootPath;
  for (const part of parts.slice(0, -1)) {
    current = `${current.replace(/\/+$/, "")}/${part}`;
    result.push(current);
  }
  return result;
}

/** JSON-RPC「方法不存在」`-32601`（旧版远端没有 `fs/createDir`）。 */
function isMethodNotFound(error: unknown): boolean {
  if (error !== null && typeof error === "object") {
    const record = error as { code?: unknown; rpcCode?: unknown; message?: unknown };
    if (record.code === -32601 || record.rpcCode === -32601) return true;
    if (
      typeof record.message === "string" &&
      (record.message.includes("-32601") || /method not found/i.test(record.message))
    ) {
      return true;
    }
  }
  const message = formatError(error);
  return message.includes("-32601") || /method not found/i.test(message);
}

export function RemoteDirPicker({
  open,
  serverLabel,
  client,
  onSelect,
  onClose,
}: RemoteDirPickerProps) {
  const { t } = useI18n();

  const [rootPath, setRootPath] = useState<string | null>(null);
  const [rootParent, setRootParent] = useState<string | null>(null);
  const [expandedDirs, setExpandedDirs] = useState<Set<string>>(() => new Set());
  const [childrenByDir, setChildrenByDir] = useState<Record<string, RemoteDirEntry[]>>({});
  const [loadingDirs, setLoadingDirs] = useState<Set<string>>(() => new Set());
  const [errorByDir, setErrorByDir] = useState<Record<string, string>>({});
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [includeHidden, setIncludeHidden] = useState(false);
  const [pathInput, setPathInput] = useState("");
  const [rootLoading, setRootLoading] = useState(false);
  const [rootError, setRootError] = useState<string | null>(null);

  const [creatingIn, setCreatingIn] = useState<string | null>(null);
  const [newFolderName, setNewFolderName] = useState("");
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  // 确认按钮在途：防连点把同一个目录 `workspace/add` 两次。
  const [confirming, setConfirming] = useState(false);
  const [selectError, setSelectError] = useState<string | null>(null);

  // 世代号：只有**当前世代**发出的请求有资格落盘（见文件头第 1 条）。
  const generationRef = useRef(0);
  // 目录行 DOM 引用：新建成功后滚动到新目录。
  const rowRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  // 仅对「新建成功」后的选中项做滚动，普通单击不打扰滚动位置。
  const pendingScrollRef = useRef<string | null>(null);

  /** 读树根。`rawPath` 省略/空 = `$HOME`（契约允许空请求）。 */
  const fetchRoot = async (rawPath: string | undefined, hidden: boolean) => {
    if (client === null) return;
    const gen = (generationRef.current += 1);
    setRootError(null);
    setSelectError(null);
    setRootLoading(true);
    // 换树根后旧目录的加载/确认/新建状态都不再适用：不清掉的话，旧请求
    // 因世代过期不再回收状态，会让按钮永久禁用。
    setLoadingDirs(new Set());
    setConfirming(false);
    setCreating(false);
    setCreatingIn(null);
    setNewFolderName("");
    setCreateError(null);
    try {
      const params: { path?: string; includeHidden: boolean } = {
        includeHidden: hidden,
      };
      if (rawPath !== undefined && rawPath !== "") params.path = rawPath;
      const res = await client.request<RemoteDirListing>("fs/listDir", params);
      if (gen !== generationRef.current) return;
      const resolved =
        typeof res?.path === "string" && res.path !== "" ? res.path : (rawPath ?? "");
      const dirs = dirsOnly(res?.entries);
      setRootPath(resolved);
      setRootParent(typeof res?.parent === "string" ? res.parent : null);
      setChildrenByDir({ [resolved]: dirs });
      setExpandedDirs(new Set());
      setLoadingDirs(new Set());
      setErrorByDir({});
      setSelectedPath(resolved);
      setPathInput(resolved);
      setCreatingIn(null);
      setNewFolderName("");
      setCreating(false);
      setCreateError(null);
    } catch (e) {
      if (gen !== generationRef.current) return;
      setRootError(formatError(e));
    } finally {
      if (gen === generationRef.current) setRootLoading(false);
    }
  };

  /** 读某个子目录并写入缓存；`gen` 是发起时的世代号。 */
  const fetchDirInto = async (path: string, hidden: boolean, gen: number) => {
    if (client === null) return;
    setLoadingDirs((prev) => {
      if (prev.has(path)) return prev;
      const next = new Set(prev);
      next.add(path);
      return next;
    });
    setErrorByDir((prev) => {
      if (!(path in prev)) return prev;
      const next = { ...prev };
      delete next[path];
      return next;
    });
    try {
      const res = await client.request<RemoteDirListing>("fs/listDir", {
        path,
        includeHidden: hidden,
      });
      if (gen !== generationRef.current) return;
      const dirs = dirsOnly(res?.entries);
      setChildrenByDir((prev) => ({ ...prev, [path]: dirs }));
    } catch (e) {
      if (gen !== generationRef.current) return;
      setErrorByDir((prev) => ({ ...prev, [path]: formatError(e) }));
    } finally {
      if (gen === generationRef.current) {
        setLoadingDirs((prev) => {
          if (!prev.has(path)) return prev;
          const next = new Set(prev);
          next.delete(path);
          return next;
        });
      }
    }
  };

  // 每次打开（以及换连接）都从干净状态开始重读 `$HOME`：上一次的路径/勾选/
  // 展开/错误留在新一轮里会让人以为「刚打开就已经在某个子目录」。
  useEffect(() => {
    // 让在途请求作废：关掉再打开后，旧响应不得落进新会话。
    generationRef.current += 1;
    setRootPath(null);
    setRootParent(null);
    setExpandedDirs(new Set());
    setChildrenByDir({});
    setLoadingDirs(new Set());
    setErrorByDir({});
    setSelectedPath(null);
    setIncludeHidden(false);
    setPathInput("");
    setRootLoading(false);
    setRootError(null);
    setCreatingIn(null);
    setNewFolderName("");
    setCreating(false);
    setCreateError(null);
    setConfirming(false);
    setSelectError(null);
    rowRefs.current.clear();
    pendingScrollRef.current = null;
    if (!open || client === null) return;
    void fetchRoot(undefined, false);
    // `fetchRoot` 每轮渲染都是新函数，但这里只在「打开 / 换了连接」时重读；
    // 把 `fetchRoot` 放进依赖会变成每次渲染都重发一次 `fs/listDir`。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, client]);

  // 新建成功后，新目录行渲染出来的那一帧滚动到可见位置（jsdom 可能没有
  // `scrollIntoView`，所以先判断类型再调用）。
  useEffect(() => {
    if (selectedPath === null) return;
    if (pendingScrollRef.current !== selectedPath) return;
    pendingScrollRef.current = null;
    const el = rowRefs.current.get(selectedPath);
    if (el && typeof el.scrollIntoView === "function") {
      el.scrollIntoView({ block: "nearest" });
    }
  }, [selectedPath, childrenByDir]);

  const toggleHidden = (next: boolean) => {
    setIncludeHidden(next);
    if (client === null) return;
    if (rootPath === null) {
      void fetchRoot(undefined, next);
      return;
    }
    const gen = (generationRef.current += 1);
    setRootError(null);
    setRootLoading(true);
    setLoadingDirs(new Set());
    setConfirming(false);
    setCreating(false);
    const rootToReload = rootPath;
    const expanded = Array.from(expandedDirs);
    // 失效「不在重读集合里」的目录缓存：折叠目录里缓存的子列表是旧
    // `includeHidden` 下的结果，留着会让再次展开直接复用旧缓存、永不重拉。
    const keepDirs = new Set([rootToReload, ...expanded]);
    setChildrenByDir((prev) => pruneRecord(prev, keepDirs));
    setErrorByDir((prev) => pruneRecord(prev, keepDirs));

    // 重读树根（保持当前树根，而不是回到 $HOME）。
    void (async () => {
      try {
        const res = await client.request<RemoteDirListing>("fs/listDir", {
          path: rootToReload,
          includeHidden: next,
        });
        if (gen !== generationRef.current) return;
        const resolved =
          typeof res?.path === "string" && res.path !== "" ? res.path : rootToReload;
        const dirs = dirsOnly(res?.entries);
        setRootPath(resolved);
        setRootParent(typeof res?.parent === "string" ? res.parent : null);
        setPathInput(resolved);
        setChildrenByDir((prev) => {
          const nextChildren: Record<string, RemoteDirEntry[]> = {
            ...prev,
            [rootToReload]: dirs,
          };
          if (resolved !== rootToReload) nextChildren[resolved] = dirs;
          return nextChildren;
        });
        if (resolved !== rootToReload) {
          setExpandedDirs((prev) => {
            if (!prev.has(rootToReload)) return prev;
            const nextExpanded = new Set(prev);
            nextExpanded.delete(rootToReload);
            nextExpanded.add(resolved);
            return nextExpanded;
          });
          setSelectedPath((prev) => (prev === rootToReload ? resolved : prev));
        }
      } catch (e) {
        if (gen !== generationRef.current) return;
        setRootError(formatError(e));
      } finally {
        if (gen === generationRef.current) setRootLoading(false);
      }
    })();

    // 重读所有已展开目录，保持展开状态不变。
    for (const dirPath of expanded) {
      if (dirPath === rootToReload) continue;
      void fetchDirInto(dirPath, next, gen);
    }
  };

  const jump = () => {
    const next = pathInput.trim();
    // 空串 / `~` = `$HOME`（契约）。重新读入当前的「显示隐藏项」状态。
    void fetchRoot(next === "" || next === "~" ? undefined : next, includeHidden);
  };

  const goUp = () => {
    if (rootParent === null || client === null) return;
    void fetchRoot(rootParent, includeHidden);
  };

  const toggleExpand = (path: string) => {
    if (expandedDirs.has(path)) {
      // 收起不重拉：保留已缓存的子目录，再次展开直接复用。
      setExpandedDirs((prev) => {
        const next = new Set(prev);
        next.delete(path);
        return next;
      });
      return;
    }
    setExpandedDirs((prev) => {
      const next = new Set(prev);
      next.add(path);
      return next;
    });
    // 首次展开懒加载；之前失败过的（无缓存）再次展开时重试。
    if (
      client !== null &&
      childrenByDir[path] === undefined &&
      !loadingDirs.has(path)
    ) {
      void fetchDirInto(path, includeHidden, generationRef.current);
    }
  };

  const expandWithAncestors = (path: string) => {
    setExpandedDirs((prev) => {
      let next: Set<string> | null = null;
      for (const p of [...ancestorPaths(rootPath, path), path]) {
        if (prev.has(p)) continue;
        next ??= new Set(prev);
        next.add(p);
      }
      return next ?? prev;
    });
  };

  const startCreating = () => {
    const target = selectedPath ?? rootPath;
    if (target === null || client === null) return;
    setCreatingIn(target);
    setNewFolderName("");
    setCreateError(null);
    expandWithAncestors(target);
    if (
      target !== rootPath &&
      childrenByDir[target] === undefined &&
      !loadingDirs.has(target)
    ) {
      void fetchDirInto(target, includeHidden, generationRef.current);
    }
  };

  const cancelCreate = () => {
    if (creating) return;
    setCreatingIn(null);
    setNewFolderName("");
    setCreateError(null);
  };

  const submitCreate = async (parentPath: string) => {
    if (client === null || creating) return;
    const name = newFolderName.trim();
    if (name === "") return;
    const gen = generationRef.current;
    setCreating(true);
    setCreateError(null);
    try {
      const created = await client.request<RemoteDirEntry>("fs/createDir", {
        parent: parentPath,
        name,
      });
      if (gen !== generationRef.current) return;
      const createdPath =
        typeof created?.path === "string" && created.path !== ""
          ? created.path
          : `${parentPath.replace(/\/+$/, "")}/${name}`;
      expandWithAncestors(parentPath);
      // 刷新父目录子列表，让新目录从服务端结果出现。
      try {
        const res = await client.request<RemoteDirListing>("fs/listDir", {
          path: parentPath,
          includeHidden,
        });
        if (gen !== generationRef.current) return;
        const dirs = dirsOnly(res?.entries);
        setChildrenByDir((prev) => ({ ...prev, [parentPath]: dirs }));
      } catch (e) {
        if (gen !== generationRef.current) return;
        setErrorByDir((prev) => ({ ...prev, [parentPath]: formatError(e) }));
      }
      if (gen !== generationRef.current) return;
      pendingScrollRef.current = createdPath;
      setSelectedPath(createdPath);
      setCreatingIn(null);
      setNewFolderName("");
      setCreateError(null);
    } catch (e) {
      if (gen !== generationRef.current) return;
      if (isMethodNotFound(e)) {
        setCreateError(t("remote.createUnsupported"));
      } else {
        setCreateError(t("remote.createFailed", { reason: formatError(e) }));
      }
    } finally {
      // 世代变化时状态已由 bump 方重置；这里只在仍是当前世代时回收。
      if (gen === generationRef.current) setCreating(false);
    }
  };

  const confirm = async () => {
    const target = selectedPath ?? rootPath;
    if (confirming || target === null || client === null) return;
    const gen = generationRef.current;
    setConfirming(true);
    setSelectError(null);
    try {
      await onSelect(target);
      if (gen === generationRef.current) onClose();
    } catch (e) {
      // 宿主拒绝（权限、目录不可用）要留在弹窗里：关掉它用户就看不到原因了。
      if (gen === generationRef.current) setSelectError(formatError(e));
    } finally {
      if (gen === generationRef.current) setConfirming(false);
    }
  };

  const renderCreateRow = (parentPath: string, depth: number): ReactNode => (
    <div
      key={`create-${parentPath}`}
      style={{ paddingLeft: depth * 16 + 8 }}
      className="flex flex-col gap-1 py-1 pr-2"
    >
      <div className="flex items-center gap-1.5">
        <input
          aria-label={t("remote.newFolderName")}
          value={newFolderName}
          autoFocus
          spellCheck={false}
          disabled={creating}
          onChange={(e) => setNewFolderName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              e.stopPropagation();
              void submitCreate(parentPath);
            } else if (e.key === "Escape") {
              e.preventDefault();
              // 阻止冒泡到 Modal 的全局 Escape 监听：这里只取消新建，不关弹窗。
              e.stopPropagation();
              cancelCreate();
            }
          }}
          className="min-w-0 flex-1 rounded border border-line bg-surface px-1.5 py-0.5 text-xs text-fg outline-none focus:border-fg-subtle disabled:opacity-50"
        />
        <button
          type="button"
          onClick={() => void submitCreate(parentPath)}
          disabled={creating || newFolderName.trim() === ""}
          className="shrink-0 rounded border border-line-strong bg-raised px-2 py-0.5 text-[11px] font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-50"
        >
          {creating ? t("remote.creating") : t("remote.createFolder")}
        </button>
        <button
          type="button"
          aria-label={t("remote.cancelCreate")}
          onClick={cancelCreate}
          disabled={creating}
          className="shrink-0 rounded border border-line px-2 py-0.5 text-[11px] text-fg-muted hover:text-fg disabled:cursor-default disabled:opacity-50"
        >
          {t("common.cancel")}
        </button>
      </div>
      {createError !== null && (
        <p role="alert" className="break-all text-xs text-red-400">
          {createError}
        </p>
      )}
    </div>
  );

  const renderNodes = (parentPath: string, depth: number): ReactNode[] => {
    const nodes: ReactNode[] = [];
    for (const entry of childrenByDir[parentPath] ?? []) {
      const expanded = expandedDirs.has(entry.path);
      const selected = selectedPath === entry.path;
      const loading = loadingDirs.has(entry.path);
      const error = errorByDir[entry.path];
      nodes.push(
        <div
          key={entry.path}
          role="treeitem"
          aria-label={entry.name}
          aria-expanded={expanded}
          aria-selected={selected}
          tabIndex={0}
          ref={(el) => {
            if (el) rowRefs.current.set(entry.path, el);
            else rowRefs.current.delete(entry.path);
          }}
          onClick={() => setSelectedPath(entry.path)}
          onDoubleClick={() => toggleExpand(entry.path)}
          onKeyDown={(e) => {
            // 子元素（chevron 按钮）的按键事件会冒泡上来；不忽略会吞掉按钮的
            // 默认键盘激活（Enter/Space）。
            if (e.target !== e.currentTarget) return;
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              setSelectedPath(entry.path);
            } else if (e.key === "ArrowRight" && !expanded) {
              e.preventDefault();
              toggleExpand(entry.path);
            } else if (e.key === "ArrowLeft" && expanded) {
              e.preventDefault();
              toggleExpand(entry.path);
            }
          }}
          style={{ paddingLeft: depth * 16 + 8 }}
          className={
            selected
              ? "flex cursor-default select-none items-center gap-1.5 rounded bg-raised py-1 pr-2 text-xs text-fg"
              : "flex cursor-default select-none items-center gap-1.5 rounded py-1 pr-2 text-xs text-fg-muted hover:bg-raised"
          }
        >
          <button
            type="button"
            aria-label={`${expanded ? t("remote.collapse") : t("remote.expand")} ${entry.name}`}
            onClick={(e) => {
              e.stopPropagation();
              toggleExpand(entry.path);
            }}
            onDoubleClick={(e) => e.stopPropagation()}
            className="flex h-4 w-4 shrink-0 items-center justify-center rounded text-[10px] leading-none text-fg-subtle hover:bg-raised hover:text-fg"
          >
            {expanded ? "▾" : "▸"}
          </button>
          <span className="truncate">{entry.name}</span>
          {loading && (
            <span className="ml-auto shrink-0 text-[10px] text-fg-subtle">
              {t("remote.loading")}
            </span>
          )}
        </div>,
      );

      if (error !== undefined) {
        nodes.push(
          <p
            key={`error-${entry.path}`}
            role="alert"
            style={{ paddingLeft: (depth + 1) * 16 + 8 }}
            className="break-all py-1 pr-2 text-xs text-red-400"
          >
            {error}
          </p>,
        );
      }

      if (expanded) {
        const kids = childrenByDir[entry.path];
        if (kids === undefined) {
          if (loading) {
            nodes.push(
              <div
                key={`loading-${entry.path}`}
                style={{ paddingLeft: (depth + 1) * 16 + 8 }}
                className="py-1 pr-2 text-xs italic text-fg-subtle opacity-60"
              >
                {t("remote.loading")}
              </div>,
            );
          }
          if (creatingIn === entry.path) {
            nodes.push(renderCreateRow(entry.path, depth + 1));
          }
        } else if (kids.length === 0) {
          nodes.push(
            <div
              key={`empty-${entry.path}`}
              style={{ paddingLeft: (depth + 1) * 16 + 8 }}
              className="py-1 pr-2 text-xs italic text-fg-subtle opacity-60"
            >
              {t("remote.emptySubdir")}
            </div>,
          );
          if (creatingIn === entry.path) {
            nodes.push(renderCreateRow(entry.path, depth + 1));
          }
        } else {
          nodes.push(...renderNodes(entry.path, depth + 1));
        }
      }
    }
    if (creatingIn === parentPath) {
      nodes.push(renderCreateRow(parentPath, depth));
    }
    return nodes;
  };

  const selectedTarget = selectedPath ?? rootPath;

  return (
    <Modal
      open={open}
      onClose={onClose}
      overlayClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
      panelClassName="flex max-h-[80vh] w-full max-w-[36rem] flex-col rounded-xl border border-line-strong bg-panel text-fg shadow-xl"
      ariaLabel={t("remote.dialogAria")}
    >
      <header className="flex shrink-0 items-center justify-between gap-2 border-b border-line px-4 py-3">
        <div className="min-w-0">
          <h2 className="text-sm font-semibold text-fg">{t("remote.title")}</h2>
          <p className="truncate text-xs text-fg-subtle">{serverLabel}</p>
        </div>
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={onClose}
          className="shrink-0 rounded px-2 py-0.5 text-base leading-none text-fg-muted hover:bg-raised hover:text-fg"
        >
          ×
        </button>
      </header>

      <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-2">
        <button
          type="button"
          onClick={goUp}
          disabled={rootParent === null || rootLoading || client === null}
          className="shrink-0 rounded-md border border-line px-2.5 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg disabled:cursor-default disabled:opacity-50"
        >
          {t("remote.parent")}
        </button>
        <input
          aria-label={t("remote.path")}
          value={pathInput}
          spellCheck={false}
          disabled={client === null}
          onChange={(e) => setPathInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            e.preventDefault();
            jump();
          }}
          className="min-w-0 flex-1 rounded border border-line bg-surface px-2 py-1 font-mono text-xs text-fg outline-none focus:border-fg-subtle disabled:opacity-50"
        />
      </div>

      <div className="flex shrink-0 items-center justify-between gap-2 px-4 py-2 text-xs text-fg-muted">
        <label className="flex items-center gap-1.5">
          <input
            type="checkbox"
            checked={includeHidden}
            disabled={client === null}
            onChange={(e) => toggleHidden(e.target.checked)}
          />
          {t("remote.showHidden")}
        </label>
        <div className="flex items-center gap-2">
          {(rootLoading || loadingDirs.size > 0) && (
            <span className="text-fg-subtle">{t("remote.loading")}</span>
          )}
          <button
            type="button"
            onClick={startCreating}
            disabled={client === null || rootPath === null}
            className="shrink-0 rounded-md border border-line px-2.5 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg disabled:cursor-default disabled:opacity-50"
          >
            {t("remote.newFolder")}
          </button>
        </div>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-1">
        {client === null ? (
          <p className="px-2 py-3 text-xs text-fg-subtle">{t("remote.notConnected")}</p>
        ) : (
          <>
            {rootError !== null && (
              <p role="alert" className="break-all px-2 py-2 text-xs text-red-400">
                {rootError}
              </p>
            )}
            {rootPath !== null && (
              <div role="tree" aria-label={t("remote.title")} className="flex flex-col">
                {renderNodes(rootPath, 0)}
                {(childrenByDir[rootPath]?.length ?? 0) === 0 &&
                  creatingIn !== rootPath &&
                  !rootLoading && (
                    <div
                      style={{ paddingLeft: 8 }}
                      className="py-1 pr-2 text-xs italic text-fg-subtle opacity-60"
                    >
                      {t("remote.emptySubdir")}
                    </div>
                  )}
              </div>
            )}
            {rootPath === null && rootLoading && (
              <p className="px-2 py-3 text-xs text-fg-subtle">{t("remote.loading")}</p>
            )}
          </>
        )}
      </div>

      <footer className="flex shrink-0 flex-col gap-2 border-t border-line px-4 py-3">
        {selectError !== null && (
          <p role="alert" className="break-all text-xs text-red-400">
            {selectError}
          </p>
        )}
        <div className="flex items-center justify-between gap-2">
          <span className="min-w-0 truncate font-mono text-[11px] text-fg-subtle">
            {selectedTarget ?? t("remote.notLoaded")}
          </span>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-md border border-line px-3 py-1.5 text-xs text-fg-muted hover:text-fg"
            >
              {t("common.cancel")}
            </button>
            <button
              type="button"
              onClick={() => void confirm()}
              disabled={selectedTarget === null || confirming || client === null}
              className="rounded-md border border-line-strong bg-raised px-3 py-1.5 text-xs font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-50"
            >
              {t("remote.select")}
            </button>
          </div>
        </div>
      </footer>
    </Modal>
  );
}
