/**
 * 右侧的会话详情栏：浏览器式工作区（多标签 + 新建标签页启动器）。
 *
 * 它与**左侧会话侧栏同级**（都是主体行的独立列），而不是聊天区下方的一块内容。
 * 标签条里每个标签有自己的图标、标题与关闭按钮；`+` 打开一个新的启动器标签。
 *
 * 标签状态由 `useWorkspaceTabs` 持有（按会话隔离），本组件只负责渲染与交互：
 * - `new_tab` → `WorkspaceNewTab` 启动器；
 * - `files` → `FileExplorerPane`，只要「文件」标签存在就保持挂载（非当前标签 `hidden`），
 *   展开目录、过滤词、隐藏开关、目录缓存与滚动位置在切换标签时不丢；关掉标签才卸载，
 *   换会话由 `files-${threadId}` key 重建；
 * - `file` → `FileTabView`，**所有已打开的文件标签保持挂载**（非当前标签 `hidden`），
 *   草稿、冲突状态与命令式保存回调在切换标签时都不丢；
 * - `subagents` / `processes` / `inference` → 既有对应视图；
 * - `preview` → `LivePreviewPanel`，只在预览标签存在时挂载并保活，关掉标签才卸载。
 * - `side_chat` → `SideChatPanel`，同理在 `side_chat` 标签存在时挂载并保活；
 *   打开/关闭该标签分别回调 `onOpenSideChat` / `onCloseSideChat` 管理旁支会话；
 *   旁支在跑时标签内显示运行点。
 *
 * 关闭 dirty 文件标签前先把它切到当前标签，再弹内联确认条（保存并关闭 / 放弃修改 /
 * 取消）：「保存并关闭」先 `await` 该标签注册的保存回调，只有返回 `true` 才真正
 * 关标签；保存失败时的冲突/错误横幅始终显示在用户眼前，而不是藏在 hidden 面板里。
 *
 * 宽度可拖拽调整，持久化在 `lib/panelWidth.ts`（与左侧栏同一套约定）。
 * 左缘的拖拽手柄只在桌面端出现：手机端它是抽屉，宽度由媒体查询定。
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { SubagentTrace } from "./SubagentTrace";
import { SubagentRail } from "./SubagentRail";
import { ProcessRail } from "./ProcessRail";
import { ProcessDetail } from "./ProcessDetail";
import { SubagentStatusIcon } from "./SubagentStatusIcon";
import { ProcessStatusIcon } from "./ProcessStatusIcon";
import type { SubagentRow } from "../lib/subagents";
import { activeProcessCount, aggregateProcessStatus } from "../lib/processes";
import type { ProcessInfo, ThreadFsEntry } from "../lib/protocol";
import {
  clampPanelWidth,
  loadPanelWidth,
  publishPanelDesiredWidth,
  savePanelWidth,
} from "../lib/panelWidth";
import {
  clampFileTreeWidth,
  loadFileTreeWidth,
  saveFileTreeWidth,
} from "../lib/fileTreeWidth";
import type { ComponentProps, RefObject } from "react";
import { useI18n, type MessageKey, type TranslateFn } from "../lib/i18n";
import { InferencePanel } from "./InferencePanel";
import type { ThreadTelemetrySnapshot } from "../lib/inferenceTelemetry";
import { LivePreviewPanel, type LivePreviewPanelProps } from "./LivePreviewPanel";
import { SideChatPanel, type SideChatPanelProps } from "./SideChatPanel";
import { WorkspaceNewTab } from "./WorkspaceNewTab";
import { FileExplorerPane } from "./files/FileExplorerPane";
import { FileTabView, type FileSaveHandler } from "./files/FileTabView";
import { TabIcon } from "./files/FileIcons";
import type { RpcCall } from "../lib/rpcCall";
import type {
  SingletonTabKind,
  UseWorkspaceTabsResult,
  WorkspaceTab,
} from "../hooks/useWorkspaceTabs";

/**
 * 实时预览台的演示加宽（px）。
 *
 * 预览画面需要比 360px 的日常栏宽更大的画布才看得出布局：只放大**展示宽度**，
 * 绝不写进 `savePanelWidth`，切走预览标签或退出演示即还原。
 */
const DEMO_PREVIEW_WIDTH = 640;

/**
 * 分栏文件工作区（左文件内容 + 右常驻目录树）的自动加宽宽度（px）。
 *
 * 与预览演示同一口径：只放大**展示宽度**，绝不写进 `savePanelWidth`；收起目录树、
 * 切走文件标签或用户主动拖拽面板左缘后即还原。
 */
const SPLIT_FILE_PANEL_WIDTH = 640;

/** 低于这个面板宽度（或手机端）时，目录树改为抽屉覆盖，不硬挤左右双栏。 */
const SPLIT_MIN_PANEL_WIDTH = 480;

/** 分栏时左侧文件内容区至少保留的宽度（px），目录树宽度按它钳制。 */
const MIN_FILE_CONTENT_WIDTH = 240;

/** 视口安全上限：临时扩宽也不许把聊天区挤到不可用。 */
const VIEWPORT_SAFETY_RATIO = 0.6;
const VIEWPORT_SAFETY_MIN = 320;

/**
 * 宽度受视口约束：最多占视口宽度的 `VIEWPORT_SAFETY_RATIO`，且下限为
 * `VIEWPORT_SAFETY_MIN`（否则极窄窗口下栏会缩到不可读）。视口宽度不可知
 * （SSR / 测试未定义）时原样返回，让桌面默认宽度生效。
 *
 * 普通拖拽宽度与预览演示加宽都走这一层：窄窗口里持久化的旧宽度也不能把
 * 聊天区挤没。
 */
function viewportSafeWidth(desired: number, viewportWidth: number): number {
  if (!Number.isFinite(viewportWidth) || viewportWidth <= 0) return desired;
  const cap = Math.max(
    VIEWPORT_SAFETY_MIN,
    Math.floor(viewportWidth * VIEWPORT_SAFETY_RATIO),
  );
  // 下限 320 是为了可读，但窗口本身窄于 320 时它会把栏顶出视口；此时以视口
  // 为硬上限，宁可挤也不溢出。
  return Math.min(desired, cap, viewportWidth);
}

/** 标签标题的 i18n 键：启动器与所有单例标签共用 `app.detail.tab.*`。 */
const TAB_LABEL_KEYS: Record<SingletonTabKind | "new_tab", MessageKey> = {
  new_tab: "app.detail.tab.newTab",
  files: "app.detail.tab.files",
  subagents: "app.detail.tab.subagents",
  processes: "app.detail.tab.processes",
  inference: "app.detail.tab.inference",
  preview: "app.detail.tab.preview",
  side_chat: "app.detail.tab.sideChat",
};

function tabLabel(tab: WorkspaceTab, t: TranslateFn): string {
  if (tab.kind === "file") return tab.title;
  return t(TAB_LABEL_KEYS[tab.kind]);
}

const TAB_BASE_CLASS =
  "flex min-w-0 items-center gap-[3px] whitespace-nowrap border-b-2 px-1.5 py-2 text-xs transition-colors focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle";

const TAB_CLOSE_CLASS =
  "shrink-0 rounded px-0.5 py-2 text-[10px] leading-none text-fg-subtle transition-colors hover:text-fg-muted focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle";

const UNSAVED_BUTTON_CLASS =
  "rounded px-1.5 py-0.5 text-fg-muted transition-colors hover:bg-raised hover:text-fg disabled:cursor-not-allowed disabled:opacity-40 motion-reduce:transition-none";

type FileWorkspaceTab = Extract<WorkspaceTab, { kind: "file" }>;

/**
 * 文件标签的保活宿主：每个打开的文件标签各挂一份，切走只加 `hidden`。
 *
 * 单独抽出来是为了让 `registerSaveHandler` / `onDirtyChange` 按 `tab.id` 稳定：
 * `FileTabView` 的注册 effect 依赖回调身份，父级每次重渲染都换新闭包会让它反复
 * 注销/注册保存回调。
 */
function FileTabPane({
  tab,
  active,
  threadId,
  workspaceRoot,
  call,
  registerSaveHandler,
  setDirty,
  fileTreeOpen,
  onToggleFileTree,
}: {
  tab: FileWorkspaceTab;
  active: boolean;
  threadId: string;
  workspaceRoot?: string;
  call: RpcCall;
  registerSaveHandler: (tabId: string, handler: FileSaveHandler | null) => void;
  setDirty: (tabId: string, dirty: boolean) => void;
  fileTreeOpen: boolean;
  onToggleFileTree: () => void;
}) {
  const register = useCallback(
    (handler: FileSaveHandler | null) => registerSaveHandler(tab.id, handler),
    [registerSaveHandler, tab.id],
  );
  const onDirtyChange = useCallback(
    (dirty: boolean) => setDirty(tab.id, dirty),
    [setDirty, tab.id],
  );
  return (
    <div
      data-file-pane={tab.id}
      className={active ? "flex min-h-0 flex-1 flex-col" : "hidden"}
    >
      <FileTabView
        threadId={threadId}
        path={tab.path}
        workspaceRoot={workspaceRoot}
        call={call}
        onDirtyChange={onDirtyChange}
        registerSaveHandler={register}
        fileTreeOpen={fileTreeOpen}
        onToggleFileTree={onToggleFileTree}
        reloadNonce={tab.reloadNonce}
        jumpLine={tab.jumpLine}
      />
    </div>
  );
}

export function ThreadDetailPanel({
  workspaceTabs,
  threadId,
  workspaceRoot,
  call,
  onClose,
  railRows,
  activeCount,
  selectedTaskId,
  onOpenTask,
  traceProps,
  processProps,
  isMobile,
  effectiveWidth: effectiveWidthProp,
  inferenceTelemetryEnabled = false,
  inferenceProps,
  livePreviewEnabled = false,
  previewProps,
  sideChatEnabled = false,
  sideChatProps,
  onOpenSideChat,
  onCloseSideChat,
  mainDropTargetRef,
  onMainSessionDragOverChange,
  onDropToMainSession,
}: {
  workspaceTabs: UseWorkspaceTabsResult;
  /** 当前会话 id（`thread/fs/*` 以它的 cwd 为根）。 */
  threadId: string;
  /** 线程工作区根（绝对路径）；传给文件标签的兜底卡片。 */
  workspaceRoot?: string | null;
  /** 与 App 其余部分共用的 RPC 调用签名。 */
  call: RpcCall;
  onClose: () => void;
  /** 本会话的子 agent 卡片列表。 */
  railRows: SubagentRow[];
  /**
   * 这批行里还在跑的数量，由 `App` 算好传进来。
   *
   * **不要**在这里重新过滤：状态栏入口显示的是同一个数，两处各自算一遍就必然
   * 有机会分叉（入口曾在旁支视图里硬置 0，于是同一批子 agent 在入口写「N」、
   * 在标签栏写「active/N」）。计数只有一个来源，判据在 `activeSubagentCount`。
   */
  activeCount: number;
  /** 正在下钻的任务；为 null 时「子 agent」标签显示卡片列表。 */
  selectedTaskId: string | null;
  onOpenTask: (taskId: string) => void;
  /** 选中任务时的轨迹详情 props；`selectedTaskId` 为 null 时该位为 null。 */
  traceProps: ComponentProps<typeof SubagentTrace> | null;
  /** 「后台进程」Tab 的全部 props；列表/详情二选一由 `selectedProcessId` 决定。 */
  processProps: {
    processes: ProcessInfo[];
    selectedProcessId: string | null;
    onOpenProcess: (processId: string) => void;
    onCloseProcess: () => void;
    output: { stdout: string; stderr: string; truncated: boolean } | null;
    onKill: () => Promise<void>;
  };
  /** 手机端不渲染拖拽手柄（那里宽度由媒体查询定）。 */
  isMobile: boolean;
  /**
   * 三栏共享预算算出的当前展示宽度（px）。桌面端优先于自动加宽与视口安全上限，
   * 只影响展示，绝不写入 `savePanelWidth`。缺省时走原有的本地计算。
   */
  effectiveWidth?: number;
  /**
   * 推理遥测偏好 `inference_telemetry_enabled`（设置 → 特色功能）。为假时启动器
   * 不渲染「推理速度」卡片，侧栏与改动前逐像素一致。
   */
  inferenceTelemetryEnabled?: boolean;
  /** 「推理速度」标签的面板 props；缺省时该标签渲染空态而不是崩掉。 */
  inferenceProps?: {
    snapshot: ThreadTelemetrySnapshot;
  };
  /**
   * 实时预览实验开关（`live_preview`）。为假时启动器不渲染「实时演播台」卡片，
   * 侧栏与改动前逐像素一致。
   */
  livePreviewEnabled?: boolean;
  /**
   * 「实时演播台」标签的面板 props。
   *
   * `threadId` 只用作 key：换会话时必须**卸载** iframe（否则旧会话的画面会连着
   * 旧 dev server 继续活着），而同会话内切标签只隐藏、不卸载（保活）。
   */
  previewProps?: LivePreviewPanelProps & { threadId: string };
  /**
   * 侧边聊天实验开关。为假时启动器不渲染「侧边聊天」卡片。
   */
  sideChatEnabled?: boolean;
  /**
   * 「侧边聊天」标签的面板 props（`active` 由本组件按当前标签决定，故省略）。
   *
   * 换会话时必须卸载旧旁支面板（`ThreadDetailPanel` 自身 `threadId` prop 作为
   * 保活宿主的 `key`）；同会话内切标签只隐藏保活。
   */
  sideChatProps?: Omit<SideChatPanelProps, "active">;
  /** 从启动器打开 `side_chat` 标签时回调（宿主据此发起 side/open）。 */
  onOpenSideChat?: () => void;
  /** 关闭 `side_chat` 标签时回调（宿主据此收掉旁支会话）。 */
  onCloseSideChat?: () => void;
  /** 主会话可投放区域的元素引用；侧栏文件树拖入其中时高亮并松手转为附件。 */
  mainDropTargetRef?: RefObject<HTMLElement | null>;
  /** 文件树拖拽悬停主会话投放区时回调（用于联动输入框高亮）。 */
  onMainSessionDragOverChange?: (active: boolean) => void;
  /** 文件树条目拖到主会话投放区松手时回调；`rootPath` 是工作区绝对根路径。 */
  onDropToMainSession?: (entry: ThreadFsEntry, rootPath: string) => void;
}) {
  const { t } = useI18n();
  const {
    tabs,
    activeTab,
    openNewTab,
    openSingletonTab,
    openFileTab,
    pinFileTab,
    activateTab,
    closeTab,
  } = workspaceTabs;

  const [width, setWidth] = useState(loadPanelWidth);
  const [dragging, setDragging] = useState(false);
  const [viewportWidth, setViewportWidth] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth : 0,
  );
  const widthRef = useRef(width);
  const cleanupDrag = useRef<(() => void) | null>(null);

  // 分栏文件工作区：右侧目录树开关与宽度（持久化在 lib/fileTreeWidth.ts）。
  // 桌面端默认展开；手机端默认收起，避免一打开文件就被抽屉挡住内容。
  const [treeOpen, setTreeOpen] = useState(() => !isMobile);
  const [treeWidth, setTreeWidth] = useState(loadFileTreeWidth);
  const treeWidthRef = useRef(treeWidth);
  const cleanupTreeDrag = useRef<(() => void) | null>(null);
  /** 用户是否在分栏状态下主动拖过面板左缘；离开分栏态即重置。 */
  const [splitManualWidth, setSplitManualWidth] = useState(false);
  const toggleFileTree = useCallback(() => setTreeOpen((v) => !v), []);

  // 未保存关闭确认：pendingClose 是等待用户决定的 dirty 文件标签 id。
  const [pendingClose, setPendingClose] = useState<string | null>(null);
  const [savingClose, setSavingClose] = useState(false);
  const savingCloseRef = useRef(false);
  /** 每个文件标签挂载时注册的命令式保存回调（按 tab.id 索引）。 */
  const saveHandlersRef = useRef<Map<string, FileSaveHandler>>(new Map());

  const registerSaveHandler = useCallback(
    (tabId: string, handler: FileSaveHandler | null) => {
      if (handler) {
        saveHandlersRef.current.set(tabId, handler);
      } else {
        saveHandlersRef.current.delete(tabId);
      }
    },
    [],
  );

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onResize = () => setViewportWidth(window.innerWidth);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // 待确认的标签被关掉、不再是文件或不再 dirty 时，确认条自动收起。
  useEffect(() => {
    if (pendingClose === null) return;
    const tab = tabs.find((candidate) => candidate.id === pendingClose);
    if (!tab || tab.kind !== "file" || !tab.dirty) {
      setPendingClose(null);
    }
  }, [pendingClose, tabs]);

  const previewDemoActive =
    !isMobile && activeTab.kind === "preview" && previewProps?.state.demoWide === true;

  const activeKind = activeTab.kind;

  // 分栏文件工作区（桌面端 + 文件标签 + 目录树展开 + 用户未主动拖过面板）自动加宽。
  const fileSplitWideActive =
    !isMobile && activeKind === "file" && treeOpen && !splitManualWidth;

  // 向三栏共享预算广播本栏的期望宽度（含预览演示 / 分栏自动加宽）：只广播，
  // 绝不落盘；预算再据此决定本栏与侧栏的最终展示宽度。
  const desiredWidth = previewDemoActive
    ? Math.max(width, DEMO_PREVIEW_WIDTH)
    : fileSplitWideActive
      ? Math.max(width, SPLIT_FILE_PANEL_WIDTH)
      : width;
  useEffect(() => {
    publishPanelDesiredWidth(desiredWidth);
  }, [desiredWidth]);

  const autoWideWidth = previewDemoActive
    ? viewportSafeWidth(Math.max(width, DEMO_PREVIEW_WIDTH), viewportWidth)
    : fileSplitWideActive
      ? viewportSafeWidth(Math.max(width, SPLIT_FILE_PANEL_WIDTH), viewportWidth)
      : null;
  // 桌面端三栏预算下发的展示宽度优先于本地计算；手机端仍走原路径。
  const effectiveWidth =
    effectiveWidthProp !== undefined && !isMobile
      ? effectiveWidthProp
      : (autoWideWidth ?? viewportSafeWidth(width, viewportWidth));

  // 不在分栏态（切走文件标签 / 收起目录树 / 手机端）时，重置手动宽度覆盖。
  useEffect(() => {
    if (!(activeKind === "file" && treeOpen)) {
      setSplitManualWidth(false);
    }
  }, [activeKind, treeOpen]);

  // 窄屏 / 手机端用抽屉覆盖，不硬挤左右双栏。
  const isDrawerMode = isMobile || effectiveWidth < SPLIT_MIN_PANEL_WIDTH;
  // 打开文件后是否落在抽屉模式：从 `files` 标签点开文件时，面板还没进入分栏
  // （`effectiveWidth` 还是用户自己的 360px），但文件标签激活 + 目录树展开会立刻
  // 自动加宽到 `SPLIT_FILE_PANEL_WIDTH`。这里按「打开后」的宽度判定，否则桌面端
  // 默认 360px 下点文件永远会被当成抽屉而把目录树收掉。文件标签激活后它与
  // `isDrawerMode` 等价。
  //
  // 桌面端父级始终会下发预算宽度（`effectiveWidthProp`），但 `files` 标签下它只是
  // 用户当前期望宽度（如 360），并不代表打开文件后的宽度；只有「已处于自动加宽态」
  // 或「预算确实把当前宽度压得比本地计算更窄」时才用它，否则仍按打开后的投影宽度
  // 判定，避免宽屏默认 360px 下点文件被误判为抽屉而收起目录树。
  const budgetClampingWidth =
    effectiveWidthProp !== undefined &&
    !isMobile &&
    effectiveWidthProp < viewportSafeWidth(width, viewportWidth);
  const splitWidthIfTreeOpen =
    effectiveWidthProp !== undefined &&
    !isMobile &&
    (fileSplitWideActive || previewDemoActive || budgetClampingWidth)
      ? effectiveWidthProp
      : splitManualWidth
        ? viewportSafeWidth(width, viewportWidth)
        : viewportSafeWidth(Math.max(width, SPLIT_FILE_PANEL_WIDTH), viewportWidth);
  const drawerModeWhenTreeOpen =
    isMobile || splitWidthIfTreeOpen < SPLIT_MIN_PANEL_WIDTH;
  // 目录树渲染宽度：保证左侧文件内容区至少 `MIN_FILE_CONTENT_WIDTH`。
  const clampedTreeWidth = Math.min(
    treeWidth,
    Math.max(160, effectiveWidth - MIN_FILE_CONTENT_WIDTH),
  );

  // 手柄在左缘，往左拖是变宽：故位移取反。其余（清理、body 样式、blur 兜底）
  // 与 `ThreadSidebar` 的右缘手柄逐条对齐，避免两处行为漂移。
  const onHandleDown = (e: React.MouseEvent) => {
    e.preventDefault();
    cleanupDrag.current?.();
    const startX = e.clientX;
    const startWidth = effectiveWidth;
    let exitedDemo = false;
    let enteredManualSplit = false;
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;

    const onMove = (ev: MouseEvent) => {
      const delta = ev.clientX - startX;
      if (delta === 0) return;
      if (!exitedDemo && previewDemoActive) {
        exitedDemo = true;
        previewProps?.state.toggleDemoWide();
      }
      if (!enteredManualSplit && fileSplitWideActive) {
        enteredManualSplit = true;
        setSplitManualWidth(true);
      }
      const next = clampPanelWidth(startWidth - delta);
      widthRef.current = next;
      setWidth(next);
    };

    const cleanup = () => {
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      window.removeEventListener("blur", onBlur);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      setDragging(false);
      cleanupDrag.current = null;
    };

    const onUp = () => {
      cleanup();
      savePanelWidth(widthRef.current);
    };

    const onBlur = () => {
      cleanup();
      savePanelWidth(widthRef.current);
    };

    setDragging(true);
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
    window.addEventListener("blur", onBlur);
    cleanupDrag.current = cleanup;
  };

  useEffect(() => () => cleanupDrag.current?.(), []);

  // 目录树垂直分隔条（内容区与右置目录树之间）：往左拖目录树变宽，位移取反。
  // 复用面板拖拽的 `dragging` 遮罩，避免 iframe / PDF 抢走 mousemove。
  const onTreeHandleDown = (e: React.MouseEvent) => {
    e.preventDefault();
    cleanupTreeDrag.current?.();
    const startX = e.clientX;
    const startWidth = clampedTreeWidth;
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;

    const onMove = (ev: MouseEvent) => {
      const delta = ev.clientX - startX;
      if (delta === 0) return;
      const next = clampFileTreeWidth(startWidth - delta);
      treeWidthRef.current = next;
      setTreeWidth(next);
    };

    const cleanup = () => {
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      window.removeEventListener("blur", onBlur);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      setDragging(false);
      cleanupTreeDrag.current = null;
    };

    const onUp = () => {
      cleanup();
      saveFileTreeWidth(treeWidthRef.current);
    };

    const onBlur = () => {
      cleanup();
      saveFileTreeWidth(treeWidthRef.current);
    };

    setDragging(true);
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
    window.addEventListener("blur", onBlur);
    cleanupTreeDrag.current = cleanup;
  };

  useEffect(() => () => cleanupTreeDrag.current?.(), []);

  // 标签一律不换行（单行）。焦点环自带 `outline-offset-[-2px]`：`overflow-x-auto`
  // 让标签条成了滚动容器，会裁掉画在 border box 之外的默认焦点环；负偏移等于
  // 环宽（2px）时整圈都落在 border box 之内。与 `SubagentRail` 同一套约定。
  const tabClass = (active: boolean) =>
    `${TAB_BASE_CLASS} ${
      active
        ? "border-accent-solid font-medium text-accent-fg"
        : "border-transparent text-fg-muted hover:text-fg"
    }`;

  const activeProcesses = activeProcessCount(processProps.processes);
  const processStatus = aggregateProcessStatus(processProps.processes);

  const pendingTab = pendingClose
    ? tabs.find(
        (tab): tab is FileWorkspaceTab =>
          tab.id === pendingClose && tab.kind === "file" && tab.dirty === true,
      )
    : undefined;

  const requestClose = (tab: WorkspaceTab) => {
    if (tab.kind === "file" && tab.dirty) {
      // 非当前标签也必须先激活：之后「保存并关闭」若失败（冲突 / 写盘报错），
      // 错误横幅渲染在 FileTabView 里，hidden 面板会让用户看不到失败原因。
      activateTab(tab.id);
      setPendingClose(tab.id);
      return;
    }
    closeTab(tab.id);
    if (tab.kind === "side_chat") {
      onCloseSideChat?.();
    }
  };

  const discardAndClose = (tabId: string) => {
    closeTab(tabId);
    setPendingClose((current) => (current === tabId ? null : current));
  };

  const saveAndClose = async (tabId: string) => {
    if (savingCloseRef.current) return;
    const handler = saveHandlersRef.current.get(tabId);
    if (!handler) return;
    savingCloseRef.current = true;
    setSavingClose(true);
    try {
      const saved = await handler();
      if (saved) {
        closeTab(tabId);
        setPendingClose((current) => (current === tabId ? null : current));
      }
    } catch {
      // 保存回调本应自行把错误转成 `false`；万一抛出也绝不关掉有草稿的标签。
    } finally {
      savingCloseRef.current = false;
      setSavingClose(false);
    }
  };

  const fileTabs = tabs.filter((tab): tab is FileWorkspaceTab => tab.kind === "file");
  const filesTabOpen = tabs.some((tab) => tab.kind === "files");
  const previewTabOpen = tabs.some((tab) => tab.kind === "preview");
  const showPreviewHost = livePreviewEnabled && previewProps !== undefined && previewTabOpen;
  const sideChatTabOpen = tabs.some((tab) => tab.kind === "side_chat");
  const showSideChatHost =
    sideChatEnabled && sideChatProps !== undefined && sideChatTabOpen;

  // 统一文件工作区：只要有 `files` 或任一 `file` 标签，就挂载唯一一个目录树实例。
  const hasFileWorkspace = filesTabOpen || fileTabs.length > 0;
  const activeFileTab = activeTab.kind === "file" ? activeTab : null;
  const fileWorkspaceActive = activeKind === "files" || activeKind === "file";
  // 目录树可见（也是拖放路由门控）：`files` 标签全屏展示，`file` 标签看开关。
  const treeVisible = activeKind === "files" || (activeKind === "file" && treeOpen);

  // 单击 = 预览标签；双击（或编辑 dirty）= 固定标签。抽屉模式下选完自动收起。
  const handleOpenFile = (path: string) => {
    openFileTab(path, { preview: true });
    if (drawerModeWhenTreeOpen) setTreeOpen(false);
  };
  const handlePinFile = (path: string) => {
    openFileTab(path, { preview: false });
    if (drawerModeWhenTreeOpen) setTreeOpen(false);
  };

  // 单一目录树容器：`files` 占满全宽、`file` 分栏右置、收起时 `hidden` 保活、
  // 抽屉模式下绝对定位覆盖在内容区之上。
  const treeHostClass = !fileWorkspaceActive
    ? "hidden"
    : activeKind === "files"
      ? "flex min-h-0 flex-1 flex-col"
      : !treeOpen
        ? "hidden"
        : !isDrawerMode
          ? "flex min-h-0 shrink-0 flex-col border-l border-line"
          : "absolute inset-y-0 right-0 z-20 flex w-[min(260px,85%)] flex-col border-l border-line bg-surface shadow-xl";
  const treeHostStyle =
    activeKind === "file" && treeOpen && !isDrawerMode
      ? { width: clampedTreeWidth }
      : undefined;

  return (
    <aside
      aria-label={t("app.aria.detailPanel")}
      className="relative flex min-h-0 shrink-0 flex-col border-l border-line bg-surface"
      style={isMobile ? undefined : { width: effectiveWidth }}
    >
      {/* 拖拽手柄：贴左缘，只在桌面端出现（与左侧栏右缘手柄同一形态）。 */}
      {!isMobile && (
        <div
          role="separator"
          aria-label={t("app.detail.resizeAria")}
          aria-orientation="vertical"
          onMouseDown={onHandleDown}
          className="absolute inset-y-0 left-0 z-30 w-1.5 cursor-col-resize hover:bg-raised/50"
        />
      )}

      <div className="flex items-center gap-1 border-b border-line px-2.5">
        {/*
          标签条自己横向滚动：标签一多、计数变长或文件名太长时宁可横滑，也不让
          标题折行/被切掉。滚动容器需要 `min-w-0` 才能收缩。
        */}
        <div
          role="tablist"
          className="flex min-w-0 items-center gap-0.5 overflow-x-auto [scrollbar-width:none]"
        >
          {tabs.map((tab) => {
            const active = tab.id === activeTab.id;
            const isPreview = tab.kind === "file" && Boolean(tab.preview);
            return (
              <div
                key={tab.id}
                data-workspace-tab={tab.id}
                data-tab-kind={tab.kind}
                className="inline-flex shrink-0 items-center"
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={active}
                  data-tab-preview={isPreview ? "true" : undefined}
                  title={tab.kind === "file" ? tab.path : undefined}
                  className={tabClass(active)}
                  onClick={() => activateTab(tab.id)}
                  onDoubleClick={
                    isPreview ? () => pinFileTab(tab.id) : undefined
                  }
                >
                  <TabIcon
                    kind={tab.kind}
                    path={tab.kind === "file" ? tab.path : undefined}
                    className="h-3.5 w-3.5 shrink-0"
                  />
                  <span
                    className={`max-w-[160px] truncate ${isPreview ? "italic" : ""}`}
                  >
                    {tabLabel(tab, t)}
                  </span>
                  {tab.kind === "subagents" ? (
                    activeCount > 0 ? (
                      <>
                        <SubagentStatusIcon state="running" size="sm" />
                        <span className="tabular-nums">
                          {activeCount}/{railRows.length}
                        </span>
                      </>
                    ) : railRows.length > 0 ? (
                      <span className="tabular-nums"> {railRows.length}</span>
                    ) : null
                  ) : null}
                  {tab.kind === "processes" ? (
                    activeProcesses > 0 ? (
                      <>
                        <ProcessStatusIcon status={processStatus} size="sm" />
                        <span className="tabular-nums">
                          {activeProcesses}/{processProps.processes.length}
                        </span>
                      </>
                    ) : processProps.processes.length > 0 ? (
                      <span className="tabular-nums"> {processProps.processes.length}</span>
                    ) : null
                  ) : null}
                  {tab.kind === "file" && tab.dirty ? (
                    <span
                      data-dirty-dot=""
                      aria-hidden="true"
                      className="size-1.5 shrink-0 rounded-full bg-accent-solid"
                    />
                  ) : null}
                  {tab.kind === "side_chat" && sideChatProps?.side?.running ? (
                    <span
                      data-side-running-dot=""
                      aria-hidden="true"
                      className="size-1.5 shrink-0 animate-pulse rounded-full bg-accent-solid"
                    />
                  ) : null}
                </button>
                <button
                  type="button"
                  aria-label={t("app.workspace.tab.close")}
                  data-tab-close={tab.id}
                  className={TAB_CLOSE_CLASS}
                  onClick={() => requestClose(tab)}
                >
                  <span aria-hidden="true">✕</span>
                </button>
              </div>
            );
          })}
        </div>
        {/*
          `+` 紧跟在标签条之后：标签少时贴着标签，标签多时标签条先收缩/横滑。
        */}
        <button
          type="button"
          aria-label={t("app.workspace.tab.add")}
          onClick={openNewTab}
          className="shrink-0 rounded px-1 py-1.5 text-xs leading-none text-fg-subtle transition-colors hover:bg-raised hover:text-fg-muted focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle motion-reduce:transition-none"
        >
          <span aria-hidden="true">+</span>
        </button>
        <button
          type="button"
          aria-label={t("app.detail.close")}
          className="ml-auto shrink-0 rounded px-1 py-1.5 text-xs leading-none text-fg-subtle hover:text-fg-muted focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-fg-subtle"
          onClick={onClose}
        >
          <span aria-hidden="true">✕</span>
        </button>
      </div>

      {pendingTab && (
        <div
          role="alert"
          data-unsaved-close=""
          className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line bg-raised px-3 py-1.5 text-xs text-fg-muted"
        >
          <span className="min-w-0 flex-1">
            {t("app.files.unsaved.prompt", { name: pendingTab.title })}
          </span>
          <button
            type="button"
            className={UNSAVED_BUTTON_CLASS}
            disabled={savingClose}
            onClick={() => void saveAndClose(pendingTab.id)}
          >
            {t("app.files.unsaved.save")}
          </button>
          <button
            type="button"
            className={UNSAVED_BUTTON_CLASS}
            disabled={savingClose}
            onClick={() => discardAndClose(pendingTab.id)}
          >
            {t("app.files.unsaved.discard")}
          </button>
          <button
            type="button"
            className={UNSAVED_BUTTON_CLASS}
            disabled={savingClose}
            onClick={() => setPendingClose(null)}
          >
            {t("app.files.unsaved.cancel")}
          </button>
        </div>
      )}

      <div className="relative flex min-h-0 flex-1 flex-col">
        {dragging && (
          <div
            data-testid="detail-panel-drag-shield"
            aria-hidden="true"
            className="absolute inset-0 z-20 cursor-col-resize"
          />
        )}

        {/*
          实时预览的**保活宿主**：只有当预览标签存在且开关开着、props 在时才挂载。
          切到别的标签加 `hidden`（画面与进度保活）；关闭预览标签、开关变假、
          props 消失都得卸载；换会话由 `key={previewProps.threadId}` 重建整棵子树。
        */}
        {showPreviewHost ? (
          <div
            key={previewProps.threadId}
            className={activeKind === "preview" ? "flex min-h-0 flex-1 flex-col" : "hidden"}
          >
            <LivePreviewPanel {...previewProps} />
          </div>
        ) : null}

        {/*
          侧边聊天的**保活宿主**：只要 `side_chat` 标签存在且开关开着、props 在时
          挂载；切到别的标签加 `hidden`（旁支正文、草稿不丢），关闭标签才卸载，
          换会话由 `key={`side-chat-${threadId}`}` 重建整棵子树。
        */}
        {showSideChatHost ? (
          <div
            key={`side-chat-${threadId}`}
            data-side-chat-pane-host=""
            className={activeKind === "side_chat" ? "flex min-h-0 flex-1 flex-col" : "hidden"}
          >
            <SideChatPanel {...sideChatProps} active={activeKind === "side_chat"} />
          </div>
        ) : null}

        {/*
          统一文件工作区宿主：左侧是全部保活的文件标签（当前激活的显示，其余
          `hidden`），右侧是唯一一个目录树实例 `FileExplorerPane`（`key=
          "files-${threadId}"`）。`files` 标签在尚未打开文件时占满全宽；点开文件
          后标签原地转为 `file`，目录树留在右侧分栏（桌面宽屏）或抽屉（窄屏/手机）。
          切到非文件工作区标签时整块加 `hidden` 保活：展开目录、过滤词、隐藏开关、
          目录缓存、滚动位置与文件草稿都不丢。换会话由 key 重建。
        */}
        {hasFileWorkspace ? (
          <div
            data-file-workspace-host=""
            className={
              fileWorkspaceActive ? "relative flex min-h-0 flex-1 flex-row" : "hidden"
            }
          >
            {/* 左侧文件内容区：`files` 标签激活时整列隐藏（目录树占满全宽）。 */}
            <div
              data-file-workspace-content=""
              className={
                activeKind === "file"
                  ? "flex min-h-0 min-w-0 flex-1 flex-col"
                  : "hidden"
              }
            >
              {fileTabs.map((tab) => (
                <FileTabPane
                  key={tab.id}
                  tab={tab}
                  active={tab.id === activeTab.id}
                  threadId={threadId}
                  workspaceRoot={workspaceRoot ?? undefined}
                  call={call}
                  registerSaveHandler={registerSaveHandler}
                  setDirty={workspaceTabs.setFileTabDirty}
                  fileTreeOpen={treeOpen}
                  onToggleFileTree={toggleFileTree}
                />
              ))}
            </div>

            {/* 桌面宽屏分栏的垂直分隔条（拖动调整右侧目录树宽度）。 */}
            {activeKind === "file" && treeOpen && !isDrawerMode ? (
              <div
                role="separator"
                aria-orientation="vertical"
                aria-label={t("app.files.resizeTreeAria")}
                onMouseDown={onTreeHandleDown}
                className="w-1.5 shrink-0 cursor-col-resize bg-transparent hover:bg-raised/50"
              />
            ) : null}

            {/* 抽屉模式的半透明遮罩：点击关闭目录树。 */}
            {activeKind === "file" && treeOpen && isDrawerMode ? (
              <div
                data-file-tree-backdrop=""
                className="absolute inset-0 z-10 bg-black/25"
                onClick={() => setTreeOpen(false)}
              />
            ) : null}

            {/*
              唯一的目录树实例（`files` 与所有 `file` 标签共用）：切走/收起只加
              `hidden` 保活，关闭最后一个文件工作区标签才卸载。
            */}
            <div
              key={`files-${threadId}`}
              data-files-pane-host=""
              data-file-tree-drawer={
                activeKind === "file" && treeOpen && isDrawerMode ? "true" : undefined
              }
              className={treeHostClass}
              style={treeHostStyle}
            >
              <FileExplorerPane
                threadId={threadId}
                call={call}
                active={treeVisible}
                activeFilePath={activeFileTab?.path ?? null}
                compact={activeKind === "file"}
                onOpenFile={handleOpenFile}
                onPinFile={handlePinFile}
                onEntryMoved={(fromPath, toPath) =>
                  workspaceTabs.remapFileTabPaths(threadId, fromPath, toPath)
                }
                onEntryDeleted={(path, isDir) =>
                  workspaceTabs.closeFileTabsByPath(threadId, path, isDir)
                }
                mainDropTargetRef={mainDropTargetRef}
                onMainSessionDragOverChange={onMainSessionDragOverChange}
                onDropToMainSession={onDropToMainSession}
              />
            </div>
          </div>
        ) : null}

        {activeKind === "new_tab" ? (
          <WorkspaceNewTab
            onSelect={(kind) => {
              openSingletonTab(kind);
              if (kind === "files") setTreeOpen(true);
              if (kind === "side_chat") onOpenSideChat?.();
            }}
            showSideChat={sideChatEnabled}
            showInference={inferenceTelemetryEnabled}
            showPreview={livePreviewEnabled}
            activeSubagentCount={activeCount}
            activeProcessCount={activeProcesses}
          />
        ) : activeKind === "subagents" ? (
          selectedTaskId && traceProps ? (
            /*
              退回列表的路只有 `SubagentTrace` 的面包屑（`‹ 全部` → `onBack`，在
              `App` 里本就绑到 `leaveSubagentTask`）。这里再画一个「← 返回子 agent
              列表」就是同一个动作的第二个入口，只会让人犹豫点哪个。
            */
            <SubagentTrace {...traceProps} />
          ) : (
            <SubagentRail
              rows={railRows}
              onOpen={onOpenTask}
              selectedTaskId={selectedTaskId}
              embedded
            />
          )
        ) : activeKind === "inference" ? (
          // `inferenceProps` 缺省只可能出现在「开关开着但宿主还没组好快照」的
          // 一瞬：渲染空态比让面板去读一个伪造的快照更诚实。
          inferenceProps ? (
            <InferencePanel {...inferenceProps} />
          ) : null
        ) : activeKind === "processes" ? (
          processProps.selectedProcessId &&
          processProps.processes.some((p) => p.process_id === processProps.selectedProcessId) ? (
            <ProcessDetail
              info={
                processProps.processes.find(
                  (p) => p.process_id === processProps.selectedProcessId,
                )!
              }
              output={processProps.output}
              onClose={processProps.onCloseProcess}
              onKill={processProps.onKill}
            />
          ) : (
            <ProcessRail
              processes={processProps.processes}
              selectedProcessId={processProps.selectedProcessId}
              onOpen={processProps.onOpenProcess}
              embedded
            />
          )
        ) : null}
      </div>
    </aside>
  );
}
