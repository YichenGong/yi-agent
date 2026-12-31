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
 * - **拖放**：内部条目搬动用 Pointer Events（`pointerdown` → window
 *   `pointermove`/`pointerup`，绝不挂 HTML5 `draggable`）；拖到树外的主会话投放区
 *   （`mainDropTargetRef`）时高亮并转为「附加到会话」回调而非搬动。外部文件从系统
 *   文件管理器拖入走窗口级拖放路由（`useDragDropTarget`），本组件**不**自己订阅
 *   `onDragDropEvent`——全局只允许一次订阅，它在 `App` 的 `DragDropProvider`。
 *   落点冲突（`already_exists`）弹确认框，其余失败给可关闭的错误横幅。
 * - **删除**：右键行弹出菜单，经确认弹窗后调 `thread/fs/delete`，本地剪枝缓存并
 *   重拉父目录。
 * - **状态**：空目录、无关联工作区、列举失败（可重试）各有明确文案。
 *
 * 只消费 `RpcCall` 与 `threadFs` 的纯封装，不碰具体传输层；所有界面文案走 i18n。
 */
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
} from "react";
import {
  deleteThreadFsEntry,
  listThreadDir,
  formatFileSize,
  importExternalFiles,
  moveThreadFsEntry,
  ThreadFsError,
} from "../../lib/threadFs";
import {
  isValidMoveTarget,
  parentDir,
  pruneEntriesCache,
  pruneExpandedDirs,
  remapEntriesCache,
  remapExpandedDirs,
  resolveDropTargetDir,
} from "../../lib/fileTreeDnd";
import { useDragDropTarget } from "../../contexts/DragDropContext";
import { Modal } from "../../ui/Modal";
import { Popover } from "../../ui/Popover";
import { formatError } from "../../lib/errorMessage";
import { useI18n } from "../../lib/i18n";
import type { RpcCall } from "../../lib/rpcCall";
import type { ThreadFsEntry } from "../../lib/protocol";
import { FileIcon, fileIconKindForPath } from "./FileIcons";

/** 记住「显示点开头的隐藏项」开关偏好的 localStorage 键。 */
const SHOW_HIDDEN_STORAGE_KEY = "yi-agent.files.showHidden";

/**
 * 读取隐藏项开关偏好：缺失、非法或存储不可用时一律退回 `true`——
 * 让 `.worktrees/`、`.yi-agent/` 等点开头的目录默认可见。
 */
function loadShowHiddenFiles(): boolean {
  try {
    const stored = localStorage.getItem(SHOW_HIDDEN_STORAGE_KEY);
    if (stored === "false") return false;
    if (stored === "true") return true;
  } catch {
    // 存储不可用（隐私模式 / 沙箱）：沿用默认值。
  }
  return true;
}

/** 持久化隐藏项开关偏好；写入失败（配额 / 存储禁用）静默忽略。 */
function saveShowHiddenFiles(value: boolean): void {
  try {
    localStorage.setItem(SHOW_HIDDEN_STORAGE_KEY, value ? "true" : "false");
  } catch {
    // 忽略写入失败，开关照常生效。
  }
}

export interface FileExplorerPaneProps {
  /** 当前会话 id；`thread/fs/list` 以它的 cwd 为根。 */
  threadId: string;
  /** 与 App 其余部分共用的 RPC 调用签名。 */
  call: RpcCall;
  /**
   * 面板当前是否可见（保活宿主在切到其他标签时传 `false`）。
   * 不可见时禁用窗口级外部拖放路由，避免隐藏的树截获拖入事件。
   */
  active?: boolean;
  /** 点文件行时触发；参数是相对线程 cwd、以 `/` 分隔的路径。 */
  onOpenFile: (path: string) => void;
  /**
   * 条目搬动成功后触发（参数都是相对线程 cwd 的路径）。
   * 上层的「文件」标签据此重映射已打开的文件标签路径。
   */
  onEntryMoved?: (fromPath: string, toPath: string) => void;
  /**
   * 当前正在查看的文件路径（相对线程 cwd）。匹配的文件行会带上
   * `data-fs-active="true"` / `aria-current="true"` 与高亮样式；目录行永不匹配。
   */
  activeFilePath?: string | null;
  /**
   * 双击文件行时触发（用于把预览标签固定为常驻标签）。经过与单击相同的拖拽
   * 点击抑制判断；目录行不触发。
   */
  onPinFile?: (path: string) => void;
  /**
   * 紧凑模式（右侧分栏里作为目录树面板时）：隐藏顶栏的根目录名 span，把宽度
   * 留给筛选框与目录项。
   */
  compact?: boolean;
  /** 条目删除成功后触发（参数是相对线程 cwd 的路径）。 */
  onEntryDeleted?: (path: string, isDir: boolean) => void;
  /** 主会话可投放区域的元素引用；内部拖拽落入其中时高亮并在松手时转为「附加到会话」。 */
  mainDropTargetRef?: RefObject<HTMLElement | null>;
  /** 内部拖拽是否正悬停于主会话投放区；只在值变化时回调。 */
  onMainSessionDragOverChange?: (active: boolean) => void;
  /** 拖到主会话投放区松手时触发；`rootPath` 是工作区绝对根路径。 */
  onDropToMainSession?: (entry: ThreadFsEntry, rootPath: string) => void;
}

/** 起手判定阈值：手抖一两像素仍是点击，不算拖拽。 */
const DRAG_THRESHOLD_PX = 4;
/** 悬停折叠目录多久自动展开。 */
const AUTO_EXPAND_MS = 600;
/** 拖拽收尾后吞掉紧随其后的那次 click 的时限（与长按的吞 click 同口径）。 */
const CLICK_SUPPRESS_MS = 400;
/** 冲突弹窗里直接列出的路径条数，其余折成「以及另外 N 项」（规格：前 5 项）。 */
const CONFLICT_PREVIEW_LIMIT = 5;
/** 右键菜单的估算尺寸，用于贴边时钳制坐标，避免菜单落出视口。 */
const CONTEXT_MENU_WIDTH = 144;
const CONTEXT_MENU_HEIGHT = 36;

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

/** 一次指针按下的起手信息；是否成拖由 window 上的位移决定。 */
interface PressOrigin {
  entry: ThreadFsEntry;
  startX: number;
  startY: number;
  pointerId: number;
}

/** 命中检测结果：指针在不在树里、落在哪一行、那个目录是否折叠着。 */
interface TreeHit {
  /** 指针是否落在树容器（含行间空白）内。 */
  inside: boolean;
  /** 命中的行路径；命中空白或树外为 `null`。 */
  hitPath: string | null;
  hitIsDir: boolean;
  /** 命中的是折叠中的目录行（`aria-expanded="false"`）。 */
  hitCollapsed: boolean;
}

/** 等待用户确认覆盖的冲突操作。 */
type PendingConflict =
  | {
      kind: "move";
      sourcePath: string;
      sourceIsDir: boolean;
      targetDir: string;
      /** 冲突目标路径（`ThreadFsError.targetPath` 归一成的单元素列表）。 */
      paths: string[];
    }
  | {
      kind: "import";
      sourcePaths: string[];
      targetDir: string;
      /** 冲突路径列表（`ThreadFsError.conflicts`）。 */
      paths: string[];
    };

const OUTSIDE_TREE: TreeHit = {
  inside: false,
  hitPath: null,
  hitIsDir: false,
  hitCollapsed: false,
};

/**
 * 把窗口坐标落到树里的某一行（或空白处）。
 *
 * 优先用 `document.elementsFromPoint`（真实 WebView 里按绘制层叠取，滚动、
 * ghost 遮挡一概天然正确）；它不存在（jsdom）或被桩掉时退回对 `[data-fs-path]`
 * 按钮做矩形扫描。两条路都只看 DOM 属性，不依赖 React 状态，故在事件回调里
 * 读到的一定是最新布局。
 */
function hitTestTreeAt(container: HTMLElement | null, x: number, y: number): TreeHit {
  if (container === null) return OUTSIDE_TREE;

  const readRow = (row: HTMLElement): TreeHit => ({
    inside: true,
    hitPath: row.getAttribute("data-fs-path"),
    hitIsDir: row.getAttribute("data-fs-is-dir") === "true",
    hitCollapsed: row.getAttribute("aria-expanded") === "false",
  });

  let stack: Element[] | null = null;
  if (typeof document.elementsFromPoint === "function") {
    try {
      stack = document.elementsFromPoint(x, y) ?? null;
    } catch {
      stack = null;
    }
  }
  if (stack !== null && stack.length > 0) {
    const withinTree = stack.some((el) => el === container || container.contains(el));
    if (!withinTree) return OUTSIDE_TREE;
    for (const el of stack) {
      const rowEl = el.closest<HTMLElement>("[data-fs-path]");
      if (rowEl !== null && container.contains(rowEl)) return readRow(rowEl);
    }
    return { ...OUTSIDE_TREE, inside: true };
  }

  const surface = container.getBoundingClientRect();
  const inSurface =
    x >= surface.left && x < surface.right && y >= surface.top && y < surface.bottom;
  if (!inSurface) return OUTSIDE_TREE;
  for (const rowEl of Array.from(container.querySelectorAll<HTMLElement>("[data-fs-path]"))) {
    const rect = rowEl.getBoundingClientRect();
    if (x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom) return readRow(rowEl);
  }
  return { ...OUTSIDE_TREE, inside: true };
}

export function FileExplorerPane({
  threadId,
  call,
  active = true,
  onOpenFile,
  onEntryMoved,
  activeFilePath = null,
  onPinFile,
  compact = false,
  onEntryDeleted,
  mainDropTargetRef,
  onMainSessionDragOverChange,
  onDropToMainSession,
}: FileExplorerPaneProps) {
  const { t } = useI18n();

  // 所有目录项按目录路径缓存；根目录用 `""`。
  const [entriesByDir, setEntriesByDir] = useState<Record<string, ThreadFsEntry[]>>({});
  const [expandedDirs, setExpandedDirs] = useState<Set<string>>(new Set());
  const [loadingDirs, setLoadingDirs] = useState<Set<string>>(new Set());
  const [filter, setFilter] = useState("");
  const [includeHidden, setIncludeHidden] = useState<boolean>(loadShowHiddenFiles);
  const [rootPath, setRootPath] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [noWorkspace, setNoWorkspace] = useState(false);
  /**
   * 每次整棵重置（`threadId` / `includeHidden` / 刷新）自增；异步响应回来时若
   * 代数已变就丢弃，避免旧线程 / 旧隐藏开关的结果污染当前树。
   */
  const generationRef = useRef(0);
  /** 正在请求的目录（`代数:路径` → 本次请求的令牌）：挡住同一目录的并发重复请求。 */
  const inFlightRef = useRef<Map<string, symbol>>(new Map());
  /**
   * 最新 `call` 放 ref：调用方常传一个每次渲染都新建的闭包，若把它放进
   * effect 依赖，父组件每次重渲染都会触发整棵缓存重置（甚至自激循环）。
   */
  const callRef = useRef(call);
  useEffect(() => {
    callRef.current = call;
  });
  /** 最新缓存表：600ms 自动展开的计时器回调要据此决定是否需要拉取。 */
  const entriesRef = useRef(entriesByDir);
  useEffect(() => {
    entriesRef.current = entriesByDir;
  });

  // ---- 拖放状态 ------------------------------------------------------------

  const treeContainerRef = useRef<HTMLDivElement | null>(null);
  /** 树里被命中的落点目录：`""` 为根，`null` 表示无效 / 树外。 */
  const dropTargetRef = useRef<string | null>(null);
  const [dropTargetDir, setDropTargetDir] = useState<string | null>(null);
  /** 悬停中的折叠目录（等 600ms 自动展开）。 */
  const [hoveredCollapsedDir, setHoveredCollapsedDir] = useState<string | null>(null);
  const [press, setPress] = useState<PressOrigin | null>(null);
  /** 越过阈值后正在拖的条目；为 null 即没有内部拖拽。 */
  const [draggingEntry, setDraggingEntry] = useState<ThreadFsEntry | null>(null);
  const [ghostPos, setGhostPos] = useState<{ x: number; y: number } | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [pendingConflict, setPendingConflict] = useState<PendingConflict | null>(null);
  const conflictTitleId = useId();
  /**
   * 拖拽收尾后吞掉紧随其后的那次 click（否则「拖回原位松手」会顺带打开文件）。
   * 按被拖条目的路径限定：只在同一条目上吞，别的行的快速点击照常生效。
   */
  const suppressClickPathRef = useRef<string | null>(null);
  const suppressTimerRef = useRef<number | null>(null);
  /** 覆盖重试在途：挡住同一 tick 里的重复点击。 */
  const overwriteInFlightRef = useRef(false);
  /** 右键菜单：条目 + 视口坐标。 */
  const [contextMenu, setContextMenu] = useState<{
    entry: ThreadFsEntry;
    x: number;
    y: number;
  } | null>(null);
  /** 待确认删除的条目。 */
  const [pendingDelete, setPendingDelete] = useState<ThreadFsEntry | null>(null);
  const [deleting, setDeleting] = useState(false);
  /** 删除请求在途：挡住同一 tick 里的重复确认。 */
  const deleteInFlightRef = useRef(false);
  /**
   * 删除生命周期令牌：`runDelete` 起手自增一次，`refresh` / 会话重置再自增一次。
   * 只有令牌仍相等的那一次删除才有资格清 `deleteInFlightRef` / `deleting`——
   * 用代数守卫做不到这一点：`refresh()` 自增代数却不让重置 effect 跑，
   * 旧删除的 `finally` 看到代数变了就永远不收尾，旗标会卡死。
   */
  const deleteRequestRef = useRef(0);
  const deleteTitleId = useId();
  const cancelDeleteRef = useRef<HTMLButtonElement | null>(null);
  /** 内部拖拽是否悬停在主会话投放区（同步 ref 供窗口事件回调读取）。 */
  const [mainDropHover, setMainDropHover] = useState(false);
  const mainDropHoverRef = useRef(false);
  /** 最新根路径与回调放 ref：窗口级拖拽监听只在起手时安装一次。 */
  const rootPathRef = useRef<string | null>(null);
  const onEntryDeletedRef = useRef(onEntryDeleted);
  const onDropToMainSessionRef = useRef(onDropToMainSession);
  const onMainSessionDragOverChangeRef = useRef(onMainSessionDragOverChange);
  const mainDropTargetPropRef = useRef(mainDropTargetRef);
  useEffect(() => {
    rootPathRef.current = rootPath;
    onEntryDeletedRef.current = onEntryDeleted;
    onDropToMainSessionRef.current = onDropToMainSession;
    onMainSessionDragOverChangeRef.current = onMainSessionDragOverChange;
    mainDropTargetPropRef.current = mainDropTargetRef;
  });

  useEffect(() => {
    return () => {
      if (suppressTimerRef.current !== null) window.clearTimeout(suppressTimerRef.current);
      // 卸载时若还悬在主会话投放区，通知上层清掉高亮。
      if (mainDropHoverRef.current) {
        mainDropHoverRef.current = false;
        onMainSessionDragOverChangeRef.current?.(false);
      }
    };
  }, []);

  const setDropTarget = useCallback((dir: string | null) => {
    dropTargetRef.current = dir;
    setDropTargetDir(dir);
  }, []);

  /** 只在值变化时通知上层（避免每次 pointermove 都回调）。 */
  const updateMainDropHover = useCallback((next: boolean) => {
    if (mainDropHoverRef.current === next) return;
    mainDropHoverRef.current = next;
    setMainDropHover(next);
    onMainSessionDragOverChangeRef.current?.(next);
  }, []);

  const clearDrag = useCallback(() => {
    setPress(null);
    setDraggingEntry(null);
    setGhostPos(null);
    setDropTarget(null);
    setHoveredCollapsedDir(null);
    updateMainDropHover(false);
  }, [setDropTarget, updateMainDropHover]);

  const clearSuppress = useCallback(() => {
    suppressClickPathRef.current = null;
    if (suppressTimerRef.current !== null) {
      window.clearTimeout(suppressTimerRef.current);
      suppressTimerRef.current = null;
    }
  }, []);

  const suppressNextClick = useCallback(
    (path: string) => {
      suppressClickPathRef.current = path;
      if (suppressTimerRef.current !== null) window.clearTimeout(suppressTimerRef.current);
      suppressTimerRef.current = window.setTimeout(() => {
        suppressTimerRef.current = null;
        suppressClickPathRef.current = null;
      }, CLICK_SUPPRESS_MS);
    },
    [],
  );

  // ---- 目录列举 ------------------------------------------------------------

  /**
   * 拉取目录条目。`force` 为真时作废该目录在途的请求并无视去重——搬动/导入
   * 完成后必须看到服务端最新结果，不能被 600ms 自动展开留下的在途请求顶掉。
   */
  const loadDir = useCallback(
    async (path: string, generation: number, force = false) => {
      const key = `${generation}:${path}`;
      if (force) {
        // 作废本代数下该目录的在途请求：它回来时令牌校验会把它丢弃。
        inFlightRef.current.delete(key);
      } else if (inFlightRef.current.has(key)) {
        return;
      }
      const token = Symbol(key);
      inFlightRef.current.set(key, token);
      setLoadingDirs((prev) => new Set(prev).add(path));
      try {
        const result = await listThreadDir(callRef.current, threadId, path, includeHidden);
        if (generationRef.current !== generation) return;
        if (inFlightRef.current.get(key) !== token) return;
        setEntriesByDir((prev) => ({ ...prev, [path]: sortEntries(result.entries) }));
        if (path === "") {
          setRootPath(result.root);
          setError(null);
          setNoWorkspace(false);
        }
      } catch (thrown) {
        if (generationRef.current !== generation) return;
        if (inFlightRef.current.get(key) !== token) return;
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
        // 只有当前令牌仍在位时才收尾：被强制刷新顶替的旧请求不得提前摘掉加载态。
        if (inFlightRef.current.get(key) === token) {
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
  // 同时清掉上一线程的冲突弹窗、错误横幅与拖拽态——否则切线程后仍停在弹窗上
  // 点「覆盖」，会把 overwrite: true 提交到新线程的工作区。
  useEffect(() => {
    const generation = beginReset();
    setExpandedDirs(new Set());
    setPendingConflict(null);
    setActionError(null);
    overwriteInFlightRef.current = false;
    setContextMenu(null);
    setPendingDelete(null);
    deleteRequestRef.current += 1;
    deleteInFlightRef.current = false;
    setDeleting(false);
    clearDrag();
    clearSuppress();
    if (!threadId) {
      setNoWorkspace(true);
      return;
    }
    void loadDir("", generation);
  }, [threadId, includeHidden, beginReset, loadDir, clearDrag, clearSuppress]);

  /**
   * 刷新：清空目录缓存，保留展开集合，重拉根目录与所有已展开目录。
   * 也用于错误态的 Retry。
   */
  const refresh = useCallback(() => {
    setContextMenu(null);
    // 刷新会作废整棵树（`beginReset` 自增代数），在途的删除结果一律丢弃；
    // 同时作废它的令牌并清掉删除旗标/弹窗，否则旧删除的 `finally` 见代数
    // 变了就不收尾，确认按钮会永远禁用、本会话后续删除静默失效。
    deleteRequestRef.current += 1;
    deleteInFlightRef.current = false;
    setDeleting(false);
    setPendingDelete(null);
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

  const ensureExpanded = useCallback((path: string) => {
    if (path === "") return;
    setExpandedDirs((prev) => (prev.has(path) ? prev : new Set(prev).add(path)));
  }, []);

  /** 展开目录；缓存里还没有它的条目就补拉一次。 */
  const expandDir = useCallback(
    (path: string) => {
      ensureExpanded(path);
      if (entriesRef.current[path] === undefined) {
        void loadDir(path, generationRef.current);
      }
    },
    [ensureExpanded, loadDir],
  );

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

  /** 悬停折叠目录满 600ms 自动展开（内部拖拽与外部拖入共用）。 */
  useEffect(() => {
    if (hoveredCollapsedDir === null) return;
    if (draggingEntry !== null && hoveredCollapsedDir === draggingEntry.path) return;
    if (expandedDirs.has(hoveredCollapsedDir)) return;
    const timer = window.setTimeout(() => {
      expandDir(hoveredCollapsedDir);
    }, AUTO_EXPAND_MS);
    return () => window.clearTimeout(timer);
  }, [hoveredCollapsedDir, draggingEntry, expandedDirs, expandDir]);

  // ---- 搬动 / 导入 ----------------------------------------------------------

  const runMove = useCallback(
    async (sourcePath: string, sourceIsDir: boolean, targetDir: string, overwrite: boolean) => {
      const generation = generationRef.current;
      setActionError(null);
      try {
        const result = await moveThreadFsEntry(
          callRef.current,
          threadId,
          sourcePath,
          targetDir,
          overwrite,
        );
        // 在途期间换了线程 / 刷新过：这次结果属于旧树，一律丢弃。
        if (generationRef.current !== generation) return;
        if (!result.moved) return;
        onEntryMoved?.(result.fromPath, result.toPath);
        if (sourceIsDir) {
          setExpandedDirs((prev) => remapExpandedDirs(prev, result.fromPath, result.toPath));
          setEntriesByDir((prev) => remapEntriesCache(prev, result.fromPath, result.toPath));
        }
        ensureExpanded(targetDir);
        // 旧父目录里还挂着被搬走的条目、落点目录少了新条目：两处都以服务端为准
        // 重拉一次（目录搬动时 `remap*` 只改了前缀，缓存里仍然没有新父目录的对位）。
        // 强制重拉：600ms 自动展开留下的在途请求不能把这次刷新去重掉。
        for (const dir of new Set<string>([parentDir(result.fromPath), targetDir])) {
          void loadDir(dir, generation, true);
        }
      } catch (thrown) {
        if (generationRef.current !== generation) return;
        const failure = ThreadFsError.from(thrown);
        if (failure.code === "already_exists") {
          // 宿主总会带 `targetPath`；缺口时按落点目录推一个，别让弹窗里出现空引号。
          const fallbackPath =
            targetDir === "" ? basenameOf(sourcePath) : `${targetDir}/${basenameOf(sourcePath)}`;
          setPendingConflict({
            kind: "move",
            sourcePath,
            sourceIsDir,
            targetDir,
            paths: [failure.targetPath ?? fallbackPath],
          });
          return;
        }
        setActionError(formatError(failure));
      }
    },
    [threadId, loadDir, onEntryMoved, ensureExpanded],
  );

  const runImport = useCallback(
    async (sourcePaths: string[], targetDir: string, overwrite: boolean) => {
      const generation = generationRef.current;
      setActionError(null);
      try {
        await importExternalFiles(callRef.current, threadId, sourcePaths, targetDir, overwrite);
        if (generationRef.current !== generation) return;
        ensureExpanded(targetDir);
        void loadDir(targetDir, generation, true);
      } catch (thrown) {
        if (generationRef.current !== generation) return;
        const failure = ThreadFsError.from(thrown);
        if (failure.code === "already_exists") {
          // 宿主批量冲突会带完整 `conflicts`；缺省时退回源文件的末段名，别让弹窗空着。
          const paths =
            failure.conflicts !== undefined && failure.conflicts.length > 0
              ? failure.conflicts
              : sourcePaths.map((path) => basenameOf(path));
          setPendingConflict({
            kind: "import",
            sourcePaths,
            targetDir,
            paths,
          });
          return;
        }
        setActionError(formatError(failure));
      }
    },
    [threadId, loadDir, ensureExpanded],
  );

  /** 删除条目：成功后本地剪枝、通知上层，并强制重拉父目录。 */
  const runDelete = useCallback(
    async (entry: ThreadFsEntry) => {
      if (deleteInFlightRef.current) return;
      deleteInFlightRef.current = true;
      setDeleting(true);
      setActionError(null);
      const request = ++deleteRequestRef.current;
      const generation = generationRef.current;
      try {
        const result = await deleteThreadFsEntry(callRef.current, threadId, entry.path);
        // 在途期间换了线程 / 刷新过：这次结果属于旧树，一律丢弃。
        if (generationRef.current !== generation) return;
        setExpandedDirs((prev) => pruneExpandedDirs(prev, result.path, result.isDir));
        setEntriesByDir((prev) => pruneEntriesCache(prev, result.path, result.isDir));
        onEntryDeletedRef.current?.(result.path, result.isDir);
        void loadDir(parentDir(result.path), generation, true);
        setPendingDelete(null);
      } catch (thrown) {
        if (generationRef.current !== generation) return;
        setActionError(formatError(thrown));
        setPendingDelete(null);
      } finally {
        // 只有令牌仍属于这一次删除才收尾：刷新 / 换会话 / 新一次删除都会让
        // 令牌前移，旧请求回来时不得清掉后来的「删除中」旗标。
        if (deleteRequestRef.current === request) {
          deleteInFlightRef.current = false;
          setDeleting(false);
        }
      }
    },
    [threadId, loadDir],
  );

  // 破坏性确认：默认焦点落在「取消」（同 ModeChip 的先例），键盘上连按 Enter
  // 不会误触永久删除。
  useEffect(() => {
    if (pendingDelete !== null) cancelDeleteRef.current?.focus();
  }, [pendingDelete]);

  /** 内部拖拽的松手回调只在起手时装一次监听，故最新 `runMove` 经 ref 取。 */
  const runMoveRef = useRef(runMove);
  const runImportRef = useRef(runImport);
  useEffect(() => {
    runMoveRef.current = runMove;
    runImportRef.current = runImport;
  });

  // ---- 内部拖拽（Pointer Events） -------------------------------------------

  const handleRowPointerDown = useCallback(
    (entry: ThreadFsEntry, event: ReactPointerEvent<HTMLButtonElement>) => {
      // 只认主键，且按住修饰键时不起手（那是选区 / 多选手势）。
      if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
        return;
      }
      // 必须挡住原生文本拖拽：行标题是可选中文本，WebKit 在「按下 + 拖动」时会先
      // 启动原生 NSDragging 会话，Tauri 装的原生处理器会把它判为「已消费」，后续
      // pointermove / pointerup 一个都不再派发到页面——拖拽永远走不到 4px 阈值。
      event.preventDefault();
      clearSuppress();
      setContextMenu(null);
      setPress({
        entry,
        startX: event.clientX,
        startY: event.clientY,
        pointerId: event.pointerId,
      });
    },
    [clearSuppress],
  );

  useEffect(() => {
    if (press === null) return;
    const { entry, startX, startY, pointerId } = press;
    let active = false;

    const onMove = (event: PointerEvent) => {
      if (event.pointerId !== pointerId) return;
      if (!active) {
        if (Math.hypot(event.clientX - startX, event.clientY - startY) < DRAG_THRESHOLD_PX) return;
        active = true;
        setDraggingEntry(entry);
      }
      setGhostPos({ x: event.clientX, y: event.clientY });
      const hit = hitTestTreeAt(treeContainerRef.current, event.clientX, event.clientY);
      if (!hit.inside) {
        // 树外：先看是否落在主会话投放区（跨区拖拽为「附加到会话」）。
        const mainEl = mainDropTargetPropRef.current?.current ?? null;
        let overMain = false;
        if (mainEl !== null) {
          const rect = mainEl.getBoundingClientRect();
          overMain =
            event.clientX >= rect.left &&
            event.clientX < rect.right &&
            event.clientY >= rect.top &&
            event.clientY < rect.bottom;
        }
        setDropTarget(null);
        setHoveredCollapsedDir(null);
        updateMainDropHover(overMain);
        return;
      }
      updateMainDropHover(false);
      const targetDir = resolveDropTargetDir(hit.hitPath, hit.hitIsDir);
      const valid = targetDir !== null && isValidMoveTarget(entry.path, entry.isDir, targetDir);
      setDropTarget(valid ? targetDir : null);
      setHoveredCollapsedDir(valid && hit.hitIsDir && hit.hitCollapsed ? hit.hitPath : null);
    };

    const onUp = (event: PointerEvent) => {
      if (event.pointerId !== pointerId) return;
      const targetDir = dropTargetRef.current;
      const mainHover = mainDropHoverRef.current;
      const root = rootPathRef.current;
      const wasActive = active;
      clearDrag();
      if (!wasActive) return;
      suppressNextClick(entry.path);
      if (mainHover && root !== null) {
        onDropToMainSessionRef.current?.(entry, root);
        return;
      }
      if (targetDir !== null) {
        void runMoveRef.current(entry.path, entry.isDir, targetDir, false);
      }
    };

    const onCancel = (event: PointerEvent) => {
      if (event.pointerId !== pointerId) return;
      if (active) suppressNextClick(entry.path);
      clearDrag();
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (active) suppressNextClick(entry.path);
      clearDrag();
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [press, clearDrag, setDropTarget, suppressNextClick, updateMainDropHover]);

  // ---- 外部拖入（窗口级路由） -----------------------------------------------

  const dragDropEnabled = active && !noWorkspace && error === null && threadId !== "";

  /** 由 CSS 坐标解出落点目录与「悬停中的折叠目录」。 */
  const resolveExternalHit = useCallback(
    (cssPos: { x: number; y: number }) => {
      const hit = hitTestTreeAt(treeContainerRef.current, cssPos.x, cssPos.y);
      if (!hit.inside) return { targetDir: null as string | null, collapsedDir: null as string | null };
      return {
        targetDir: resolveDropTargetDir(hit.hitPath, hit.hitIsDir),
        collapsedDir: hit.hitIsDir && hit.hitCollapsed ? hit.hitPath : null,
      };
    },
    [],
  );

  useDragDropTarget({
    id: "file-explorer",
    elementRef: treeContainerRef,
    enabled: dragDropEnabled,
    onHover: (cssPos) => {
      const { targetDir, collapsedDir } = resolveExternalHit(cssPos);
      setDropTarget(targetDir);
      setHoveredCollapsedDir(collapsedDir);
    },
    onLeave: () => {
      setDropTarget(null);
      setHoveredCollapsedDir(null);
    },
    onDrop: (paths, cssPos) => {
      const { targetDir } = resolveExternalHit(cssPos);
      setDropTarget(null);
      setHoveredCollapsedDir(null);
      if (paths.length === 0) return;
      // 路由只把落在容器矩形内的 drop 交过来；真到不了的话按根目录处理。
      void runImportRef.current(paths, targetDir ?? "", false);
    },
  });

  // ---- 点击 / 渲染 ----------------------------------------------------------

  const handleRowClick = useCallback(
    (entry: ThreadFsEntry) => {
      // 刚结束一次拖拽：这条被拖动行紧跟的 click 是手势的尾巴，不是「打开」。
      // 只吞被拖条目的那次 click——其它行的快速点击照常生效。
      if (suppressClickPathRef.current === entry.path) {
        clearSuppress();
        return;
      }
      if (entry.isDir) {
        toggleDir(entry.path);
      } else {
        onOpenFile(entry.path);
      }
    },
    [toggleDir, onOpenFile, clearSuppress],
  );

  const handleRowDoubleClick = useCallback(
    (entry: ThreadFsEntry) => {
      // 与单击同一口径：拖拽收尾后的那次双击是手势的尾巴，不是「固定」。
      if (suppressClickPathRef.current === entry.path) {
        clearSuppress();
        return;
      }
      if (!entry.isDir) {
        onPinFile?.(entry.path);
      }
    },
    [onPinFile, clearSuppress],
  );

  const confirmOverwrite = useCallback(() => {
    const pending = pendingConflict;
    if (pending === null || overwriteInFlightRef.current) return;
    overwriteInFlightRef.current = true;
    setPendingConflict(null);
    const task =
      pending.kind === "move"
        ? runMove(pending.sourcePath, pending.sourceIsDir, pending.targetDir, true)
        : runImport(pending.sourcePaths, pending.targetDir, true);
    void task.finally(() => {
      overwriteInFlightRef.current = false;
    });
  }, [pendingConflict, runMove, runImport]);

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
  const conflictPaths = pendingConflict?.paths ?? [];
  const conflictPreview = conflictPaths.slice(0, CONFLICT_PREVIEW_LIMIT);
  const conflictMore = conflictPaths.length - conflictPreview.length;

  return (
    <section aria-label={t("app.detail.tab.files")} className="flex min-h-0 flex-1 flex-col bg-surface">
      <div className="flex items-center gap-1.5 border-b border-line px-2.5 py-1.5">
        {!compact && (
          <span
            title={rootPath ?? undefined}
            className="min-w-0 max-w-[40%] truncate text-xs font-medium text-fg-muted"
          >
            {rootPath ? basenameOf(rootPath) : ""}
          </span>
        )}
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
          onClick={() => {
            const next = !includeHidden;
            setIncludeHidden(next);
            saveShowHiddenFiles(next);
          }}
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

      {actionError !== null ? (
        <div
          role="alert"
          data-fs-action-error="true"
          className="flex items-start gap-2 border-b border-line bg-panel px-2.5 py-1.5"
        >
          <span className="min-w-0 flex-1 break-words text-[11px] leading-4 text-fg-muted">
            {actionError}
          </span>
          <button
            type="button"
            aria-label={t("app.files.dnd.errorDismiss")}
            title={t("app.files.dnd.errorDismiss")}
            onClick={() => setActionError(null)}
            className="shrink-0 rounded px-1 text-[11px] leading-none text-fg-subtle hover:bg-raised hover:text-fg-muted focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
          >
            ✕
          </button>
        </div>
      ) : null}

      <div
        ref={treeContainerRef}
        data-fs-tree-surface="true"
        data-fs-drop-root={dropTargetDir === "" ? "true" : undefined}
        className={`min-h-0 flex-1 overflow-auto py-1 ${
          dropTargetDir === "" ? "bg-accent-soft" : ""
        } ${draggingEntry !== null ? "select-none" : ""}`}
      >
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
              const isDropTarget = entry.isDir && dropTargetDir === entry.path;
              const isDragged = draggingEntry?.path === entry.path;
              const isActiveFile = !entry.isDir && activeFilePath === entry.path;
              const isDotEntry = entry.name.startsWith(".");
              return (
                <button
                  key={entry.path}
                  type="button"
                  aria-expanded={entry.isDir ? displayExpanded : undefined}
                  aria-current={isActiveFile ? "true" : undefined}
                  data-fs-path={entry.path}
                  data-fs-is-dir={entry.isDir ? "true" : undefined}
                  data-fs-active={isActiveFile ? "true" : undefined}
                  data-fs-drop-target={isDropTarget ? "true" : undefined}
                  data-fs-dragging={isDragged ? "true" : undefined}
                  data-fs-hidden={isDotEntry ? "true" : undefined}
                  onPointerDown={(event) => handleRowPointerDown(entry, event)}
                  onClick={() => handleRowClick(entry)}
                  onDoubleClick={() => handleRowDoubleClick(entry)}
                  onContextMenu={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    setContextMenu({ entry, x: event.clientX, y: event.clientY });
                  }}
                  style={{ paddingLeft: depth * 14 + 8 }}
                  className={`flex h-6 w-full items-center gap-1.5 pr-2 text-left text-xs text-fg-muted transition-colors duration-150 hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-fg-subtle motion-reduce:transition-none ${
                    isDropTarget
                      ? "bg-accent-soft text-accent-fg"
                      : isActiveFile
                        ? "bg-accent-soft font-medium text-accent-fg"
                        : ""
                  } ${
                    isDragged
                      ? "opacity-50"
                      : isDotEntry && !isActiveFile && !isDropTarget
                        ? "opacity-75"
                        : ""
                  }`}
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

      {draggingEntry !== null && ghostPos !== null ? (
        <div
          data-fs-drag-ghost="true"
          aria-hidden="true"
          style={{ left: ghostPos.x + 12, top: ghostPos.y + 12 }}
          className={`pointer-events-none fixed z-50 flex items-center gap-1 rounded border px-1.5 py-0.5 text-[11px] shadow-lg ${
            mainDropHover
              ? "border-accent-border bg-accent-soft text-accent-fg"
              : "border-line-strong bg-panel text-fg"
          }`}
        >
          <FileIcon
            kind={draggingEntry.isDir ? "folder" : fileIconKindForPath(draggingEntry.path)}
            className="h-3 w-3 text-fg-subtle"
          />
          <span className="max-w-[12rem] truncate">{draggingEntry.name}</span>
          {mainDropHover ? (
            <span data-fs-attach-hint="true" className="shrink-0 text-[10px] text-accent-fg">
              {t("app.files.dnd.attachHint")}
            </span>
          ) : null}
        </div>
      ) : null}

      <Popover
        open={contextMenu !== null}
        onClose={() => setContextMenu(null)}
        backdropProps={{
          "data-fs-context-menu-overlay": "",
          onClick: (event) => {
            event.stopPropagation();
            setContextMenu(null);
          },
          onContextMenu: (event) => {
            // 菜单已开时右键空白/遮罩：只拦掉原生菜单，本菜单继续留在原地。
            event.preventDefault();
          },
        }}
      >
        {contextMenu !== null ? (
          <div
            role="menu"
            onClick={(event) => event.stopPropagation()}
            style={{
              left: Math.max(
                0,
                Math.min(contextMenu.x, window.innerWidth - CONTEXT_MENU_WIDTH),
              ),
              top: Math.max(
                0,
                Math.min(contextMenu.y, window.innerHeight - CONTEXT_MENU_HEIGHT),
              ),
            }}
            className="fixed z-20 min-w-32 rounded-md border border-line-strong bg-raised py-1 shadow-xl"
          >
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setContextMenu(null);
                setPendingDelete(contextMenu.entry);
              }}
              className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-trace-danger hover:bg-raised focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-fg-subtle"
            >
              {t("app.files.context.delete")}
            </button>
          </div>
        ) : null}
      </Popover>

      <Modal
        open={pendingDelete !== null}
        onClose={() => setPendingDelete(null)}
        overlayClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
        panelClassName="w-full max-w-sm rounded-xl border border-line-strong bg-surface p-4 shadow-2xl"
        labelledBy={deleteTitleId}
      >
        <h2 id={deleteTitleId} className="text-sm font-semibold text-fg">
          {t("app.files.delete.title")}
        </h2>
        <p className="mt-2 break-words text-xs leading-relaxed text-fg-muted">
          {pendingDelete !== null
            ? pendingDelete.isDir
              ? t("app.files.delete.bodyDir", { path: pendingDelete.path })
              : t("app.files.delete.bodyFile", { path: pendingDelete.path })
            : ""}
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <button
            ref={cancelDeleteRef}
            type="button"
            onClick={() => setPendingDelete(null)}
            className="rounded border border-line bg-panel px-2.5 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
          >
            {t("app.files.delete.cancel")}
          </button>
          <button
            type="button"
            disabled={deleting}
            onClick={() => {
              if (pendingDelete === null) return;
              void runDelete(pendingDelete);
            }}
            className="rounded border border-trace-danger/60 bg-trace-danger/10 px-2.5 py-1 text-xs text-trace-danger hover:bg-trace-danger/20 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle disabled:cursor-default disabled:opacity-60"
          >
            {t("app.files.delete.confirm")}
          </button>
        </div>
      </Modal>

      <Modal
        open={pendingConflict !== null}
        onClose={() => setPendingConflict(null)}
        overlayClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
        panelClassName="w-full max-w-sm rounded-xl border border-line-strong bg-surface p-4 shadow-2xl"
        labelledBy={conflictTitleId}
      >
        <h2 id={conflictTitleId} className="text-sm font-semibold text-fg">
          {t("app.files.overwrite.title")}
        </h2>
        <p className="mt-2 text-xs leading-relaxed text-fg-muted">
          {conflictPaths.length <= 1
            ? t("app.files.overwrite.bodySingle", { path: conflictPaths[0] ?? "" })
            : t("app.files.overwrite.bodyMultiple", { count: conflictPaths.length })}
        </p>
        {conflictPaths.length > 1 ? (
          <ul className="mt-2 space-y-0.5 text-[11px] text-fg-subtle">
            {conflictPreview.map((path) => (
              <li key={path} className="truncate font-mono">
                {path}
              </li>
            ))}
            {conflictMore > 0 ? (
              <li>{t("app.files.overwrite.more", { count: conflictMore })}</li>
            ) : null}
          </ul>
        ) : null}
        <div className="mt-4 flex justify-end gap-2">
          <button
            type="button"
            onClick={() => setPendingConflict(null)}
            className="rounded border border-line bg-panel px-2.5 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
          >
            {t("app.files.overwrite.cancel")}
          </button>
          <button
            type="button"
            onClick={confirmOverwrite}
            className="rounded border border-accent-border bg-accent-soft px-2.5 py-1 text-xs text-accent-fg hover:bg-raised focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
          >
            {t("app.files.overwrite.confirm")}
          </button>
        </div>
      </Modal>
    </section>
  );
}
