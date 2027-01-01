/**
 * 主界面布局层（`App.tsx` 的 Layer 4 视图部分）。
 *
 * 这一层只做**组装**：把 `App` 已经算好的数据、回调与既有子组件拼成 DOM。
 * 它不持有跨渲染状态、不发 RPC、不写任何 store——所有 `useState` / `useEffect` /
 * 生命周期仍留在 `App`，这里拿到的只是一个**当帧快照**。
 *
 * 为什么是单个组件而不是再拆十几个：这段 JSX 原来就是 `App` 里一个 684 行的
 * `const body = (...)`，与 `composerSection`、详情栏开关、查找条共享同一批闭包
 * 变量。整段原样搬移（连注释一起）能把重排风险压到最低：唯一的改动是把 `App`
 * 作用域里的名字改成从 `model` 解构，JSX 本身一个字节都没动。
 *
 * 类型一律从既有 hook 推导，不手抄接口：手抄的副本不会随源改，漏一个字段只会
 * 在运行期变成 `undefined`，而推导版本漏掉就是编译错误。
 */
import {
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import type { Item } from "../lib/generated/Item";
import type { NoticeItem, ReasoningItem } from "../lib/session";
import type { TranslateFn } from "../lib/i18n";
import type { RpcClient } from "../lib/rpc";
import type { RpcCall } from "../lib/rpcCall";
import type { ApprovalRequest } from "../lib/protocol";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import { ConnectionError } from "../lib/connectionError";
import type { KanbanTarget } from "../lib/kanbanTarget";
import type { TagId } from "../lib/threadTags";
import type { ImageReadCall } from "../lib/useImageData";
import type { PendingAttachment } from "../lib/attachmentLimits";
import type { PendingQuote, PendingSideQuote } from "../lib/textQuoteAnchor";
import type { ThreadTelemetrySnapshot } from "../lib/inferenceTelemetry";
import type { PreviewState } from "../hooks/usePreviewState";
import type { TranscriptWindowApi } from "../hooks/useTranscriptWindow";
import type { ViewAnchor } from "../lib/viewAnchor";
import type { ThreadView } from "../lib/threadStore";
import type { DraftInlineLink } from "../lib/inlineLinks";
import type { ThreadMode } from "../lib/threadPermissionMode";
import { DRAFT_ATTACHMENT_KEY, type DraftThread } from "../lib/draftThread";
import { WorkspaceBubble } from "./WorkspaceBubble";
import type { SubagentRailStore } from "../lib/subagents";
import type { UseSideSession } from "../hooks/useSideSession";
import type { ThreadStatus, TurnStatus } from "../lib/protocol";
import type { SideCommand } from "../lib/sideCommands";
import type { CurrentConversation } from "../lib/currentConversation";
import type { UnifiedWorkspace } from "../lib/unifiedWorkspace";
import type { ThreadFsEntry, Workspace, WorkspaceGroup } from "../lib/protocol";
import type { WorkspaceActions } from "../contexts/WorkspaceActionsContext";
import type { ThreadSelection } from "../hooks/useThreadSelection";
import type { ThreadMutations } from "../hooks/useThreadMutations";
import type { UpdaterState } from "../lib/appUpdater";
import type { ComposerActions } from "../hooks/useComposerActions";
import type { useSessionState } from "../hooks/useSessionState";
import type { useSettingsState } from "../hooks/useSettingsState";
import type { useProcessState } from "../hooks/useProcessState";
import type { useSubagentTrace } from "../hooks/useSubagentTrace";
import type { useTranscriptSearch } from "../hooks/useTranscriptSearch";
import type { SettingsTabId } from "./SettingsDialog";

import { isMacOS, isRemoteClient, isTauriRuntime, modKeyLabel } from "../lib/platform";
import { formatError } from "../lib/errorMessage";
import { sideItemsForChat } from "../lib/sideItems";
import { NO_SUBAGENTS } from "../lib/protocol";
import { traceTargetKey } from "../lib/subagentTraceSubscription";
import { childrenOf, parentOf } from "../lib/subagents";
import { projectPaths } from "../lib/projectPaths";
import { isCompactBlockedByTurn } from "../hooks/useComposerActions";
import { EMPTY_INFERENCE_SNAPSHOT } from "../lib/inferenceTelemetry";
import { extractTurnMilestones } from "../lib/turnMilestones";
import { DEFAULT_LIMITS } from "../lib/transcriptWindow";
import { computeDesktopLayoutWidths } from "../lib/layoutWidthBudget";
import { currentSidebarWidth, subscribeSidebarWidth } from "../lib/sidebarWidth";
import { currentPanelDesiredWidth, subscribePanelDesiredWidth } from "../lib/panelWidth";

import { RemoteDirPicker } from "./RemoteDirPicker";
import { OnboardingWizard } from "./OnboardingWizard";
import { ProjectKanban } from "./ProjectKanban";
import { HomeHero } from "./HomeHero";
import { CacheNotice } from "./CacheNotice";
import { WorkspaceActionsProvider } from "../contexts/WorkspaceActionsContext";
import {
  WorkspaceFileOpenerProvider,
  type OpenWorkspaceFileOptions,
  type WorkspaceFileOpener,
} from "../contexts/WorkspaceFileOpenerContext";
import {
  createWorkspaceFileStatStore,
  type WorkspaceFileStatStore,
} from "../lib/workspaceFileStat";
import { derivePreferredWorktreeFromItems } from "../lib/workspaceFileLink";
import { useAppServices } from "../contexts/AppServicesContext";
import { SideBackBar } from "./SideBackBar";
import { ErrorBoundary } from "../ui/ErrorBoundary";
import { TranscriptPlaceholder } from "./TranscriptPlaceholder";
import { ChatView } from "./ChatView";
import { ThreadContentBoundary, ThreadDraftBoundary } from "./ThreadBoundaries";
import { TurnMilestoneRail } from "./TurnMilestoneRail";
import { ApprovalDialog } from "./ApprovalDialog";
import { ApprovalBanner } from "./ApprovalBanner";
import { StatusBar } from "./StatusBar";
import { ThreadDetailPanel } from "./ThreadDetailPanel";
import type { UseWorkspaceTabsResult } from "../hooks/useWorkspaceTabs";
import { ThreadSidebar } from "./ThreadSidebar";
import { SubagentStatusIcon } from "./SubagentStatusIcon";
import { ProcessStatusIcon } from "./ProcessStatusIcon";
import type { EnvironmentServer, StatusRow } from "../hooks/useRemoteEnvironments";
import { KanbanGuideModal } from "./KanbanGuideModal";
import { SettingsDialog } from "./SettingsDialog";
import { SearchBar } from "./SearchBar";
import { SessionErrorBanner } from "./SessionErrorBanner";
import { MessageInput } from "./MessageInput";
import { ModelPicker } from "./ModelPicker";
import { DelegationWarningNotice } from "./DelegationWarningNotice";

type SessionState = ReturnType<typeof useSessionState>;
type SettingsState = ReturnType<typeof useSettingsState>;
type ProcessState = ReturnType<typeof useProcessState>;
type TraceState = ReturnType<typeof useSubagentTrace>;
type SearchState = ReturnType<typeof useTranscriptSearch>;

/**
 * `Session` 没有激活时的稳定空数组：避免 `current === null` 时每次渲染传入
 * 新数组字面量，导致里程碑 `useMemo` 失效（`Session.items` 原地变异）。
 */
const EMPTY_ITEMS: ReadonlyArray<Item | NoticeItem | ReasoningItem> = [];

/**
 * 一个「只读 + 几个 intent 回调」的模型。
 *
 * 分层刻意做粗：每个子对象对应 `App` 里一个关注点（会话、偏好、进程、追踪 …），
 * 而不是逐个字段平铺。平铺 90 个标量 props 的组件边界，与原来那个 684 行的
 * `const` 在认知上没区别，还多一次「谁传了什么」的翻译成本。
 */
export interface MainLayoutModel {
  sess: SessionState;
  prefs: SettingsState;
  proc: ProcessState;
  trace: TraceState;
  search: SearchState;
  /** 推理遥测快照；开关关着或还没收到帧时为 `null`。 */
  telemetrySnapshot: ThreadTelemetrySnapshot | null;
  /**
   * 远端组件版本偏斜横幅（远端比本机旧才非 null）。
   *
   * 由 App 依据各槽位握手带回的版本与本机 `build/info` 版本算出；这里只负责
   * 把它当非阻塞提示条画在主内容区顶部。「升级到本机版本」清掉手动版本锁再
   * 重连，「稍后」按 `(slot, remoteVersion)` 记在内存里。
   */
  remoteVersionSkewBanner: {
    remoteVersion: string;
    localVersion: string;
    onUpgrade: () => void;
    onDismiss: () => void;
  } | null;

  selection: {
    /**
     * `selectThread(id, opts)`；`opts.slot` 为隐式槽位路由入口（spec §5.3）：
     * 槽位不一致时先按需建连、再静默对齐槽位，最后加载会话。省略 `slot` 时
     * 保持旧行为（活动槽位）。
     */
    selectThread: (
      id: string,
      opts?: Parameters<ThreadSelection["selectThread"]>[1] & { slot?: Slot },
    ) => ReturnType<ThreadSelection["selectThread"]>;
    loadOlderItems: ThreadSelection["loadOlderItems"];
  };
  mutations: Pick<
    ThreadMutations,
    | "selectRemoteDir"
    | "closeRemotePicker"
    | "browseWorkspace"
    | "saveTagName"
    | "changeThreadModel"
    | "changeThreadEffort"
    | "setThreadMode"
  >;
  seams: {
    /** 转发到当前活动 client 的单一 RPC 接缝（模型/技能/看板/图片/宿主设置共用）。 */
    rpcCall: RpcCall;
    loadFullToolItem: (itemId: string) => Promise<void>;
    /** 来源环境 id → 展示名（跨端来信气泡的环境徽标，spec §2.2）。 */
    environmentLabelOf: (env: string) => string;
  };
  composer: Pick<
    ComposerActions,
    | "send"
    | "onSlashCommand"
    | "handleRetryCompact"
    | "pickAttachments"
    | "removePendingAttachment"
    | "installSuperpowers"
    | "stopTurn"
    | "stopping"
  >;

  /** 会话与通知的实时状态。 */
  live: {
    status: string;
    statuses: Map<string, ThreadStatus>;
    unread: Map<string, TurnStatus>;
    /** 客户端观测到的未恢复中断会话集合（sidecar 退出时仍在跑的会话）。 */
    clientInterrupted: ReadonlySet<string>;
    offline: boolean;
    syncStale: boolean;
    mainSyncing: boolean;
    mainSyncError: string | null;
    isHomeEmpty: boolean;
    approval: ApprovalRequest | null;
    bannerItems: ApprovalRequest[];
    dismissedApprovals: { current: Set<string> };
    setBannerTick: (updater: (n: number) => number) => void;
    /** 当前会话的单一判别投影（旁支 / 主会话）。 */
    conversation: CurrentConversation;
  };

  /** 侧栏动作表（Provider value，身份由 App 的 useMemo 固定）。 */
  workspaceActions: WorkspaceActions;

  /** 远端环境、统一工作区与按需建连（spec §5）。 */
  environments: {
    remoteEnabled: boolean;
    activeSlot: Slot;
    activeRemoteEnvironment: { label: string; host: string } | null;
    environmentServers: EnvironmentServer[];
    environmentStatuses: Record<string, StatusRow>;
    pendingApprovalsBySlot: Record<Slot, ApprovalRequest[]>;
    remoteNeedsModels: boolean;
    setRemoteNeedsModels: (v: boolean) => void;
    remotePickerOpen: boolean;
    /** 目录选择器当前浏览的槽位（默认 `local`；Task 6 按服务器切换）。 */
    remotePickerSlot: Slot;
    setRemotePickerSlot: (slot: Slot) => void;
    /** 按槽位的会话列表（权威数据；侧栏统一工作区按槽位取行）。 */
    groupsBySlot: Record<Slot, WorkspaceGroup[]>;
    /** 按槽位的远端 `workspace/list` 实时结果。 */
    remoteWorkspacesBySlot: Record<Slot, Workspace[]>;
    /** 本机 + 远程工作区合并后的统一视图模型。 */
    unifiedWorkspaces: UnifiedWorkspace[];
    /** 确保某槽位已连接（幂等、并发去重；失败返回 null 并写 banner）。 */
    ensureSlotConnected: (slot: Slot) => Promise<RpcClient | null>;
    /** 静默对齐活动槽位（不清侧栏列表 / 草稿 / 选中项）。 */
    focusSlot: (slot: Slot) => void;
    /** 删除远端服务器后的清理（摘连接、清槽位、必要时切回本机）。 */
    onRemoteServerRemoved: (serverId: Slot) => void;
    /** 跳转 设置 → 远程（`autoOpenAddForm` 自动展开新增表单）。 */
    onOpenRemoteSettings: (autoOpenAddForm?: boolean) => void;
    /** 侧栏远程工作区「断开服务器」。 */
    onDisconnectRemoteServer: (serverId: Slot) => void;
    /** 侧栏远程错误行「重试」（摘死连接后重建）。 */
    retryRemoteConnect: (serverId: Slot) => void;
    /** 侧栏远程错误行「信任主机」并重连。 */
    onTrustRemoteHost: (serverId: Slot) => void;
    /** 侧栏远程工作区「从列表移除」。 */
    onRemoveRemoteWorkspace: (serverId: Slot, path: string) => void | Promise<void>;
    /** 从侧栏 `+` / 气泡菜单为指定服务器打开目录选择器。 */
    browseRemoteServer: (serverId: Slot) => Promise<void>;
    /** 外部请求侧栏展开某工作区（picker 确认后自动展开）。 */
    expandWorkspaceRequest: { key: string; nonce: number } | null;
    /** 设置页跳转：模型 Tab 预选的目标槽位（`null` = 不指定）。 */
    settingsInitialModelsSlot: Slot | null;
    setSettingsInitialModelsSlot: (slot: Slot | null) => void;
    /** 设置页跳转：打开「远程」Tab 时自动展开新增服务器表单。 */
    settingsAutoAddRemoteServer: boolean;
    setSettingsAutoAddRemoteServer: (open: boolean) => void;
    refreshKanbanAdded: () => Promise<unknown>;
  };

  /** 看板与设置。 */
  kanban: {
    /** 正在看的看板目标（槽位 + 项目路径）；`null` = 主视图照常显示会话。 */
    target: KanbanTarget | null;
    setTarget: (target: KanbanTarget | null) => void;
    /** 按槽位的已装看板项目列表（本机 + 各远端槽位）。 */
    addedBySlot: Record<Slot, string[]>;
    guideOpen: boolean;
    setGuideOpen: (open: boolean) => void;
    closeKanbanGuide: () => void;
    settingsInitialTab: SettingsTabId | undefined;
    setSettingsInitialTab: (tab: SettingsTabId | undefined) => void;
    /** 设置页跳转：看板 Tab 预选的目标槽位（`null` = 不指定）。 */
    settingsInitialKanbanSlot: Slot | null;
    setSettingsInitialKanbanSlot: (slot: Slot | null) => void;
  };

  /** 推理遥测开关与入口。 */
  inference: {
    enabled: boolean;
    openInferenceTab: () => void;
  };

  /**
   * 实时预览台（实验特性 `live_preview`）。
   *
   * 门控与 props 一次交清：面板本身不持有开关、也不决定何时可用。
   * `threadId` 让面板在换会话时重建 iframe（保活只限同会话内切 Tab）。
   */
  preview: {
    enabled: boolean;
    props:
      | {
          threadId: string;
          state: PreviewState;
          processes: ProcessState["processes"];
          turnRunning?: boolean;
        }
      | undefined;
  };

  /** 子 agent 详情栈与详情栏标签。 */
  rail: {
    store: SubagentRailStore;
    panelRailRows: SessionState["railRows"];
    panelActiveChildren: number;
    panelActiveProcesses: number;
    panelProcessStatus: { state: "running" | "ready" };
    workspaceTabs: UseWorkspaceTabsResult;
    closeSubagentPanel: () => void;
    openSubagentTask: (threadId: string, taskId: string) => void;
    leaveSubagentTask: () => void;
    /** 启动器卡片点开 `side_chat` 标签后的按需 `side/open`。 */
    openSideFromTab: () => void;
    /** 关闭 `side_chat` 标签：退出并销毁旁问（标签即会话）。 */
    closeSideFromTab: () => void;
  };

  /** 转录区与输入卡的 ref 与派生值。 */
  composerView: {
    current: ThreadView | null;
    activeSide: UseSideSession["active"];
    composerConversation: {
      view: "main" | "side";
      supported: boolean;
      canControl: boolean;
    };
    composerConversationKey: string;
    composerFeedback: { tone: "error" | "warn" | "info"; text: string } | null;
    runSideCommand: (command: SideCommand) => Promise<boolean>;
    changeDraft: (text: string, id?: string | null) => void;
    changeDraftState: (
      text: string,
      links: DraftInlineLink[],
      id?: string | null,
    ) => void;
    pending: Record<string, PendingAttachment[]>;
    /** 当前会话（或草稿键）的待发引用。 */
    pendingQuotes: Record<string, PendingQuote[]>;
    /** 当前激活的引用 id（打开评论浮层 / 芯片高亮）。 */
    activeQuoteId: string | null;
    /** 宿主请求定位/编辑某条引用（芯片点击或已发送引用卡点击）。 */
    quoteFocusRequest: {
      seq: number;
      itemId: string;
      quote: Pick<PendingQuote, "text" | "prefix" | "suffix"> & { textOffset?: number };
      mode: "edit" | "flash";
      quoteId?: string;
    } | null;
    /** 划词「在侧边聊天中提问」留下的待发引用。 */
    pendingSideQuote: PendingSideQuote | null;
    /** 同一引用重复发起时递增，驱动侧边输入框重新聚焦。 */
    sideQuoteRevision: number;
    onAddQuote: (quote: Omit<PendingQuote, "id" | "comment">) => void;
    onAskSideQuote: (quote: PendingSideQuote) => void;
    onUpdateQuoteComment: (quoteId: string, comment: string | undefined) => void;
    onDeleteQuote: (quoteId: string) => void;
    onSelectQuote: (quoteId: string) => void;
    onClearSideQuote: () => void;
    /** 旁支会话的中性提示（`/usage` 输出等），侧边面板展示。 */
    sideNotice: string | null;
    /** 当前旁支正文的结构版本（桌面右侧面板用；与 mobile 的 map 同源）。 */
    sideStructuralVersionValue: number;
    /** 本设备是否可控制旁支（Observe 只读）。 */
    sideCanControl: boolean;
    /** 关闭评论浮层（不清引用本身）。 */
    onCloseQuoteComment: () => void;
    caretSeek: { seq: number; pos: number } | null;
    composerCaret: { current: number };
    composerCardRef: { current: HTMLDivElement | null };
    dragDrop: { active: boolean };
    transcriptEpoch: number;
    setTranscriptEpoch: (updater: (n: number) => number) => void;
    transcriptRef: { current: HTMLDivElement | null };
    transcriptWindowRef: { current: TranscriptWindowApi | null };
    captureTranscriptRef: { current: (() => void) | null };
    sideSessionRef: { current: UseSideSession };
    sideAnchors: { current: Map<string, ViewAnchor> };
    sideStructuralVersion: { current: Map<string, number> };
    sideParentTitle: string | null;
    statusConversationLabel: string | null;
    sideUsageTotals: {
      input: number;
      output: number;
      cacheRead: number;
      cacheWrite: number;
    } | null;
    /** 新建会话草稿态（null = 不在草稿态）。 */
    draftThread?: DraftThread | null;
    /** 草稿态错误提示（`current` 为 null 时 banner 从这里取）。 */
    draftError?: string | null;
    onDismissDraftError?: () => void;
    onDraftModeChange?: (mode: ThreadMode) => void;
    onDraftModelChange?: (ref: string | null, model: string | null) => void;
    onDraftEffortChange?: (effort: string | null) => void;
    onDraftWorkspaceSelect?: (cwd: string, slot?: Slot) => void;
    onDraftWorkspaceBrowse?: () => void;
  };

  /** 侧栏数据。 */
  sidebar: {
    revealRequest: { threadId: string; nonce: number } | null;
    tagNames: Record<TagId, string>;
    leadAgentEnabled: boolean | null;
    /** 自动更新状态与安装回调；缺省时侧栏不渲染右下角更新按钮。 */
    updater?: { state: UpdaterState; onInstall: () => void };
  };

  /** 外壳与配对/重配接线。 */
  misc: {
    tr: TranslateFn;
    isMobile: boolean;
    activeSlotRef: { current: Slot };
    cachedAt: { current: Map<string, number> };
    rejectImageRead: ImageReadCall;
    islandEnabled: boolean | null;
    onToggleDynamicIsland: (next: boolean) => void;
    onToggleInferenceTelemetry: (next: boolean) => void;
    liveStageEnabled: boolean;
    onToggleLiveStage: (next: boolean) => void;
    cesDemoEnabled: boolean;
    onToggleCesDemo: (next: boolean) => void;
    buildKind: "dev" | "release" | "nogit" | null;
    /** 应用版本展示串（壳版本优先、后端 `build/info` 兜底）；`null` = 尚未读到。 */
    appVersion: string | null;
    restartSidecar: () => void;
  };

  /**
   * 侧栏文件树 → 主会话的跨区拖拽（Pointer 拖拽落到主会话区即转为待发附件）。
   * 主会话容器 ref 由 `App` 持有，按 `conversation.kind === "main"` 才启用。
   */
  fsDrag?: {
    mainSessionDropRef: RefObject<HTMLDivElement | null>;
    /** 文件树拖拽正悬停于主会话投放区（驱动输入框/主会话高亮）。 */
    fileTreeDragOverMain: boolean;
    onMainSessionDragOverChange: (active: boolean) => void;
    onDropToMainSession: (entry: ThreadFsEntry, rootPath: string) => void;
  };

  /** 会话内查找条（searchBar 常量与 ChatView 的 query/命中都用它）。 */
  searchbar: {
    open: boolean;
    input: string;
    setInput: (v: string) => void;
    query: string;
    close: () => void;
  };
}

export function MainLayout({ model }: { model: MainLayoutModel }) {
  // 解构用与 `App` 相同的短名：搬来的注释与 JSX 因此不必改任何标识符，
  // 对照 git 历史能一眼看出这是纯搬移。
  const { sess, prefs, proc, trace, search, telemetrySnapshot, preview } = model;
  const { remoteVersionSkewBanner } = model;
  const { selectThread, loadOlderItems } = model.selection;
  /**
   * 跨会话来信气泡的跳转。
   *
   * 跨端来信会带上来源环境（spec §5.2）：`selectThread(id, { slot })` 是隐式
   * 槽位路由的唯一入口——槽位不一致时它先按需建连、静默对齐活动槽位，最后才
   * 加载会话；同端（老格式没有 `environment`）时行为与从前完全一致。
   */
  const handleOpenIncomingThread = useCallback(
    (targetThreadId: string, environment?: string) => {
      void selectThread(
        targetThreadId,
        environment === undefined
          ? { reveal: true }
          : { reveal: true, slot: environment },
      );
    },
    [selectThread],
  );
  const {
    selectRemoteDir,
    closeRemotePicker,
    saveTagName,
    changeThreadModel,
    changeThreadEffort,
    setThreadMode,
  } = model.mutations;
  const { rpcCall, loadFullToolItem, environmentLabelOf } = model.seams;
  const {
    send,
    onSlashCommand,
    handleRetryCompact,
    pickAttachments,
    removePendingAttachment,
    installSuperpowers,
    stopTurn,
    stopping,
  } = model.composer;

  const {
    status,
    statuses,
    unread,
    clientInterrupted,
    offline,
    syncStale,
    mainSyncing,
    mainSyncError,
    isHomeEmpty,
    approval,
    bannerItems,
    dismissedApprovals,
    setBannerTick,
    conversation,
  } = model.live;
  const fsDrag = model.fsDrag;
  const {
    activeRemoteEnvironment,
    environmentServers,
    pendingApprovalsBySlot,
    remoteNeedsModels,
    setRemoteNeedsModels,
    remoteEnabled,
    environmentStatuses,
    groupsBySlot,
    unifiedWorkspaces,
    ensureSlotConnected,
    focusSlot,
    remotePickerOpen,
    remotePickerSlot,
    onRemoteServerRemoved,
    onOpenRemoteSettings,
    onDisconnectRemoteServer,
    retryRemoteConnect,
    onTrustRemoteHost,
    onRemoveRemoteWorkspace,
    browseRemoteServer,
    expandWorkspaceRequest,
    settingsInitialModelsSlot,
    setSettingsInitialModelsSlot,
    settingsAutoAddRemoteServer,
    setSettingsAutoAddRemoteServer,
    refreshKanbanAdded,
  } = model.environments;
  const {
    target: kanbanTarget,
    setTarget: setKanbanTarget,
    addedBySlot: kanbanAddedBySlot,
    guideOpen: kanbanGuideOpen,
    setGuideOpen: setKanbanGuideOpen,
    closeKanbanGuide,
    settingsInitialTab,
    setSettingsInitialTab,
    settingsInitialKanbanSlot,
    setSettingsInitialKanbanSlot,
  } = model.kanban;
  const {
    enabled: inferenceTelemetryEnabled,
    openInferenceTab,
  } = model.inference;
  const {
    store: railStore,
    panelRailRows,
    panelActiveChildren,
    panelActiveProcesses,
    panelProcessStatus,
    workspaceTabs,
    closeSubagentPanel,
    openSubagentTask,
    leaveSubagentTask,
    openSideFromTab,
    closeSideFromTab,
  } = model.rail;
  const {
    current,
    activeSide,
    composerConversation,
    composerConversationKey,
    composerFeedback,
    runSideCommand,
    changeDraft,
    changeDraftState,
    pending,
    pendingQuotes,
    activeQuoteId,
    quoteFocusRequest,
    pendingSideQuote,
    sideQuoteRevision,
    onAddQuote,
    onAskSideQuote,
    onUpdateQuoteComment,
    onDeleteQuote,
    onSelectQuote,
    onClearSideQuote,
    sideNotice,
    sideStructuralVersionValue,
    sideCanControl,
    onCloseQuoteComment,
    caretSeek,
    composerCaret,
    composerCardRef,
    dragDrop,
    transcriptEpoch,
    setTranscriptEpoch,
    transcriptRef,
    transcriptWindowRef,
    captureTranscriptRef,
    sideSessionRef,
    sideAnchors,
    sideStructuralVersion,
    sideParentTitle,
    statusConversationLabel,
    sideUsageTotals,
    draftThread = null,
    draftError = null,
    onDismissDraftError,
    onDraftModeChange,
    onDraftModelChange,
    onDraftEffortChange,
    onDraftWorkspaceSelect,
    onDraftWorkspaceBrowse,
  } = model.composerView;
  const draftActive = draftThread !== null;
  const {
    open: searchOpen,
    input: searchInput,
    setInput: setSearchInput,
    query: searchQuery,
    close: closeSearch,
  } = model.searchbar;
  const { revealRequest, tagNames, leadAgentEnabled, updater } = model.sidebar;
  const {
    tr,
    isMobile,
    activeSlotRef,
    cachedAt,
    rejectImageRead,
    islandEnabled,
    onToggleDynamicIsland,
    onToggleInferenceTelemetry,
    liveStageEnabled,
    onToggleLiveStage,
    cesDemoEnabled,
    onToggleCesDemo,
    buildKind,
    appVersion,
    restartSidecar,
  } = model.misc;

  // 桌面端三栏（左侧栏 + 主会话区 + 右侧详情栏）共享同一份宽度预算：两栏的
  // 期望宽度各自广播，这里统一分配并下发临时展示宽度（绝不改持久化值）。
  const [viewportWidth, setViewportWidth] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth : 0,
  );
  useEffect(() => {
    if (typeof window === "undefined") return;
    const onResize = () => setViewportWidth(window.innerWidth);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);
  const sidebarDesiredWidth = useSyncExternalStore(subscribeSidebarWidth, currentSidebarWidth);
  const detailDesiredWidth = useSyncExternalStore(
    subscribePanelDesiredWidth,
    currentPanelDesiredWidth,
  );
  const detailPanelVisible = Boolean(sess.currentId && sess.panelOpen && !isMobile);
  const sidebarVisible = !isMobile && !sess.sidebarCollapsed;
  const layoutBudget = useMemo(
    () =>
      computeDesktopLayoutWidths({
        viewportWidth,
        sidebarOpen: sidebarVisible,
        desiredSidebarWidth: sidebarDesiredWidth,
        detailOpen: detailPanelVisible,
        desiredDetailWidth: detailDesiredWidth,
      }),
    [viewportWidth, sidebarVisible, sidebarDesiredWidth, detailPanelVisible, detailDesiredWidth],
  );

  /*
   * `store` 与按槽位的注册表已经由 `AppServicesContext` 以稳定身份提供
   * （`App.tsx` 的 `useMemo(..., [])`），不再经 `misc` 逐字段透传——两者都是
   * 整应用共享的稳定句柄，正是那份上下文存在的理由。
   */
  const { store, registry: registryRef, rpc, localRpc } = useAppServices();
  /*
   * `clientRef.current` 的读取口同样是共享服务里的 `rpc()`（`App.tsx` 里它就是
   * `() => clientRef.current`）：同一份 ref，经 Context 取比再透传一个
   * `{ current }` 字段更符合「稳定句柄走 Context」的约定。
   */

  /*
   * 看板的 RPC 接缝按**看板目标所属槽位**路由，而不是走 `rpcCall`（`rpcCall`
   * 转发到当前活动槽位）：远端看板的项目在另一台机器上，用活动槽位的连接去问
   * 只会问错机器（同一路径可能在本机与多台服务器上都存在）。
   *
   * 没有目标或该槽位没连上时抛结构化的 `ConnectionError("disconnected")`：
   * `ProjectKanban` 按错误种类分流文案（冷启动等待 / 去设置里连 / 已断开），
   * 抛普通 `Error` 会被归到「看板不可用」那一类，用户不知道该做什么。
   */
  const kanbanCall = useCallback<RpcCall>(
    <T,>(method: string, params: unknown): Promise<T> => {
      if (!kanbanTarget) {
        return Promise.reject(
          new ConnectionError("disconnected", "no kanban target"),
        );
      }
      const c =
        kanbanTarget.slot === LOCAL_SLOT
          ? (registryRef.get(LOCAL_SLOT) ?? localRpc() ?? null)
          : (registryRef.get(kanbanTarget.slot) ?? null);
      if (!c) {
        return Promise.reject(
          new ConnectionError("disconnected", "slot not connected"),
        );
      }
      return c.request<T>(method, params);
    },
    [kanbanTarget, registryRef, localRpc],
  );
  /*
   * 看板顶栏的服务器徽章文案：**只有远端看板**才标出来（本机看板不标，旧行为
   * 不变）。取服务器清单里的显示名，缺省回落到主机名与槽位 id——徽章宁可粗糙，
   * 也不能空着：用户必须一眼看出这块板是哪台机器上的。
   */
  const kanbanServerLabel =
    kanbanTarget && kanbanTarget.slot !== LOCAL_SLOT
      ? (() => {
          const srv = environmentServers.find((s) => s.id === kanbanTarget.slot);
          return srv ? srv.label?.trim() || srv.host || srv.id : kanbanTarget.slot;
        })()
      : null;

  /*
   * 右侧详情栏的**常驻**入口：收起动作够不着的地方必须
   * 留一条回去的路，否则收起就成了单向操作。常驻图标在收起后仍在，故栏的开合
   * 可逆（面板的「关闭」是另一条路，两者都走 panelOpen）。手机端栏是抽屉、由
   * 媒体查询收口，入口不适用（与侧栏一致）。标签用「会话详情面板」而非
   * 「收起/展开…」，以免与控件内文案的无障碍名撞车（两个同名控件会让人/测试都
   * 选不准）。
   *
   * 它挂在主区顶部拖拽条的右端（`[data-main-topbar]`），不再占用状态栏：
   * 状态栏是窗口级信息，面板开关属于会话区。
   */
  // 桌面端右侧分栏时主区仍是主会话（side 不占整页）：状态栏、徽章、遥测
  // 都该继续反映主会话，而不是把主视图说成「/side」。只有移动端整页切换才
  // 把「当前视图 = side」。
  const sideViewActive = isMobile && activeSide !== null;
  const detailPanelToggleButton: ReactNode =
    sess.currentId && !isMobile ? (
      <button
        type="button"
        aria-label={tr("app.aria.detailPanelToggle")}
        aria-expanded={sess.panelOpen}
        title={sess.panelOpen ? tr("app.detail.collapse") : tr("app.detail.expand")}
        onClick={() => sess.setPanelOpen((v) => !v)}
        className={`flex items-center gap-1 rounded p-1 hover:bg-raised/50 hover:text-fg ${
          panelRailRows.length > 0 || proc.processes.length > 0
            ? "text-fg-muted"
            : "text-fg-subtle"
        } ${sess.panelOpen ? "bg-raised/40" : ""}`}
      >
        <svg
          viewBox="0 0 16 16"
          className="size-4"
          fill="currentColor"
          aria-hidden="true"
        >
          <path d="M1.5 3.5h5.2v9H1.5v-9Zm1.2 1.2v6.6h2.8V4.7H2.7Z" />
          <path d="M9.1 5.8 11.3 8 9.1 10.2V5.8Z" />
          <path d="M12.2 5.8 14.4 8l-2.2 2.2V5.8Z" />
        </svg>
        {/*
          收起时也要能看出后台有东西在跑：有活跃的就在图标旁放一个迷你
          状态图标 + `活跃/总数`，全部结束只剩总数（spec §4.1）。
        */}
        {panelActiveChildren > 0 ? (
          <>
            <SubagentStatusIcon state="running" size="sm" />
            <span className="text-xs tabular-nums">
              {panelActiveChildren}/{panelRailRows.length}
            </span>
          </>
        ) : panelRailRows.length > 0 ? (
          <span className="text-xs tabular-nums">{panelRailRows.length}</span>
        ) : null}
        {/*
          后台进程这一段（spec §4.2）：子 agent 也在跑时，进程只报活跃
          条数（``2/3 · 1``）——两个分子分母并排会读成四个数字；只有
          进程时它才带自己的分母，因为此时它是唯一的信息源。
        */}
        {panelActiveProcesses > 0 ? (
          <>
            {panelRailRows.length > 0 && (
              <span aria-hidden="true" className="text-fg-faint">
                ·
              </span>
            )}
            <ProcessStatusIcon status={panelProcessStatus} size="sm" />
            <span className="text-xs tabular-nums">
              {panelActiveChildren > 0
                ? panelActiveProcesses
                : `${panelActiveProcesses}/${proc.processes.length}`}
            </span>
          </>
        ) : panelRailRows.length === 0 && proc.processes.length > 0 ? (
          // 两者都没活跃：沿用原有行为，退回到「有多少条历史」。
          <span className="text-xs tabular-nums">{proc.processes.length}</span>
        ) : null}
      </button>
    ) : null;

  /**
   * 会话内查找条。
   *
   * 提到外层变量是因为两套主布局都要挂它（空会话也能开查找——既有行为如此），
   * 而它的 props 不该写两遍。同时只有一支真正渲染，DOM 里不会有第二个实例。
   */
  const searchBar: ReactNode =
    searchOpen && conversation.kind === "main" ? (
      <SearchBar
        value={searchInput}
        total={search.total}
        active={search.active}
        onChange={setSearchInput}
        onNext={search.next}
        onPrev={search.prev}
        onClose={closeSearch}
      />
    ) : null;

  /**
   * 主会话提示条的文案与色调。
   *
   * - 意外中断原因（`lastInterruptedReason`）映射成对应语言的警告文案，
   *   不直接把服务端原始错误串展示给用户；
   * - 普通 `lastError` 原样展示；`lastStatus === "interrupted"` 时为 warning 色，
   *   其余为 error 色（用户主动 Stop 不会写 lastError，因此不会弹横幅）。
   */
  const mainBannerMessage: string | null =
    conversation.kind === "main" && !draftActive
      ? current?.session.lastInterruptedReason === "crashed"
        ? tr("chat.interrupted.serverRestarted")
        : current?.session.lastInterruptedReason === "sidecar_exited"
          ? tr("chat.interrupted.sidecarExited")
          : (current?.session.lastError ?? null)
      : null;
  const mainBannerTone: "error" | "warning" =
    current?.session.lastInterruptedReason != null ||
    (current?.session.lastError != null && current?.session.lastStatus === "interrupted")
      ? "warning"
      : "error";

  /**
   * 输入区（反馈行 + 错误条 + 输入卡 + 会话级提示）。
   *
   * 两种主布局共用同一份 JSX：`MessageInput` 的 props 近百行，复制一份就意味着
   * 以后每加一个输入相关的能力都要记得改两处。形态差异只由 `variant` 承担。
   */
  /**
   * 输入卡片本体。把 `value` / `draftLinks` 作为参数而不是闭包读 `current`：
   * 主会话分支包在 `ThreadDraftBoundary` 里，由草稿频道驱动重渲染；草稿态与旁支
   * 仍走各自的非 store 数据源（`draftThread` / 旁支视图），逐字保持原行为。
   */
  const renderMessageInput = (
    value: string,
    draftLinks: DraftInlineLink[],
  ) => (
    <MessageInput
      // 空会话首页用无明显底栏的 home 形态；对话态保持停靠底部。
      variant={isHomeEmpty ? "home" : "chat"}
      // 侧栏里「这一轮在跑」指**当前显示的那条**会话在跑。
      turnActive={
        draftActive
          ? false
          : conversation.kind === "side"
            ? conversation.view.running
            : (current?.session.turnActive ?? false)
      }
      onSend={send}
      onInterrupt={
        conversation.kind === "side"
          ? () => void sideSessionRef.current.stop()
          : stopTurn
      }
      // 旁支的 stopping 状态来自它自己的 stop()；主会话用
      // `useComposerActions` 的按会话 stopping。
      stopping={
        draftActive
          ? false
          : conversation.kind === "side"
            ? conversation.view.stopping
            : stopping
      }
      // 模式属于父会话的权限设置。旁支只读、没有自己的权限模式，
      // 传 `null` 让 chip 自身置灰（不是「继承父的 YOLO」）。
      mode={
        draftActive
          ? draftThread.mode
          : conversation.kind === "side"
            ? null
            : (current?.mode ?? null)
      }
      onModeChange={draftActive ? (m) => onDraftModeChange?.(m) : setThreadMode}
      onSlashCommand={onSlashCommand}
      // 主视图也要接旁支命令：`/btw`、`/side`、`/back`、
      // `/side-close` 必须能与 Enter/Send/按钮走同一条策略。
      // 不接的话它们会被当成普通文本发给模型（"模型收到 /btw"）。
      onSideCommand={runSideCommand}
      // 旁支正文由单活 hook 受理：受理成功才清稿，运行中提交保留
      // 草稿并提示，不经父 `send` 的「true 就清稿」分支。
      onSubmitSide={
        conversation.kind === "side"
          ? (text) => sideSessionRef.current.submit(text)
          : null
      }
      conversationKey={composerConversationKey}
      conversation={composerConversation}
      // 正文身份与输入身份来自同一份投影：旁支读它自己的草稿，
      // 主会话读父的。失效目标保留空白且不可发送。
      value={value}
      onDraftChange={
        draftActive
          ? (text) => changeDraft(text, null)
          : conversation.kind === "side"
            ? (text) => sideSessionRef.current.setDraft(text)
            : changeDraft
      }
      // 行内链接与草稿同属主会话：旁支没有链接编辑，传空数组且不接回调，
      // 避免把父会话的链接串进旁支输入框。
      draftLinks={draftLinks}
      onDraftStateChange={
        draftActive
          ? (text, links) => changeDraftState(text, links, null)
          : conversation.kind === "side"
            ? undefined
            : (text, links, id) => changeDraftState(text, links, id ?? sess.currentId)
      }
      cardRef={composerCardRef}
      // 拖放落点判定的是父输入卡片的矩形；旁支没有附件入口，
      // 因此不在旁支里高亮（也不接 drop）。侧栏文件树拖到主会话区时
      // 同样点亮输入框（`fileTreeDragOverMain`），两路高亮共用同一视觉态。
      dropActive={
        conversation.kind === "main" &&
        (dragDrop.active || fsDrag?.fileTreeDragOverMain === true)
      }
      caretSeek={caretSeek}
      onCaretChange={(caret) => {
        composerCaret.current = caret;
      }}
      // 待发附件按会话取：切会话时 chip 行随当前会话变，绝不会串。
      // 旁支**不显示任何附件**（spec §4.2），父的保持原位。
      attachments={
        draftActive
          ? (pending[DRAFT_ATTACHMENT_KEY] ?? [])
          : conversation.kind === "side"
            ? []
            : sess.currentId
              ? (pending[sess.currentId] ?? [])
              : []
      }
      onPickAttachments={() => void pickAttachments()}
      onRemoveAttachment={removePendingAttachment}
      quotes={
        draftActive
          ? (pendingQuotes[DRAFT_ATTACHMENT_KEY] ?? [])
          : conversation.kind === "side"
            ? []
            : sess.currentId
              ? (pendingQuotes[sess.currentId] ?? [])
              : []
      }
      activeQuoteId={conversation.kind === "side" ? null : activeQuoteId}
      onSelectQuote={onSelectQuote}
      onRemoveQuote={onDeleteQuote}
      threadId={draftActive ? null : conversation.kind === "side" ? null : sess.currentId}
      // 稳定的 `rpcCall`（见上）：待发图片 chip 的缩略图也经它读取，
      // 内联箭头会让每张缩略图每次渲染都重拉。
      call={rpcCall}
      disabled={conversation.kind === "main" && current === null && !draftActive}
      isMobile={isMobile}
      // 本会话压缩中时把 Send 切成「压缩中…」并拦提交；旁支没有压缩，
      // 恒为 false（否则旁支里会借父会话的锁把自己锁住）。
      compacting={
        draftActive
          ? false
          : conversation.kind === "main"
            ? (current?.compacting ?? false)
            : false
      }
      // 模型切换改的是父会话的落盘配置，旁支里不提供（spec §4.2）。
      modelPicker={
        draftActive ? (
          <ModelPicker
            call={rpcCall}
            threadId={null}
            draftMode
            currentRef={draftThread.modelRef}
            currentModel={null}
            currentEffort={draftThread.reasoningEffort}
            onChanged={() => {}}
            onDraftModelChange={(ref, model) =>
              onDraftModelChange?.(ref, model)
            }
            onDraftEffortChange={(effort) => onDraftEffortChange?.(effort)}
          />
        ) : conversation.kind === "main" &&
          current !== null &&
          sess.currentId !== null ? (
          <ModelPicker
            call={rpcCall}
            threadId={sess.currentId}
            currentRef={current.info?.model_ref ?? null}
            currentModel={current.info?.model ?? null}
            currentEffort={current.reasoningEffort}
            onChanged={(id, ref, model) =>
              changeThreadModel(id, ref, model)
            }
            onEffortChanged={(id, effort) =>
              changeThreadEffort(id, effort)
            }
          />
        ) : null
      }
    />
  );

  const composerSection = (
    <>
      {/*
       旁支/失效目标的反馈行。
       - 被拒（policy 或服务端）与失败都按**来源会话**显示在这里；
         不写进父的 `lastError`（那会把 A 的失败说成 B 的）。
       - `uncertain` 是「发送结果待确认」：既不重发也不清稿。
       - 只是提示（`/config` 输出、没有可关闭的旁问）时同样占这一行。
       无事件时整行不渲染，不占固定高度（spec §4.1）。
      */}
      {composerFeedback !== null && !(activeSide !== null && !isMobile) && (
        <p
          role="status"
          className={`flex items-center gap-2 pt-2 text-xs ${
            composerFeedback.tone === "error"
              ? "text-red-500"
              : composerFeedback.tone === "warn"
                ? "text-amber-600"
                : "text-fg-muted"
          }`}
        >
          <span>{composerFeedback.text}</span>
        </p>
      )}
      {/*
       会话错误提示条：固定停靠在输入卡片正上方，而不是混在聊天记录最底端。
       无论当前处于顶部还是正在翻阅历史，错误都立刻可见，且支持复制与手动关闭。
      */}
      <SessionErrorBanner
        message={
          conversation.kind === "side"
            ? conversation.view.error !== null
              ? conversation.view.error.message ||
                conversation.view.error.reason ||
                tr("app.side.turnFailed")
              : null
            : draftActive
              ? draftError
              : mainBannerMessage
        }
        tone={
          conversation.kind === "main" && !draftActive ? mainBannerTone : undefined
        }
        onDismiss={
          conversation.kind === "side" && conversation.view.error !== null
            ? () => sideSessionRef.current.dismissError()
            : draftActive
              ? (draftError !== null ? () => onDismissDraftError?.() : undefined)
              : conversation.kind === "main" &&
                  (current?.session.lastError || current?.session.lastInterruptedReason)
                ? () => {
                    // `current` 就是当前会话的视图；id 取「此刻选中谁」。
                    if (sess.currentId) store.setSessionError(sess.currentId, null);
                  }
                : undefined
        }
      />
      {draftActive ? (
        renderMessageInput(draftThread.text, draftThread.links)
      ) : conversation.kind === "side" ? (
        renderMessageInput(conversation.view.draft, [])
      ) : (
        <ThreadDraftBoundary store={store} threadId={sess.currentId}>
          {(draft, draftLinks) => renderMessageInput(draft ?? "", draftLinks ?? [])}
        </ThreadDraftBoundary>
      )}
      {/*
        会话级提示：只说「这条会话」的事，因此随会话分支一起卸载。
        它曾经跟在三元之外，于是一个后台会话的委派降级横幅会悬在
        项目看板页底部，让用户以为是看板在报错。
      */}
      <DelegationWarningNotice warning={current?.delegationWarning ?? null} />
    </>
  );

  /*
   * 工作区文件链接（spec 2026-12-30-workspace-doc-links-sidebar-design）：
   * 右栏文件标签、存在性批量探测与「当前会话当前视图」在这里汇合。全部为
   * 无条件顶层 hook，位于 `const body` 之前；`SettingsDialog` 在 app-shell 之外，
   * 因此设置页（例如 SettingsSkillsTab）依然拿不到 opener。
   */
  const workspaceRoot = current?.info?.cwd ?? null;
  const activeTurnRunning =
    conversation.kind === "side"
      ? conversation.view.running
      : (current?.session.turnActive ?? false);
  // `Session.items` 原地变异，不能拷贝；空态用稳定 EMPTY_ITEMS，避免 memo 失效。
  const transcriptItems =
    conversation.kind === "side"
      ? conversation.view.items
      : (current?.session.items ?? EMPTY_ITEMS);
  const mainStructuralVersion = current?.session.structuralVersion ?? 0;

  const statStore = useMemo(() => createWorkspaceFileStatStore(rpcCall), [rpcCall]);
  /*
   * React.StrictMode 会模拟卸载再重挂；`dispose()` 不可逆（`disposed = true`）。
   * 因此清理时延迟一拍再 dispose：同一 store 重挂时 clearTimeout 取消；真正卸载
   * 或 rpcCall 换了（新 store）时让旧 timer 落下。
   */
  const pendingStatDisposeRef = useRef<{
    store: WorkspaceFileStatStore;
    timer: ReturnType<typeof setTimeout>;
  } | null>(null);
  useEffect(() => {
    const pending = pendingStatDisposeRef.current;
    if (pending && pending.store === statStore) {
      clearTimeout(pending.timer);
      pendingStatDisposeRef.current = null;
    }
    return () => {
      const timer = setTimeout(() => {
        statStore.dispose();
        if (pendingStatDisposeRef.current?.timer === timer) {
          pendingStatDisposeRef.current = null;
        }
      }, 0);
      pendingStatDisposeRef.current = { store: statStore, timer };
    };
  }, [statStore]);

  const preferredWorktree = useMemo(
    () => derivePreferredWorktreeFromItems(transcriptItems, workspaceRoot),
    // 依赖 structuralVersion 而非 textVersion：items 原地变异后需重扫，但流式
    // 每个 text delta 不该全量倒扫工具调用列表。
    [
      transcriptItems,
      workspaceRoot,
      mainStructuralVersion,
      sideStructuralVersionValue,
      conversation.kind,
    ],
  );

  // 同一会话 running -> idle 视为回合结束：清 missing 缓存并静默刷新活动文件标签。
  // 切换会话只重置基准，绝不误触发。
  const prevTurnRef = useRef<{ threadId: string | null; running: boolean }>({
    threadId: null,
    running: false,
  });
  const refreshActiveFileTab = workspaceTabs.refreshActiveFileTab;
  useEffect(() => {
    const prev = prevTurnRef.current;
    const threadId = sess.currentId;
    if (
      prev.threadId === threadId &&
      threadId !== null &&
      prev.running &&
      !activeTurnRunning
    ) {
      statStore.invalidateMissing(threadId);
      refreshActiveFileTab();
    }
    prevTurnRef.current = { threadId, running: activeTurnRunning };
  }, [sess.currentId, activeTurnRunning, statStore, refreshActiveFileTab]);

  const setPanelOpen = sess.setPanelOpen;
  const openFileTab = workspaceTabs.openFileTab;
  const openWorkspaceFile = useCallback(
    (relPath: string, options?: OpenWorkspaceFileOptions) => {
      setPanelOpen(true);
      openFileTab(relPath, {
        preview: false,
        line: options?.line,
        refreshIfOpen: true,
      });
    },
    [setPanelOpen, openFileTab],
  );
  const fileOpener = useMemo<WorkspaceFileOpener | null>(() => {
    if (!sess.currentId || isMobile) return null;
    return {
      threadId: sess.currentId,
      workspaceRoot,
      preferredWorktree,
      statStore,
      openFile: openWorkspaceFile,
    };
  }, [
    sess.currentId,
    isMobile,
    workspaceRoot,
    preferredWorktree,
    statStore,
    openWorkspaceFile,
  ]);

  const body = (
    <>
      {/*
       * 远端目录选择器：纯浏览器宿主，或本机对话框不适用的槽位下由 `onBrowse`
       * / `linkFolder` 打开。`client` 传活动槽位的连接——`null`（刚断开）时
       * 组件自己内联提示，不崩。
       */}
      <RemoteDirPicker
        open={remotePickerOpen}
        serverLabel={
          environmentServers.find((s) => s.id === remotePickerSlot)?.label ??
          (remotePickerSlot === LOCAL_SLOT
            ? LOCAL_SLOT
            : (activeRemoteEnvironment?.label ?? remotePickerSlot))
        }
        client={registryRef.get(remotePickerSlot) ?? null}
        onSelect={selectRemoteDir}
        onClose={closeRemotePicker}
      />
      {prefs.onboarding.needed && (
        <OnboardingWizard
          reasons={prefs.onboarding.reasons}
          call={(m, p) => (rpc() as RpcClient).request(m, p)}
          onDone={() => {
            prefs.setOnboarding({ needed: false, reasons: [] });
            // 新配置要重启侧车才生效（cfg/清单在启动时读入）。宿主重启后会经
            // 既有 exited → 重新握手路径刷回来；顺带尽力刷一次模型清单。
            void restartSidecar();
            void rpcCall("model/list", {}).catch(() => {});
          }}
        />
      )}
      {/*
       * 远端槽位缺模型配置：同一套引导，但 `targetServer` 让文案指向那台服务器
       * 的 `~/.yi-agent/models.json`。**不能** `restartSidecar()`——那重启的是
       * 本机侧车，远端那份清单根本不会重读，用户还会看到本机会话被踢下线。
       */}
      {remoteNeedsModels && activeRemoteEnvironment !== null && (
        <OnboardingWizard
          targetServer={activeRemoteEnvironment}
          reasons={["model"]}
          call={(m, p) => (rpc() as RpcClient).request(m, p)}
          onConfigureInSettings={() => {
            // 提示条里的「配置模型」：不走向导，直接打开 设置 → 模型 并预选
            // 当前这台远端服务器；关掉提示避免向导压在设置对话框上面。
            setRemoteNeedsModels(false);
            setSettingsInitialModelsSlot(model.environments.activeSlot);
            setSettingsAutoAddRemoteServer(false);
            setSettingsInitialTab("models");
            prefs.setSettingsOpen(true);
          }}
          onDone={() => {
            setRemoteNeedsModels(false);
            // 远端侧车在每次新会话时读清单，无需重启；刷一次下拉即可。
            void rpcCall("model/list", {}).catch(() => {});
          }}
        />
      )}
      <WorkspaceFileOpenerProvider value={fileOpener}>
        <div className="app-shell flex h-screen flex-col bg-surface text-fg">
          <div className="flex min-h-0 flex-1 flex-row overflow-x-hidden">
          {isMobile && sess.sidebarOpen && (
            <div
              className="app-sidebar-backdrop"
              aria-hidden="true"
              onClick={() => sess.setSidebarOpen(false)}
            />
          )}
          {/*
           * 包裹层必须自己也是 flex 容器并带 `min-h-0`。它无条件存在（桌面端只是
           * 没有手机类名），而 `ThreadSidebar` 的 `aside` 是 flex item：若包裹层是
           * 块级容器，`aside` 会按内容取高并溢出这一行，行内随之长高、撑大整个文档，
           * 于是内层 `flex-1 overflow-y-auto` 永远不溢出（不滚动），页面本身却能上下
           * 滑动。`shrink-0` 锁住既有宽度（原先 `flex-basis:auto` 也不收缩），故桌面
           * 与手机布局逐像素不变，仅去掉溢出。
           */}
          {(isMobile || !sess.sidebarCollapsed) && (
            <div
              className={
                isMobile
                  ? `app-sidebar flex min-h-0 shrink-0${sess.sidebarOpen ? " sidebar-open" : ""}`
                  : "flex min-h-0 shrink-0"
              }
            >
              <WorkspaceActionsProvider value={model.workspaceActions}>
                <ThreadSidebar
                  // 只传数据 / UI 状态；26 个动作回调由 Context 提供（见上）。
                  groups={remoteEnabled ? (groupsBySlot[LOCAL_SLOT] ?? []) : sess.groups}
                  workspaces={remoteEnabled ? sess.localWorkspaces : sess.workspaces}
                  currentId={sess.currentId}
                  revealRequest={revealRequest}
                  pinned={remoteEnabled ? (sess.pinnedBySlot[LOCAL_SLOT] ?? []) : sess.pinned}
                  statuses={statuses}
                  runningSubagents={sess.runningSubagents}
                  unread={unread}
                  clientInterrupted={clientInterrupted}
                  tagNames={tagNames}
                  // 已添加的项目才显示「打开看板」与常驻行；未添加的只给「添加看板」。
                  // 按槽位传（远端工作区行按自己槽位查），本机那一份同时走旧字段
                  // 回落，保持既有调用形态不变。
                  kanbanAddedBySlot={kanbanAddedBySlot}
                  kanbanAdded={kanbanAddedBySlot[LOCAL_SLOT] ?? []}
                  // 侧栏那行要能标出「当前看的就是这个项目的板」（带槽位，避免
                  // 同名路径在不同机器上被一起点亮）。
                  activeKanban={kanbanTarget}
                  effectiveWidth={isMobile ? undefined : layoutBudget.sidebarWidth}
                  isMobile={isMobile}
                  onCollapseSidebar={isMobile ? undefined : sess.toggleSidebarCollapsed}
                  // 手机端下拉刷新：线程列表拉到 `null`（未知/失败）算这次刷新失败，
                  // 让指示条给出失败反馈，而不是无声地当作成功。
                  refreshOffline={offline}
                  onRefresh={
                    isMobile
                      ? async () => {
                          const [threads] = await Promise.all([
                            sess.refreshThreads(),
                            sess.refreshWorkspaces(),
                            refreshKanbanAdded().catch(() => null),
                          ]);
                          return threads !== null;
                        }
                      : undefined
                  }
                  statusStale={offline || syncStale}
                  leadAgentEnabled={leadAgentEnabled === true}
                  updater={updater}
                  unifiedWorkspaces={unifiedWorkspaces}
                  remoteEnabled={remoteEnabled}
                  environmentServers={environmentServers}
                  environmentStatuses={environmentStatuses}
                  groupsBySlot={groupsBySlot}
                  activeSlot={model.environments.activeSlot}
                  onConnectRemoteWorkspace={(serverId) =>
                    // 把建连结果交回侧栏：早失败（远端二进制不兼容等）不会让
                    // `connectionState` 离开 `disconnected`，只有靠 Promise 的
                    // 结果才能清掉乐观的「正在连接」态。
                    ensureSlotConnected(serverId)
                  }
                  onRetryRemoteConnect={retryRemoteConnect}
                  onTrustRemoteHost={onTrustRemoteHost}
                  onOpenRemoteSettings={onOpenRemoteSettings}
                  onBrowseRemoteServer={(serverId) => {
                    void browseRemoteServer(serverId);
                  }}
                  onDisconnectRemoteServer={onDisconnectRemoteServer}
                  onRemoveRemoteWorkspace={onRemoveRemoteWorkspace}
                  expandWorkspaceRequest={expandWorkspaceRequest}
                  pendingApprovalsBySlot={pendingApprovalsBySlot}
                />
              </WorkspaceActionsProvider>
            </div>
          )}
          <div className="app-main @container/main relative flex min-w-0 flex-1 flex-col overflow-x-hidden">
            {/*
              通顶壳层的主区拖拽条：`titleBarStyle: "Overlay"` 下窗口没有系统标题栏，
              可拖拽区只能自绘。高度与左侧栏那条对齐（h-9），无底边框，融进
              `bg-surface`。右端是详情面板开关：Tauri 只在拖拽区空白处起拖，按钮
              自身仍可点击。

              移动端由 `[data-mobile="true"] .app-titlebar { display: none }` 收掉，
              与侧栏那条同时隐藏；`.app-main` 的 48px 上内边距仍为抽屉按钮让位。

              这条还托管着侧栏展开按钮与详情面板开关，所以 Windows 上**不能**挂
              `app-titlebar`：那条 CSS 规则（`[data-platform="windows"] .app-titlebar
              { display: none }`）会把整条连同按钮一起隐藏。Windows 由系统绘制原生
              标题栏，只有侧栏那条空的 `.app-titlebar` 拖拽条需要隐藏；这里保留
              flex/h-9 让按钮照常渲染，仅 macOS 才是自绘拖拽区。
            */}
            <div
              data-main-topbar=""
              {...(isMacOS() ? { "data-tauri-drag-region": true } : {})}
              className={
                (isMacOS() ? "app-titlebar " : "") +
                "relative flex h-9 shrink-0 items-center " +
                (!isMobile && sess.sidebarCollapsed
                  ? "justify-between " + (isMacOS() ? "pl-[76px] " : "") + "pr-3"
                  : "justify-end px-3")
              }
            >
              {!isMobile && sess.sidebarCollapsed && (
                <button
                  type="button"
                  data-sidebar-expand=""
                  aria-label={tr("app.aria.sidebarExpand")}
                  title={tr("app.sidebar.expand", { mod: modKeyLabel() })}
                  onClick={sess.toggleSidebarCollapsed}
                  className="flex items-center rounded p-1 text-fg-muted hover:bg-raised/50 hover:text-fg"
                >
                  <svg viewBox="0 0 16 16" className="size-4" fill="currentColor" aria-hidden="true">
                    <path d="M1.5 3.5h13v9h-13v-9Zm1.2 1.2v6.6h3.1V4.7H2.7Zm4.3 0v6.6h6.3V4.7H7Z" />
                  </svg>
                </button>
              )}
              {detailPanelToggleButton}
            </div>
            {/*
              远端组件版本偏斜：这台机器上跑的 yi-agent 比本机旧。非阻塞——不遮
              内容、不动焦点，用户可以照常用着；只有点「升级到本机版本」才动手清
              版本锁并重连。颜色走语义 token（`trace-warning`），亮/暗主题各自换值。
            */}
            {remoteVersionSkewBanner !== null && (
              <div
                role="status"
                data-remote-version-skew=""
                className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-trace-warning/35 bg-trace-warning/10 px-3 py-1.5 text-xs leading-relaxed text-trace-warning"
              >
                <p className="min-w-0 flex-1">
                  {tr("settings.remoteServer.versionSkew.message", {
                    remote: remoteVersionSkewBanner.remoteVersion,
                    local: remoteVersionSkewBanner.localVersion,
                  })}
                </p>
                <div className="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    data-remote-version-skew-upgrade=""
                    className="rounded-md border border-trace-warning/40 px-2 py-0.5 text-xs font-medium transition-colors hover:bg-trace-warning/15 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-trace-warning/40"
                    onClick={remoteVersionSkewBanner.onUpgrade}
                  >
                    {tr("settings.remoteServer.versionSkew.upgrade")}
                  </button>
                  <button
                    type="button"
                    data-remote-version-skew-dismiss=""
                    className="rounded-md px-2 py-0.5 text-xs text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40"
                    onClick={remoteVersionSkewBanner.onDismiss}
                  >
                    {tr("settings.remoteServer.versionSkew.dismiss")}
                  </button>
                </div>
              </div>
            )}
            {isMobile && (
              <button
                type="button"
                aria-label={tr("app.aria.threadList")}
                aria-expanded={sess.sidebarOpen}
                onClick={() => {
                  sess.setSidebarOpen(true);
                  // 打开列表等于用户说「我要看最新的列表」：已连接就顺手对账一次，
                  // 兜住其它端改过列表而本端没收到（或漏收）通知的情况。离线时不发
                  // ——`refreshThreads` 走 `rpc()`，没有客户端时只会安静地返回 null。
                  if (rpc() !== null && status === "connected") {
                    void sess.refreshThreads();
                    void refreshKanbanAdded();
                  }
                }}
                // 手机上的唯一会话入口：44px 触控目标（Apple HIG），浮在主列左上角，
                // 不再占一条常驻的左侧竖条——抽屉本身是 fixed 离屏的，收起时聊天区
                // 因此能拿满整宽。顶部让位内边距由 .app-main 提供（见 index.css），
                // 免得按钮压住首条消息或看板顶栏。
                className="absolute left-1 top-1 z-10 flex size-11 items-center justify-center rounded-md text-fg-muted hover:text-fg"
              >
                <svg
                  viewBox="0 0 16 16"
                  className="size-5"
                  fill="currentColor"
                  aria-hidden="true"
                >
                  <path d="M2 4h12v1.5H2V4Zm0 3.25h12v1.5H2v-1.5ZM2 10.5h12V12H2v-1.5Z" />
                </svg>
              </button>
            )}
            {/*
             项目看板：用户从侧栏点名打开时占满主区域。这是桌面端**唯一**的看板视图
             （会话页里那条折叠看板栏已于 2026-11-26 删除）。放在这里而不是塞进会话
             正文下方，是因为看板属于**项目**：一个项目的板不该跟着某条会话的滚动位置
             走，也不该在没开会话时无处可看。

             点击任意会话即离开看板（见 `selectThread` 开头）：用户点了会话就是想看
             会话。板头的「关闭看板」按钮用于"不切会话、只想退出看板"的情形。
            */}
            {kanbanTarget !== null ? (
              // 看板顶栏（项目名、筛选、刷新、关闭）由 `ProjectKanban` 内部的
              // `KanbanHeader` 负责，这里不再套一层「项目名 + 关闭看板」。
              // `key` 带上槽位：同一路径在不同机器上是两块不同的板，切槽位必须
              // 重挂（否则会沿用上一台机器的板面与刷新定时器）。
              <ProjectKanban
                key={`${kanbanTarget.slot}:${kanbanTarget.project}`}
                enabled
                isMobile={isMobile}
                project={kanbanTarget.project}
                serverLabel={kanbanServerLabel}
                call={kanbanCall}
                onOpenThread={(threadId) => {
                  // 看板卡片指向的是**看板所属槽位**上的会话：先关板、把活动槽位
                  // 对齐过去，再按槽位路由选择（与隐式槽位路由同一入口）。
                  const targetSlot = kanbanTarget.slot;
                  setKanbanTarget(null);
                  focusSlot(targetSlot);
                  void selectThread(threadId, { reveal: true, slot: targetSlot });
                }}
                // 「使用说明」是用户主动重看引导的入口，与「首次自动弹出」
                // 无关：看过一次之后，自动弹窗不会再出现，只能从这里回来。
                // 「并发设置」：一步进到设置的「看板」页（并落到同一台机器），
                // 比让人自己找分类快。
                onOpenSettings={() => {
                  setSettingsInitialKanbanSlot(kanbanTarget.slot);
                  setSettingsInitialTab("kanban");
                  prefs.setSettingsOpen(true);
                }}
                onOpenGuide={() => setKanbanGuideOpen(true)}
                onClose={() => setKanbanTarget(null)}
              />
            ) : (
              /*
                两套主布局共用同一个容器，只换类名：
                - 空会话首页：竖排居中（hero + 限宽输入卡）。
                - 对话态：`flex-1` 的转录区在上，输入区停靠底部。
                输入区（`composerSection`）在两条分支下都是同一个带 key 的子节点，
                React 因此复用同一份 DOM：切布局不会重挂 `MessageInput`，已输入的
                文字、光标、输入法组合态与焦点都不会丢。
              */
              <>
                {/*
                  空会话首页的搜索栏挂在滚动容器**之上**的文档流里：
                  下面那个容器在空首页分支带 `overflow-y-auto`（hero 与输入卡
                  都随之滚动）与 `px-6` 左右内边距，若把整宽带底边框的搜索栏
                  塞进容器，会跟着 hero 一起滚、还被缩进一截。`app-main` 是
                  flex-col，`shrink-0` 的搜索栏因此稳稳占住滚动区上方一行。
                  对话态的搜索栏则挂在转录 scroller 之上（见下方转录分支）。
                */}
                {isHomeEmpty ? searchBar : null}
                <div
                  // 主会话列容器（转录区 + 输入区）：侧栏文件树拖入这里松手即转为
                  // 附件。不挂 `.app-main`——那会把右侧详情栏（含文件树本身）也算进去。
                  ref={fsDrag?.mainSessionDropRef}
                  className={
                    isHomeEmpty
                      ? "relative flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 pt-6 pb-12"
                      : "relative flex min-h-0 min-w-0 flex-1 flex-col"
                  }
                >
                  {isHomeEmpty ? (
                    /*
                     * 空主会话首页：hero，加上（仅在 Cmd+F 后出现的）搜索栏与输入卡。
                     * 没有历史可显示，故不渲染转录容器；`isHomeEmpty` 已含
                     * `approval === null`，审批弹窗也不必进来。hero 只活在这一支里，
                     * 主壳内因此只有一个 `<h1>`。
                     */
                    <HomeHero />
                  ) : (
                    <>
                      {sess.currentId !== null &&
                        ((offline && cachedAt.current.has(sess.currentId)) ||
                          mainSyncing ||
                          mainSyncError !== null) && (
                          <CacheNotice
                            savedAt={cachedAt.current.get(sess.currentId) ?? null}
                            // 不再要求 !offline：冷启动时 offline 为真只是因为握手还没
                            // 走完（status 尚未置 connected），而 syncState 是更强的证据。
                            syncing={mainSyncing}
                            failed={mainSyncError !== null}
                          />
                        )}
                      {/*
                      转录区是审批弹窗的定位作用域：弹窗只盖住历史内容，不盖输入卡片。
                      它曾经挂在 `.app-main`（整个主列）下，`absolute inset-0` 于是连
                      Stop 一起涂黑——一个正在等审批的 turn 在用户眼里变成「点不动」，
                      只能先答审批才能打断。作用域收到这一层后，弹窗的 `inset-0` 只覆盖
                      `flex-1` 的转录列，输入区仍在它下面可用。
                    */}
                      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
                        {/*
                         旁支的返回出口。此前只有 `/back` 一条路，而提示只写在
                         placeholder 与状态栏里——placeholder 一被打字遮住，GUI 上就
                         等于没有出口（用户报的「没有返回按钮」）。

                         放在转录区**之上**而不是给它自己的整行：返回条与消息列共享
                         同一条垂直流，标题栏不让会话内容整体下移一个系统栏的高度。
                         返回是纯本地动作，不停旁支也不发 RPC（spec §1 第 7 条）。
                        */}
                        {conversation.kind === "side" && (
                          <SideBackBar
                            parentTitle={sideParentTitle}
                            onBack={() => sideSessionRef.current.closeSide("back")}
                          />
                        )}
                        {/*
                         会话内搜索只覆盖**父**的转录：旁支正文不在搜索索引里
                         （不进 ThreadStore/搜索/未读/排序，spec §5.1）。在旁支里
                         还显示一条父的搜索栏会让用户以为在搜旁支。

                         放在转录 scroller **之上**的文档流里（不是 absolute 浮在
                         正文上），窄主区下不会遮住消息文字。
                        */}
                        {searchBar}
                        <ErrorBoundary
                          // 切会话必须清掉错误位，否则切到好会话仍是错误页。
                          // 用 resetKey 而不是 key：key 会连 ChatView 一起重挂，
                          // 每次切会话丢滚动位置与展开的 reasoning 块。
                          resetKey={`${sess.currentId ?? "none"}:${transcriptEpoch}`}
                          onError={(e) => console.error("transcript render failed", e)}
                          fallback={
                            <TranscriptPlaceholder
                              kind="crashed"
                              reason={tr("app.transcriptUnrenderable")}
                              // 换 resetKey 才能真的清掉 hasError；只让父组件重渲染
                              // 的话 boundary 会一直停在 fallback 上。
                              onRetry={() => setTranscriptEpoch((n) => n + 1)}
                            />
                          }
                        >
                          {conversation.kind === "side" ? (
                            <ChatView
                              // 旁支的正文是服务端的只读快照，**剥掉**图片与附件：
                              // 旁支不能调 `image/read`，也不该把父的字节流进来。
                              items={sideItemsForChat(conversation.view.items)}
                              // 只放**这一轮**的失败（服务端在帧里给的）；UI 展示已统一
                              // 停靠在输入框上方（SessionErrorBanner），此处不再在转录流末尾重复渲染。
                              error={null}
                              // 旁支没有「重试」语义：它的正文来自快照，失败只说明
                              // 这一轮没答完，没有可以重放的请求。
                              retrying={null}
                              // 合成一个稳定 id：`ChatView` 用它做滚动采集的归属判定，
                              // 而旁支根本不是一条 thread。旁支的媒体已被剥离，所以
                              // 这个 id 不会被当成宿主去读图。
                              threadId={`side:${conversation.view.sideId}`}
                              // 稳定的**拒绝**函数：绝不传父 `rpcCall`。
                              call={rejectImageRead}
                              structuralVersion={
                                sideStructuralVersion.current.get(composerConversationKey) ?? 0
                              }
                              // 搜索只覆盖父会话的转录（旁支正文不在搜索索引里）。
                              query=""
                              anchor={sideAnchors.current.get(composerConversationKey)}
                              onRememberView={(_owner, next) => {
                                // 只存内存、不落盘（spec §5.1）。
                                if (next === null) sideAnchors.current.delete(composerConversationKey);
                                else sideAnchors.current.set(composerConversationKey, next);
                              }}
                              syncing={false}
                              syncError={null}
                              isRemote={isRemoteClient()}
                              scrollerRef={transcriptRef}
                              captureViewRef={captureTranscriptRef}
                            />
                          ) : (
                            <ThreadContentBoundary store={store} threadId={sess.currentId}>
                              {(view) => (
                                <ChatView
                                  items={view?.session.items ?? []}
                                  error={null}
                                  retrying={view?.session.retrying ?? null}
                                  threadId={sess.currentId}
                                  // 稳定的 `rpcCall`（见上），别在这里内联箭头：它会进
                                  // `useImageData` 的依赖数组，换身份即等于每次渲染重拉图片。
                                  call={rpcCall}
                                  // 展开被 `compactToolCalls` 截断的工具卡时按 id 补全文。
                                  // 只给主视图：旁支是只读快照，不能调 `thread/readItem`。
                                  onLoadFullItem={loadFullToolItem}
                                  // 跨会话来信气泡的来源徽标：点击切到来源会话并定位。
                                  onOpenThread={handleOpenIncomingThread}
                                  environmentLabelOf={environmentLabelOf}
                                  structuralVersion={view?.session.structuralVersion ?? 0}
                                  // 折叠态 CoT 走马灯只驱动「仍在流式思考」的那一块：只有尾部
                                  // 且 id 命中 activeReasoningId 的块会拿到 streaming=true，
                                  // 历史块恒为 false，保持 HistoryWindow 冻结不重绘。
                                  activeReasoningId={view?.session.activeReasoningId ?? null}
                                  // 纯文本增长（流式 delta / CoT 摘要）不会动结构版本，但
                                  // 跟随贴底必须知道它：回答被 CoT 块或工具卡顶到非尾部时，
                                  // 「尾部文本」信号恒为空，视口会冻住（真机可复现）。
                                  textVersion={view?.session.textVersion ?? 0}
                                  query={searchQuery}
                                  windowApiRef={transcriptWindowRef}
                                  activeHit={search.activeHit}
                                  anchor={
                                    sess.currentId
                                      ? sess.anchorFor(sess.currentId)
                                      : undefined
                                  }
                                  // 内容是否仍在从服务端补齐：冷会话回放分帧到达，恢复要能分清
                                  // "还没到"（继续等）与"真的没了"（回退到底部）。
                                  // 向上翻页入口（spec §3.4）：仅主视图透传；旁支快照没有分页。
                                  hasOlder={view?.hasOlder}
                                  loadingOlder={view?.loadingOlder}
                                  olderError={view?.olderError}
                                  onLoadOlder={() => {
                                    const id = sess.currentId;
                                    if (id) void loadOlderItems(id);
                                  }}
                                  // 与 `isHomeEmpty` 同源（见上）：两处各写一遍同一段 `store.peek`
                                  // 就会漂移——表现为「会话还在同步，却先闪了一下空首页」。
                                  syncing={mainSyncing}
                                  // 失败原因：非 null 即失败态。有内容时不渲染占位（ChatView 内判）。
                                  syncError={mainSyncError}
                                  onRetrySync={() => {
                                    const id = sess.currentId;
                                    // `forceResume` 跳过 selectThread 的全部早退，是唯一可靠的
                                    // 强制重同步路径（设计 §4.3）。
                                    if (id) void selectThread(id, { forceResume: true });
                                  }}
                                  // 只有远端才渲染骨架屏：桌面端不加任何新视觉元素（设计 §6.1）。
                                  isRemote={isRemoteClient()}
                                  // 每次采集都按**当时屏幕上那条**会话归属（见 ChatView 的属性
                                  // 注释），所以直接透传，不在闭包里另读 currentId。
                                  onRememberView={sess.rememberView}
                                  // 失败卡上的「重试」：按当前会话原地重跑同一条 `runCompact`。
                                  onRetryCompact={handleRetryCompact}
                                  // 用与 `runCompact` 内部那道门**完全一致**的判据禁用重试：只要它会拒绝，
                                  // 按钮就必须变灰，避免留下点了毫无反馈的死按钮。
                                  compactRetryDisabled={Boolean(
                                    view && (view.compacting || isCompactBlockedByTurn(view)),
                                  )}
                                  // 主对话流默认开启可折叠执行过程；旁支 SideChatPanel 刻意不传（保持平铺）。
                                  collapsibleTurnProcess
                                  turnActive={view?.session.turnActive ?? false}
                                  activeTurnId={view?.session.activeTurnId ?? null}
                                  turnTimings={view?.session.turnTimings}
                                  scrollerRef={transcriptRef}
                                  captureViewRef={captureTranscriptRef}
                                  // 桌面端主会话划词引用（侧边聊天内不启用）。
                                  enableTextSelection={!isMobile}
                                  canAskSide={!isMobile && sideCanControl}
                                  pendingQuotes={
                                    draftActive
                                      ? (pendingQuotes[DRAFT_ATTACHMENT_KEY] ?? [])
                                      : sess.currentId
                                        ? (pendingQuotes[sess.currentId] ?? [])
                                        : []
                                  }
                                  activeQuoteId={activeQuoteId}
                                  onAddQuote={onAddQuote}
                                  onAskSideQuote={onAskSideQuote}
                                  onUpdateQuoteComment={onUpdateQuoteComment}
                                  onDeleteQuote={onDeleteQuote}
                                  onCloseQuoteComment={onCloseQuoteComment}
                                  quoteFocusRequest={quoteFocusRequest}
                                />
                              )}
                            </ThreadContentBoundary>
                          )}
                        </ErrorBoundary>
                        {/*
                         左侧空白区时间线（spec §2.1）：作为 `absolute` 兄弟挂在转录区
                         `relative` 容器内，不参与文档流，不影响居中列宽 / 滚动条槽位 /
                         输入框对齐。仅主对话视图挂载；显隐（leftSlack < 48 / 移动端 /
                         无里程碑）由 `TurnMilestoneRail` 自身判定。
                        */}
                        {conversation.kind === "main" && (
                          <ThreadContentBoundary store={store} threadId={sess.currentId}>
                            {(view) => {
                              const items = view?.session.items ?? EMPTY_ITEMS;
                              const milestones = extractTurnMilestones(items, {
                                turnTimings: view?.session.turnTimings,
                                activeTurnId: view?.session.activeTurnId ?? null,
                              });
                              return (
                                <TurnMilestoneRail
                                  milestones={milestones}
                                  scrollerRef={transcriptRef}
                                  isMobile={isMobile}
                                  hasOlder={view?.hasOlder ?? false}
                                  onJump={(milestone) => {
                                    transcriptWindowRef.current?.requestFocus({
                                      index: milestone.index,
                                      before: DEFAULT_LIMITS.buffer,
                                      after: 3 * DEFAULT_LIMITS.buffer,
                                    });
                                  }}
                                />
                              );
                            }}
                          </ThreadContentBoundary>
                        )}
                        {/*
                         父审批的**操作 UI 只在父视图**（spec §4.1）。旁支里显示它
                         会让一次批准落到错误的线程上——approval id 属于父会话。
                         父等待审批这件事由状态栏那句简述提示，详情只能回父看。
                        */}
                        {approval && conversation.kind === "main" && (
                          <ApprovalDialog
                            key={approval.id}
                            request={approval}
                            onDecide={async (decision) => {
                              try {
                                // 审批响应必须回到**发出它的那条连接**：审批 id 只在
                                // 那个 app-server 里有意义。发到别的槽位是一个必然被拒
                                // 的请求。`sourceSlot` 由路由在收到时盖上；老路径（没有
                                // 来源戳）按当前活动槽位兜底。
                                const target =
                                  registryRef.get(
                                    approval.sourceSlot ?? activeSlotRef.current,
                                  ) ?? rpc();
                                await target?.respond(approval.id, decision);
                              } catch (e) {
                                store.setSessionError(
                                  approval.params.thread_id,
                                  formatError(e),
                                );
                              } finally {
                                store.clearApproval(approval.params.thread_id);
                              }
                            }}
                          />
                        )}
                      </div>
                    </>
                  )}
                  {/* 输入卡的横向 gutter 必须与转录滚动容器镜像（见 ChatView 的
                      `px-2.5 @[520px]/main:px-4`）：窄主区收紧到 10px、宽主区恢复 16px，
                      否则窄主列下正文列与输入卡左右缘会错开 6px。 */}
                  <div
                    key="composer"
                    className={
                      isHomeEmpty
                        ? "mb-auto w-full max-w-3xl shrink-0"
                        : "w-full px-2.5 @[520px]/main:px-4"
                    }
                  >
                    <div
                      data-composer-inner=""
                      className={isHomeEmpty ? "w-full" : "mx-auto w-full max-w-3xl"}
                    >
                      {isHomeEmpty && draftActive ? (
                        <div className="mb-2 flex justify-start">
                          <WorkspaceBubble
                            cwd={draftThread.cwd}
                            workspaces={sess.workspaces}
                            unifiedWorkspaces={unifiedWorkspaces}
                            remoteEnabled={remoteEnabled}
                            remoteServers={environmentServers}
                            activeSlot={draftThread.slot ?? LOCAL_SLOT}
                            onSelect={(cwd, serverId) =>
                              onDraftWorkspaceSelect?.(cwd, serverId ?? LOCAL_SLOT)
                            }
                            onBrowse={() => onDraftWorkspaceBrowse?.()}
                            onBrowseRemoteServer={(serverId) => {
                              void browseRemoteServer(serverId);
                            }}
                            onManageRemoteServers={(autoOpenAddForm) =>
                              onOpenRemoteSettings(autoOpenAddForm)
                            }
                            disabled={false}
                          />
                        </div>
                      ) : null}
                      {composerSection}
                    </div>
                  </div>
                </div>
              </>
            )}
            <ApprovalBanner
              items={bannerItems}
              onJump={(id) => void selectThread(id, { reveal: true })}
              onDismiss={() => {
                for (const r of bannerItems)
                  dismissedApprovals.current.add(r.id);
                // 被划掉的是 ref 里的集合；下一帧的 `bannerItems` 计算已能读到它。
                setBannerTick((n) => n + 1);
              }}
            />
            {/* StatusBar 保持无条件渲染：看板只覆盖会话区，状态栏是窗口级的。 */}
            <StatusBar
              cwd={current?.info?.cwd ?? (draftActive ? draftThread.cwd : null)}
              status={status}
              // 远端槽位上常驻一句「你在哪台机器」：会话区与本地一模一样，
              // 不标出来用户会把发往远端的指令当成在本机跑。
              remoteEnvironment={activeRemoteEnvironment}
              // 手机端离线时给出重连的出路：状态栏此刻必然在屏上，与状态显示同源。
              onRepair={
                offline
                  ? () => {
                      // 手动进入不带自动路径的原因文案（那是另一条路的事）。
                      prefs.setRepairNotice(null);
                      prefs.setRepairing(true);
                    }
                  : undefined
              }
              // 旁支没有「自己的标题栏」，当前会话只能借这个已有文本位表达。
              conversationLabel={statusConversationLabel}
              // 累计值是主体；`usage` 快照只作老服务端的兜底。
              // 旁支有它**自己**的一份用量，绝不与父相加（spec §5.1）。
              totals={sideUsageTotals ?? current?.session.usageTotals ?? null}
              subagentTotals={
                sideViewActive
                  ? NO_SUBAGENTS
                  : (current?.session.subagentTotals ?? NO_SUBAGENTS)
              }
              subagentCount={sideViewActive ? 0 : sess.railRows.length}
              // 旁支没有「最后一轮快照」这个概念，也不该拿父的去兜底。
              fallbackUsage={sideViewActive ? null : (current?.session.usage ?? null)}
              // 切换会话（含旁支换代）时数字直接跳终值，不从上一个会话滚过来。
              usageId={sideViewActive ? composerConversationKey : sess.currentId}
              // 推理速率徽章：开关打开、且不在旁支视图里才给（旁支没有
              // 自己的遥测，拿父会话的读数会指认错对象）。
              // `tokPerSec` 取本会话展示用的 Decode 速率（跨回合保留上次测出的值）；
              // 从未测出有效速率时为 null，徽章整体不渲染，状态栏不会出现 `-- tok/s`。
              inferenceBadge={
                inferenceTelemetryEnabled && !sideViewActive
                  ? {
                      tokPerSec: telemetrySnapshot?.decodeTokPerSec ?? null,
                      active:
                        (telemetrySnapshot?.liveTokPerSec ?? null) !== null &&
                        telemetrySnapshot?.phase !== "idle",
                      onClick: openInferenceTab,
                    }
                  : null
              }
              // 持久模式徽章：只看当前活动根会话（旁支没有自己的持久模式，
              // 拿父会话的徽章会指认错对象）。休眠中优先于「已开启」显示；
              // 关闭时传 null → 整块不渲染，普通会话状态栏逐像素不变。
              persistentBadge={
                sideViewActive
                  ? null
                  : draftActive
                    ? draftThread?.persistentMode
                      ? { mode: "persistent" }
                      : null
                    : current === null
                      ? null
                      : current.sleeping !== null
                        ? {
                            mode: "sleeping",
                            seconds: current.sleeping.seconds,
                            ...(current.sleeping.reason !== undefined
                              ? { reason: current.sleeping.reason }
                              : {}),
                          }
                        : current.persistentMode
                          ? { mode: "persistent" }
                          : null
              }
            />
          </div>
          {/*
          右侧详情栏：浏览器式工作区标签页，与左侧会话侧栏同级的独立列。
          初始只有一个「新建标签页」启动器标签，单例标签（子 agent / 文件 /
          后台进程 / 推理速度 / 实时演播台）要从启动器或快捷键打开；
          标签状态由 `useWorkspaceTabs` 按会话隔离。子 agent 的卡片列表与轨迹详情
          都收在这个栏的「子 agent」标签内。
          可见性由主区顶部拖拽条右端那颗图标管（`panelOpen`）；手机端不渲染（窄屏
          上它会挤没聊天区，与侧栏同一理由）。
        */}
          {sess.currentId && sess.panelOpen && !isMobile ? (
            <ThreadDetailPanel
              workspaceTabs={workspaceTabs}
              threadId={sess.currentId}
              workspaceRoot={current?.info?.cwd ?? null}
              call={rpcCall}
              onClose={() => closeSubagentPanel()}
              mainDropTargetRef={
                conversation.kind === "main" && (Boolean(sess.currentId) || draftActive)
                  ? fsDrag?.mainSessionDropRef
                  : undefined
              }
              onMainSessionDragOverChange={fsDrag?.onMainSessionDragOverChange}
              onDropToMainSession={fsDrag?.onDropToMainSession}
              sideChatEnabled={composerConversation.supported}
              onOpenSideChat={openSideFromTab}
              onCloseSideChat={closeSideFromTab}
              sideChatProps={{
                side: activeSide,
                phase: sideSessionRef.current.phase,
                openError: sideSessionRef.current.error,
                notice: activeSide?.notice ?? sideNotice,
                pendingSideQuote,
                quoteRevision: sideQuoteRevision,
                onClearQuote: onClearSideQuote,
                onSubmit: (text, rawDraft) =>
                  sideSessionRef.current.submit(text, rawDraft),
                onSideCommand: runSideCommand,
                supported: composerConversation.supported,
                canControl: sideCanControl,
                onStop: () => void sideSessionRef.current.stop(),
                onDismissError: () => sideSessionRef.current.dismissError(),
                draft: activeSide?.draft ?? "",
                onDraftChange: (text) => sideSessionRef.current.setDraft(text),
                structuralVersion: sideStructuralVersionValue,
                isRemote: isRemoteClient(),
              }}
              // 开关与快照都在这里一次性交给面板：面板本身不持有开关，
              // 也不决定何时可用——门控只有一个来源。
              inferenceTelemetryEnabled={inferenceTelemetryEnabled}
              inferenceProps={
                inferenceTelemetryEnabled && !sideViewActive
                  ? {
                      // 旁支没有自己的遥测：快照是主会话的，旁支视图下同样
                      // 不给（与状态栏徽章同一判据，两处不能各说一套）。
                      // `telemetrySnapshot` 在开关刚开、快照还没到时可能为
                      // null：空快照让面板渲染空态，而不是崩溃。
                      snapshot: telemetrySnapshot ?? EMPTY_INFERENCE_SNAPSHOT,
                    }
                  : undefined
              }
              railRows={panelRailRows}
              activeCount={panelActiveChildren}
              selectedTaskId={trace.view.selected?.taskId ?? null}
              onOpenTask={(taskId) => openSubagentTask(sess.currentId!, taskId)}
              traceProps={
                trace.view.selected !== null && trace.view.actions !== null
                  ? {
                      // 身份键带槽位与服务端绑定代际：换机器后即使 taskId 相同，
                      // 也是另一个视图（折叠状态、滚动窗都重来）。
                      identityKey: traceTargetKey(trace.view.selected),
                      taskId: trace.view.selected.taskId,
                      row:
                        railStore
                          .get(trace.view.selected.threadId)
                          .find((r) => r.taskId === trace.view.selected!.taskId) ?? null,
                      parent: parentOf(railStore.get(trace.view.selected.threadId), trace.view.selected.taskId),
                      children: childrenOf(
                        railStore.get(trace.view.selected.threadId),
                        trace.view.selected.taskId,
                      ),
                      subscription: trace.view.subscription,
                      actions: trace.view.actions,
                      onDrill: (taskId: string) =>
                        openSubagentTask(trace.view.selected!.threadId, taskId),
                      onBack: leaveSubagentTask,
                      onRetry: () => trace.controller.retry(),
                      // 动作一律传**捕获的**目标：回调里的 `trace.view.selected`
                      // 可能已经是下一次选择了，拿它去写就是把消息发给别人。
                      onDraftChange: (text: string) =>
                        trace.controller.setDraft(trace.view.selected!, text),
                      onSend: () => trace.controller.send(trace.view.selected!),
                      onPreview: () => trace.controller.preview(trace.view.selected!),
                      onConfirm: () => trace.controller.confirm(trace.view.selected!),
                      onDismiss: () => trace.controller.dismiss(trace.view.selected!),
                    }
                  : null
              }
              processProps={{
                processes: proc.processes,
                selectedProcessId: proc.openProcessId,
                onOpenProcess: (processId) => {
                  proc.setOpenProcessId(processId);
                  proc.setProcessOutput(null);
                },
                onCloseProcess: () => {
                  proc.setOpenProcessId(null);
                  proc.setProcessOutput(null);
                },
                output: proc.processOutput,
                onKill: async () => {
                  try {
                    await rpc()?.request("process/kill", {
                      thread_id: sess.currentId,
                      process_id: proc.openProcessId,
                    });
                  } finally {
                    // 无论成败都重拉:失败时列表会保持原状态,不留下假象。
                    await proc.refreshProcesses(sess.currentId!);
                  }
                },
              }}
              isMobile={isMobile}
              effectiveWidth={layoutBudget.detailWidth}
              livePreviewEnabled={preview.enabled}
              previewProps={preview.props}
            />
          ) : null}
        </div>
      </div>
      </WorkspaceFileOpenerProvider>
      {/*
        新手引导弹窗与设置页同级挂在顶层：它是全屏遮罩，必须盖住主区域的看板
        与会话，挂在看板内部会被布局裁掉。`open` 控制显隐，关闭时组件不渲染。
      */}
      <KanbanGuideModal
        open={kanbanGuideOpen}
        // 检测 superpowers 时问的是「这个项目下装了哪些 skill」：项目级与用户级
        // 根都要算，所以带上当前看板项目（没有看板时回落到当前会话的 cwd）。
        project={kanbanTarget?.project ?? current?.info?.cwd ?? null}
        // 检测必须问**看板目标所属槽位**那台机器：`rpcCall` 走的是活动槽位，远端
        // 板上的项目路径在本机并不存在（反之亦然），问错机器会把「装了」判成
        // 「没装」，引导于是永远弹给已经装好的用户。没有看板目标（引导讲的是通用
        // 用法，跟着当前会话走）时仍用 `rpcCall`——`kanbanCall` 在没有目标时会直接
        // 抛「已断开」，不能用。
        rpcCall={kanbanTarget ? kanbanCall : rpcCall}
        onClose={closeKanbanGuide}
        onInstallSuperpowers={installSuperpowers}
      />
      <SettingsDialog
        open={prefs.settingsOpen}
        onServerRemoved={onRemoteServerRemoved}
        // 手机端把设置改成全屏页（见 index.css 的 [data-mobile="true"] .settings-shell）。
        // 复用上面已有的 `isMobile`，不在这里新探测。
        isMobile={isMobile}
        theme={prefs.theme}
        onThemeChange={prefs.changeTheme}
        fontScale={prefs.fontScale}
        onFontScaleChange={prefs.changeFontScale}
        // 界面语言（三态偏好）：`prefs` 负责落盘与回滚，这里只接线。
        language={prefs.language}
        onLanguageChange={prefs.changeLanguage}
        // 「特色功能」页的灵动岛开关。**手机端整节不传**：浮窗是桌面上的东西，
        // 手机上既看不到也拨不动（子组件同样按 isMobile 收成空状态，两处防呆）。
        // 灵动岛是 Tauri 桌面壳的能力（浮窗由壳建），纯浏览器桌面同样没有，
        // 故这里按 `isTauriRuntime()` 与 `isMobile` 两个闸门一起收。
        dynamicIslandEnabled={
          isTauriRuntime() && !isMobile ? islandEnabled === true : undefined
        }
        onToggleDynamicIsland={
          isTauriRuntime() && !isMobile ? onToggleDynamicIsland : undefined
        }
        // 「特色功能」页的推理速度可视化开关：与灵动岛同一口径，手机端整项不传。
        inferenceTelemetryEnabled={isMobile ? undefined : inferenceTelemetryEnabled}
        onToggleInferenceTelemetry={isMobile ? undefined : onToggleInferenceTelemetry}
        // 「特色功能」页的实时演播台开关：与推理速度可视化同一口径，手机端整项不传。
        liveStageEnabled={isMobile ? undefined : liveStageEnabled}
        onToggleLiveStage={isMobile ? undefined : onToggleLiveStage}
        // 「特色功能」页的 CES Demo 模式开关：与实时演播台同一口径，手机端整项不传。
        cesDemoEnabled={isMobile ? undefined : cesDemoEnabled}
        onToggleCesDemo={isMobile ? undefined : onToggleCesDemo}
        // 看板顶栏来时落到「看板」页（并预选看板所属槽位）；关闭时清掉，下次
        // 普通打开仍回通用页、且不再拽到远端目标。
        initialTab={settingsInitialTab}
        initialModelsSlot={settingsInitialModelsSlot}
        initialKanbanSlot={settingsInitialKanbanSlot}
        autoAddRemoteServer={settingsAutoAddRemoteServer}
        remoteEnabled={remoteEnabled}
        remoteServers={environmentServers}
        onBrowseRemoteServer={browseRemoteServer}
        onRemoveRemoteWorkspace={onRemoveRemoteWorkspace}
        onConnectServer={ensureSlotConnected}
        onClose={() => {
          // 跳转状态一并清掉：否则下次普通打开会莫名落到上次的 Tab/目标，
          // 或（autoAdd）又弹出一张新增服务器表单。
          setSettingsInitialTab(undefined);
          setSettingsInitialModelsSlot(null);
          setSettingsInitialKanbanSlot(null);
          setSettingsAutoAddRemoteServer(false);
          prefs.setSettingsOpen(false);
        }}
        // 远端槽位下告诉「模型」Tab 当前读写的是哪台服务器的 models.json。
        modelsTargetServer={activeRemoteEnvironment}
        // 技能三层根同样按项目解析（`<项目>/.yi-agent/skills`），候选与默认值直接
        // 复用同一份项目列表——两者指的都是「项目目录下的 .yi-agent」，来源分叉会让
        // 用户在两个面板里看到不同的项目列表。
        skillsProjects={projectPaths(sess.workspaces)}
        skillsDefaultProject={current?.info?.cwd}
        // MCP 的配置也是项目级文件（<项目>/.yi-agent/mcp.json），候选与默认值直接
        // 复用技能那份——两者指的都是「项目目录下的 .yi-agent」，来源分叉会让
        // 用户在两个面板里看到不同的项目列表。
        mcpProjects={projectPaths(sess.workspaces)}
        mcpDefaultProject={current?.info?.cwd}
        // 写盘后立刻让**当前会话**重载工具集：不点名的话，服务端只写盘，
        // 用户会以为开关没生效（这一轮仍用旧工具集，直到重启）。
        mcpThreadId={sess.currentId ?? undefined}
        mcpThreadProject={current?.info?.cwd}
        relayUrl={prefs.relayUrl}
        // Tauri 桌面宿主才给保存接缝（写侧车配置经 Tauri 命令）；纯浏览器与
        // iOS（ws 客户端）都没有这条宿主能力。
        saveRelayUrl={isTauriRuntime() ? prefs.saveRelayUrl : undefined}
        tagNames={tagNames}
        saveTagName={saveTagName}
        // `null`（尚未读到）按 undefined 传：Tab 不出现，读回来是 dev 才出现。
        buildKind={buildKind ?? undefined}
        appVersion={appVersion ?? undefined}
      />
    </>
  );

  return <>{body}</>;
}
