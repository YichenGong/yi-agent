import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { isIos, isRemoteClient, isTauriRuntime } from "./lib/platform";
import { resolveAppVersion } from "./lib/appVersion";
import { isRemoteVersionOutdated } from "./lib/remoteVersionSkew";
import { storedRemoteConfig } from "./lib/remoteConfig";
import { useIsMobile } from "./lib/useIsMobile";
import { useMobileViewport } from "./hooks/useMobileViewport";
import { useInThreadSearch } from "./hooks/useInThreadSearch";
import { useAppRpcSeams } from "./hooks/useAppServices";
import { createNotificationRouter } from "./hooks/notificationRouter";
import { createHandshakeRecovery } from "./hooks/handshakeRecovery";
import { createConnectionLifecycle } from "./hooks/connectionLifecycle";
import { PeerRelayHub } from "./lib/peerRelay";
import { peerRelayConnectedSlots, peerRelaySlotLabel } from "./lib/peerRelayHost";
import { useProcessState } from "./hooks/useProcessState";
import { usePreviewState } from "./hooks/usePreviewState";
import { useSessionState } from "./hooks/useSessionState";
import { useSubagentRailVersion, useThreadHasContent, useThreadStoreSummaryVersion } from "./hooks/useThreadStore";
import { useSubagentTrace } from "./hooks/useSubagentTrace";
import {
  useWorkspaceTabs,
  type SingletonTabKind,
} from "./hooks/useWorkspaceTabs";
import { useThreadSelection, type SelectThreadOptions } from "./hooks/useThreadSelection";
import { useSelectionLedger } from "./hooks/appLedgers";
import type {
  ConnectionContext,
  ContentCacheLedger,
} from "./hooks/appLedgers";
import { useThreadMutations } from "./hooks/useThreadMutations";
import { useComposerActions } from "./hooks/useComposerActions";
import { useAppShortcuts } from "./hooks/useAppShortcuts";
import { useSettingsState } from "./hooks/useSettingsState";
import { useContentCache } from "./hooks/useContentCache";
import { useDraftThreadLifecycle } from "./hooks/useDraftThreadLifecycle";
import { I18nProvider, t as translate } from "./lib/i18n";
import {
  InferenceTelemetryStore,
  writeInferenceTelemetry,
  type ThreadTelemetrySnapshot,
} from "./lib/inferenceTelemetry";
import { writeLiveStage } from "./lib/preview";
import { writeCesDemo } from "./lib/cesDemo";
import { resolveLanguage } from "./lib/language";
import { setSlashPersistentEnabled } from "./lib/slash";
import { RpcClient, type RequestFn } from "./lib/rpc";
import { ThreadStore, type ThreadView as ThreadView_ } from "./lib/threadStore";
import type { DraftInlineLink } from "./lib/inlineLinks";
import { reconcileLinksAfterTextChange } from "./lib/inlineLinks";
import { DRAFT_ATTACHMENT_KEY, type DraftThread } from "./lib/draftThread";
import type { PendingQuote, PendingSideQuote } from "./lib/textQuoteAnchor";
import { ClientRegistry } from "./lib/clientRegistry";
import { useSideSession } from "./hooks/useSideSession";
import { useAppUpdater } from "./hooks/useAppUpdater";
import { parseSideCapability, SideCapabilityRegistry } from "./lib/sideCapability";
import { describeCloseReason } from "./lib/sideCommands";
import { LOCAL_SLOT, type Slot } from "./lib/slots";
import { isSameKanbanTarget, type KanbanTarget } from "./lib/kanbanTarget";
import type { ApprovalRequest as ApprovalRequest_ } from "./lib/protocol";

import { transportFactory } from "./transportFactory";
import {
  hasSeenKanbanGuide,
  markKanbanGuideSeen,
} from "./lib/kanbanGuide";
import type {
  ThreadStatus,
  ThreadSummary,
  TurnStatus,
  WorkspaceGroup,
} from "./lib/protocol";
import {
  activeSubagentCount,
  SubagentRailStore,
} from "./lib/subagents";
import { activeProcessCount, aggregateProcessStatus } from "./lib/processes";
import { resolveTagNames, type TagId } from "./lib/threadTags";
import { SubscriptionWindow } from "./lib/subscriptionWindow";
import { TranscriptResidencyTracker } from "./lib/transcriptEviction";
import type { UsageTotals } from "./lib/protocol";
import type { ThreadFsEntry } from "./lib/protocol";
import type { CurrentConversation } from "./lib/currentConversation";
import type { ImageReadCall } from "./lib/useImageData";
import type { ViewAnchor } from "./lib/viewAnchor";
import { ConnectionError } from "./lib/connectionError";
import { formatError } from "./lib/errorMessage";
import {
  classifyDroppedPaths,
  pendingAttachmentFromFsEntry,
  type PendingAttachment,
} from "./lib/attachmentLimits";
import { onRuntimeSettingsInvalidated } from "./lib/runtimeSettingsBus";
import { installContextMenuGuard } from "./lib/contextMenuGuard";
import type { ThreadMode } from "./lib/threadPermissionMode";
import type { SettingsTabId } from "./components/SettingsDialog";
import { needsPairing } from "./components/PairingScreen";
import { consumePairCodeFromUrl } from "./lib/pairingUrl";
import { readListCache, DESKTOP_THREAD_LIST_CACHE_KEY } from "./lib/sessionCache";
import { resetCacheScope } from "./lib/cacheScope";
import {
  contentFingerprintOf,
  normalizeForCache,
} from "./lib/contentStore";
import {
  REMOTE_HISTORY_LIMITS,
  type ReadItemsResponse,
} from "./lib/remoteHistory";
import {
  AppServicesProvider,
  type AppServices,
} from "./contexts/AppServicesContext";
import { defaultHostInvoke } from "./RemoteSettings";
import { createDragDropRouter, type DragDropRouter } from "./lib/dragDropRouter";
import { DragDropProvider, useDragDropTarget } from "./contexts/DragDropContext";
import { useRemoteEnvironments } from "./hooks/useRemoteEnvironments";
import { mergeUnifiedWorkspaces } from "./lib/unifiedWorkspace";
import { useWorkspaceActions } from "./hooks/useWorkspaceActions";
import { useDynamicIsland } from "./hooks/useDynamicIsland";
import { useSlotSwitching } from "./hooks/useSlotSwitching";
import { useSideCommands } from "./hooks/useSideCommands";
import { subscribeDragDrop } from "./lib/dragDropSubscribe";
import { insertDroppedPaths } from "./lib/droppedPaths";
import { PairingShell } from "./components/PairingShell";
import { evictIdleTranscripts as evictIdleTranscriptsImpl } from "./lib/evictIdleTranscripts";
import { adoptReadItems, adoptReadPayloadIntoView } from "./lib/adoptReadItems";
import { getVersion } from "@tauri-apps/api/app";
import { MainLayout, type MainLayoutModel } from "./components/MainLayout";

/**
 * Read the persisted permission mode for a thread from the `thread/listAll`
 * response. `thread/resume`/`thread/start` responses do not carry the mode, so it
 * is read back from the listing. Returns `null` when the thread is absent from
 * the listing (so callers never mistake "unknown" for "normal"); a present
 * thread with an omitted `permission_mode` (legacy) is treated as "normal".
 *
 * 置顶会话同时存在于顶层 `pinned` 与它自己的分组内（服务端为向后兼容不摘除），
 * 两个来源都要扫：任一侧缺失都不能让模式回读落空。
 */
function modeForThread(
  groups: WorkspaceGroup[],
  pinned: ThreadSummary[],
  id: string,
): ThreadMode | null {
  const t =
    pinned.find((th) => th.thread_id === id) ??
    groups.flatMap((g) => g.threads).find((th) => th.thread_id === id);
  return t ? (t.permission_mode ?? "normal") : null;
}




/**
 * 引导写盘后重启侧车，让新 `.env` 生效（侧车启动时把 `cfg`/清单读进内存）。
 * 远端/网页客户端没有 Tauri 也没有侧车，直接跳过；重启失败也不阻塞——配置
 * 已在磁盘上，宿主重启后自然生效。
 */
async function restartSidecar() {
  if (isRemoteClient()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("restart_sidecar");
  } catch {
    // 见上：失败不阻塞。
  }
}

// 文案本体移进 `lib/repairCopy.ts`（hook 也要用，留在这里会形成环）；此处
// 保留同名 re-export，既有 import 点与测试断言都不用改。
export { REPAIR_REMOVED_TEXT } from "./lib/repairCopy";

/**
 * 冷态首次发送时，「运行环境正在准备」提示的延迟上屏时间（毫秒）。
 *
 * 唤醒通常只要几十到一两百毫秒，立刻上屏再清掉只会让用户看到一闪。拖过这个
 * 窗口仍在等才值得提示；窗口内就绪则全程不弹（spec §3.2）。
 */
export const PREPARING_NOTICE_DELAY_MS = 400;

export default function App() {
  // Per-thread state lives in a mutable store; the `force` tick is how React
  // learns that a view changed (the views are mutated in place, not setState'd).
  // 远端默认 "cold"：命中本地缓存（cache_none）的会话不会走 readonly_tail，若默认
  // "active" 会让首次发送/压缩跳过懒激活直接撞 unknown_thread。
  const storeRef = useRef<ThreadStore | null>(null);
  if (storeRef.current === null) {
    storeRef.current = new ThreadStore(isRemoteClient() ? "cold" : "active");
  }
  const store = storeRef.current;
  // Per-thread state lives in a mutable store; the views are mutated in place, so
  // React learns about changes through the store's version channels. App only
  // subscribes to the **summary** channel (sidebar rows, badges, approvals, turn
  // boundaries): streaming deltas and drafts never bump it, so they no longer
  // re-render the whole tree. The transcript subtree subscribes to the per-thread
  // content channel itself (see `ThreadContentBoundary`).
  const summaryVersion = useThreadStoreSummaryVersion(store);
  // 转录区 boundary 的重试计数：boundary 的 hasError 一旦置位就粘住，
  // 重试必须换 resetKey 才清得掉。用独立的计数器而不是复用一个现有值，
  // 是为了让「切换会话」与「点重试」两条复位路径互不干扰。
  const [transcriptEpoch, setTranscriptEpoch] = useState(0);
  /**
   * 按槽位持有连接（本地 + 每个已连接的远端项目）。
   *
   * `clientRef` 仍然存在，但语义收窄成「**当前活动槽位**的客户端」：全文几十处
   * 读取点都是「当前项目」语义，让它们继续读同一个名字，比逐个改成
   * `registry.current()` 安全得多——那批改动里混入一处误改就是跨项目写错数据。
   * 连接管理（建连/重连/dispose/全局只读）一律走注册表。
   */
  const registryRef = useRef(new ClientRegistry<RpcClient>());
  /**
   * 每条连接的旁支能力（`capabilities.side_conversation_v2` + scope）。
   *
   * 按 **client 身份**登记：手机为主项目与每个远端项目各建一条连接，各条的能力
   * 位互不相干；同槽位重连后是一个新 client，旧答案随之失效。
   */
  const sideCapabilityRef = useRef(new SideCapabilityRegistry());
  /**
   * 导航代数：切会话 / 切项目 / 切宿主时递增。
   *
   * `useSideSession.open()` 在途时若它变了，迟到的 `side/open` 回包必须补发
   * `side/close({ sideId })` 并丢弃，绝不能把用户拽回一条已经离开的旁问。
   */
  const [navRev, setNavRev] = useState(0);
  /** 递增导航代数并触发重渲染（`useSideSession` 以它为依赖比对迟到回包）。 */
  const bumpNavRev = useCallback(() => setNavRev((n) => n + 1), []);

  /**
   * 卸载终结检查排下的定时器（spec §6.4）。
   *
   * 用 ref 而不是局部变量：StrictMode 的 cleanup 与紧接着的重新挂载是两次
   * 不同的 effect 调用，只有共享的 ref 才能让后一次撤销前一次。
   */
  const pendingSideTermination = useRef<ReturnType<typeof setTimeout> | null>(null);

  /**
   * 刚刚被**服务端**关闭的旁问原因（`side/closed`）。
   *
   * 它必须活过紧跟着的那次「切会话/离开旁问就清提示」的 effect：`side/closed`
   * 会让 `active` 立刻变 `null`，清理 effect 随之把 `sideNotice` 抹掉，用户就
   * 永远看不到「为什么旁问突然没了」。所以记一个 ref，清理 effect 见到它时
   * 保留这条提示（只豁免一次）。
   */
  const closedReason = useRef<string | null>(null);


  /**
   * 旁支作用域里的一行提示（`/help`、`/config`、`/usage` 的输出）。
   *
   * 与主会话的 `session.notice` 分开：旁支没有 `Session`，也不该把内容写进父的
   * 转录。切走时清掉——提示属于那一次操作，跟到另一条会话上会误导。
   *
   * **必须声明在 `needsPairing`/`repairing` 那两个早退之前**：它们在上面的
   * `return` 里，把 hook 放到后面会让「配对界面 ↔ 主界面」切换时 hook 数量变化，
   * React 直接抛「Rendered fewer hooks than expected」。
   */
  const [sideNotice, setSideNotice] = useState<string | null>(null);

  /**
   * 旁支的滚动锚：**只存内存、不进父的持久化位置表**（spec §5.1）。
   *
   * 父的锚点按 `threadId` 落盘，旁支没有 threadId（它根本不是一条 thread）。用
   * 会话键做键，切走再回来落在原处；换代即换键，旧的自然失效。
   */
  const sideAnchors = useRef(new Map<string, ViewAnchor>());
  /** 旁支正文的结构版本：`items` 是可变数组，插入/替换要靠一个数字让 memo 重算。 */
  const sideStructuralVersion = useRef(new Map<string, number>());
  const sideLastShape = useRef(new Map<string, string>());

  /**
   * 旁支的图片读取**一律拒绝**：旁支正文已经剥掉媒体引用（`sideItemsForChat`），
   * 这道函数只是 `ImageReadCall` 类型上必填的那个接缝。绝不传父的 `rpcCall`
   * ——那会拿宿主去读一张属于父会话、在旁支进程里根本不存在的图。
   */
  const rejectImageRead = useMemo<ImageReadCall>(
    () => () => Promise.reject(new Error(translate("app.sideImageReadForbidden"))),
    [],
  );

  /**
   * 摘掉某槽位的跨端中继注册（由生命周期闭包在 effect 里赋值）。
   *
   * 槽位被摘掉（断开/删除远端服务器、关掉远端总闸）时必须先摘注册再销毁连接：
   * 只 `registry.remove` 的话，中继表里会留下指向已销毁连接的闭包。
   */
  const detachPeerRelayRef = useRef<(slot: Slot) => void>(() => {});
  /**
   * 摘掉一个槽位的客户端（含跨端中继注册）。
   *
   * 「先摘中继注册、再销毁连接」这个顺序收在一处，免得各个断开入口各写一遍
   * 而漏掉前一步。所有「用户主动断开/删除远端」的路径都走它。
   */
  const dropSlotClient = useCallback((slot: Slot) => {
    detachPeerRelayRef.current(slot);
    registryRef.current.remove(slot);
  }, []);
  /** 摘掉全部远端槽位的客户端（关掉远端总闸时用；本机槽位不动）。 */
  const dropRemoteSlotClients = useCallback(() => {
    for (const slot of registryRef.current.keys()) {
      if (slot !== LOCAL_SLOT) dropSlotClient(slot);
    }
  }, [dropSlotClient]);
  const clientRef = useRef<RpcClient | null>(null);
  /** 当前活动槽位：本地是 `local`，切到某台 SSH 服务器时换成它的 server id。 */
  const activeSlotRef = useRef<Slot>(LOCAL_SLOT);
  /**
   * 槽位建连 / 焦点对齐的早期 ref 桥。
   *
   * `useSlotSwitching` 声明在 App 后部（依赖一批 ref），而草稿生命周期（约 1649
   * 行）、`useThreadMutations`（约 1989 行）与灵动岛都需要 `ensureSlotConnected`
   * / `focusSlot`。用 ref 转发，声明后立即赋值（见 `useSlotSwitching` 之后），
   * 调用只发生在用户交互/异步回调之后，届时已指向真实实现。
   */
  const ensureSlotConnectedForIslandRef = useRef<
    (slot: Slot) => Promise<RpcClient | null>
  >(async () => null);
  const focusSlotForIslandRef = useRef<(slot: Slot) => void>(() => {});
  /**
   * 活动槽位的 React 影子，**只**由 `switchSlot` 写。
   *
   * 需要一个 state 而不是只读 ref：环境徽章、侧栏切换器、空态文案都要随它重绘。
   * 但它**不是**判据——所有逻辑判定一律读 `activeSlotRef.current`，否则一个在途
   * 的 `switchSlot` 会让两处看到不同的「当前槽位」。
   */
  const [activeSlot, setActiveSlot] = useState<Slot>(LOCAL_SLOT);
  /**
   * 每个槽位上次的会话 id。
   *
   * 切走再切回来要停在原来那条会话上：远端服务器上「本机的那条 t-1」根本不存在，
   * 不按槽位记忆就会每次切回都退回该槽位列表的第一条，把用户从正在读的位置踢走。
   * 记住的是**本会话内**的选择，不落盘——跨进程恢复由 `selectedThread` 负责。
   */
  const slotThreadMemory = useRef<Map<Slot, string | null>>(new Map());
  /**
   * `switchSlot` 的调用序号，用来判定「这次切换是否已经过时」。
   *
   * 切换里要 `await` 建连与握手（远端可能要等安装上传），期间用户可能又切了
   * 一次。每次进入都自增，`await` 之后核对；不是最后一次就只保留建连，丢掉
   * 视图收尾动作（否则会用新槽位的连接去打开旧槽位记住的会话）。
   */
  const switchRunRef = useRef(0);
  /**
   * 后台槽位（非活动）上到达的审批，按槽位排队。
   *
   * 不直接弹框：在「本机」界面上批准一台 SSH 服务器的命令，而对话框里没有任何
   * 东西说明来源，是一次静默的错配。切换器据此亮红点，用户切过去时由
   * `switchSlot` 把队首弹出来。
   */
  const [pendingApprovalsBySlot, setPendingApprovalsBySlot] = useState<
    Record<Slot, ApprovalRequest_[]>
  >({});
  /**
   * 后台待审批队列的 live 影子。`switchSlot` 跨多个 `await` 后再弹出队首时，
   * 绝不能读闭包快照——否则 `await` 期间新到的审批会被旧快照覆盖丢失。
   */
  const pendingApprovalsRef = useRef<Record<Slot, ApprovalRequest_[]>>({});
  pendingApprovalsRef.current = pendingApprovalsBySlot;
  /**
   * 环境切换器的数据源（`remote_list` + `remote_status` + 状态事件订阅）。
   *
   * 整簇逻辑与它的两个「保住引用稳定」比较器都搬进 hook：它们只服务
   * `EnvironmentSwitcher`，与 App 其余状态没有交集。
   */
  const remoteEnvironments = useRemoteEnvironments();
  // `refreshKanbanAdded` / 生命周期回调要保持稳定身份并读最新状态，故把远端
  // 开关与状态行镜像进 ref（与下面 `kanbanAddedBySlot` 同口径）。
  const remoteEnabledRef = useRef(remoteEnvironments.enabled);
  remoteEnabledRef.current = remoteEnvironments.enabled;
  const remoteStatusesRef = useRef(remoteEnvironments.statuses);
  remoteStatusesRef.current = remoteEnvironments.statuses;
  // 闸门未读到（`null`）与「关着」在界面上等价：都不渲染环境 UI。
  const remoteEnabled = remoteEnvironments.enabled === true;
  const environmentServers = remoteEnvironments.servers;
  const environmentStatuses = remoteEnvironments.statuses;
  const refreshRemoteEnvironments = remoteEnvironments.refresh;
  /**
   * 远端目录选择器的开合。远端槽位下「打开项目」不能弹本机对话框，改由服务端
   * `fs/listDir` 浏览（那台机器上的路径本机根本不存在）。
   */
  const [remotePickerOpen, setRemotePickerOpen] = useState(false);
  /**
   * 目录选择器当前浏览的是哪个槽位。
   *
   * 默认 `local`；Task 6 的远程工作区右键 / 新建会话菜单会在打开前把它设成
   * 目标服务器 id，这样用户即使正看着本机会话，也能浏览远端机器的磁盘。
   * 旧的浏览入口仍按活动槽位打开（见 `useThreadMutations` 的 `setRemotePickerSlot`
   * 调用），保持既有行为。
   */
  const [remotePickerSlot, setRemotePickerSlot] = useState<Slot>(LOCAL_SLOT);
  /** `remotePickerSlot` 的 ref 影子：确认目录时按它决定路由到哪台服务器。 */
  const remotePickerSlotRef = useRef<Slot>(LOCAL_SLOT);
  remotePickerSlotRef.current = remotePickerSlot;
  /**
   * 外部请求侧栏展开某个工作区（picker 确认后自动展开刚加入的远程工作区）。
   * `nonce` 递增保证同一个 key 连续请求也能再次触发。
   */
  const [expandWorkspaceRequest, setExpandWorkspaceRequest] = useState<{
    key: string;
    nonce: number;
  } | null>(null);
  const expandWorkspaceNonceRef = useRef(0);
  const requestExpandWorkspace = useCallback((key: string) => {
    expandWorkspaceNonceRef.current += 1;
    setExpandWorkspaceRequest({ key, nonce: expandWorkspaceNonceRef.current });
  }, []);
  // Set once the effect wires up; `RpcClient` calls it to re-handshake the current
  // client after the relay bridge restarts (see `RpcClient.request`). A ref, not
  // a closure over `clientRef`, so the client created inside the effect captures
  // the latest one.
  const recoveryRef = useRef<
    ((raw: RequestFn, client: RpcClient, slot: Slot) => Promise<void>) | null
  >(null);
  const inited = useRef(false);
  /**
   * 取当前的 RPC 客户端；未连接即 null。
   *
   * 供附属视图的读取当接缝：拿不到客户端就静默返回——附属视图断线读不到，
   * 不该在对话里留一条红字，也不该漏出一个没人 catch 的 rejection（故不学下面那几个
   * 宿主接缝的 `Promise.reject`）。只闭合 ref，空依赖即稳定。
   */
  const rpc = useCallback(() => clientRef.current, []);
  /**
   * 「永远写本机」的接缝：界面上全局偏好（主题、字号）只属于这台电脑。
   *
   * 不能用 `rpc()`（= 活动槽位的连接）：切到远端之后它指向那台服务器，写进去
   * 的就是**远端**的 `preferences.json`——用户在本机调主题，结果改的是构建机。
   * 与 `forGlobalReads()` 同一个道理（CONTRACTS.md：`ui/settings/*` 恒定本地）。
   * 本机槽位还没握手时返回 null，调用方按「未连接」静默跳过，行为不变。
   */
  const localRpc = useCallback(
    () => registryRef.current.forGlobalReads() ?? null,
    [],
  );
  // 会话选择与在途回放的共享账本（warm / inFlightResume / pendingResumes /
  // selectionRevision / syncWatchdogs / toppedUp + resetSelectionState）。
  // 它在整个 App 生命周期只建一次：连接生命周期、重连重置与 `useThreadSelection`
  // 读写的是同一份引用——不再需要「传进 hook 再原样透出回 App」的循环桥接。
  const selectionLedger = useSelectionLedger();
  const {
    warm,
    inFlightResume,
    pendingResumes,
    selectionRevision,
    syncWatchdogs,
    toppedUp,
    resetSelectionState,
  } = selectionLedger;
  const notifyHistoryReady = useRef<(client: RpcClient, id: string, token: string) => void>(() => {});
  // Remote-only (S2): the LRU of threads we keep warm via `thread/subscribe`.
  // Content notifications are only delivered for subscribed threads, so the
  // window bounds how many histories stream live; the rest stay cold and are
  // caught up on demand with `thread/readItems`.
  const subWindow = useRef(new SubscriptionWindow());
  // 通知回调（effect 内）→ 组件体的续命入口。两者不在同一作用域，用 ref 桥接
  // （与 captureTranscriptRef / storeRef 同一模式）。
  const notifySyncActivity = useRef<(threadId: string) => void>(() => {});
  // 非当前会话正文的 LRU 记账：超过 `MAX_RESIDENT_TRANSCRIPTS` 后，最旧的空闲
  // 会话正文被脱水（正文可透明重拉，几十个会话的全文没必要一直占着 JS 堆）。
  const residencyRef = useRef(new TranscriptResidencyTracker());
  // Approvals the user has dismissed from the banner; keyed by approval id.
  const dismissedApprovals = useRef(new Set<string>());
  // 划掉横幅只改动上面那个 ref（多了条目的集合），React 看不见 ref 的变化；
  // 用一个小计数器把那一次「用户操作」翻译成一次重渲染，banner 的过滤随之重算。
  const [bannerTick, setBannerTick] = useState(0);
  // 旁支能力注册表是 ref（按连接实例存），自愈重握手 `initialize` 回来时会原地
  // 更新它。同样需要一个 tick 把「注册表变了」翻译成一次重渲染，`sideSupported`
  // 才会在下一帧读到新能力（否则要多等一次无关的重渲染才生效）。
  const [, setSideCapTick] = useState(0);
  // 每个会话待发送的附件。按会话隔离，与草稿同理：切走时留在原会话、切回时
  // 原样出现，绝不会把 A 的附件发到 B 上。草稿态用 `DRAFT_ATTACHMENT_KEY`。
  const [pending, setPending] = useState<Record<string, PendingAttachment[]>>(
    {},
  );
  /** 每个会话（或草稿键）待发送的引用附件。 */
  const [pendingQuotes, setPendingQuotes] = useState<Record<string, PendingQuote[]>>({});
  /** 当前激活（编辑/高亮）的待发引用 id。 */
  const [activeQuoteId, setActiveQuoteId] = useState<string | null>(null);
  /** 宿主请求 ChatView 定位/强调/编辑某条引用。 */
  const [quoteFocusRequest, setQuoteFocusRequest] = useState<{
    seq: number;
    itemId: string;
    quote: Pick<PendingQuote, "text" | "prefix" | "suffix"> & { textOffset?: number };
    mode: "edit" | "flash";
    quoteId?: string;
  } | null>(null);
  const quoteFocusSeq = useRef(0);
  const quoteIdSeq = useRef(0);
  /** 划词「在侧边聊天中提问」留下的待发引用。 */
  const [pendingSideQuote, setPendingSideQuote] = useState<PendingSideQuote | null>(null);
  /** 同一引用重复发起时递增，驱动侧边输入框重新聚焦。 */
  const [sideQuoteRevision, setSideQuoteRevision] = useState(0);
  /**
   * 新建会话草稿态（null = 不在草稿态）。
   *
   * 发首条消息前只存在于客户端：不调 `thread/start`、不占侧栏会话行。
   */
  const [draftThread, setDraftThread] = useState<DraftThread | null>(null);
  /** 最新的草稿态（供异步回调/闭包读，避免陈旧渲染值）。 */
  const draftThreadRef = useRef<DraftThread | null>(null);
  /** 草稿态错误（`current` 为 null，不能用 `store.setSessionError` 写）。 */
  const [draftError, setDraftError] = useState<string | null>(null);
  const [status, setStatus] = useState<string>("connecting");
  /**
   * 服务端列表是否已对账（`thread/listAll` 成功过一次）。
   *
   * 与 `status === "connected"` 是**两件事**：连接就绪发生在 `initialize` 回来时，
   * 而列表可能还没到。手机上「未同步」意味着点开的可能是缓存快照、发送可能落进
   * 一个已不存在的会话，所以这三道 UI 闸门（缓存徽标、未读点、发送拦截）都看它，
   * 而不是看连接态（spec §4.5）。
   *
   * 桌面端不受影响：这三道闸门都套了 `isRemoteClient()`。
   */
  const [listSynced, setListSynced] = useState(false);
  const listSyncedRef = useRef(false);
  /** 同步写 ref + state：`send()` 这类同步路径读的都是 ref。 */
  const updateListSynced = useCallback((v: boolean) => {
    listSyncedRef.current = v;
    setListSynced(v);
  }, []);

  // 首屏先画快照。Desktop local 使用独立键，绝不读配对远端的列表。
  const initialListCache = useRef(
    isRemoteClient() ? readListCache() : readListCache(localStorage, DESKTOP_THREAD_LIST_CACHE_KEY),
  ).current;
  /**
   * 标签显示名（6 键齐全）。默认名来自 threadTags.ts，服务端只给覆盖项。
   *
   * 存的是**原始覆盖项**，完整映射在渲染时按当前语言现算：若在握手时就把默认名
   * 合并进 state，合并那一瞬的语言会被冻结，切到英文后侧栏标签仍是中文
   * （`DEFAULT_TAG_NAMES` 是模块加载时的兼容导出）。`prefs.language` 一变，
   * `useMemo` 重算，默认名随之换语言；用户自定义的覆盖项原样保留。
   */
  const [tagOverrides, setTagOverrides] = useState<Record<string, string>>({});
  /**
   * 宿主的构建类型（`build/info`）。`null` = 还不知道，此时**不**渲染「实验功能」
   * Tab——宁可晚一帧出现，也不要在 stable 上闪一个必然报错的面板。
   * 这个值在一次连接内不会变，故握手时读一次就够。
   */
  const [buildKind, setBuildKind] = useState<
    "dev" | "release" | "nogit" | null
  >(null);
  /**
   * 应用版本的两个来源：壳版本（Tauri `getVersion()`，仅 Tauri 运行时读）与
   * 后端 `build/info` 报的版本（握手时读，`setServerVersion` 写入）。
   *
   * 展示串由 `resolveAppVersion` 合并：壳版本优先、后端兜底；两者都缺时设置页
   * 不渲染「关于」小节。它们只在启动/握手时变，故都按普通 state 存。
   */
  const [serverVersion, setServerVersion] = useState<string | null>(null);
  const [shellVersion, setShellVersion] = useState<string | null>(null);
  /**
   * 各槽位握手带回的组件版本（`initialize` 的 `serverInfo.version`；没带为 `null`）。
   *
   * 主界面的「远端版本偏斜」横幅据此比较远端与本机版本：远端更旧才提醒，且只
   * 提醒、不拦路、不自动重装——那台机器上可能正跑着长任务。按槽位记，切来切去
   * 不丢；版本变了（重装/升级成功）会被下一次握手覆盖。
   */
  const [remoteServerVersions, setRemoteServerVersions] = useState<
    Record<string, string | null>
  >({});
  /**
   * 已被用户「稍后」掉的版本偏斜，键是 `(slot, remoteVersion)` 拼出的串。
   *
   * 只记在内存里：同一个偏斜不再反复打扰；远端换了版本就是新的偏斜，会重新
   * 提醒。用集合而不是单个键——几台旧机器之间来回切时，不会互相抹掉对方已
   * 读过的「稍后」。
   */
  const [dismissedSkewKeys, setDismissedSkewKeys] = useState<ReadonlySet<string>>(
    () => new Set(),
  );

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let cancelled = false;
    void getVersion()
      .then((v) => {
        if (!cancelled) setShellVersion(v);
      })
      .catch(() => {
        // 读取壳版本失败时由 `serverVersion`（build/info）兜底。
      });
    return () => {
      cancelled = true;
    };
  }, []);
  /**
   * 组长功能开关（`flags/list` 里的 `lead_agent`）。`null` = 还不知道。
   *
   * 与 `buildKind` 不同，这里读的是**开关值**而不是构建类型：stable 上这个
   * flag 恒为关（服务端 `status_at` 的第一条就把它挡掉了），所以不需要再判
   * `buildKind`。读失败按关处理——服务端关掉时会话里根本没有组长。
   *
   * 只有 `=== true` 才算开：`null` 时既不能补建组长（会对 stable 发一个必然
   * 返回 -32601 的请求），也不能提前把侧栏的组长行藏起来。
   */
  const [leadAgentEnabled, setLeadAgentEnabled] = useState<boolean | null>(
    null,
  );
  /**
   * 长跑持久模式实验开关（`flags/list` 的 `persistent_mode`）。`null` = 还不知道。
   *
   * 只有 `=== true` 才算开（fail-closed，与 Rust 侧 `persistent_gate` 同口径）：
   * 关着时 `/persistent` 不进补全与帮助目录，直接输入会得到「需先在设置中开启」的
   * 明确提示，也不会发 `thread/setPersistentMode`（服务端同样以 `-32601` 拒绝）。
   */
  const [persistentModeFlagEnabled, setPersistentModeFlagEnabled] = useState<
    boolean | null
  >(null);
  /**
   * 把实验开关值同步给 slash 目录（`/persistent` 在补全弹窗与 `/help` 里的可见性）。
   *
   * 只在 `=== true` 时放行（fail-closed）：`null`（还没读到）与 `false` 同样隐藏。
   * 写的是模块级状态而非 props：`MessageInput` 与 `HelpCard` 经
   * `useSyncExternalStore` 订阅它，因此不必把开关沿 memo 化的组件树逐层透传。
   */
  useEffect(() => {
    setSlashPersistentEnabled(persistentModeFlagEnabled === true);
  }, [persistentModeFlagEnabled]);
  // 卸载时回到模块默认（完整目录）：门控是模块级可变状态，留着上一个 App
  // 实例的「关」会泄露到下一次挂载，直到新实例拿到 flags/list 为止——那期间
  // 用户会看到一个少了 `/persistent` 的 `/help`。测试里 App 卸载重挂同样受益。
  // 独立成 effect 且依赖为空：清理只在卸载时跑，不能因开关值变化而额外翻转一次。
  useEffect(() => () => setSlashPersistentEnabled(true), []);
  /**
   * 灵动岛开关（`ui/settings/read` 的 `dynamic_island_enabled`）。`null` = 还不知道。
   *
   * 它已从实验开关毕业成 `preferences.json` 里的普通偏好：release 版同样可用，
   * 缺省关。只有 `=== true` 才算开，`null` 时不创建浮窗（fail-closed，与 Rust
   * 侧 `load_dynamic_island_enabled` 同口径）。
   */
  const [islandEnabled, setIslandEnabled] = useState<boolean | null>(null);
  /**
   * 推理速度可视化开关（`ui/settings/read` 的 `inference_telemetry_enabled`）。
   *
   * 已从实验开关毕业成 `preferences.json` 里的普通偏好，release 构建同样可用。
   * 只有 `true` 才算开，其余一律按关渲染（fail-closed）。开关打开时状态栏出现
   * `tok/s` 徽章、右侧栏出现「推理速度」Tab，通知路由开始喂
   * `InferenceTelemetryStore`。
   */
  const [inferenceTelemetryEnabled, setInferenceTelemetryEnabled] = useState<boolean>(
    false,
  );
  /**
   * 实时演播台开关（`ui/settings/read` 的 `live_stage_enabled`）。
   *
   * 已从实验开关毕业成 `preferences.json` 里的普通偏好，release 构建同样可用。
   * 只有 `true` 才算开，其余一律按关处理（fail-closed）。关着时右侧栏不渲染
   * 「实时演播台」Tab，也不发任何 `preview/*` 请求。
   */
  const [livePreviewEnabled, setLivePreviewEnabled] = useState<boolean>(false);
  /**
   * CES Demo 模式开关（`ui/settings/read` 的 `ces_demo_enabled`）。
   *
   * 只有 `true` 才算开，其余一律按关处理（fail-closed）。开启后后端把首轮会话
   * 自动重命名推迟到主 turn 正常完成并落盘之后执行（见后端 `ces_demo_gate`）。
   */
  const [cesDemoEnabled, setCesDemoEnabled] = useState<boolean>(false);
  /**
   * 内存遥测态的唯一实例。**不落盘**：它只描述当前进程里最近发生的推理。
   *
   * 放 ref 而不是 state：`InferenceTelemetryStore` 自己就是订阅源，组件经
   * `useSyncExternalStore` 读快照。用 state 持有它会让每次遥测更新都重建
   * 整个 App 的渲染树，而这恰恰是本特性要避免的。
   */
  const telemetryStoreRef = useRef<InferenceTelemetryStore | null>(null);
  if (telemetryStoreRef.current === null) {
    telemetryStoreRef.current = new InferenceTelemetryStore();
  }
  const telemetryStore = telemetryStoreRef.current;
  /**
   * 路由闭包读的活门控：路由只建一次，用户运行中拨开关必须立刻生效。
   */
  const inferenceTelemetryEnabledRef = useRef(inferenceTelemetryEnabled);
  useEffect(() => {
    inferenceTelemetryEnabledRef.current = inferenceTelemetryEnabled;
  }, [inferenceTelemetryEnabled]);
  /**
   * 路由/回调闭包读的活门控：路由只建一次，开关状态必须按**此刻**判定。
   * （`preview/snapshotAdded` 的总线本身不门控——订阅方自己按开关决定是否挂。）
   */
  const livePreviewEnabledRef = useRef(livePreviewEnabled);
  useEffect(() => {
    livePreviewEnabledRef.current = livePreviewEnabled;
  }, [livePreviewEnabled]);
  /**
   * 用户是否已拨过灵动岛开关。
   *
   * 拨过之后，在途的 `ui/settings/read`（重启重放的握手）回来时不能再把开关
   * 拨回旧值——用户的选择才是当前选择。
   */
  const islandTouchedRef = useRef(false);
  /**
   * 用户是否已拨过推理速度可视化开关。
   *
   * 与 `islandTouchedRef` 同一理由：在途的 `ui/settings/read` 回来时不能把用户
   * 刚拨下的开关悄悄拨回旧值。
   */
  const inferenceTelemetryTouchedRef = useRef(false);
  /**
   * 用户是否已拨过实时演播台开关。
   *
   * 与 `inferenceTelemetryTouchedRef` 同一理由：在途的 `ui/settings/read` 回来时
   * 不能把用户刚拨下的开关悄悄拨回旧值。
   */
  const liveStageTouchedRef = useRef(false);
  /**
   * 用户是否已拨过 CES Demo 模式开关。
   *
   * 与 `liveStageTouchedRef` 同一理由：在途的 `ui/settings/read` 回来时不能把
   * 用户刚拨下的开关悄悄拨回旧值。
   */
  const cesDemoTouchedRef = useRef(false);
  /**
   * 正在看的项目看板（槽位 + 项目根绝对路径）。`null` = 主视图照常显示会话。
   *
   * 由用户从侧栏右键（或项目下方那条常驻行）点名打开，占满主区域（会话页里
   * 那条折叠看板栏已于 2026-11-26 删除，这是桌面端唯一的看板视图）。看板是
   * 项目级队列，用户想看的是一个项目的板，不是某条会话的板。
   *
   * 带 `slot` 而不是裸路径：同一路径可能同时存在于本机与多台远端服务器上，
   * 只按路径记会串台（看板 RPC 打到错误的机器上）。
   */
  const [kanbanTarget, setKanbanTarget] = useState<KanbanTarget | null>(null);
  /**
   * 按槽位记录哪些项目装了看板（`<项目>/.yi-agent/superpowers-kanban/added.json`
   * 存在）。
   *
   * 这是**唯一**的入口判据：未添加的项目不该有任何看板痕迹，也不该起进程。
   * 从宿主读，不在前端自己推断——推断会与磁盘真相分叉。
   */
  const [kanbanAddedBySlot, setKanbanAddedBySlot] = useState<
    Record<Slot, string[]>
  >({});
  /**
   * 每槽位 `kanban/installed` 请求的单调序号：晚到的旧响应不得覆盖新结果
   * （慢请求与刷新交错时，否则会把刚加上的项目又判成未添加）。
   */
  const kanbanInstalledSeqRef = useRef<Map<Slot, number>>(new Map());
  /**
   * 新手引导弹窗是否打开。
   *
   * 它有自己的开关而不是挂在 `kanbanTarget` 上：引导讲的是「看板怎么用」，
   * 用户关掉引导时往往还想继续看着板；反过来，看板开着时用户也能随时从顶栏
   * 「使用说明」把引导调回来。两者生命周期不同，合在一起就会互相牵连。
   */
  const [kanbanGuideOpen, setKanbanGuideOpen] = useState(false);
  /**
   * 本次打开设置时直接落到哪个分类。
   *
   * 只有「看板顶栏 → 并发设置」会设它（值恒为 `"kanban"`）；普通「设置」入口
   * 保持 `undefined`，由 `SettingsDialog` 沿用本次会话上次停留的分类（首次为
   * 通用页）。关闭时清掉，免得下次从普通入口打开又被强制拽回看板。
   */
  const [settingsInitialTab, setSettingsInitialTab] = useState<
    SettingsTabId | undefined
  >(undefined);
  /**
   * 本次打开设置时「模型」Tab 预选的目标槽位。
   *
   * 两个来源：① 远程设置页「配置模型」→ serverId；② `remoteNeedsModels` 提示条
   * 的「配置模型」→ 当前活动远端槽位。关闭时清掉，普通入口不再被拽到远端目标。
   */
  const [settingsInitialModelsSlot, setSettingsInitialModelsSlot] =
    useState<Slot | null>(null);
  /**
   * 本次打开设置时「看板」Tab 预选的目标槽位。
   *
   * 从远端看板顶栏的「并发设置」进来时记下当前看板所属槽位，让设置页的
   * 「看板」页直接落到同一台机器上（本机看板记 `local`）。关闭时清掉。
   */
  const [settingsInitialKanbanSlot, setSettingsInitialKanbanSlot] =
    useState<Slot | null>(null);
  /**
   * 打开「远程」设置 Tab 时是否自动展开新增服务器表单（从新建会话的
   * 「添加远程工作区…」且没有服务器时跳入）。关闭时清掉。
   */
  const [settingsAutoAddRemoteServer, setSettingsAutoAddRemoteServer] =
    useState(false);
  /**
   * 关掉引导，并**顺手记为已读**。
   *
   * 所有关闭路径（「开始使用」/ 右上角 × / Esc / 点遮罩 / 一键安装）都走这里：
   * 看过就是看过，用户不该因为「这次是从 Esc 关的」而在下次点开看板时再被
   * 弹一次。标记已读写的是本机 localStorage，失败静默降级，不阻塞关闭。
   */
  const closeKanbanGuide = useCallback(() => {
    markKanbanGuideSeen();
    setKanbanGuideOpen(false);
  }, []);
  // 子 agent 暂留区:按对话隔离的折叠状态 + 用户是否收起了它。收起是纯 UI 选择,
  // 不进 store;数据本身仍随通知累积,展开即是当前值。
  const railStore = useRef(new SubagentRailStore()).current;
  // 手机端：会话侧栏与子 agent 栏是抽屉，不是常驻列，否则聊天区被挤到看不清。
  const isMobile = useIsMobile();
  // 手机端软键盘弹出时 `100dvh` 不收缩：把真实可视高度写进 `--mobile-vvh`
  // 供 `[data-mobile="true"] body` 跟随，避免底部输入区被键盘遮住。
  useMobileViewport(isMobile);
  /**
   * 已完成 `initialize` 的连接（按 client 身份，WeakMap 语义：连接被换掉即回收）。
   *
   * 跨端中继的「本机槽位算不算在线」必须看**本机自己那条连接**的握手结果。
   * `status` 不能拿来当判据：它是活动槽位/最近一次失败的共享字符串，某个远端
   * 槽位握手报错就会把它写成 `error: …`。本机槽位在线判错会直接让别的环境
   * 往本机投递时报「目标环境 local 未连接」。
   */
  const initializedClients = useRef(new WeakSet<RpcClient>());
  /**
   * 跨环境会话互通的**唯一**中继枢纽（spec §6）。
   *
   * 整个 App 只有这一份实例：熔断计数活在它内部，而握手声明（`initialize` 的
   * `peerRelay` / `slotId` / `slotLabel`）、各槽位 client 的反向请求注册
   * （`attachSlot`）与用户介入后的重置（`resetThread`）**必须**打在同一个对象
   * 上——各建一份会变成「重置清的不是真正在计数的那一份」。
   *
   * 三个依赖都用 ref 转发：它们读的是渲染态（本机握手状态、远端状态行、远端
   * profile 清单），而枢纽只建一次。用闭包快照会把标签冻在建连那一刻，用户
   * 重命名远端服务器后气泡与回帧里仍是旧名字。
   */
  const peerRelaySlotLabelRef = useRef<(slot: Slot) => string>(() => "");
  peerRelaySlotLabelRef.current = (slot) => peerRelaySlotLabel(slot, environmentServers);
  const peerRelayConnectedRef = useRef<Slot[]>([]);
  const peerRelayLocalClient = registryRef.current.get(LOCAL_SLOT);
  peerRelayConnectedRef.current = peerRelayConnectedSlots({
    localConnected:
      peerRelayLocalClient !== undefined &&
      initializedClients.current.has(peerRelayLocalClient),
    remoteStatuses: environmentStatuses,
  });
  const peerRelayHub = useMemo(
    () =>
      new PeerRelayHub({
        getClient: (slot) => registryRef.current.get(slot),
        listConnectedSlots: () => peerRelayConnectedRef.current,
        labelOf: (slot) => peerRelaySlotLabelRef.current(slot),
      }),
    [],
  );
  /**
   * 跨环境互通的 `initialize` 字段（常规握手与自愈重握手共用一份）。
   *
   * **只有桌面宿主**（`！isRemoteClient()`）声明：中继枢纽靠的是它手上的多条槽位
   * 连接（本机 + 各远端服务器）。配对客户端（手机 / 桌面浏览器）只有一条通往
   * 电脑的通道、没有第二个环境可中继，声明了反而会让服务端把 `peer/*` 反向请求
   * 发到一个答不上来的客户端上（发起方要悬挂到 5 秒超时才降级）。不声明即退化为
   * 仅同环境互聊（spec §7）。
   *
   * 判据必须是 `isRemoteClient()`（传输身份）而不是 `isMobile`（布局档位）：
   * 后者在窄视口为真，会随窗口宽度变化把桌面端的中继能力误关掉；而宽屏的配对
   * 浏览器明明没有中继能力却被算成桌面端。
   */
  const peerRelayInitializeParams = useCallback(
    (slot: Slot): Record<string, unknown> =>
      isRemoteClient()
        ? {}
        : {
            peerRelay: true,
            slotId: slot,
            slotLabel: peerRelaySlotLabelRef.current(slot),
          },
    [],
  );
  /** 气泡来源环境徽标的标签解析（引用稳定，见 `seams.environmentLabelOf`）。 */
  const peerRelayEnvironmentLabelOf = useCallback(
    (env: string) => peerRelaySlotLabel(env, environmentServers),
    [environmentServers],
  );
  /** 用户手工介入（发消息 / 删会话）后清掉该会话的跨端熔断计数（spec §6.4）。 */
  const onPeerRelayThreadReset = useCallback(
    (threadId: string, slot?: Slot) => {
      peerRelayHub.resetThread(slot ?? activeSlotRef.current, threadId);
    },
    [peerRelayHub],
  );
  // 自动更新：Tauri 桌面端静默检查（5s 后首次、此后每 4h），结果供侧栏右下角按钮消费。
  const appUpdater = useAppUpdater();
  // 桌面壳默认右键菜单（WebView2 的后退/刷新/打印/检查；WKWebView 亦无桌面应用
  // 所需的原生菜单）：只在输入框、可编辑区与有选区的地方保留原生菜单，其余区域
  // 拦下。**所有** Tauri 桌面壳都安装（不按平台区分），平台判断集中在 isTauriRuntime。
  useEffect(() => {
    if (!isTauriRuntime()) return;
    return installContextMenuGuard(document, window);
  }, []);
  // 手机端离线 = 尚未握手成功。桌面端恒为 false（不显示缓存相关 UI）。
  const offline = isRemoteClient() && status !== "connected";
  /**
   * 「手上的内容可能与服务端不一致」的**远端**判据（spec §4.5）。
   *
   * `!listSynced` 只对远端有意义：桌面端 `offline` 恒为 false，若把
   * `!listSynced` 也算进去，桌面端会在整个握手窗口、以及 `thread/listAll` 每次
   * 失败后永久挂着缓存徽标——而桌面端本地模式下读的本来就是权威内容。spec §4.5
   * 把这三道闸门明确限定在远端，桌面端行为保持不变。
   */
  const syncStale = isRemoteClient() && !listSynced;
  // 正文快照（本地 desktop 与配对 remote 分库）连同内存镜像（cacheMetaRef/
  // persistedFp/cachedAt/syncPlanRef/confirmedHistory/evictedTranscripts）、冷启
  // IDB 遍历、预填/去抖落盘/flush/删除与 resume hints 整体搬进 hook，见
  // `hooks/useContentCache.ts`。返回的 ref 身份在 hook 生命周期内不变，
  // `useThreadSelection`、连接生命周期与重连重置都直接读写同一份。
  const {
    getContentStore,
    canCacheContent,
    cacheLocal,
    persistTimers,
    cachedAt,
    cacheMetaRef,
    syncMetaIndex,
    confirmedHistory,
    evictedTranscripts,
    isEvictedAndEmpty,
    persistedFp,
    syncPlanRef,
    prefillFromCache,
    buildResumeHints,
    markThreadRead,
    schedulePersist,
    flushContent,
    deleteCachedContent,
  } = useContentCache({ activeSlotRef, store, clientRef });

  /**
   * 往当前会话的 `Session` 写一条错误。
   *
   * 走 `store.setSessionError` 而不是裸写 `session.lastError`：后者只有靠 App 的
   * 全局 `force` 才会被看见，而 `force` 正在被逐批移除。store 的写方法会在写入后
   * 通知该会话的订阅者，故错误始终能上屏。
   */
  const setCurrentError = (msg: string) => {
    // 草稿态没有真实线程：错误进 draft error banner，不往 fake id 写。
    if (draftThreadRef.current !== null) {
      setDraftError(msg);
      return;
    }
    if (store.currentId) store.setSessionError(store.currentId, msg);
  };

  // 设置关注点（设置页/配对界面开合、首启引导、本机中继地址、主题、重配提示）
  // 整体搬进 hook，见 `hooks/useSettingsState.ts`。跨关注点的编排不在这里：
  // 生命周期 effect 里那几处（跟随 `ui/settings/updated`、采纳首屏 read、4401
  // 进重配、握手成功重新武装提示）与 JSX（`SettingsDialog`/`PairingScreen`/
  // `OnboardingWizard`，后者的 `onDone` 还要 `restartSidecar`/`rpcCall`）都留在
  // App，只把引用改成 `prefs.*`。`changeTheme` 的写失败要落一条对话红字并强制
  // 重渲染，故 `force`/`setCurrentError` 作为参数注入。
  //
  // **必须排在 `sess` 之前**：`useSessionState` 要拿 `prefs.pairingVersion` 判断
  // 「服务端换了没有」，写在后面会踩 TDZ。反过来 `useSettingsState` 只依赖
  // `rpc`/`force`/`setCurrentError`，三者此刻都已可用，不依赖 `sess`/`proc`/
  // `proc`——两者没有循环，只是原先的书写顺序恰好相反。
  // `isMobile` 决定字号偏好的归属：两个平台各占 preferences.json 里的一个键，
  // 默认档也不同（手机 small、桌面 standard）。`isMobile` 在本函数开头就已求值
  // （`useIsMobile()`），故这里不踩 TDZ。
  const prefs = useSettingsState({
    // 全局偏好只写本机；见 `localRpc`。
    rpc: localRpc,
    setCurrentError,
    isMobile,
  });

  /**
   * 浏览器（非 Tauri）首启 `?pair=` 引导态。
   *
   * 首帧就按 URL 判定，避免在兑换完成前闪现配对表单或抢跑常规连接；
   * 兑换成功后 bump `pairingVersion` 走常规 WS 连接，失败时保留提示供配对页展示。
   */
  const [browserPairing, setBrowserPairing] = useState<{
    checking: boolean;
    notice?: string;
  }>(() => {
    if (isTauriRuntime()) return { checking: false };
    const search = typeof window === "undefined" ? "" : window.location.search;
    const code = new URLSearchParams(search).get("pair") ?? "";
    return { checking: code.length > 0 };
  });
  const pairBootstrapRef = useRef<Promise<Awaited<ReturnType<typeof consumePairCodeFromUrl>>> | null>(null);
  useEffect(() => {
    // 仅非 Tauri 浏览器首启执行一次；desktop/Tauri 走既有侧车路径。
    if (isTauriRuntime()) return;
    if (pairBootstrapRef.current === null) {
      const search = typeof window === "undefined" ? "" : window.location.search;
      const code = new URLSearchParams(search).get("pair") ?? "";
      // 没有一次性码：首帧 `checking` 已是 false，无需再写状态。
      if (code.length === 0) return;
      pairBootstrapRef.current = consumePairCodeFromUrl();
    }
    let live = true;
    void pairBootstrapRef.current.then((result) => {
      if (!live) return;
      if (result.status === "paired") {
        // 与手动配对 `onPaired` 同口径：先重置缓存范围再 bump 版本号，
        // 否则旧服务端的列表/选中项会挂到新连接上。
        void resetCacheScope().catch(() => {
          /* 清理失败：scope 键保持旧值，下次启动会重试。 */
        });
        setBrowserPairing({ checking: false });
        prefs.setPairingVersion((v) => v + 1);
        return;
      }
      if (result.status === "failed") {
        let hasConfig = false;
        try {
          hasConfig = storedRemoteConfig(localStorage) !== null;
        } catch {
          // storage 不可用按「没有配置」处理，交给配对页。
        }
        if (hasConfig) {
          setBrowserPairing({ checking: false });
          return;
        }
        setBrowserPairing({ checking: false, notice: result.message });
        return;
      }
      setBrowserPairing({ checking: false });
    });
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const languageLocale = resolveLanguage(prefs.language);
  const tagNames = useMemo<Record<TagId, string>>(
    () => resolveTagNames(tagOverrides, languageLocale),
    [tagOverrides, languageLocale],
  );

  /**
   * 本组件自己的翻译函数：**绑定当前语言偏好**。
   *
   * `App` 自己渲染在最后那层 `<I18nProvider>` 之外（Provider 在 return 里才包住
   * `shell`/`body`），所以不能靠模块级 `t()`——模块级 locale 要等 Provider 渲染
   * 才同步，而 App 的字符串在 Provider 之前就求值了。这里按 `prefs.language`
   * 显式解析二态语言，语言一改 `prefs` 重渲染，所有回调与 JSX 自然换语言。
   */
  const tr = (key: Parameters<typeof translate>[0], params?: Parameters<typeof translate>[1]) =>
    translate(key, params, resolveLanguage(prefs.language));

  // 会话关注点（当前会话 id/会话列表与置顶/最近目录/侧栏抽屉/详情栈与右侧
  // 详情栏开合，连同它们的 ref 影子与读取器）整体搬进 hook，见
  // `hooks/useSessionState.ts`。跨关注点的编排不在这里：`selectThread`/
  // `newThread`/`deleteThread`/`send` 那些动作与生命周期 effect 留在 App，
  // 只把引用改成 `sess.*`。顺序：`sess` 必须排在 `proc` 之前——`proc` 取它的
  // `currentId`，那是「此刻选中谁」的判据，而这份状态正是本 hook 持有的。
  const sess = useSessionState({
    rpc,
    store,
    setCurrentError,
    railStore,
    initialListCache,
    cacheLocal,
    pairingVersion: prefs.pairingVersion,
    activeSlot,
    activeSlotRef,
    getClient: (slot) => registryRef.current.get(slot) ?? null,
  });
  // 按槽位的列表/工作区镜像：`refreshKanbanAddedForSlot` 需要稳定身份且读最新
  // 值（`groupsBySlotRef` 在 `useSessionState` 内部未对外暴露，这里自留一份）。
  const groupsBySlotRef = useRef(sess.groupsBySlot);
  groupsBySlotRef.current = sess.groupsBySlot;
  const remoteWorkspacesBySlotRef = useRef(sess.remoteWorkspacesBySlot);
  remoteWorkspacesBySlotRef.current = sess.remoteWorkspacesBySlot;

  // 统一工作区视图模型（spec §3.3）：本机最近目录 + 远端服务器的持久化工作区
  // 与已连接槽位的 `workspace/list` 取并集。顺序与键隔离由纯函数负责，这里
  // 只做记忆化，避免每次渲染生成新数组把侧栏整棵树拖着重绘。
  const unifiedWorkspaces = useMemo(
    () =>
      mergeUnifiedWorkspaces(
        sess.localWorkspaces,
        remoteEnabled,
        environmentServers,
        environmentStatuses,
        sess.remoteWorkspacesBySlot,
      ),
    [
      sess.localWorkspaces,
      remoteEnabled,
      environmentServers,
      environmentStatuses,
      sess.remoteWorkspacesBySlot,
    ],
  );

  // 右侧详情栏的浏览器式多标签状态（按会话 id 隔离）。放在 `sess` 之后：它按
  // 「此刻选中哪条会话」取桶。程序化入口（快捷键、router、`openSubagentTask` 等）
  // 都经 `workspaceTabsRef` 调用，因为 `useWorkspaceTabs` 暴露的动作身份随每次
  // 标签变更而变，不能进长生命周期 effect 的依赖。
  const workspaceTabs = useWorkspaceTabs(sess.currentId);
  const workspaceTabsRef = useRef(workspaceTabs);
  workspaceTabsRef.current = workspaceTabs;
  const activeWorkspaceKindRef = useRef(workspaceTabs.activeTab.kind);
  activeWorkspaceKindRef.current = workspaceTabs.activeTab.kind;

  /**
   * 推理速度可视化开关「开 → 关」的收拾出口。
   *
   * 与实时演播台同口径：开关可能被用户拨关、握手失败 fail-closed 或重连回读
   * 改成关，只认 setter 会漏掉后两条路；故按 `inferenceTelemetryEnabled` 的
   * 翻转统一清理，且清理**所有**会话桶里的「推理速度」标签——它门控掉之后在
   * 任何会话都是空面板，只清当前会话的话切回去照样残留。
   *
   * 经 `workspaceTabsRef` 调用：动作身份随每次标签变更而变，不能进依赖数组。
   */
  const prevInferenceEnabledRef = useRef(inferenceTelemetryEnabled);
  useEffect(() => {
    const prev = prevInferenceEnabledRef.current;
    prevInferenceEnabledRef.current = inferenceTelemetryEnabled;
    if (prev && !inferenceTelemetryEnabled) {
      workspaceTabsRef.current.removeSingletonTabEverywhere("inference");
    }
  }, [inferenceTelemetryEnabled]);

  // 子 agent 暂留区也有自己的版本流：`useSessionState.refreshSubagents` 与
  // 通知路由都会往 `railStore` 里写，写后自行广播。挂上它，那些写入就不再需要
  // App 层的 `force` 才能上屏（`railStore` 是可变实例，读到的永远是当前值）。
  useSubagentRailVersion(railStore, sess.currentId);

  /**
   * 当前会话的遥测快照（特色功能开关 `inference_telemetry_enabled`）。
   *
   * 订阅与读取都排在 `sess` 之后：它要读「此刻选中哪条会话」。
   *
   * `useSyncExternalStore` 的 `getSnapshot` 必须返回**稳定身份**（同一个值多次
   * 读取时 `Object.is` 相等），否则 React 会无限重渲染。故按「当前会话 + 每次
   * store 通知的版本号」缓存一份：store 没有新事件时复用上一次对象。
   *
   * 开关关着时不订阅、也不读 store——状态栏与面板都不该出现，省掉这份开销。
   */
  const telemetryVersionRef = useRef(0);
  const telemetryCacheRef = useRef<{
    threadId: string | null;
    version: number;
    snapshot: ThreadTelemetrySnapshot | null;
  }>({ threadId: null, version: -1, snapshot: null });
  const subscribeTelemetry = useCallback(
    (listener: () => void) => {
      telemetryVersionRef.current += 1;
      const unsub = telemetryStore.subscribe(() => {
        telemetryVersionRef.current += 1;
        listener();
      });
      // 投递一次：订阅建立之前 store 可能已经收过帧（先连接、后开面板）。
      listener();
      return unsub;
    },
    [telemetryStore],
  );
  const getTelemetrySnapshot = useCallback(
    (): ThreadTelemetrySnapshot | null => {
      const threadId = sess.currentId;
      if (!inferenceTelemetryEnabled || threadId === null) return null;
      const cache = telemetryCacheRef.current;
      if (
        cache.threadId === threadId &&
        cache.version === telemetryVersionRef.current &&
        cache.snapshot !== null
      ) {
        return cache.snapshot;
      }
      const snapshot = telemetryStore.snapshot(threadId);
      telemetryCacheRef.current = {
        threadId,
        version: telemetryVersionRef.current,
        snapshot,
      };
      return snapshot;
    },
    [inferenceTelemetryEnabled, sess.currentId, telemetryStore],
  );
  const telemetrySnapshot = useSyncExternalStore(
    subscribeTelemetry,
    getTelemetrySnapshot,
    () => null,
  );
  /**
   * 单活旁问（spec §6.1）。整个 `desktop` 只维护当前这一条旁问：
   * 4 个 RPC + 3 条定向通知，绝不 `thread/subscribe`、绝不定时轮询。
   *
   * 依赖通过 `resolveTarget` 现解析：它必须看到**此刻**的活动连接与能力位，
   * 而能力位在握手回调里按 client 登记，早于本 hook 的任何一次渲染。
   */
  const sideSession = useSideSession({
    resolveTarget: () => {
      const client = clientRef.current;
      if (client === null) return null;
      const cap = sideCapabilityRef.current.get(client);
      return {
        client,
        hostKey: activeSlotRef.current,
        supported: cap?.supported ?? false,
        canControl: cap?.canControl ?? false,
      };
    },
    parentId: sess.currentId,
    navRev,
    onClosed: (reason) => {
      // 服务端主动关闭（父被 clear/delete、开关关闭、owner 断连……）：立刻回到
      // 主视图由 hook 完成，这里只把**原因**说出来。不能说成父会话的错误——
      // 那会把「你问的那条旁问没了」读成「父会话出问题了」。
      closedReason.current = reason;
      // `setSideNotice` 是 `useState` setter，本身就驱动重渲染。
      setSideNotice(describeCloseReason(reason));
      // 标签即会话：旁问被服务端关掉时，`side_chat` 标签也必须消失（覆盖
      // `opening` 阶段就被关闭——那时 `active` 一直是 null，`prevSideIdRef`
      // 的「非空 → 空」判据捕不到）。
      workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat");
    },
  });
  const sideSessionRef = useRef(sideSession);
  sideSessionRef.current = sideSession;

  // 侧边聊天关闭后丢弃待发引用（消失的会话不该在下次打开时偷偷带出旧引用）。
  // 只在「曾经打开过 → 关闭」时清；打开失败（一直 null）时保留，供用户重试。
  const prevSideIdRef = useRef<string | null>(null);
  useEffect(() => {
    const currentSideId = sideSession.active?.sideId ?? null;
    if (currentSideId !== null) {
      prevSideIdRef.current = currentSideId;
      return;
    }
    if (prevSideIdRef.current !== null) {
      prevSideIdRef.current = null;
      setPendingSideQuote(null);
      // 标签即会话：旁问被销毁（`/back`、`/side-close`、`side/closed`、切会话）
      // 时，所有会话桶里的 `side_chat` 标签一并收敛掉（幂等）。
      workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat");
    }
  }, [sideSession.active]);

  /**
   * 切会话（含切到/离开旁问）就清掉上一条 scoped 提示。
   *
   * 提示属于**那一次操作**，跟着走到另一条会话上会把「刚才那条旁问的配置」
   * 说成这一条的（与 `session.notice` 同一条理由）。
   */
  const sideNoticeScope = sideSession.active === null ? null : sideSession.active.sideId;
  useEffect(() => {
    if (closedReason.current !== null) {
      // 刚因 `side/closed` 回到主视图：这条提示就是「为什么」。保留它，并
      // 清掉 ref——下一次真正的切换仍按原规则清场。
      closedReason.current = null;
      return;
    }
    setSideNotice(null);
  }, [sideNoticeScope]);

  /**
   * 子 agent 轨迹的唯一状态机（订阅 + 动作 + 归属门禁）。
   *
   * 它取代了 `useSessionState` 里的 `detailStack`/`traceRows`/`openTaskId` 三份
   * 状态：那三份只能回答「现在画什么」，答不出「这一帧是哪个连接、哪次绑定、
   * 哪条会话送来的」。控制器按完整身份核对，所以迟到帧天然被丢弃，不需要在每个
   * 关闭路径上再手动清一次数组。
   */
  const trace = useSubagentTrace();
  /**
   * 服务端绑定代际：只有「换了台服务端」（重新配对/重配）才递增，普通重连不变。
   *
   * 判据是 `prefs.pairingVersion`。控制器用它让「同一 taskId 在另一台机器上」
   * 变成另一个视图；普通重连时保持不变，轨迹与草稿原地刷新而不是被清空。
   */
  const serverBindingRef = useRef(new Map<Slot, number>());
  const bindingVersionRef = useRef(prefs.pairingVersion);
  if (bindingVersionRef.current !== prefs.pairingVersion) {
    bindingVersionRef.current = prefs.pairingVersion;
    // 换绑即所有槽位递增代际：沿用旧值会让旧连接的接受判据继续成立。
    for (const slot of [...serverBindingRef.current.keys()]) {
      serverBindingRef.current.set(slot, (serverBindingRef.current.get(slot) ?? 0) + 1);
    }
  }
  /** 连接代际：每条新 client 递增，跨槽位共享，用来区分「同一个 slot 的新旧连接」。 */
  const connectionGenerationRef = useRef(0);
  /**
   * 每条 client 的握手 epoch。
   *
   * 用 WeakMap 而不是计数器：epoch 只对那一条连接有意义，连接被换掉后条目
   * 自然回收。同一条连接上先后两轮握手（快速重连、raw recovery）靠它分出
   * 胜负——只有最新一轮能宣布「就绪」。
   */
  const handshakeEpoch = useRef(new WeakMap<RpcClient, number>());

  /**
   * 开始一轮握手：递增 epoch、立刻把连接退回未就绪，并返回本轮编号。
   *
   * 退回是必须的：上一轮已成功的「就绪」若留在控制器里，新一轮初始化期间发起的
   * watch 会撞上 `-32010`，而界面还在放行动作按钮。
   */
  const handshakeEpochFor = useCallback(
    (client: RpcClient) => {
      const epoch = (handshakeEpoch.current.get(client) ?? 0) + 1;
      handshakeEpoch.current.set(client, epoch);
      const source = trace.controller.connectionFor(client);
      if (source !== null) trace.controller.setConnectionReady(source, false);
      return epoch;
    },
    [trace.controller],
  );

  /** 某槽位当前的服务端绑定代际；首次出现即 0，无需预置。 */
  const serverBindingGeneration = useCallback(
    (slot: Slot) => serverBindingRef.current.get(slot) ?? 0,
    [],
  );

  /**
   * 打开某任务的详情。
   *
   * 目标身份取自**这次调用时**的槽位与绑定代际：闭包捕获它们，之后用户切走
   * 也不会把动作发到新选择上（控制器的动作回调同样传捕获值）。
   */
  const openSubagentTask = useCallback(
    (threadId: string, taskId: string) => {
      // 点卡片即回到右栏：打开栏并把标签拨回「子 agent」（它可能正停在别的标签）。
      // 标签即会话：侧边聊天不再与详情栏互斥，`side_chat` 标签保持打开继续保活。
      sess.setPanelOpen(true);
      workspaceTabsRef.current.openSingletonTab("subagents");
      // 手机端只读态下 `agent/*` 会被 `require_known_thread` 拒：先轻量激活。刻意
      // **不 await**——轨迹控制器自己会重试，等它只会让点击多一顿。
      if (isRemoteClient()) void ensureRuntimeActiveRef.current(threadId);
      trace.controller.open({
        slot: activeSlotRef.current,
        serverBindingGeneration: serverBindingGeneration(activeSlotRef.current),
        threadId,
        taskId,
      });
    },
    // `sess` 的 setter 身份稳定（useState 的 setter），故无需进依赖。
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [serverBindingGeneration, trace.controller],
  );

  /**
   * 退回任务列表：只失效选择，栏保持打开。
   *
   * 与「关闭详情栏」是两件事：列表还在这个 Tab 里，用户只是不下钻了。把它们
   * 合成一个动作会让「返回」顺手把整个栏收起来。
   */
  const leaveSubagentTask = useCallback(() => {
    trace.controller.close();
  }, [trace.controller]);

  /** 关掉详情栏：先失效选择（同步），再隐藏 UI。 */
  const closeSubagentPanel = useCallback(() => {
    trace.controller.close();
    sess.setPanelOpen(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [trace.controller]);

  /**
   * Tab 的唯一程序化入口：把目标单例标签打开/聚焦。
   *
   * UI 点击、router 的程序跳转、快捷键都走这里或面板内部同一组
   * `workspaceTabs` 动作。真正的副作用（离开「子 agent」让预览失效、切走进程
   * 标签收起详情等）由下面那条「活跃标签种类变化」的 effect 统一处理，故 UI
   * 点击与程序跳转不会分叉。
   */
  const changeDetailTab = useCallback((tab: SingletonTabKind) => {
    workspaceTabsRef.current.openSingletonTab(tab);
  }, []);

  /**
   * 状态栏 `tok/s` 徽章的点击动作：打开详情栏并落在「推理速度」标签。
   *
   * 与 `openSubagentTask` 同一形态——先开栏再切标签，两步都在同一个回调里，
   * 否则用户会看到栏先闪一下默认标签。
   */
  const openInferenceTab = useCallback(() => {
    sess.setPanelOpen(true);
    changeDetailTab("inference");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [changeDetailTab]);

  /**
   * 打开右侧栏并激活 `side_chat` 标签（桌面端）。
   *
   * 标签即会话：打开标签不销毁任何旁问，已存在就只激活它；`side/open` 由调用方
   * 按 `sideSession` 的当前状态决定是否发起（`openSideFromTab` / `askInSideChat`）。
   *
   * 草稿态（`sess.currentId === null`）没有可挂载 `side_chat` 面板的宿主：
   * `MainLayout` 只在 `sess.currentId` 非空时渲染 `ThreadDetailPanel`，而
   * `side/open` 会以 `noParent` 拒绝。此时不插标签——否则它会落进无会话桶，
   * 反过来让下面 `composerFeedback` 的 `side_chat` 抑制条件把 `noParent` 错误吞掉。
   */
  const openSideChatTab = useCallback(() => {
    if (isMobile) return;
    if (sess.currentIdRef.current === null) return;
    sess.setPanelOpen(true);
    workspaceTabsRef.current.openSingletonTab("side_chat");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isMobile]);

  /** 启动器卡片点开 `side_chat` 标签后的按需 `side/open`（已有旁问时什么都不做）。 */
  const openSideFromTab = useCallback(() => {
    const side = sideSessionRef.current;
    if (side.active === null && side.phase === "idle") {
      void side.open("");
    }
  }, []);

  /**
   * 关闭 `side_chat` 标签：标签即会话，关标签 = 退出并销毁旁问。
   *
   * 打开失败（`active` 一直 null、`error` 非空）时标签内显示错误横幅，这里只清
   * 掉错误，让下次打开重新开始。待发引用一并丢弃。
   */
  const closeSideFromTab = useCallback(() => {
    const side = sideSessionRef.current;
    if (side.active !== null || side.phase === "opening") {
      side.closeSide("tab-close");
    } else if (side.error !== null) {
      side.dismissError();
    }
    setPendingSideQuote(null);
  }, []);

  // 会话级后台进程关注点（列表/详情 id/增量输出 + 详情轮询与列表重拉）整体搬进
  // hook，见 `hooks/useProcessState.ts`。详情 Tab 的开合不在这里：它属会话关注点，
  // 由下面切 Tab 与 `selectThread` 几处调用点自己收起详情。
  const proc = useProcessState({
    rpc,
    store,
    currentId: sess.currentId,
  });
  /**
   * 实时预览是否**真正**可用：开关打开、不是手机端、且活动槽位是本地。
   *
   * 预览的 `<iframe>` 加载的是**本机** dev server，`preview/*` 操作的也是本地
   * 工作区——远端槽位下的预览没有意义（画面会是一张永远连不上的空白）。纯浏览器
   * 桌面宿主连的就是本机侧车，故这里按「是否手机」而不是「是否远端客户端」判断，
   * 这样浏览器版也能用实时预览。三处使用点（`usePreviewState` 的 `enabled`、
   * 开关「开→关」的收拾 effect、`ThreadDetailPanel` 的预览 props）必须读同一个
   * 派生值，否则会出现「开关开、面板在、但既拉不到也不还原」的半开状态。
   */
  const effectiveLivePreviewEnabled =
    livePreviewEnabled && !isMobile && activeSlot === LOCAL_SLOT;
  /**
   * 实时演播台的会话级状态（偏好 `live_stage_enabled`）。
   *
   * 与进程状态并列创建：探测地址直接派生自 `proc.processes`，两者本来就同源。
   * `request` 传 `rpc`（活动槽位的连接）——预览的 `<iframe>` 加载的是**本机**
   * dev server，而 `preview/*` 操作的是本地工作区，远端槽位下的预览没有意义。
   */
  const preview = usePreviewState({
    request: rpc,
    threadId: sess.currentId,
    processes: proc.processes,
    enabled: effectiveLivePreviewEnabled,
  });
  /**
   * 预览状态的 ref 影子。
   *
   * 「关开关时还原 LIVE」在迁移效应里调用，必须按**此刻**的会话判定，而不是
   * 捕获迁移效应建好那一帧的 `preview`。`checkout` 自身是稳定回调（依赖链只到
   * `rpc`），经 ref 调用既不丢最新会话，也不会引发重渲染。
   */
  const previewRef = useRef(preview);
  previewRef.current = preview;
  /**
   * 实时演播台开关「开 → 关」的唯一收拾出口。
   *
   * 用户在「特色功能」页关掉开关（`onToggleLiveStage` 落盘成功）、握手失败时的
   * fail-closed、重连后 `ui/settings/read` 带回关值，各路都会让
   * `livePreviewEnabled` 变假；收拾动作只在这里写一次：
   * 1. 所有会话桶里的「实时演播台」标签一并移除——这一步只看**原始开关值**
   *    （`livePreviewEnabled` 从真翻假），必须排在早退之前：在远端槽位上
   *    `effectiveLivePreviewEnabled` 早已是 false（见上），若等早退门放行才清，
   *    本地会话记住的 preview 标签会漏清，切回本地就出现它们。
   * 2. 工作区若停在历史快照上，立刻 `checkout(null)` 还原 LIVE——否则用户的
   *    文件永久卡在旧版本，而他连回到 LIVE 的按钮都没有了。
   * 3. 正停在「实时演播台」Tab 就切回默认 Tab，否则会看到一张没有入口的空面板。
   *
   * 用 ref 记住上一帧而不是把副作用塞进 setter：开关可能被握手路径（非用户
   * 操作）改掉，只认 setter 会漏掉那条路。
   */
  const prevLivePreviewEnabledRef = useRef(effectiveLivePreviewEnabled);
  /**
   * 上一个帧的 `livePreviewEnabled` 原始开关值。
   *
   * 用途单一：判断这次变假**是不是因为切走了本地槽位**。`effectiveLivePreviewEnabled`
   * 由「开关 ∧ 非远端 ∧ 本地槽位」三者合成，只看它变假无法区分是用户关了开关
   * （该立刻 `checkout(null)` 还原本地工作区），还是只是切到了远端槽位（本地工作区
   * 此刻不在这个连接上，且 `activeSlotRef` 在 `switchSlot` 第一步就已指向新槽位，
   * 发出去只会打到远端 sidecar）。
   */
  const prevRawLivePreviewEnabledRef = useRef(livePreviewEnabled);
  useEffect(() => {
    const prev = prevLivePreviewEnabledRef.current;
    const prevRaw = prevRawLivePreviewEnabledRef.current;
    prevLivePreviewEnabledRef.current = effectiveLivePreviewEnabled;
    prevRawLivePreviewEnabledRef.current = livePreviewEnabled;
    // 用户真的关掉开关时把所有会话的 preview 标签都移除（切槽位不算，保留
    // per-thread 记忆）。这一步必须排在下面的早退**之前**：在远端槽位上
    // `effectiveLivePreviewEnabled` 早已是 false，关开关只会让「原始开关值」
    // 翻假，若把清理放在早退之后，本地会话记住的 preview 标签就会漏清。
    if (!livePreviewEnabled && prevRaw) {
      workspaceTabsRef.current.removeSingletonTabEverywhere("preview");
    }
    if (!prev || effectiveLivePreviewEnabled) return;
    // 还原 LIVE 只在「用户确实关掉了开关」时做：工作区若停在历史快照上，文件会
    // 永久卡在旧版本，而用户连回到 LIVE 的按钮都没有了。纯粹切走槽位不还原——
    // 下一次本地槽位的 `turn/start` 会由 `ensure_live_head()` 兜住。
    if (!livePreviewEnabled && prevRaw) previewRef.current.checkout(null);
    // 离开 preview 标签（开关关、切远端槽位等）时切回「子 agent」，避免空面板。
    if (activeWorkspaceKindRef.current === "preview") {
      workspaceTabsRef.current.openSingletonTab("subagents");
    }
  }, [effectiveLivePreviewEnabled, livePreviewEnabled]);
  // `ensureRuntimeActive` 定义在本函数更靠后的位置（它要读 `selectThread` 那一片的
  // 状态）；而 `openSubagentTask` 等更早建好的闭包要调它。用 ref 桥接拿到最新
  // 实现——与 `notifySyncActivity` / `sideApiRef` 同一模式，避免 const 的 TDZ。
  const ensureRuntimeActiveRef = useRef<(threadId: string) => Promise<boolean>>(
    async () => true,
  );
  /**
   * 活跃标签切换的唯一副作用出口。
   *
   * 面板 UI 直接调 `workspaceTabs` 动作（点标签、关标签、点启动器卡片），程序
   * 入口则经 `changeDetailTab`；两边都不各自做副作用——这里只在「激活标签种类」
   * 真的变了时收尾：
   * - 离开「子 agent」让取消预览/确认失效，回来时恢复已选中的任务；
   * - 离开「后台进程」收起当前进程详情，免得详情盖住别的标签。
   * 首次挂载 `prev === cur`，不触发任何动作。
   */
  const prevActiveKindRef = useRef(workspaceTabs.activeTab.kind);
  useEffect(() => {
    const cur = workspaceTabs.activeTab.kind;
    const prev = prevActiveKindRef.current;
    if (prev === cur) return;
    prevActiveKindRef.current = cur;
    if (prev === "subagents") trace.controller.tabChanged(false);
    if (cur === "subagents") trace.controller.tabChanged(true);
    if (prev === "processes") {
      proc.setOpenProcessId(null);
      proc.setProcessOutput(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workspaceTabs.activeTab.kind]);
  /**
   * 取某槽位用于看板 RPC 的客户端。
   *
   * 本机槽位沿用旧路径的回落（注册表里没有时退回 `clientRef`）；远端槽位只看
   * 注册表，没连上就是 `null`。
   */
  const getKanbanClientForSlot = useCallback((slot: Slot): RpcClient | null => {
    if (slot === LOCAL_SLOT) {
      return registryRef.current.get(LOCAL_SLOT) ?? clientRef.current ?? null;
    }
    return registryRef.current.get(slot) ?? null;
  }, []);

  /**
   * 作废某槽位在途的 `kanban/installed` 响应。
   *
   * 必须**自增**序号，不能把键删掉：删掉后该槽位下一次刷新又从 1 开始计数，
   * 而作废之前发出的那条（seq 1）若在重连之后才回来，就会与新连接发出的 seq 1
   * 撞号，把新结果覆盖成旧机器的答案（远端开关关掉再打开、服务器删了再加回、
   * 工作区移除后重新添加都会踩到）。自增保证任何在途请求的序号都追不上新值。
   */
  const invalidateKanbanInstalled = useCallback((slot: Slot) => {
    kanbanInstalledSeqRef.current.set(
      slot,
      (kanbanInstalledSeqRef.current.get(slot) ?? 0) + 1,
    );
  }, []);

  /**
   * 重读某槽位「哪些项目装了看板」。
   *
   * 只问**该槽位侧栏里真实存在的项目**，不自行推断（推断会与磁盘真相分叉）。
   * 用 `groupsBySlot` 而不是 `workspaces`：看板入口挂在项目组头上，而组头来自
   * `thread/listAll`；`workspace/list` 只是「最近目录」，可能为空或缺少登记在册
   * 的项目，用它会让入口凭空不出现。远端槽位还要并上 live 工作区列表（远端项目
   * 可能还没有会话，组头根本不存在，但侧栏的远程工作区行上就有看板入口）。
   *
   * 读失败就当没有：不显示一个未确认的入口，比显示一个点了会失败的入口好。
   *
   * 读的是 ref 镜像（本函数依赖数组只有稳定回调，身份稳定）：它被 `addKanban` /
   * `removeKanban` 引用，也被下面那条「分组变化即重读」的 effect 依赖。若闭包的是
   * 渲染期 state，就会捕获首帧那一版（那时分组通常还是空数组），把已添加项目
   * 全部判成未添加——右键菜单清一色「添加看板」。
   *
   * 每个槽位带单调序号：晚到的旧响应不得覆盖新结果（刷新交错时否则会把刚加上
   * 的项目又判成未添加）。
   */
  const refreshKanbanAddedForSlot = useCallback(
    async (slot: Slot) => {
      const unique = new Set<string>();
      if (slot === LOCAL_SLOT) {
        for (const group of groupsBySlotRef.current[LOCAL_SLOT] ?? []) {
          unique.add(group.workspace);
        }
      } else {
        for (const workspace of remoteWorkspacesBySlotRef.current[slot] ?? []) {
          if (workspace.exists !== false) unique.add(workspace.path);
        }
        for (const group of groupsBySlotRef.current[slot] ?? []) {
          unique.add(group.workspace);
        }
      }
      const projects = [...unique];
      const seq = (kanbanInstalledSeqRef.current.get(slot) ?? 0) + 1;
      kanbanInstalledSeqRef.current.set(slot, seq);
      const apply = (next: string[]) => {
        if (kanbanInstalledSeqRef.current.get(slot) !== seq) return;
        setKanbanAddedBySlot((prev) => {
          const current = prev[slot] ?? [];
          if (
            current.length === next.length &&
            current.every((project, i) => project === next[i])
          ) {
            return prev;
          }
          return { ...prev, [slot]: next };
        });
      };
      if (projects.length === 0) {
        apply([]);
        return;
      }
      const c = getKanbanClientForSlot(slot);
      if (!c) {
        apply([]);
        return;
      }
      try {
        const result = await c.request<{ installed?: string[] }>(
          "kanban/installed",
          { projects },
        );
        apply(result.installed ?? []);
      } catch {
        apply([]);
      }
    },
    [getKanbanClientForSlot],
  );

  /**
   * 重读本机 + 所有已连接远端槽位的看板安装状态。
   *
   * 远端开关/状态行经 ref 读取，故本函数身份稳定（与 `refreshKanbanAddedForSlot`
   * 一起满足旧调用方对稳定身份的依赖）。远端槽位只有 `connected` 才问：没连上
   * 时问也只会失败。
   */
  const refreshKanbanAdded = useCallback(async () => {
    const remoteSlots =
      remoteEnabledRef.current === true
        ? Object.entries(remoteStatusesRef.current)
            .filter(
              ([slot, row]) => slot !== LOCAL_SLOT && row.status === "connected",
            )
            .map(([slot]) => slot)
        : [];
    await Promise.all([
      refreshKanbanAddedForSlot(LOCAL_SLOT),
      ...remoteSlots.map((slot) => refreshKanbanAddedForSlot(slot)),
    ]);
  }, [refreshKanbanAddedForSlot]);

  /**
   * 给某个项目装配看板。
   *
   * 宿主负责落 `added.json`、写监督清单并拉起该项目的看板进程——**只这一个
   * 项目**。失败要把原因原样给用户看，否则点了没反应。
   *
   * 远端槽位先确保该项目已在远端 `workspace/list` 里（否则看板挂在一个侧栏
   * 根本不列出的目录上）：不在就补一次 `workspace/add` 并刷新该槽位列表。
   */
  const addKanban = async (cwd: string, slot: Slot = LOCAL_SLOT) => {
    const c = getKanbanClientForSlot(slot);
    if (!c) return;
    try {
      if (
        slot !== LOCAL_SLOT &&
        !(remoteWorkspacesBySlotRef.current[slot] ?? []).some(
          (workspace) => workspace.path === cwd,
        )
      ) {
        await c.request("workspace/add", { path: cwd });
        await sess.refreshWorkspaces(slot);
      }
      await c.request("kanban/add", { project: cwd });
      await refreshKanbanAddedForSlot(slot);
      // 首次装配看板是最自然的上手时机：板子刚建好、下一眼就要看到四列。
      // 只在**成功之后**弹，失败时用户该先看错误，不该再叠一层引导。
      if (!hasSeenKanbanGuide()) {
        setKanbanTargetSafe({ slot, project: cwd });
        setKanbanGuideOpen(true);
      }
    } catch (e) {
      // `setCurrentError` 经 `store.setSessionError` 写入并广播。
      setCurrentError(tr("app.kanbanAddFailed", { error: formatError(e) }));
    }
  };

  /**
   * 移除某个项目的看板。卡片数据（`board.json` / `inbox/`）**一律保留**。
   *
   * 宿主拒绝时（还有卡在跑）必须把它的说明原样展示：只说「失败」的话，用户
   * 不知道是卡在跑还是别的原因，也就无从处理。
   */
  const removeKanban = async (cwd: string, slot: Slot = LOCAL_SLOT) => {
    const c = getKanbanClientForSlot(slot);
    if (!c) return;
    try {
      await c.request("kanban/remove", { project: cwd });
      // 移除的正是当前打开的那个项目时，把看板关掉，别留一块读不到数据的空板。
      setKanbanTarget((prev) =>
        isSameKanbanTarget(prev, { slot, project: cwd }) ? null : prev,
      );
      await refreshKanbanAddedForSlot(slot);
    } catch (e) {
      // `setCurrentError` 经 `store.setSessionError` 写入并广播。
      setCurrentError(tr("app.kanbanRemoveFailed", { error: formatError(e) }));
    }
  };

  /**
   * `settings/changed` 的订阅接缝。
   *
   * 稳定身份（空依赖）是必须的：它只闭合 `clientRef`，故每次渲染都是同一个函数，
   * 设置页的订阅 effect 不会因为父组件重渲染而反复退订/重订。真正的 client 身份
   * 在**订阅那一刻**从 ref 取——重连后新的 client 是另一个对象，旧的订阅不会
   * 收到新宿主的通知，所以退订由组件在卸载/重连时完成。
   */
  const runtimeSettingsSubscribe = useCallback((listener: () => void) => {
    const c = clientRef.current;
    if (!c) return () => {};
    return onRuntimeSettingsInvalidated(c, listener);
  }, []);

  // 下面这组接缝要用当前会话 id（异步回写时的防串写守卫），取别名与 `sess` 同源。
  const currentIdRef = sess.currentIdRef;

  // 一组「只闭合 clientRef 的转发接缝」统一由 `useAppRpcSeams` 构造，理由见该文件
  // 头注释：每个都是设置面板的 effect 依赖，身份必须恒定。原本 9 个同形别名
  // （`hostCall`/`modelCall`/...）现已收敛成一个 `rpcCall`。
  const { rpcCall, kanbanSettingsCall, loadFullToolItem } = useAppRpcSeams({
    clientRef,
    currentIdRef,
    store,
  });

  /**
   * 「实验功能」Tab 的宿主接缝。理由同 `rpcCall`：只闭合 `clientRef`，空依赖
   * 即稳定；换新身份会让面板的读取 effect 重跑。
   *
   * **写入成功后必须把开关值回灌到这里**。这些值原本只在握手时读一次，而用户
   * 恰恰是在运行中拨开关的：不回灌的话，拨完开关界面上什么都不会发生——既没有
   * 入口长出来，也没有任何提示告诉用户"得重启"。
   *
   * 回灌的是**权威值**（重读 `flags/list`），不是把 `params.enabled` 直接塞进
   * state：宿主可能拒绝或改写成别的值（到期、未注册、构建类型硬闸），拿请求里
   * 的值当结论会显示一个并不存在的状态。
   */
  const flagsCall = useCallback(
    (method: string, params?: unknown): Promise<unknown> => {
      // `flags/list` 与 `flags/set` 一律问**本机**槽位（CONTRACTS「Frontend slot
      // semantics」）：远端跑的是它自己的二进制，它的开关描述的是那台机器。
      // 拿远端的答案渲染本机的「实验功能」面板，会显示一个来源完全错误的状态；
      // 而写远端的 flags 等于替另一台机器改配置。
      const c = registryRef.current.get(LOCAL_SLOT) ?? clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      const pending = c.request(method, params ?? {});
      if (method !== "flags/set") return pending;
      const written = (params ?? {}) as { name?: unknown; enabled?: unknown };
      // 关远端开关要在写后收拾本地资源：这里先拍下「此刻的活动槽位是不是远端」，
      // 因为下面的清理会把活动槽位切回本机，切完再判就永远为假了。
      const leavingRemoteSlot = activeSlotRef.current !== LOCAL_SLOT;
      return pending.then(async (result) => {
        const fresh = await c.request<{
          flags?: Array<{ name?: unknown; enabled?: unknown }>;
        }>("flags/list", {});
        const rows = fresh.flags ?? [];
        const read = (name: string) =>
          rows.find((row) => row.name === name)?.enabled === true;
        setLeadAgentEnabled(read("lead_agent"));
        setPersistentModeFlagEnabled(read("persistent_mode"));
        // 可折叠执行过程已转正为默认功能，主对话流恒开，不再经 flags/list 回灌。
        // 推理速度可视化**不再**在这里处理：它已从实验开关毕业成
        // preferences.json 里的普通偏好，由「特色功能」页走 `ui/settings/write`
        // + `onToggleInferenceTelemetry`，release 构建同样可用。
        // 实时演播台**也不再**在这里处理：它同样已毕业成 preferences.json 里的
        // 普通偏好，由「特色功能」页走 `ui/settings/write` + `onToggleLiveStage`；
        // 开关「开 → 关」时的资源收拾（还原 LIVE、切走预览 Tab）由下面那个
        // **迁移效应**按 `livePreviewEnabled` 的翻转统一负责。
        // 灵动岛**不再**在这里处理：它已经毕业成 preferences.json 里的普通偏好，
        // 由「特色功能」页走 `ui/settings/write` + `onToggleDynamicIsland`。
        // 看板**也不在这里**处理：它已转正为默认功能，不由 `flags/list` 门控，
        // 因而拨任何实验开关都不该再触发看板入口的重算。已添加项目列表由
        // `sess.groups` 变化与添加/移除成功后的 `refreshKanbanAdded()` 维护。
        // 关掉远端开关时立刻清掉所有远端连接与进程（spec §5.4）。只改
        // `flags.json` 的话，已经连上的 ssh 会一直跑，用户看到的是「开关关了，
        // 远端还在」。写后处理放在前端而不是 Rust 侧：`flags/set` 在宿主里是
        // 通用的，只有前端知道「哪个开关关掉意味着要收拾本地资源」。
        if (written.name === "remote_ssh" && written.enabled === false) {
          void (async () => {
            try {
              const { invoke } = await import("@tauri-apps/api/core");
              await invoke("kill_remote_slots");
            } catch {
              // 清理失败不该让开关操作整体报错：开关本身已经生效了。
            }
          })();
          // 活动槽位若正停在某个远端，先切回本机**再**摘连接：顺序反了的话
          // `clientRef` 会短暂指向一条已被 dispose 的连接，切槽位的收尾动作
          // （刷新列表 / 恢复选中会话）就会打在一个死 client 上。
          if (leavingRemoteSlot) {
            await switchSlotRef.current(LOCAL_SLOT);
          }
          // 其余远端槽位（含刚被切走的那个）的连接与 transport 监听一并摘掉：
          // 进程已经被杀，留着的监听只会把死帧应用一遍。走 `dropRemoteSlotClients`
          // 而不是 `removeRemotes`：前者先把跨端中继注册摘掉再销毁连接。
          dropRemoteSlotClients();
          // 远程槽位的会话列表 / 工作区 / ETag 一并清空（spec §7）。开关关掉后
          // 这些数据不再有任何来源，留着会在重新打开开关时闪出过期列表。
          sess.clearRemoteSlots();
          // 看板状态跟着按槽位收拾：远端开关关掉后那些槽位不再存在，已装列表
          // 只留本机；正在看远端看板的话一并关掉（否则板子挂在死连接上）。
          for (const key of [...kanbanInstalledSeqRef.current.keys()]) {
            if (key !== LOCAL_SLOT) invalidateKanbanInstalled(key);
          }
          setKanbanAddedBySlot((prev) => {
            const stale = Object.keys(prev).filter((slot) => slot !== LOCAL_SLOT);
            if (stale.length === 0) return prev;
            const next: Record<Slot, string[]> = {};
            const local = prev[LOCAL_SLOT];
            if (local !== undefined) next[LOCAL_SLOT] = local;
            return next;
          });
          setKanbanTarget((prev) =>
            prev && prev.slot !== LOCAL_SLOT ? null : prev,
          );
          // 清单/状态跟着开关走：侧栏远程工作区随之隐藏，而不是留一排灰点。
          void refreshRemoteEnvironments();
          syncActiveClientRef.current();
        }
        return result;
      });
    },
    [dropRemoteSlotClients],
  );

  /**
   * 「特色功能」页的推理速度可视化开关。
   *
   * 与 `onToggleDynamicIsland` 同一口径：不做乐观更新，写盘成功才改本地状态。
   * 关掉时立刻清空本地遥测——不清空的话旧读数仍挂在面板上，而服务端已经停发
   * 新帧，界面看起来像卡死。各会话的「推理速度」标签由上面那条开关翻转效应统一
   * 清理（跨会话，且覆盖重连/fail-closed 路径）。
   */
  const onToggleInferenceTelemetry = useCallback(
    (next: boolean) => {
      inferenceTelemetryTouchedRef.current = true;
      void writeInferenceTelemetry(rpcCall, next)
        .then(() => {
          setInferenceTelemetryEnabled(next);
          if (!next) telemetryStoreRef.current?.clearAll();
        })
        .catch(() => {
          // 落盘失败保持原状态，避免出现「看着开着、其实没存下来」的开关。
        });
    },
    [rpcCall],
  );

  /**
   * 「特色功能」页的实时演播台开关。
   *
   * 与 `onToggleInferenceTelemetry` 同一口径：不做乐观更新，写盘成功才改本地
   * 状态。关掉时由下面那个「开 → 关」迁移效应统一收拾资源——还原 LIVE
   * （`checkout(null)`）并把停在「实时演播台」的 Tab 切回默认 Tab。
   */
  const onToggleLiveStage = useCallback(
    (next: boolean) => {
      liveStageTouchedRef.current = true;
      void writeLiveStage(rpcCall, next)
        .then(() => {
          setLivePreviewEnabled(next);
        })
        .catch(() => {
          // 落盘失败保持原状态，避免出现「看着开着、其实没存下来」的开关。
        });
    },
    [rpcCall],
  );

  /**
   * 「特色功能」页的 CES Demo 模式开关。
   *
   * 与 `onToggleLiveStage` 同一口径：不做乐观更新，写盘成功才改本地状态。
   */
  const onToggleCesDemo = useCallback(
    (next: boolean) => {
      cesDemoTouchedRef.current = true;
      void writeCesDemo(rpcCall, next)
        .then(() => {
          setCesDemoEnabled(next);
        })
        .catch(() => {
          // 落盘失败保持原状态，避免出现「看着开着、其实没存下来」的开关。
        });
    },
    [rpcCall],
  );

  // Context 里的「宿主能力」表：只放稳定引用（store / registry / 已稳定的接缝）。
  // 依赖数组故意为空——store 与 registry 是 ref 里的可变实例、各接缝都是空依赖的
  // `useCallback`，身份本来就恒定；若把 `sess` 之类每渲染换新的对象放进来，value
  // 每次渲染都会变身份，全部消费方跟着级联重渲染，正是这次重构要消除的模式。
  const appServices = useMemo<AppServices>(
    () => ({
      store,
      railStore,
      registry: registryRef.current,
      rpc,
      localRpc,
      rpcCall,
      hostInvoke: defaultHostInvoke,
      runtimeSettingsSubscribe,
      kanbanSettingsCall,
      flagsCall,
      loadFullToolItem,
    }),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 见上：引用恒定
    [],
  );

  const current = sess.currentId ? store.view(sess.currentId) : null;

  /**
   * 新建会话草稿态生命周期（进入/清空、字段修改、目录浏览、默认值记忆、看板
   * 项目安全切换）已抽到 `useDraftThreadLifecycle`：它们共用草稿重入清理、旁支
   * 退出与切模型后的 effort 清理，散在组件体里最难看出边界。函数体逐字搬移，
   * 依赖仍是 App 的闭包与 ref，行为不变。
   *
   * `ensureDraftCwd` 由后面的 `useThreadMutations` 返回（它反过来消费这里的
   * `enterDraftThread`），故经 ref 桥接拿最新实现——与 `ensureRuntimeActiveRef`
   * 同一模式。`browseDraftWorkspace` 只在用户交互后调用，届时 ref 已就位。
   */
  const ensureDraftCwdRef = useRef<(slot?: Slot) => Promise<string | null>>(() =>
    Promise.resolve(null),
  );
  const {
    clearDraftState,
    leaveDraftThread,
    enterDraftThread,
    adoptBrowsedWorkspace,
    dismissDraftError,
    updateDraft,
    changeDraftMode,
    changeDraftModel,
    changeDraftEffort,
    browseDraftWorkspace,
    selectDraftWorkspace,
    persistNewThreadDefaults,
    setKanbanProjectSafe,
  } = useDraftThreadLifecycle({
    activeSlotRef,
    clientRef,
    current,
    draftThreadRef,
    ensureDraftCwdRef,
    focusSlot: (slot) => focusSlotForIslandRef.current(slot),
    ensureSlotConnected: (slot) => ensureSlotConnectedForIslandRef.current(slot),
    workspacesForSlot: (slot) =>
      slot === LOCAL_SLOT
        ? sess.localWorkspaces
        : (sess.remoteWorkspacesBySlot[slot] ?? []),
    sess,
    setDraftError,
    setDraftThread,
    // 草稿生命周期只认「本机槽位」的看板目标（它返回的 `setKanbanProjectSafe`
    // 负责「非空先离开草稿」），这里把裸路径映射成 `KanbanTarget`。
    setKanbanProject: (cwd) =>
      setKanbanTarget(cwd ? { slot: LOCAL_SLOT, project: cwd } : null),
    setPending,
    setPendingQuotes,
    draftAttachments: pending[DRAFT_ATTACHMENT_KEY],
    draftQuotes: pendingQuotes[DRAFT_ATTACHMENT_KEY],
    sideSessionRef,
    bumpNavRev,
    store,
    trace,
  });

  /**
   * 离开草稿的转发桥：`leaveDraftThread` 由上面这个 hook 产出，而 `addKanban`
   *（就在本函数更前面定义）也要用它，故与 `ensureRuntimeActiveRef` 同一模式。
   */
  const leaveDraftThreadRef = useRef<() => void>(() => {});
  leaveDraftThreadRef.current = leaveDraftThread;
  /**
   * 切换看板目标的安全入口。
   *
   * 打开某个项目的看板（非空目标）前先离开草稿视图：看板占满主区，草稿留在
   * 背后会让「关掉看板后还算不算在写草稿」变得含糊。置 `null`（关看板）不动
   * 草稿。身份稳定（空依赖 + ref 转发），下游回调可以放心引用它。
   */
  const setKanbanTargetSafe = useCallback((target: KanbanTarget | null) => {
    if (target !== null) leaveDraftThreadRef.current();
    setKanbanTarget(target);
  }, []);

  const {
    searchOpen,
    searchInput,
    setSearchInput,
    searchQuery,
    transcriptRef,
    captureTranscriptRef,
    transcriptWindowRef,
    search,
    closeSearch,
  } = useInThreadSearch({ currentId: sess.currentId, settingsOpen: prefs.settingsOpen, current });

  // 首屏：把缓存里的会话播种进 store（标题/cwd/model/状态徽标），并预填选中会话
  // 的内容。预填**不**置 warm：那会让连上后的 `thread/resume` 被跳过，服务端历史
  // 永远合不进来。
  const prefilledOnce = useRef(false);
  useEffect(() => {
    const c = initialListCache;
    if (!c || prefilledOnce.current) return;
    prefilledOnce.current = true;
    store.seed([...c.pinned, ...c.groups.flatMap((g) => g.threads)]);
    if (
      c.selectedId &&
      (c.pinned.some((t) => t.thread_id === c.selectedId) ||
       c.groups.some((g) => g.threads.some((t) => t.thread_id === c.selectedId)))
    ) {
      store.select(c.selectedId);
      sess.setCurrentId(c.selectedId);
      void prefillFromCache(c.selectedId);
    }
    // 上面 `store.select`/`seed`/`sess.setCurrentId` 都会各自通知：`select` 走
    // store，`setCurrentId` 是 `useState` setter。故这里不再需要一次全局 `force`。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 连上即清"内容来自缓存"的标记——已改为在该会话对账完成后按会话清除
  // （selectThread 的 resume/readItems 收尾），否则另一个仍在显示缓存的会话
  // 会失去标注（spec §5.3）。

  // 页面隐藏 / 卸载时把在途的会话内容立刻写盘：手机切后台后可能很久不再执行
  // 定时器，等着防抖会把最后一段内容丢掉。
  useEffect(() => {
    const flushAll = () => {
      if (!canCacheContent()) return;
      for (const id of persistTimers.current.keys()) {
        window.clearTimeout(persistTimers.current.get(id));
      }
      // 候选 = 脏集 ∪ 指纹变化的会话。
      //
      // 不能只刷脏集：内容进入会话有三条路径，只有 schedulePersist 会注册防抖。
      // thread/readItems 的两个分支直接 upsertItems，prefillFromCache 同理——
      // 只看 persistTimers 会让这些会话丢掉首次落盘机会。
      //
      // 也不能用「有没有内容」当判据：它不区分「内容变了」与「内容一直在」，
      // 每次切后台都会把所有有内容的会话重写一遍、savedAt 一起抬到当下，
      // 写序被抹平成迭代顺序，LRU 仍然失效。
      const dirty = persistTimers.current.keys();
      const changed = store.ids().filter((id) => {
        const sess0 = store.peek(id)?.session;
        if (!sess0) return false;
        const { items } = normalizeForCache(sess0);
        const fp = contentFingerprintOf(items, sess0.lastServerItemId, sess0.contentEpoch);
        return fp !== persistedFp.current.get(id);
      });
      const ids = new Set([...dirty, ...changed]);
      persistTimers.current.clear();
      for (const id of ids) void flushContent(id);
    };
    const onHide = () => {
      if (document.visibilityState === "hidden") flushAll();
    };
    document.addEventListener("visibilitychange", onHide);
    return () => {
      document.removeEventListener("visibilitychange", onHide);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /**
   * `thread/listAll` 的分组变化或连接就绪时重读**本机槽位**「哪些项目装了看板」。
   *
   * 只刷本机：远端槽位由下面那条按连接状态 / 按槽位数据驱动的 effect 负责。曾经
   * 这里调的是 `refreshKanbanAdded()`（本机 + 全部已连远端），而依赖里又带着整个
   * `sess.groupsBySlot`——任何一次远端分组更新都会让它重跑，于是每轮远端变化都
   * 额外打出一次本机 `kanban/installed` 与一次重复的远端请求。
   *
   * 这里必须显式依赖 `sess.groupsBySlot[LOCAL_SLOT]`：`refreshKanbanAddedForSlot`
   * 读的是 `groupsBySlotRef`、身份稳定，只依赖它是不会在分组变化时重跑的。取
   * **本机那一槽**而不是 `sess.groups`（后者是活动槽位的派生视图）：远端板上本机
   * 列表更新时本机入口也得跟上，反之看本机时远端变化不该触发本机请求。
   * `sess.workspaces`（`workspace/list`）不参与：入口挂在组头上，而组头只来自
   * `thread/listAll`。
   *
   * 同时依赖 `status`：手机冷启动先用本地缓存渲染分组，此时连接尚未就绪，首次
   * `kanban/installed` 会失败并把 `kanbanAddedBySlot` 里那一槽位置空；随后握手
   * 成功且 `thread/listAll`
   * 命中 ETag 返回 `unchanged: true` 时，`sess.groupsBySlot[LOCAL_SLOT]` 引用不变，
   * 若不监听 `status === "connected"`，侧栏看板入口就会一直不出现。
   */
  useEffect(() => {
    void refreshKanbanAddedForSlot(LOCAL_SLOT);
  }, [refreshKanbanAddedForSlot, sess.groupsBySlot[LOCAL_SLOT], status]);

  /**
   * 远端槽位的看板安装状态跟随连接状态与工作区/分组变化。
   *
   * - 已连接的远端槽位每次重读 `kanban/installed`（分组或 live 工作区列表变了，
   *   入口判据也要跟着变）；
   * - 不再 `connected` 的远端槽位清掉已装列表（断开后不该留着看板入口与常驻行）；
   * - 未连接槽位的在途序号一律递增作废：按 `kanbanInstalledSeqRef` 的键扫，所以
   *   首次 `kanban/installed` 还在途（尚未写进 `kanbanAddedBySlot`）就断开的槽位
   *   也会被 bump，迟到的旧响应不会给已断开的槽位写回过期已装列表。递增写在
   *   state updater 之外，updater 保持纯函数（只删过期键）。
   */
  useEffect(() => {
    const rows = remoteEnabled ? environmentStatuses : {};
    const connected: Slot[] = [];
    for (const [slot, row] of Object.entries(rows)) {
      if (slot !== LOCAL_SLOT && row.status === "connected") connected.push(slot);
    }
    const connectedSet = new Set(connected);
    for (const slot of connected) void refreshKanbanAddedForSlot(slot);
    for (const slot of [...kanbanInstalledSeqRef.current.keys()]) {
      if (slot !== LOCAL_SLOT && !connectedSet.has(slot)) {
        invalidateKanbanInstalled(slot);
      }
    }
    setKanbanAddedBySlot((prev) => {
      const stale = Object.keys(prev).filter(
        (slot) => slot !== LOCAL_SLOT && !connectedSet.has(slot),
      );
      if (stale.length === 0) return prev;
      const next = { ...prev };
      for (const slot of stale) delete next[slot];
      return next;
    });
  }, [
    remoteEnabled,
    environmentStatuses,
    sess.groupsBySlot,
    sess.remoteWorkspacesBySlot,
    refreshKanbanAddedForSlot,
    invalidateKanbanInstalled,
  ]);

  /**
   * 页面离开：**尽力**通知一次旁问退出（spec §6.4）。
   *
   * 与上面那条分开：那条只在远端客户端（有本地缓存）时才生效，而旁问的退出
   * 通知跟内容落盘无关。这里不承诺送达（浏览器收页面时 WebSocket 可能立刻断），
   * 也**不**因 `visibilitychange` 而退出——手机切后台、窗口隐藏都不算用户离开。
   */
  useEffect(() => {
    const onLeave = () => {
      sideSessionRef.current.closeSide("pagehide");
    };
    window.addEventListener("pagehide", onLeave);
    return () => {
      window.removeEventListener("pagehide", onLeave);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /**
   * 应用 owner 卸载时的终结检查（spec §6.4）。
   *
   * React StrictMode 在开发期会「清理 → 立即重新挂载」：如果 cleanup 里直接
   * 退出旁问，一次挂载能发出一次莫名其妙的销毁。所以 cleanup 只**安排**一次
   * 0ms 后的终结，重新挂载时撤销它——同一 owner 内立即回来就零退出。
   *
   * 订阅本身由各自的 effect 负责 dispose；这里只管「用户真的走了」这一件事。
   */
  useEffect(() => {
    // 挂载即撤销上一次清理排下的终结：同一 owner 立刻回来就不该有任何退出。
    const pending = pendingSideTermination.current;
    if (pending !== null) {
      clearTimeout(pending);
      pendingSideTermination.current = null;
    }
    return () => {
      pendingSideTermination.current = setTimeout(() => {
        pendingSideTermination.current = null;
        sideSessionRef.current.closeSide("unmount");
      }, 0);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /**
   * 对账失败的唯一收尾路径。
   *
   * 三件事必须一起做，缺一条就会留下一个「点不动」的会话：
   * 1. 置 `failed` + 记原因 —— 界面据此显示失败态与重试按钮；
   * 2. `subWindow.forget(id)` —— `selectThread` 的早退判据是
   *    `inWindow || running`，而进入时无条件 `touch(id)` 已经把它记进窗口。
   *    不摘掉，用户再点多少次都不会重走 resume（实测连点三次，计数固定为 2）；
   * 3. `warm.delete(id)` —— 这条会话并没有成功对账过，不该被当成热会话。
   *
   * 保留 `session.lastError`：连接类错误仍要靠它触发既有的
   * `clearConnectionErrorFrom` 自愈逻辑。
   */
  const failSync = (id: string, error: string): void => {
    if (store.peek(id)) {
      store.mutateThread(id, (view) => {
        view.syncState = "failed";
        view.syncError = error;
        view.session.lastError = error;
      });
    }
    subWindow.current.forget(id);
    warm.current.delete(id);
  };

  notifySyncActivity.current = (threadId: string) => {
    syncWatchdogs.current.get(threadId)?.touch();
  };

  /**
   * Switch the visible thread. A warm thread (already resumed) only swaps the
   * view — its timeline kept accumulating in the background. A cold thread is
   * resumed once; per-thread isolation means the base session list/sidebar can
   * keep serving other threads in parallel.
   */
  notifyHistoryReady.current = (client, id, token) => {
    const pending = pendingResumes.current.get(id);
    if (pending?.client === client && pending.token === token && clientRef.current === client) {
      pending.historyReady();
    }
  };

  // 侧栏外部导航的一次性揭示请求（灵动岛 / 看板卡片 / 审批横幅 / fork）。
  // 用显式 opt-in 而不是监听 `currentId`：重连重选、删除兜底同样会改它，
  // 组件侧分不出来源，那些系统行为不该打散用户收拾好的折叠布局。
  const [revealRequest, setRevealRequest] = useState<{
    threadId: string;
    nonce: number;
  } | null>(null);
  const revealNonce = useRef(0);


  /**
   * `adoptReadItems` 的绑定版：把 `store` 固定住，接口与原先的内联函数一致，
   * `useThreadSelection` 因此不必知道 store 从哪来。
   */
  const adoptReadItemsForStore = (
    id: string,
    v: ThreadView_,
    mode: "tail" | "after",
    r: ReadItemsResponse,
  ): void => adoptReadItems(store, id, v, mode, r);

  /**
   * 把超出预算的空闲会话正文从内存里脱水。
   *
   * 判据与副作用全部在 `lib/evictIdleTranscripts.ts`：这里只把 App 持有的几份
   * 在途记账与 store 交给它，保持引用透传（不改语义）。
   */
  const evictIdleTranscripts = (keepIds: readonly string[]): void =>
    evictIdleTranscriptsImpl(
      {
        store,
        residency: residencyRef.current,
        inFlightResume,
        subWindow,
        confirmedHistory,
        evictedTranscripts,
        warm,
        toppedUp,
      },
      keepIds,
    );

  /*
   * 三份领域账本（`hooks/appLedgers.ts`）：App 与五个编排模块之间的稳定引用只在
   * 这里组装一次，模块按需 `Pick<...>`。渲染快照不进账本（尤其是 `sess.pinned`）。
   *
   * 下面两个是普通对象字面量——成员全是 ref / store / 回调，身份本就稳定，
   * 薄壳每次渲染重建不改变任何字段的身份，故不需要 `useMemo`。
   */
  const connectionContext: ConnectionContext = {
    store,
    clientRef,
    registryRef,
    activeSlotRef,
    subWindow,
    listSyncedRef,
    tr,
    trace,
  };
  const contentCacheLedger: ContentCacheLedger = {
    getContentStore,
    cacheMetaRef,
    cachedAt,
    persistedFp,
    confirmedHistory,
    evictedTranscripts,
    syncPlanRef,
    residencyRef,
    persistTimers,
    syncMetaIndex,
    flushContent,
    prefillFromCache,
    markThreadRead,
    schedulePersist,
    buildResumeHints,
    deleteCachedContent,
  };

  // 会话选择、历史分页、尾部补齐与运行环境激活已抽到 `useThreadSelection`：
  // 它们共用 `warm` / `selectionRevision` / `pendingResumes` / `syncWatchdogs`
  // 这几份在途记账，散在组件体里很难看清谁在改。依赖仍是 App 自己的闭包与
  // ref（行为逐字不变），ref 的所有权也仍留在 App——连接生命周期与重连重置
  // 要直接读写它们。
  const {
    selectThread: selectThreadBase,
    loadOlderItems,
    ensureRuntimeActive,
  } = useThreadSelection({
    // ConnectionContext 的窄切片
    store: connectionContext.store,
    clientRef: connectionContext.clientRef,
    activeSlotRef: connectionContext.activeSlotRef,
    subWindow: connectionContext.subWindow,
    tr: connectionContext.tr,
    trace: connectionContext.trace,
    // SelectionLedger 的窄切片
    warm: selectionLedger.warm,
    inFlightResume: selectionLedger.inFlightResume,
    pendingResumes: selectionLedger.pendingResumes,
    selectionRevision: selectionLedger.selectionRevision,
    syncWatchdogs: selectionLedger.syncWatchdogs,
    toppedUp: selectionLedger.toppedUp,
    // ContentCacheLedger 的窄切片
    getContentStore: contentCacheLedger.getContentStore,
    cacheMetaRef: contentCacheLedger.cacheMetaRef,
    cachedAt: contentCacheLedger.cachedAt,
    persistedFp: contentCacheLedger.persistedFp,
    confirmedHistory: contentCacheLedger.confirmedHistory,
    evictedTranscripts: contentCacheLedger.evictedTranscripts,
    syncPlanRef: contentCacheLedger.syncPlanRef,
    residencyRef: contentCacheLedger.residencyRef,
    syncMetaIndex: contentCacheLedger.syncMetaIndex,
    flushContent: contentCacheLedger.flushContent,
    prefillFromCache: contentCacheLedger.prefillFromCache,
    markThreadRead: contentCacheLedger.markThreadRead,
    bumpNavRev,
    captureTranscriptRef,
    adoptReadItems: adoptReadItemsForStore,
    evictIdleTranscripts,
    failSync,
    isEvictedAndEmpty,
    isMobile,
    kanbanProject: kanbanTarget?.project ?? null,
    modeForThread,
    proc,
    revealNonce,
    sess,
    setKanbanProject: setKanbanProjectSafe,
    onLeaveDraft: leaveDraftThread,
    setRevealRequest,
    sideSessionRef,
  });
  // `openSubagentTask` 与握手恢复都在 Hook 调用之前就建好了闭包，靠这个 ref
  // 桥接到最新实现（原赋值点就在这几行之后）。
  ensureRuntimeActiveRef.current = ensureRuntimeActive;

  // 会话 / 工作区变更（新建、删除、重命名、复制、置顶、标签、权限模式、工作区
  // 增删与文件夹关联）已抽到 `useThreadMutations`：它们共用乐观更新与回滚、
  // 确认框、内容缓存与看门狗清理这一整套语义，散在组件体里最容易改漏。
  // 依赖仍是 App 的闭包与 ref，行为逐字不变。
  const {
    newThread,
    deleteThread,
    renameThread,
    forkThread,
    onTogglePin,
    onReorderPinned,
    onSetTag,
    handleSetLeadAvatar,
    saveTagName,
    batchDeleteThreads,
    batchTogglePin,
    batchSetTag,
    batchForkThreads,
    setThreadMode,
    changeThreadModel,
    changeThreadEffort,
    removeWorkspace,
    browseWorkspace: onBrowse,
    browseRemoteServer,
    selectRemoteDir,
    closeRemotePicker,
    onNew,
    linkFolder,
    unlinkFolder,
    maybePrewarmRuntime,
    ensureDraftCwd,
  } = useThreadMutations({
    // 用户删会话 = 手工介入：清掉该会话的跨端熔断计数（spec §6.4）。
    onPeerRelayThreadReset,
    // ConnectionContext 的窄切片
    activeSlotRef: connectionContext.activeSlotRef,
    clientRef: connectionContext.clientRef,
    registryRef: connectionContext.registryRef,
    store: connectionContext.store,
    subWindow: connectionContext.subWindow,
    listSyncedRef: connectionContext.listSyncedRef,
    tr: connectionContext.tr,
    trace: connectionContext.trace,
    // SelectionLedger 的窄切片
    warm: selectionLedger.warm,
    syncWatchdogs: selectionLedger.syncWatchdogs,
    // ContentCacheLedger 的窄切片
    cachedAt: contentCacheLedger.cachedAt,
    deleteCachedContent: contentCacheLedger.deleteCachedContent,
    evictedTranscripts: contentCacheLedger.evictedTranscripts,
    persistTimers: contentCacheLedger.persistTimers,
    residencyRef: contentCacheLedger.residencyRef,
    bumpNavRev,
    captureTranscriptRef,
    dismissedApprovals,
    modeForThread,
    offline,
    ensureRuntimeActive,
    revealNonce,
    // `sess` 自带渲染时的 `pinned` 快照（不是 ref）：搬移前 `newThread` 与
    // `onReorderPinned` 读的就是当次渲染的绑定值。
    sess,
    setRemotePickerOpen,
    setRemotePickerSlot,
    remotePickerSlotRef,
    ensureSlotConnected: (slot) => ensureSlotConnectedForIslandRef.current(slot),
    focusSlot: (slot) => focusSlotForIslandRef.current(slot),
    onRemoteWorkspaceAdded: remoteEnvironments.addRemoteWorkspace,
    onExpandWorkspace: requestExpandWorkspace,
    setCurrentError,
    setKanbanProject: setKanbanProjectSafe,
    onEnterDraft: enterDraftThread,
    onWorkspaceBrowsed: adoptBrowsedWorkspace,
    setRevealRequest,
    sideSession: sideSessionRef.current,
    serverBindingGeneration,
  });
  // `ensureDraftCwd` 的 ref 桥接：`useDraftThreadLifecycle` 在本 hook 之前创建，
  // 而它的 `browseDraftWorkspace` 要用这里返回的实现（调用只在用户交互之后）。
  ensureDraftCwdRef.current = ensureDraftCwd;

  // 输入框动作（发送、斜杠命令、压缩、附件、中断）已抽到 `useComposerActions`：
  // 它们都以当前会话为中心，失败时把错误摆到同一处。职责边界参见该文件头。
  const {
    send,
    onSlashCommand,
    handleRetryCompact,
    pickAttachments,
    removePendingAttachment,
    addPendingAttachments,
    installSuperpowers,
    stopTurn,
    stopping,
  } = useComposerActions({
    // 用户亲手发消息 = 手工介入：清掉该会话的跨端熔断计数（spec §6.4）。
    onPeerRelayThreadReset,
    // ConnectionContext 的窄切片
    clientRef: connectionContext.clientRef,
    store: connectionContext.store,
    listSyncedRef: connectionContext.listSyncedRef,
    tr: connectionContext.tr,
    activeSlotRef: connectionContext.activeSlotRef,
    // SelectionLedger 的窄切片
    warm: selectionLedger.warm,
    inFlightResume: selectionLedger.inFlightResume,
    pendingResumes: selectionLedger.pendingResumes,
    selectionRevision: selectionLedger.selectionRevision,
    // ContentCacheLedger 的窄切片
    cachedAt: contentCacheLedger.cachedAt,
    deleteCachedContent: contentCacheLedger.deleteCachedContent,
    status,
    offline,
    isMobile,
    ensureRuntimeActive,
    ensureRuntimeActiveRef,
    selectThread: selectThreadBase,
    sideSessionRef,
    pending,
    setPending,
    pendingQuotes,
    setPendingQuotes,
    sess,
    newThread,
    kanbanProject: kanbanTarget?.project ?? null,
    current,
    markKanbanGuideSeen,
    setKanbanGuideOpen,
    rpcCall,
    maybePrewarmRuntime,
    draftThread,
    ensureDraftCwd,
    ensureSlotConnected: (slot) => ensureSlotConnectedForIslandRef.current(slot),
    persistNewThreadDefaults,
    updateDraft,
    clearDraft: clearDraftState,
    setDraftError,
    persistentModeFlagEnabled,
  });

  /**
   * 引导弹窗里的「一键安装 Superpowers」必须落在**看板目标所属槽位**上。
   *
   * `useComposerActions` 的 `installSuperpowers` 用的是 `newThread`，而 `newThread`
   * 打的是**活动槽位**的连接（`clientRef.current`）。看板却可以挂在别的机器上：
   * 首次给远端项目装配看板（`addKanban(cwd, serverId)`）顺手弹出的引导里，活动
   * 槽位通常还是本机，直接调用会把安装会话建在本机、还把 cwd 指到只有远端才存在
   * 的路径上，安装命令注定失败。这里在调用前先用 `focusSlot` 把活动槽位同步对齐
   * 到看板所属槽位（它会立刻换 `clientRef`），再交给原实现；没有看板目标时保持
   * 原样（引导讲的是通用用法，跟着当前会话走即可）。
   */
  const installSuperpowersForBoard = useCallback((): Promise<void> => {
    if (kanbanTarget) focusSlotForIslandRef.current(kanbanTarget.slot);
    return installSuperpowers();
  }, [installSuperpowers, kanbanTarget]);

  useEffect(() => {
    // 浏览器 `?pair=` 兑换仍在进行：不要抢跑建连，等兑换结果决定是否 bump。
    if (browserPairing.checking) return;
    // iOS 首启还没配对：这一步不能建客户端。`transportFactory` 此时只可能落到
    // `tauriTransport()`，而 iOS 上根本没有 Tauri IPC——那正是要避开的死路。
    // 配对把配置落盘并 bump 版本号后本 effect 重跑，这一次才真的去连 ws。
    if (needsPairing(isIos())) return;
    if (inited.current) return; // guard against React StrictMode double-invoke
    inited.current = true;
    // 连接生命周期（建连 / 重连 / 退避 / 前台唤醒）已搬进
    // `hooks/connectionLifecycle.ts`。这里只保留 effect 自己的守卫与本轮 effect
    // 的两个记账变量：
    // - `restartTimer`：本轮 effect 的在途退避定时器；
    // - `attempt`：连续失败次数，握手成功即清零，所以偶尔一次闪断不会让下一次
    //   重连背负更大的延迟。
    // 两者必须是 effect 内的对象（而不是工厂内部的局部量），才能跨多次
    // `reconnect*` 调用保持同一份，退避语义才与搬移前一致。
    let disposed = false;
    const restartTimer: { current: number | null } = { current: null };
    const attempt = { current: 0 };

    // `switchSlot`（组件体里的 `useCallback`）要调 effect 里现建的
    // `connectSlot` / `handshake` / `syncActiveClient`，而它们每个 effect 运行
    // 都是新的一批闭包。下面在 `lifecycle` / `handshake` 建好之后用 ref 转发，
    // 让组件体那个稳定函数总是拿到最新实现（与原来 `connectRemoteTargetsRef`
    // 的破循环手法同源）。
    // `wireClient` / `handshake` 需要 `scheduleReconnect`，而后者又属于下面才建
    // 好的 lifecycle：同样用一个转发 ref 破掉循环，语义与原来「同一作用域的
    // 函数声明、调用发生在之后」等价。
    let scheduleReconnectRef: () => void = () => {};

    // 通知/审批/状态回调与整段握手逻辑见
    // `hooks/notificationRouter.ts` / `hooks/handshakeRecovery.ts`。
    // 依赖由参数显式传入：这与原来「闭包直接抓 effect 局部量」等价，但把
    // 「漏抓一个就静默失效」变成 tsc 编译错误。
    const wireClient = createNotificationRouter({
      // ConnectionContext / SelectionLedger / ContentCacheLedger 的窄切片
      activeSlotRef: connectionContext.activeSlotRef,
      store: connectionContext.store,
      subWindow: connectionContext.subWindow,
      toppedUp: selectionLedger.toppedUp,
      warm: selectionLedger.warm,
      markThreadRead: contentCacheLedger.markThreadRead,
      schedulePersist: contentCacheLedger.schedulePersist,
      sess,
      prefs,
      proc,
      railStore,
      setStatus,
      setTagOverrides,
      notifySyncActivity: (id) => notifySyncActivity.current(id),
      onHistoryReady: (client, id, token) => notifyHistoryReady.current(client, id, token),
      selectThread: selectThreadBase,
      disposed,
      scheduleReconnect: () => scheduleReconnectRef(),
      acceptSideNotification: (n) => sideSessionRef.current.handleNotification(n),
      onBackgroundApproval: (slot, request) => {
        // 非活动槽位来的审批：进按槽位的队列，切换器亮红点。**不**弹框——那会
        // 让用户在「本机」界面上批准另一台机器的命令。
        setPendingApprovalsBySlot((prev) => {
          const existing = prev[slot] ?? [];
          // 同 id 重推不重复入队（服务端可能重发）。
          if (existing.some((r) => r.id === request.id)) return prev;
          return { ...prev, [slot]: [...existing, request] };
        });
      },
      trace: trace.controller,
      setListSynced: updateListSynced,
      // 遥测落点只在开关打开时才真的被喂数据；`enabled` 读 ref，用户运行中
      // 拨开关立刻生效（路由闭包只建一次，不能捕获建时的布尔值）。
      inferenceTelemetry: {
        store: telemetryStore,
        enabled: () => inferenceTelemetryEnabledRef.current,
      },
    });
    const handshake = createHandshakeRecovery({
      // ConnectionContext / ContentCacheLedger 的窄切片
      clientRef: connectionContext.clientRef,
      registryRef: connectionContext.registryRef,
      store: connectionContext.store,
      syncPlanRef: contentCacheLedger.syncPlanRef,
      buildResumeHints: contentCacheLedger.buildResumeHints,
      sess,
      prefs,
      isMobile,
      isDraftActive: () => draftThreadRef.current !== null,
      setStatus,
      setTagOverrides,
      setCurrentError,
      setBuildKind,
      setServerVersion,
      /**
       * 远端槽位握手带回的组件版本：存进按槽位的版本表，供主界面判断「远端比
       * 本机旧」。本机槽位不参与比较（`build/info` 版本本来就取自它）。
       */
      onSlotServerVersion: (slot, version) => {
        if (slot === LOCAL_SLOT) return;
        setRemoteServerVersions((prev) =>
          prev[slot] === version ? prev : { ...prev, [slot]: version },
        );
      },
      setLeadAgentEnabled,
      setPersistentModeFlagEnabled,
      setInferenceTelemetryEnabled,
      setLivePreviewEnabled,
      setIslandEnabled,
      islandTouchedRef,
      inferenceTelemetryTouchedRef,
      liveStageTouchedRef,
      setCesDemoEnabled,
      cesDemoTouchedRef,
      selectThread: selectThreadBase,
      /**
       * 首屏预取的裁决输入；返回 `null` = 这条会话这一步不需要补读。
       *
       * 必须与 `selectThread` 将要走的路一致，否则预取要么白花流量、要么被丢掉：
       *
       * - 仍在订阅窗口里、且没被要求全量重同步 → `selectThread` 会直接早退成
       *   `warm`，不发任何读。预取一条只会多打一次中继。
       * - 正在跑且不在窗口里 → 走远端补齐分支，它按 `after` 补差量；缓存里确实
       *   有内容与锚点时才值得提前发。
       * - 其余（冷开 / 缓存被作废）→ 尾部窗口，直接预取。
       */
      prefetchInputs: (threadId) => {
        const action = syncPlanRef.current.get(threadId)?.action;
        if (action === "drop") {
          return { syncAction: action, hasCachedItems: false, lastServerItemId: null };
        }
        const view = store.peek(threadId);
        const status = view?.status;
        const running = status === "running" || status === "awaiting_approval";
        // 与 `selectThread` 的 `warm` 早退同一判据：窗口内且不强制重同步 = 什么都不做。
        if (subWindow.current.has(threadId) && !running) return null;
        const lastServerItemId = view?.session.lastServerItemId ?? null;
        const hasCachedItems = (view?.session.items.length ?? 0) > 0;
        // 正在跑的会话：补齐读是差量形态，没有锚点就等于全量尾部——仍可预取。
        return {
          syncAction: action,
          hasCachedItems,
          lastServerItemId,
        };
      },
      /**
       * 预取早落地（`listAll` 还扣着时）：把内容直接装进视图并宣布已对账。
       *
       * **不**在这里 `warm.current.add`：那条 flag 的语义是「本轮连接已完成
       * 对账」，由随后 `selectThread` 复用同一个 promise 时统一置位，两处都置
       * 会让「谁在哪一步把它标热」变得不可追。
       */
      applyPrefetchedTail: (threadId, mode, res) => {
        // `view()` 而不是 `peek()`：冷启首屏这一刻 store 里可能还没有这条会话
        // （列表缓存为空、或那条缓存里没有它），而预取的内容正是要画出来的东西。
        // 与 `selectThread` 冷开分支同一做法，随后 `store.seed` 只补元信息。
        const v = store.view(threadId);
        adoptReadItems(store, threadId, v, mode, res);
        store.setSyncState(threadId, "synced");
        cachedAt.current.delete(threadId);
      },
      scheduleReconnect: () => scheduleReconnectRef(),
      resetAttempt: () => {
        attempt.current = 0;
      },
      setListSynced: updateListSynced,
      // 跨环境互通握手声明（spec §2.2）：每个槽位连上都告诉服务端「我是谁」。
      peerRelayHandshakeParams: (slot) =>
        isRemoteClient() ? undefined : peerRelayInitializeParams(slot),
      sideCapability: sideCapabilityRef.current,
      // 按 client 的握手 epoch：同一条连接上后一轮握手会让前一轮的「就绪」失效。
      onTraceHandshakeStart: (client) => handshakeEpochFor(client),
      onTraceHandshakeReady: (client, epoch) => {
        // 只有该 client 的最新一轮可以宣布就绪：旧回包的 epoch 必然小于当前值。
        if (handshakeEpoch.current.get(client) !== epoch) return;
        initializedClients.current.add(client);
        const source = trace.controller.connectionFor(client);
        if (source !== null) trace.controller.setConnectionReady(source, true);
      },
    });

    const lifecycle = createConnectionLifecycle({
      activeSlotRef,
      clientRef,
      registryRef,
      restartTimer,
      attempt,
      disposed: () => disposed,
      toppedUp,
      setStatus,
      transportFactory,
      recoveryRef,
      handshake,
      wireClient,
      // 跨端中继：每个槽位的连接建好就挂上 `peer/*` 反向请求处理器（spec §6.1），
      // 换连接时由 `connectSlot` 先摘旧注册（见那里的注释）。同样只看传输身份：
      // 只有桌面宿主才同时握有多条槽位连接、才答得上中继。
      peerRelayAttach: isRemoteClient()
        ? undefined
        : (slot, client) => peerRelayHub.attachSlot(slot, client),
      sideCapability: sideCapabilityRef.current,
      onTraceConnection: (connection) => {
        // Preparation is a native promise, so disposing an RPC client cannot
        // reject it. Retire that client's barriers before its replacement
        // handshakes; otherwise the new selectThread sees an old in-flight id
        // and never starts its own activation.
        const previous = registryRef.current.get(connection.slot);
        if (previous && previous !== connection.client) {
          // 新 client 装上即重连：服务端可能已随旧进程重启，内存里的 `state.threads`
          // 不复存在，任何「我以为它已激活」的记忆都不可信。远端一律保守回到
          // `cold`，下次操作按需轻量激活；桌面端保持 `active`（恒能 resume）。
          store.resetAllRuntimeStates(isRemoteClient() ? "cold" : "active");
          for (const [id, pending] of pendingResumes.current) {
            if (pending.client !== previous) continue;
            syncWatchdogs.current.get(id)?.stop();
            syncWatchdogs.current.delete(id);
            pendingResumes.current.delete(id);
            inFlightResume.current.delete(id);
            // A replacement handshake can fail before it reselects this
            // thread. Retiring the watchdog must not leave an invisible cold
            // activation or a permanently syncing transcript with no retry.
            const view = store.peek(id);
            if (view?.syncState === "syncing") {
              failSync(id, tr("app.connectionRebuiltSync"));
            }
            if (view && connection.slot === LOCAL_SLOT && !isRemoteClient()) {
              store.mutateThread(id, (v) => {
                v.activationError = tr("app.connectionRebuilt");
                v.activationErrorKind = null;
                v.session.lastError = tr("app.connectionRebuiltRetry");
              });
              warm.current.delete(id);
            }
          }
        }
        trace.controller.setConnection(connection);
      },
      serverBindingGeneration,
      nextTraceConnectionGeneration: () => {
        connectionGenerationRef.current += 1;
        return connectionGenerationRef.current;
      },
      setListSynced: updateListSynced,
      // 前台探活判定「连接还活着」后的静默刷新（stage 3 spec §3.1 第 3 条）。
      //
      // 只在**活动槽位**上做：副项目手上那份列表属于它自己的视图，拿它覆盖
      // 当前项目会让侧栏闪一下别的项目。连接已被换掉（探活期间重连过）时也
      // 直接放弃——那次的结论已经过期。
      onSlotAlive: (slot, client) => {
        if (slot !== activeSlotRef.current || client !== clientRef.current) return;
        // 列表：`refreshThreads` 自己吞错并返回 null，绝不会把 `listSynced`
        // 打回 false，所以既不会拦住发送，也不会闪出「尚未同步」的提示。
        void sess.refreshThreads();
        // 当前会话尾部：切后台期间的回合可能已跑完，静默补一次差量。不挂
        // 「正在同步」，不打断在途回合；失败就当没发生（真故障走断连路径）。
        const id = sess.currentIdRef.current;
        if (!id) return;
        const view = store.peek(id);
        if (!view || view.syncState === "syncing" || inFlightResume.current.has(id)) return;
        const after = view.session.lastServerItemId;
        // 远端连接一律有界：`limit: initialSize` 保证切回前台时的静默补齐不会把
        // 整段历史经中继重发。桌面端（stdio 本地模式）保持原样——它是本机读盘，
        // 没有 relay 成本，改它会让桌面端分页窗口变小（spec §3 非目标）。
        const remote = isRemoteClient();
        void (async () => {
          try {
            const r = await client.request<ReadItemsResponse>(
              "thread/readItems",
              remote
                ? after
                  ? {
                      threadId: id,
                      afterItemId: after,
                      limit: REMOTE_HISTORY_LIMITS.initialSize,
                      compactToolCalls: true,
                    }
                  : {
                      threadId: id,
                      limit: REMOTE_HISTORY_LIMITS.initialSize,
                      compactToolCalls: true,
                    }
                : after
                  ? { threadId: id, afterItemId: after }
                  : { threadId: id },
            );
            const v = store.peek(id);
            // 期间换了会话/连接：这批条目属于旧视图，丢弃。
            if (!v || v !== view || clientRef.current !== client) return;
            // 同 selectThread 的补齐分支：`after` 缺失或服务端退化成尾部窗口时，
            // 分页状态必须跟着这次回包走，否则上翻入口与实际内容脱节。
            store.mutateThread(id, (view2) => {
              adoptReadPayloadIntoView(view2, r, {
                pagination: !remote ? "none" : !after ? "tail" : "after",
              });
            });
          } catch {
            // 静默：补齐是附加能力，读失败就保留已有内容。
          }
        })();
      },
    });
    scheduleReconnectRef = lifecycle.scheduleReconnect;
    // 组件体的 `switchSlot` 通过这些 ref 调本次 effect 的闭包：建某槽位连接、
    // 握手、把 `clientRef` 指到当前活动槽位。
    connectSlotRef.current = (slot: Slot) => lifecycle.connectSlot(slot);
    syncActiveClientRef.current = () => lifecycle.syncActiveClient();
    detachPeerRelayRef.current = lifecycle.detachPeerRelay;
    handshakeRef.current = (client: RpcClient) => handshake(client);

    // 经中继时的自愈钩子：服务端把本连接判为「未初始化」时，`RpcClient` 会调用
    // 它重新建立会话，再自动重发那条被拒的请求。
    //
    // 为什么需要它：全 session 只有**一条**电脑侧桥接连接被所有手机共享，
    // app-server 换进程后桥接重连会换成新 `ws-<uuid>`（未握手），而手机的
    // socket 挂在中继上从未断开、不会自己重发 `initialize`。切 session 因此
    // 撞上 `-32010`（详见 `RpcClient.request`）。
    //
    // 新进程的记忆是空的，所以要重放的不只是 `initialize`：服务端只在订阅过的
    // 会话上推送内容，不重放 `thread/subscribe` 会让后台会话静默停更。`raw` 是
    // 不触发自动恢复的裸请求，重放过程中再被拒就直接失败，不会自等待。
    recoveryRef.current = async (raw, client, slot) => {
      // raw recovery 是一条独立于常规握手的初始化路径：它同样要让「就绪」按
      // 该 client 的 epoch 走，否则恢复成功后子 agent 仍以为自己不可用。
      const epoch = handshakeEpochFor(client);
      let initialized: unknown;
      try {
        // 自愈重握手与常规握手同口径：新进程的 `PeerRelayState` 是空的，不重放
        // 这三个字段的话，一次桥接重启就会让这条连接永久退化成仅同环境互聊。
        initialized = await raw("initialize", peerRelayInitializeParams(slot));
        const win = subWindow.current.current();
        if (win.length > 0) await raw("thread/subscribe", { threadIds: win });
      } catch (e) {
        // 恢复失败：连接保持未就绪，等下次重连；错误照旧抛出给调用方。
        throw e;
      }
      // 只有本轮仍是最新时才宣布就绪（`handshakeEpochFor` 已保证是新一轮）。
      if (handshakeEpoch.current.get(client) === epoch) {
        // 自愈重握手同样要刷新旁支能力位（与常规握手同口径）：app-server 换进程
        // 后 `capabilities.side_conversation_v2` 可能已经变了（例如跨版本切换），不刷
        // 新的话手机/桌面会拿着旧答案继续误报「不支持」或把 `/side` 发给旧宿主。
        const scope = isRemoteClient()
          ? (storedRemoteConfig(localStorage)?.scope ?? "control")
          : "admin";
        sideCapabilityRef.current.set(client, parseSideCapability(initialized, scope));
        initializedClients.current.add(client);
        setSideCapTick((n) => n + 1);
        const source = trace.controller.connectionFor(client, slot);
        if (source !== null) trace.controller.setConnectionReady(source, true);
      }
    };

    void handshake(lifecycle.connect());
    // 手机/iPad 切回前台时 socket 多半已被系统掐断,而状态不会自己回来。
    document.addEventListener("visibilitychange", lifecycle.onForegroundWake);
    return () => {
      disposed = true;
      if (restartTimer.current !== null) window.clearTimeout(restartTimer.current);
      document.removeEventListener("visibilitychange", lifecycle.onForegroundWake);
      // 这一轮生命周期的中继注册全部摘掉：重跑时是另一个闭包，留着旧注册会让
      // 同一槽位上有两份处理器（若旧连接未被 dispose，一条反向请求会被回两帧）。
      lifecycle.detachAllPeerRelay();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [prefs.pairingVersion, browserPairing.checking]);



  /**
   * 把当前会话输入框里的草稿写回该会话。
   *
   * 草稿属于「那个会话」而不是「那个输入框」：每次击键都落到 store 的
   * `view(id).draft`（切走时留在原处、切回时原样出现），受控的文本框再从
   * `current.draft` 取值。store 是可变实例，改动必须经 `force` 才能抵达视图——
   * 代价与流式期间每个 delta 同量级，而昂贵的历史消息已由 `AgentMessage` /
   * `ToolCallCard` 的 memo 挡住，故无需为击键另建一套状态。
   *
   * 没有当前会话时无处可放，直接忽略（此时输入框由 `disabled` 置灰）。
   */
  const changeDraft = (text: string, id: string | null = store.currentId) => {
    // 草稿态（无真实会话 id）：写 draftThread；带 id 的异步清稿（提交成功后）若
    // 草稿已退出/已换成别的草稿则忽略。
    if (draftThreadRef.current !== null && id === null) {
      updateDraft((d) => ({
        ...d,
        text,
        links: text === "" ? [] : reconcileLinksAfterTextChange(d.text, text, d.links),
      }));
      return;
    }
    if (!id) return;
    store.setDraft(id, text);
    // 冷态远端会话：第一个非空字符就后台预热运行环境，把唤醒开销挪到打字阶段
    // （spec §3.1）。空白字符不触发；旁支草稿走 `sideSessionRef.setDraft`，不经过这里。
    if (text.trim().length > 0) {
      maybePrewarmRuntime(id);
    }
  };
  /**
   * 同时写入草稿文本与行内链接（`MessageInput` 在链接编辑后的权威状态）。
   *
   * 与 `changeDraft` 同一条通路：`onDraftChange` 仍会先经 `setDraft` 更新文本并
   * 调和链接，随后这里以 `MessageInput` 算好的链接为准覆盖（值一致时不重复通知）。
   */
  const changeDraftState = (
    text: string,
    links: DraftInlineLink[],
    id: string | null = store.currentId,
  ) => {
    if (draftThreadRef.current !== null && id === null) {
      updateDraft((d) => ({ ...d, text, links }));
      return;
    }
    if (!id) return;
    store.setDraftState(id, text, links);
    if (text.trim().length > 0) {
      maybePrewarmRuntime(id);
    }
  };

  /**
   * 拖入的路径落点：光标位置（不驱动渲染，故用 ref）与最近一次定位请求。
   *
   * `caret` 记用户最后一次移动光标的位置，拖入时用它决定插在哪；`seek` 是给
   * `MessageInput` 的"把光标放到这里"请求，用自增 `seq` 让同位置连拖也能各生效一次。
   */
  const composerCaret = useRef(0);
  const seekSeq = useRef(0);
  const [caretSeek, setCaretSeek] = useState<{
    seq: number;
    pos: number;
  } | null>(null);
  const composerCardRef = useRef<HTMLDivElement | null>(null);

  /**
   * 拖入的路径落点：白名单内的文档/图片直接进待发附件列表，其余（目录、无扩展名、
   * 非白名单代码文件）照旧插进**当前会话**的草稿光标处。
   *
   * 只改草稿这一支与 `changeDraft` 同一条通路（写 `view(id).draft` + `force`）：草稿
   * 属于会话，所以切走再切回，路径仍在原会话的输入框里。没有当前会话时无处可放，
   * 忽略——与输入框的 `disabled` 护栏一致，不留"拖进去却静默丢路径"的死路。
   */
  const dropPathsIntoDraft = (paths: string[]): void => {
    const { attachments, textPaths } = classifyDroppedPaths(paths);
    // 草稿态：附件进 `__draft__`（composer 按草稿态定向），文本插进草稿正文。
    if (draftThreadRef.current !== null && store.currentId === null) {
      if (attachments.length > 0) addPendingAttachments(attachments);
      if (textPaths.length > 0) {
        const draftNow = draftThreadRef.current;
        const { text, caret } = insertDroppedPaths(
          draftNow.text,
          composerCaret.current,
          textPaths,
        );
        changeDraft(text);
        composerCaret.current = caret;
        setCaretSeek({ seq: ++seekSeq.current, pos: caret });
      }
      return;
    }
    const id = store.currentId;
    if (!id) return;
    if (attachments.length > 0) {
      addPendingAttachments(attachments);
    }
    if (textPaths.length > 0) {
      const { text, caret } = insertDroppedPaths(
        store.view(id).draft,
        composerCaret.current,
        textPaths,
      );
      store.setDraft(id, text);
      composerCaret.current = caret;
      setCaretSeek({ seq: ++seekSeq.current, pos: caret });
    }
  };

  // 窗口级拖放路由由 App 持有：Provider 包在 App 返回的树上，App 自身隔着
  // Provider 读不到 Context，故显式把这个 router 交给 Provider 与输入框目标共用。
  const dragDropRouterRef = useRef<DragDropRouter | null>(null);
  if (dragDropRouterRef.current === null) dragDropRouterRef.current = createDragDropRouter();

  const dragDrop = useDragDropTarget({
    id: "composer",
    elementRef: composerCardRef,
    onDrop: (paths) => dropPathsIntoDraft(paths),
    router: dragDropRouterRef.current,
  });


  // Sidebar badges: server-authoritative status per thread + unread marker for
  // threads that finished a turn while the user was looking elsewhere.
  //
  // Derived from mutable store views (read through `summaryVersion`), so the two
  // Maps are rebuilt only when the summary channel moves: `item/delta` frames and
  // keystrokes never recompute them (spec §2.1). `hideUnread` / `sess.currentId`
  // are inputs of the derivation too.
  // 离线时不画未读点（spec §3.2）：此时列表来自本地缓存，两个水位都是上次同步
  // 的快照。缓存里「未读」可能早就被另一台设备读掉了，画出来是在误导用户；而
  // 手机离线时的蓝点尤其容易与桌面矛盾——那正是要修的现象。宁可少画一个点。
  const hideUnread = isMobile && (offline || syncStale);
  const { statuses, unread } = useMemo(() => {
    const statuses = new Map<string, ThreadStatus>();
    const unread = new Map<string, TurnStatus>();
    for (const g of sess.groups)
      for (const t of g.threads) {
        const v = store.peek(t.thread_id);
        if (!v) continue;
        statuses.set(t.thread_id, v.status);
        if (
          !hideUnread &&
          v.unread &&
          v.status !== "running" &&
          v.status !== "awaiting_approval" &&
          t.thread_id !== sess.currentId
        )
          unread.set(t.thread_id, v.session.lastStatus ?? "completed");
      }
    return { statuses, unread };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- summaryVersion 是 store 可变视图的失效信号
  }, [sess.groups, sess.currentId, hideUnread, summaryVersion]);

  const approval = current?.approval ?? null;
  const bannerItems = useMemo(
    () =>
      store
        .pendingApprovalsElsewhere()
        .filter((r) => !dismissedApprovals.current.has(r.id)),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- summaryVersion / bannerTick 是 store+ref 的失效信号
    [summaryVersion, bannerTick],
  );

  /**
   * 灵动岛的三段桥接（切换开关 / 模型上报 / 跳转订阅）已整体搬进
   * `hooks/useDynamicIsland.ts`：它们只通过 `islandEnabled` 与 `selectThread`
   * 与主流程相连。第二段依赖 `selectThread` 的最新实现，hook 内部用 ref 转发。
   */
  const { onToggleDynamicIsland } = useDynamicIsland({
    islandEnabled,
    setIslandEnabled,
    islandTouchedRef,
    rpcCall,
    setCurrentError,
    isMobile,
    store,
    groups: sess.groups,
    pinned: sess.pinned,
    currentId: sess.currentId,
    summaryVersion,
    activeSlotRef,
    ensureSlotConnectedRef: ensureSlotConnectedForIslandRef,
    focusSlotRef: focusSlotForIslandRef,
    selectThread: selectThreadBase,
  });

  const shell = (
    <PairingShell
      repairing={prefs.repairing}
      repairNotice={prefs.repairNotice}
      pairingNotice={browserPairing.notice}
      onPaired={() => {
        void resetCacheScope().catch(() => {
          /* 清理失败：scope 键保持旧值，下次启动会重试。
             不能让配对本身失败——否则用户卡在配对界面连不上。 */
        });
        prefs.setPairingVersion((v) => v + 1);
      }}
      onCancelRepair={() => {
        prefs.setRepairing(false);
        prefs.setRepairNotice(null);
        // 记住"用户已经答过"：退避重连再撞 4401 也不得把他弹回来。
        prefs.repairDismissedRef.current = true;
      }}
      onRepaired={() => {
        // 已配对过时 `inited.current` 仍是 true，单靠版本号会被守卫挡掉；
        // 必须先放开守卫，让旧 effect 走 cleanup、新 effect 真正建连。
        inited.current = false;
        // 内存层的串数据必须一起清：resetCacheScope 只清存储，不清 store/warm。
        //
        // 不能写 `storeRef.current = new ThreadStore()`：`store` 是
        // `storeRef.current` 的一次性快照，已经作为参数传给了 useSessionState /
        // useProcessState，换 ref 不会让它们换实例——旧会话仍在 `sess`/`proc`
        // 手里。必须就地清空同一个实例。
        store.reset();
        residencyRef.current.clear();
        evictedTranscripts.current.clear();
        // 「在途回放」那几份记账（warm / inFlightResume / pendingResumes /
        // selectionRevision / 看门狗）归 `useThreadSelection` 管，交给它一起清：
        // 看门狗必须 stop 再清，否则 15s 后它们会对着已重置的 store 报失败。
        resetSelectionState();
        cacheMetaRef.current.clear();
        cachedAt.current.clear();
        syncPlanRef.current.clear();
        persistTimers.current.clear();
        toppedUp.current.clear();
        persistedFp.current.clear();
        // SubscriptionWindow 没有 clear()，整体换新（与该重连路径保持一致）。
        subWindow.current = new SubscriptionWindow();
        void resetCacheScope().catch(() => {});
        prefs.setRepairing(false);
        prefs.setRepairNotice(null);
        prefs.setPairingVersion((v) => v + 1);
      }}
    />
  );

  /** 当前活旁问；`null` 表示主视图。 */
  const activeSide = sideSession.active;

  /**
   * 当前会话的完整身份，只用于隔离输入框的本地提交锁。
   *
   * 旁支以 `sideId` 区分：同一父下重开旁问会得到新的 `sideId`，上一代的在途
   * 回包不能解开新一代的锁（spec §5.2「双击或重复 Enter 不重复发送」）。
   */
  /** 主会话（或草稿）的输入/会话身份键。桌面端即使侧边聊天打开也保持主会话在前。 */
  const mainConversationKey = JSON.stringify([
    "main",
    activeSlotRef.current,
    sess.currentId ?? (draftThread !== null ? DRAFT_ATTACHMENT_KEY : null),
  ]);
  /** 当前旁支会话的身份键；没有旁支时为 null。 */
  const sideConversationKey =
    activeSide !== null ? JSON.stringify(["side", activeSide.sideId]) : null;
  /**
   * 当前输入区绑定哪条会话：桌面端右侧分栏时主输入区仍属于主会话；只有移动端
   * 整页切换把输入区交给旁支。
   */
  const composerConversationKey =
    isMobile && sideConversationKey !== null ? sideConversationKey : mainConversationKey;

  /**
   * 当前会话的**单一判别投影**（spec §5.1）。
   *
   * 正文、输入、动作三者的身份必须来自这同一份值：它们曾经是三处各自 `if
   * (side)` 拼出来的，于是「界面显示旁支、发出去却进了父」这种错配只需要一处
   * 漏判就能发生。这里只做一次判别，下面所有分支都从它读。
   */
  const conversation: CurrentConversation =
    isMobile && activeSide !== null
      ? { kind: "side", view: activeSide }
      : {
          kind: "main",
          hostKey: activeSlotRef.current,
          parentId: sess.currentId,
        };

  /**
   * 当前会话在侧栏列表里的那一行（置顶优先，其次分组）。快捷键要用它的
   * `cwd` 作新建会话的默认工作区，故在列表变化时重算一次。
   */
  const activeThreadMeta = useMemo(() => {
    if (!sess.currentId) return null;
    const pinnedHit = sess.pinned.find((t) => t.thread_id === sess.currentId);
    if (pinnedHit) return pinnedHit;
    for (const g of sess.groups) {
      const hit = g.threads.find((t) => t.thread_id === sess.currentId);
      if (hit) return hit;
    }
    return null;
  }, [sess.currentId, sess.pinned, sess.groups]);

  /**
   * 统一的 macOS 快捷键分发（键盘 Cmd 组合键 + 原生菜单 `menu://action`）。
   *
   * 先于所有早退分支（这里没有早退，视图挑选在最后的 JSX 里），故 hook 顺序稳定。
   * 依赖全部按最新渲染值传入——hook 内部用 ref 读最新值，闭包不会陈旧。
   */
  useAppShortcuts({
    isMobile,
    blockedByOverlay: prefs.onboarding.needed || needsPairing(isIos()) || prefs.repairing,
    settingsOpen: prefs.settingsOpen,
    currentThreadId: sess.currentId,
    currentWorkspaceCwd: activeThreadMeta?.cwd ?? null,
    fallbackWorkspaceCwd: sess.workspaces[0]?.path ?? null,
    turnRunning: Boolean(
      activeSide === null || !isMobile
        ? current?.session.turnActive
        : activeSide.running,
    ),
    fontScale: prefs.fontScale,
    onOpenSettings: () => prefs.setSettingsOpen(true),
    // Cmd/Ctrl+N 必须与侧栏「+ 新建会话」完全同一条路径：不传 `preferredCwd`，
    // 交给 `enterDraftThread` 按 §2.2 的优先级（当前会话 cwd → 记忆 cwd →
    // 第一个可用 workspace）解析。`useAppShortcuts` 预计算的 cwd 会跳过记忆值且
    // 绕过「仍在 workspaces 中」的校验。
    onNewThread: () => void onNew(),
    onOpenWorkspace: () => void onBrowse(),
    onToggleSidebar: sess.toggleSidebarCollapsed,
    onChangeFontScale: prefs.changeFontScale,
    onStopTurn: () => stopTurn(),
    onOpenDetailTab: (tab) => {
      if (!sess.panelOpen) sess.setPanelOpen(true);
      changeDetailTab(tab);
    },
  });

  /**
   * 旁支所属父会话的标题，只用于返回条的副标题。
   *
   * 从侧栏那份列表里取，与 `modeForThread` 同一口径（置顶与分组两个来源都扫）：
   * 列表还没到时为 `null`，返回条就只显示「返回主会话」，不编一个假标题。
   */
  const sideParentTitle: string | null = (() => {
    if (activeSide === null) return null;
    const parentId = activeSide.parentId;
    const summary =
      sess.pinned.find((th) => th.thread_id === parentId) ??
      sess.groups.flatMap((g) => g.threads).find((th) => th.thread_id === parentId);
    return summary?.title ?? null;
  })();

  // 用「长度 + id 序列」识别旁支正文的结构变化（纯文本追加不算）：与父
  // `Session` 的 `structuralVersion` 同一判据，避免流式每个 delta 都重建前缀。
  if (activeSide !== null && sideConversationKey !== null) {
    const key = sideConversationKey;
    const shape = `${activeSide.items.length}:${activeSide.items.map((i) => i.id).join(",")}`;
    if (sideLastShape.current.get(key) !== shape) {
      sideLastShape.current.set(key, shape);
      sideStructuralVersion.current.set(
        key,
        (sideStructuralVersion.current.get(key) ?? 0) + 1,
      );
    }
  }
  const sideStructuralVersionValue =
    sideConversationKey !== null
      ? (sideStructuralVersion.current.get(sideConversationKey) ?? 0)
      : 0;

  /**
   * 当前活动连接上的旁支能力。主视图与旁支视图都按**当前槽位**判定：单活
   * 模型下旁问就挂在当前连接上，没有「停在另一台设备的旁支上」这种情况了。
   */
  const currentSideCap = (() => {
    const client = clientRef.current;
    if (client === null) return undefined;
    return sideCapabilityRef.current.get(client);
  })();
  /** 缺能力或还没握手都按「支持」渲染，避免首帧闪一句「不支持」。 */
  const sideSupported = currentSideCap?.supported ?? true;
  /** 能不能下发 Control：Observe 只读，缺能力更是什么都不能做。 */
  const sideCanControl =
    currentSideCap !== undefined && currentSideCap.supported && currentSideCap.canControl;

  /**
   * 旁支自己的用量，映射成状态栏的客户端形状。
   *
   * 三个映射都来自协议命名差异（wire 是 snake_case 的 `cache_creation`/
   * `cache_read`，客户端是 `cacheWrite`/`cacheRead`）。subagent 三项在旁支里
   * 恒为零：旁支是只读问答，没有子任务。
   */
  const sideUsageTotals: UsageTotals | null =
    activeSide === null || !isMobile
      ? null
      : {
          input: activeSide.usage.total.input,
          output: activeSide.usage.total.output,
          cacheRead: activeSide.usage.total.cache_read,
          cacheWrite: activeSide.usage.total.cache_creation,
        };

  /**
   * 输入区上方那**唯一**一条反馈（错误 / 提示）。
   *
   * 一条而不是三条：同一时刻用户只关心「我这次操作怎么了」。优先级是
   * 失败 > 提示。
   *
   * 来源边界：旁支的内容只在旁支视图里出现。父视图只显示**属于父**的错误
   * （`currentError` 已由 `setCurrentError` 按来源写），不把旁支的失败说成父的。
   */
  const composerFeedback: {
    tone: "error" | "warn" | "info";
    text: string;
  } | null = (() => {
    if (
      !isMobile &&
      (activeSide !== null ||
        sideSession.phase === "opening" ||
        // 只有确实存在宿主面板（有当前会话）时，`side_chat` 标签才能替面板承接
        // 反馈。草稿态（`sess.currentId === null`）不渲染 `ThreadDetailPanel`，
        // 无会话桶里的标签什么都展示不出来，绝不能拿它压掉 `noParent` 之类的错误。
        (sess.currentId !== null &&
          workspaceTabs.tabs.some((tab) => tab.kind === "side_chat")))
    ) {
      // 桌面端侧边聊天是右侧工作区的 `side_chat` 标签：旁支的提示/错误由标签内
      // 的 `SideChatPanel` 自己展示，不串到左边主输入区（两边的反馈各归各）。
      // `opening` 阶段面板已经挂载（含打开失败横幅），同样由面板负责，避免同一句
      // 提示两边各显示一遍。
      return null;
    }
    if (activeSide !== null) {
      // 移动端整页切换时旁支提示仍在同一输入区上。
      if (activeSide.notice !== null) return { tone: "info", text: activeSide.notice };
      if (!sideCanControl) {
        // 只读设备：说明**为什么**发不出去，而不是让用户对着灰按钮猜。
        return {
          tone: "info",
          text: tr("app.readonlyDevice"),
        };
      }
      return sideNotice !== null ? { tone: "info", text: sideNotice } : null;
    }
    // 主视图里发起的旁支操作（`/side-close`、只读设备的 `/btw`）失败时，
    // 原因必须**当场可见**：只写进 hook 的话，用户看到的是「什么都没发生」。
    if (sideSession.error !== null) {
      return { tone: "error", text: sideSession.error };
    }
    return sideNotice !== null ? { tone: "info", text: sideNotice } : null;
  })();

  /**
   * 右侧详情栏与状态栏入口共用的行与活跃计数（子 agent / 后台进程各一对）。
   *
   * 入口与 Tab 栏必须读同一份判据，否则「入口显示 N、栏内 active/N」会打架。
   */
  const panelRailRows = sess.railRows;
  const panelActiveChildren = activeSubagentCount(panelRailRows);
  const panelActiveProcesses = activeProcessCount(proc.processes);
  const panelProcessStatus = aggregateProcessStatus(proc.processes);

  /**
   * 状态栏里的会话标识（spec §4.1：只借**已有**文本位）。
   *
   * 只标三件事：我在旁支、它只读、怎么回去。父的审批状态也在这里简述一句——
   * 详情与操作只能回父视图（旁支没有父的审批入口）。
   */
  const statusConversationLabel: string | null = (() => {
    // 桌面端右侧分栏：主视图仍是主会话，状态栏不该把主视图标成「/side」。
    if (activeSide === null || !isMobile) return null;
    const parts = [
      "/side",
      tr("app.status.side.readonly"),
      tr("app.status.side.back"),
    ];
    const parent = store.currentId !== null ? store.peek(store.currentId) : undefined;
    if (parent?.approval !== null && parent?.approval !== undefined) {
      parts.push(tr("app.status.side.parentApproval"));
    }
    return parts.join(" · ");
  })();

  /** 输入框的会话上下文：视图、能力、可控制性三者一起传。 */
  const composerConversation = {
    view: (conversation.kind === "side" ? "side" : "main") as "main" | "side",
    supported: sideSupported,
    canControl: sideCanControl,
  };

  /*
   * 移动导航时清掉 `side_chat` 标签（spec §4.2.4）。
   *
   * 切主会话 / 切项目 / 切槽位都会递增 `navRev`；在 `opening` 阶段切走时
   * `active` 一直是 null，`prevSideIdRef` 的「非空 → 空」判据捕不到，旧会话桶会
   * 残留一个空的 `side_chat` 标签。按 `navRev` 的**变化**（而非首次挂载）清理，
   * 否则初始挂载会把合法存在于桶里的标签误删。
   */
  const prevNavRevRef = useRef(navRev);
  useEffect(() => {
    if (prevNavRevRef.current === navRev) return;
    prevNavRevRef.current = navRev;
    workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat");
  }, [navRev]);

  /*
   * 宿主能力不支持旁问时收敛 `side_chat` 标签（spec §4.2.5）。
   *
   * 与 `inferenceTelemetryEnabled` / `livePreviewEnabled` 的收拾 effect 对称：
   * 能力位可能被握手 fail-closed 或自愈重握手翻成不支持，只认「此刻不支持」即可
   * —— 没有 `side_chat` 标签时 `removeSingletonTabEverywhere` 返回同一个引用，
   * 不会引起重渲染。
   */
  useEffect(() => {
    if (!composerConversation.supported) {
      workspaceTabsRef.current.removeSingletonTabEverywhere("side_chat");
    }
  }, [composerConversation.supported]);

  // ---- 划词引用附件的宿主状态（spec §2.2–2.3）------------------------------
  /** 当前待发引用所属的桶：草稿态用专用键，否则用当前会话 id。 */
  const quoteBucketKey =
    draftThread !== null ? DRAFT_ATTACHMENT_KEY : sess.currentId;
  const activeQuotes = quoteBucketKey !== null ? (pendingQuotes[quoteBucketKey] ?? []) : [];

  /** 请求 ChatView 定位/编辑某条引用（点击芯片、新建或重复添加时）。 */
  const focusQuote = useCallback((quoteId: string) => {
    const bucketKey =
      draftThreadRef.current !== null ? DRAFT_ATTACHMENT_KEY : store.currentId;
    if (bucketKey === null) return;
    const quote = (pendingQuotes[bucketKey] ?? []).find((q) => q.id === quoteId);
    if (!quote) return;
    setActiveQuoteId(quote.id);
    quoteFocusSeq.current += 1;
    setQuoteFocusRequest({
      seq: quoteFocusSeq.current,
      itemId: quote.itemId,
      quote: {
        text: quote.text,
        prefix: quote.prefix,
        suffix: quote.suffix,
        textOffset: quote.textOffset,
      },
      mode: "edit",
      quoteId: quote.id,
    });
  }, [pendingQuotes]);

  const addPendingQuote = useCallback((input: Omit<PendingQuote, "id" | "comment">) => {
    const bucketKey =
      draftThreadRef.current !== null ? DRAFT_ATTACHMENT_KEY : store.currentId;
    if (bucketKey === null) return;
    const existing = (pendingQuotes[bucketKey] ?? []).find(
      (q) =>
        q.itemId === input.itemId &&
        q.textOffset === input.textOffset &&
        q.text === input.text,
    );
    if (existing) {
      // 重复添加同一选区：不新增芯片，激活已有那条并打开评论浮层。
      setActiveQuoteId(existing.id);
      quoteFocusSeq.current += 1;
      setQuoteFocusRequest({
        seq: quoteFocusSeq.current,
        itemId: existing.itemId,
        quote: {
          text: existing.text,
          prefix: existing.prefix,
          suffix: existing.suffix,
          textOffset: existing.textOffset,
        },
        mode: "edit",
        quoteId: existing.id,
      });
      return;
    }
    quoteIdSeq.current += 1;
    const id =
      typeof globalThis.crypto?.randomUUID === "function"
        ? globalThis.crypto.randomUUID()
        : `quote-${quoteIdSeq.current}`;
    const quote: PendingQuote = { id, ...input };
    setPendingQuotes((prev) => ({
      ...prev,
      [bucketKey]: [...(prev[bucketKey] ?? []), quote],
    }));
    setActiveQuoteId(id);
    quoteFocusSeq.current += 1;
    setQuoteFocusRequest({
      seq: quoteFocusSeq.current,
      itemId: quote.itemId,
      quote: {
        text: quote.text,
        prefix: quote.prefix,
        suffix: quote.suffix,
        textOffset: quote.textOffset,
      },
      mode: "edit",
      quoteId: quote.id,
    });
  }, [pendingQuotes]);

  const updateQuoteComment = useCallback((quoteId: string, comment: string | undefined) => {
    const bucketKey =
      draftThreadRef.current !== null ? DRAFT_ATTACHMENT_KEY : store.currentId;
    if (bucketKey === null) return;
    const trimmed = comment?.trim() ?? "";
    setPendingQuotes((prev) => {
      const list = prev[bucketKey];
      if (!list) return prev;
      let changed = false;
      const next = list.map((q) => {
        if (q.id !== quoteId) return q;
        const nextComment = trimmed === "" ? undefined : trimmed;
        if (q.comment === nextComment) return q;
        changed = true;
        const { comment: _drop, ...rest } = q;
        return nextComment !== undefined ? { ...rest, comment: nextComment } : rest;
      });
      return changed ? { ...prev, [bucketKey]: next } : prev;
    });
  }, []);

  const removePendingQuote = useCallback((quoteId: string) => {
    const bucketKey =
      draftThreadRef.current !== null ? DRAFT_ATTACHMENT_KEY : store.currentId;
    if (bucketKey === null) return;
    setPendingQuotes((prev) => {
      const list = prev[bucketKey];
      if (!list || !list.some((q) => q.id === quoteId)) return prev;
      return { ...prev, [bucketKey]: list.filter((q) => q.id !== quoteId) };
    });
    setActiveQuoteId((cur) => (cur === quoteId ? null : cur));
    setQuoteFocusRequest((cur) => (cur?.quoteId === quoteId ? null : cur));
  }, []);

  const closeQuoteComment = useCallback(() => {
    setActiveQuoteId(null);
  }, []);

  /**
   * 划词气泡「在侧边聊天中提问」：写入待发引用、展开右栏并激活 `side_chat`
   * 标签、必要时新开旁支。标签已激活时不重复 `side/open`；只更新待发引用并
   * 让面板重新聚焦。
   */
  const askInSideChat = useCallback((quote: PendingSideQuote) => {
    setActiveQuoteId(null);
    setPendingSideQuote(quote);
    setSideQuoteRevision((n) => n + 1);
    openSideChatTab();
    const side = sideSessionRef.current;
    if (side.active === null && side.phase === "idle") {
      void side.open("");
    }
  }, [openSideChatTab]);

  const clearSideQuote = useCallback(() => {
    setPendingSideQuote(null);
  }, []);

  // 切会话 / 切换到草稿态时：清掉上一条会话的激活态（引用列表按桶隔离，但激活
  // 指针与评论浮层不应跨会话残留）。
  // 待发侧边引用也必须跟着桶走：若 `side/open` 失败时 active 一直为 null，
  // `prevSideIdRef` 不会清它；不在这里清，旧线程的引用会泄漏到新线程的侧边面板。
  useEffect(() => {
    setActiveQuoteId(null);
    setQuoteFocusRequest(null);
    setPendingSideQuote(null);
  }, [quoteBucketKey]);

  // 被编辑/激活的引用从当前桶里消失（移除或发送成功）时，同步清掉激活指针。
  useEffect(() => {
    if (activeQuoteId === null) return;
    if (activeQuotes.some((q) => q.id === activeQuoteId)) return;
    setActiveQuoteId(null);
  }, [activeQuotes, activeQuoteId]);

  /**
   * 旁问的命令与开关动作（打开 / 关闭 / `/help` `/config` `/usage` / `/back`）
   * 整簇搬进 `hooks/useSideCommands.ts`：它们只操作旁问会话与提示文案。
   */
  const { runSideCommand } = useSideCommands({
    sideSessionRef,
    setSideNotice,
    setCurrentError,
    tr,
    openSideTab: openSideChatTab,
  });

  /**
   * 当前活动槽位对应的服务器（用于状态栏的 `SSH: label (host)` 徽章）。
   *
   * `activeSlot === "local"` 或清单里查不到该 id 时是 `null`：一个查不到的
   * 槽位说明配置刚被删掉，此时显示空徽章比显示一个已不存在的名字更好。
   */
  const activeRemoteEnvironment = useMemo(() => {
    if (activeSlot === LOCAL_SLOT) return null;
    const server = environmentServers.find((row) => row.id === activeSlot);
    return server ? { label: server.label, host: server.host } : null;
  }, [activeSlot, environmentServers]);

  /**
   * 远端槽位缺模型配置时，主动请出引导（spec 验收 8）。
   *
   * 本机缺配置由 `prefs.onboarding` 在启动时判定；远端那台机器的 `models.json`
   * 本机看不到，只能等 `model/list` 真的报 `-32027` 才知道。切过去时由
   * `switchSlot` 探测一次，结果存这里。
   */
  const [remoteNeedsModels, setRemoteNeedsModels] = useState(false);


  // 生命周期闭包在 effect 里现建（见 `createConnectionLifecycle` 的说明），而
  // `switchSlot` 要在任意时刻调用它们。用 ref 转发，避免 `useCallback` 依赖一个
  // 每轮 effect 都换新身份的对象。
  const connectSlotRef = useRef<(slot: Slot) => RpcClient>(() => {
    throw new Error("connection lifecycle not ready");
  });
  const syncActiveClientRef = useRef<() => void>(() => {});
  const handshakeRef = useRef<(client: RpcClient) => Promise<void>>(async () => {});

  /**
   * 切槽位前的会话收尾（spec §4.2.4「切槽位」）：先销毁当前旁问（`side/close`
   * 必须发给**旧槽位**的连接，`useSlotSwitching` 会在切换活动客户端之前调用），
   * 再递增 `navRev` 让所有会话桶里的 `side_chat` 标签收敛（覆盖 `opening` 阶段
   * 切走时 `active` 仍为 null、`prevSideIdRef` 捕不到的情况）。
   */
  const leaveSlotForSide = useCallback(() => {
    sideSessionRef.current.closeSide("slot-switch");
    bumpNavRev();
  }, [bumpNavRev]);

  /**
   * 切到另一个环境（本机 ↔ 某台 SSH 服务器）的**唯一**入口。
   *
   * 整段「按依赖顺序切换外部资源」的逻辑搬进 `hooks/useSlotSwitching.ts`：
   * 它不持有渲染状态，所有记账都是本组件持有的 ref。
   */
  const { switchSlot, ensureSlotConnected, focusSlot } = useSlotSwitching({
    activeSlotRef,
    setActiveSlot,
    slotThreadMemory,
    switchRunRef,
    registryRef,
    connectSlotRef,
    handshakeRef,
    syncActiveClientRef,
    sess,
    store,
    residencyRef,
    evictedTranscripts,
    warm: selectionLedger.warm,
    pendingApprovalsRef,
    setPendingApprovalsBySlot,
    setRemoteNeedsModels,
    setCurrentError,
    onClearDraft: clearDraftState,
    onLeaveSlot: leaveSlotForSide,
  });

  const switchSlotRef = useRef<(slot: Slot) => Promise<void>>(async () => {});
  switchSlotRef.current = switchSlot;
  ensureSlotConnectedForIslandRef.current = ensureSlotConnected;
  focusSlotForIslandRef.current = focusSlot;

  /**
   * 隐式槽位路由（spec §5.3）：`selectThread(id, { slot })` 在槽位不一致时先
   * 按需建连、再静默对齐槽位，最后才加载会话。没有 `slot` 的旧调用直接走原
   * 实现——既有 1/2 参调用方与通知路由不受影响。
   *
   * 建连失败时返回 `"unknown"` 且**不**改活动槽位：留在当前槽位看 banner 错误，
   * 而不是把用户切到一条死连接上。
   *
   * 建连（远端可能要等安装上传）期间的导航会让这次跳转过时：用户可能已经切到
   * 别的槽位或选了别的会话。与灵动岛的跨槽跳转同一判据——快照三个导航信号，
   * `await` 回来任一变化就放弃 `focusSlot` 与加载，只保留它自己的建连。
   * `selectThreadBase` 每轮渲染都是新闭包，经 ref 读最新实现，避免用 `await`
   * 之前那一帧的陈旧闭包去选会话。
   */
  const selectThreadBaseRef = useRef(selectThreadBase);
  selectThreadBaseRef.current = selectThreadBase;
  // 单调序号：每次槽位感知选择（含同槽直通）都自增。三个导航信号快照判不出
  // 「两次点击落在同一个正在建连的槽位上」——它们等的是同一个去重后的建连
  // promise，先发起的旧点击会先恢复并通过快照检查，从而盖掉后点的目标。序号
  // 保证只有最后一次点击能落地；建连本身仍共享，失败时不提前推进
  // `selectionRevision`，不会干扰当前线程上在途的导航。
  const selectSeqRef = useRef(0);
  const selectThread = useCallback(
    async (
      id: string,
      opts?: SelectThreadOptions & { slot?: Slot },
    ): Promise<Awaited<ReturnType<typeof selectThreadBase>>> => {
      const seq = ++selectSeqRef.current;
      const slot = opts?.slot;
      if (slot === undefined || slot === activeSlotRef.current) {
        return selectThreadBaseRef.current(id, opts);
      }
      const originRevision = selectionRevision.current;
      const originSlot = activeSlotRef.current;
      const originThread = store.currentId;
      const client = await ensureSlotConnected(slot);
      if (client === null) return "unknown";
      if (
        selectSeqRef.current !== seq ||
        selectionRevision.current !== originRevision ||
        activeSlotRef.current !== originSlot ||
        store.currentId !== originThread
      ) {
        return "unknown";
      }
      focusSlot(slot);
      return selectThreadBaseRef.current(id, opts);
    },
    [ensureSlotConnected, focusSlot, selectionRevision],
  );

  /**
   * 摘掉某槽位的看板状态（远端服务器被删 / 断开 / 远端开关关掉时共用）。
   *
   * 三件事一起做：作废该槽位的在途 `kanban/installed` 序号、删掉按槽位的已装
   * 列表、以及关掉正看着该槽位项目的那块板（板子挂在死连接上只会整屏报错）。
   */
  const clearKanbanSlot = useCallback(
    (slot: Slot) => {
      invalidateKanbanInstalled(slot);
      setKanbanAddedBySlot((prev) => {
        if (!(slot in prev)) return prev;
        const next = { ...prev };
        delete next[slot];
        return next;
      });
      setKanbanTarget((prev) => (prev && prev.slot === slot ? null : prev));
    },
    [invalidateKanbanInstalled],
  );

  /**
   * 删除远端服务器（`remote_remove` 成功后由设置页回调）：摘连接、清该槽位
   * 数据，并把正停在该服务器上的焦点平滑切回本机（spec §7）。
   */
  const onRemoteServerRemoved = useCallback(
    (serverId: Slot) => {
      dropSlotClient(serverId);
      sess.clearSlot(serverId);
      clearKanbanSlot(serverId);
      if (activeSlotRef.current === serverId) {
        void switchSlotRef.current(LOCAL_SLOT);
      }
      void refreshRemoteEnvironments();
    },
    [dropSlotClient, sess, refreshRemoteEnvironments, clearKanbanSlot],
  );

  /** 跳转 设置 → 远程；`autoOpenAddForm` 时自动展开新增服务器表单。 */
  const onOpenRemoteSettings = useCallback(
    (autoOpenAddForm?: boolean) => {
      setSettingsInitialTab("remote");
      setSettingsAutoAddRemoteServer(Boolean(autoOpenAddForm));
      setSettingsInitialModelsSlot(null);
      setSettingsInitialKanbanSlot(null);
      prefs.setSettingsOpen(true);
    },
    [prefs, setSettingsInitialTab],
  );

  /** 侧栏远程工作区「断开服务器」：摘连接、刷新状态，焦点在本机时保持不动。 */
  const onDisconnectRemoteServer = useCallback(
    (serverId: Slot) => {
      void (async () => {
        try {
          const { invoke } = await import("@tauri-apps/api/core");
          await invoke("remote_disconnect", { serverId });
        } catch (e) {
          setCurrentError(formatError(e));
        }
        dropSlotClient(serverId);
        clearKanbanSlot(serverId);
        if (activeSlotRef.current === serverId) {
          void switchSlotRef.current(LOCAL_SLOT);
        }
        void refreshRemoteEnvironments();
      })();
    },
    [dropSlotClient, refreshRemoteEnvironments, setCurrentError, clearKanbanSlot],
  );

  /** 侧栏远程错误行「重试」：摘掉失败留下的死连接后重新建连。 */
  const retryRemoteConnect = useCallback(
    (serverId: Slot) => {
      dropSlotClient(serverId);
      void ensureSlotConnectedForIslandRef.current(serverId);
    },
    [dropSlotClient],
  );

  /** 侧栏远程错误行「信任主机」：信任后重连。 */
  const onTrustRemoteHost = useCallback(
    (serverId: Slot) => {
      const server = environmentServers.find((s) => s.id === serverId);
      if (!server) return;
      void (async () => {
        try {
          const { invoke } = await import("@tauri-apps/api/core");
          await invoke("remote_trust_host", {
            host: server.host,
            port: server.port ?? null,
          });
          dropSlotClient(serverId);
          await ensureSlotConnectedForIslandRef.current(serverId);
        } catch (e) {
          setCurrentError(formatError(e));
        }
      })();
    },
    [dropSlotClient, environmentServers, setCurrentError],
  );

  /**
   * 侧栏远程工作区「从列表移除」：更新持久化列表；若该槽位已连接，再
   * best-effort 通知服务端 `workspace/remove`（离线时仅移除本机记忆）。
   */
  const onRemoveRemoteWorkspace = useCallback(
    async (serverId: Slot, path: string) => {
      try {
        await remoteEnvironments.removeRemoteWorkspace(serverId, path);
      } catch (e) {
        setCurrentError(formatError(e));
        return;
      }
      // 移除的项目不再存在于该槽位：把它的看板痕迹一并清掉（已装列表里那一项，
      // 以及正看着它的那块板——路径都没了，板子只会读空）。在途的
      // `kanban/installed` 也要作废：它带回来的是「这个项目还在」的旧答案，落到
      // 已清空的列表上会把刚移除的项目又添回来。
      invalidateKanbanInstalled(serverId);
      setKanbanAddedBySlot((prev) => {
        const list = prev[serverId];
        if (!list || !list.includes(path)) return prev;
        return { ...prev, [serverId]: list.filter((p) => p !== path) };
      });
      setKanbanTarget((prev) =>
        isSameKanbanTarget(prev, { slot: serverId, project: path }) ? null : prev,
      );
      const client = registryRef.current.get(serverId);
      if (client) {
        await client.request("workspace/remove", { path }).catch(() => {});
        await Promise.all([
          sess.refreshWorkspaces(serverId),
          sess.refreshThreads(serverId),
        ]);
      }
    },
    [remoteEnvironments, sess, setCurrentError, invalidateKanbanInstalled],
  );

  /**
   * 主视图正文的同步态：**一份**计算同时喂 `ChatView` 与首页判定。
   *
   * 两处各写一遍同一段 `store.peek` 就会漂移——那种漂移的表现是「会话还在同步，
   * 却先闪了一下空首页」，只能靠同源排除。
   */
  const mainSyncing = sess.currentId
    ? store.peek(sess.currentId)?.syncState === "syncing"
    : false;
  const mainSyncError = sess.currentId
    ? store.peek(sess.currentId)?.syncState === "failed"
      ? (store.peek(sess.currentId)?.syncError ?? tr("app.loadFailed"))
      : null
    : null;

  /**
   * 是否渲染空会话首页（居中标语 + 居中输入卡）。
   *
   * 纯派生、不引入新状态：只有「不在看板 + 主视图 + 无正文 + 没有待同步内容 +
   * 没有待答审批」这一种组合才算首页。同步中（含失败）一律留在对话态，两个
   * 理由：一是历史可能正分帧到达，先亮一句「开始构建你的想法」再被正文顶掉
   * 是明显的闪屏；二是「正在同步 / 加载失败」这条提示与发送闸门都挂在转录区
   * 上，藏起转录区等于把唯一的状态出口一起藏了。这与 spec 的写法只差一处——
   * spec 把同步判据限在远端（`isRemoteClient() && (...)`），但桌面冷开同样有
   * 这段「还不知道空不空」的窗口，故此处按同一风险取更严的一侧。
   *
   * 「有没有正文」走 `useThreadHasContent`（按会话内容频道的布尔快照）而不是在
   * App 渲染体里直接读 `current.session.items`：App 只订阅摘要频道，流式 delta
   * 不会重渲染 App；空会话收到第一条内容时由这个布尔快照翻转一次，把首页切进
   * 对话态，此后每个 delta 快照仍是 `true`，不再唤醒 App。
   */
  const mainHasContent = useThreadHasContent(store, sess.currentId);
  const isHomeEmpty =
    kanbanTarget === null &&
    conversation.kind === "main" &&
    !mainHasContent &&
    !mainSyncing &&
    mainSyncError === null &&
    // 重试横幅（`ChatView` 内的 `retrying`）与本地缓存提示都只活在转录分支里。
    // 零条消息时它们唯一可能出现的位置就是这里，漏掉守卫会把「正在重试」与
    // 「离线读缓存」两种状态静默吞成一张干净的首页。
    (current?.session.retrying ?? null) === null &&
    !(sess.currentId !== null && offline && cachedAt.current.has(sess.currentId)) &&
    approval === null;

  /**
   * 侧栏动作表：**只放回调，不放数据**（整簇装配搬进 `useWorkspaceActions`）。
   *
   * Context value 的身份由 hook 内的 ref 转发固定在首帧，语义永远是本帧实现：
   * 这些回调有的闭包了会变的渲染态（`selectThread` 读 `kanbanTarget`），直接
   * 塞进 `useMemo(..., [])` 会被冻在首帧闭包里。
   */
  const workspaceActions = useWorkspaceActions({
    sess,
    mutations: {
      newThread,
      deleteThread,
      renameThread,
      forkThread,
      onTogglePin,
      onReorderPinned,
      onSetTag,
      handleSetLeadAvatar,
      batchDeleteThreads,
      batchForkThreads,
      batchTogglePin,
      batchSetTag,
      removeWorkspace,
      browseWorkspace: onBrowse,
      onNew,
      linkFolder,
      unlinkFolder,
    },
    selection: { selectThread },
    prefs,
    setCurrentError,
    setKanbanProject: (cwd, slot = LOCAL_SLOT) =>
      setKanbanTargetSafe(cwd ? { slot, project: cwd } : null),
    setKanbanGuideOpen,
    hasSeenKanbanGuide,
    addKanban,
    removeKanban,
    isMobile,
  });

  /**
   * 侧栏文件树 → 主会话的跨区拖拽落点。
   *
   * `mainSessionDropRef` 挂主会话列容器（`MainLayout`），`fileTreeDragOverMain`
   * 是 FileExplorerPane 悬停时的实时高亮态；松手回调把条目映射成待发附件，
   * 与原生文件拖入共用 `addPendingAttachments` 一条通路。
   */
  const mainSessionDropRef = useRef<HTMLDivElement | null>(null);
  const [fileTreeDragOverMain, setFileTreeDragOverMain] = useState(false);
  const handleDropFsEntryToMainSession = (
    entry: ThreadFsEntry,
    rootPath: string,
  ) => {
    const mapped = pendingAttachmentFromFsEntry(rootPath, entry);
    if ("error" in mapped) {
      setCurrentError(mapped.error);
      return;
    }
    addPendingAttachments([mapped.attachment]);
  };

  // 主界面（Layer 4 视图层）已整体搬到 `components/MainLayout.tsx`：这里只把它
  // 需要的当帧快照与 intent 回调按关注点分组传进去。分组刻意做粗——90 个标量
  // props 的组件边界，与原来那个 684 行的 `const body` 在认知上没区别。
  //
  // 注意 `composerSection` / `detailPanelToggleButton` / `searchBar` 这三个中间
  // 常量也一并搬走了：它们原是为「两套主布局共用同一段 JSX」而提到外层的，现在
  // 整个 `body` 都是同一个组件，没必要再在 App 里先算一遍。
  // 版本展示串：壳版本优先、后端 `build/info` 兜底；两处都缺时为 `null`。
  const appVersion = resolveAppVersion(shellVersion, serverVersion);

  /**
   * 「升级到本机版本」：先清掉该服务器的手动版本锁（`binary_version: null` ⇒
   * 跟随本机版本），再重连该槽位让新组件生效。
   *
   * 顺序不能反：先 `remote_connect` 会照着旧的被锁版本再装一遍，白跑一趟。
   * `remote_upsert` 是整体覆盖写（宿主只按 id 合并 `workspaces` / 缓存架构），
   * 所以 `id`/`label`/`host`/`port` 必须原样带上，少一项就把服务器条目改残。
   */
  const upgradeRemoteToLocalVersion = async (slot: Slot) => {
    const server = environmentServers.find((s) => s.id === slot);
    if (server === undefined) return;
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      await invoke("remote_upsert", {
        server: {
          id: server.id,
          label: server.label,
          host: server.host,
          port: server.port ?? null,
          binary_version: null,
        },
      });
      await invoke("remote_connect", { serverId: slot });
    } catch (e) {
      setCurrentError(formatError(e));
    }
  };

  /**
   * 远端版本偏斜横幅的当帧快照（`null` = 不渲染）。
   *
   * 只在「远端更旧」时提醒：远端更新（用户主动升了远端）、版本相同、或任一侧
   * 读不到版本都不打扰，免得把正常状态说成故障。`serverVersion` 用后端
   * `build/info` 的本机版本而不是壳版本——两者在开发构建里常常一个有一个没有，
   * 而远端组件版本就是照它对齐的。
   */
  const activeRemoteVersion = remoteServerVersions[activeSlot] ?? null;
  const skewKey =
    activeSlot !== LOCAL_SLOT && activeRemoteVersion !== null
      ? `${activeSlot}:${activeRemoteVersion}`
      : null;
  const remoteVersionSkewBanner =
    remoteEnabled &&
    skewKey !== null &&
    activeRemoteVersion !== null &&
    serverVersion !== null &&
    !dismissedSkewKeys.has(skewKey) &&
    isRemoteVersionOutdated(activeRemoteVersion, serverVersion)
      ? {
          remoteVersion: activeRemoteVersion,
          localVersion: serverVersion,
          onUpgrade: () => {
            void upgradeRemoteToLocalVersion(activeSlot);
          },
          onDismiss: () => {
            setDismissedSkewKeys((prev) => new Set(prev).add(skewKey));
          },
        }
      : null;
  const layoutModel: MainLayoutModel = {
    sess,
    prefs,
    proc,
    trace,
    search,
    telemetrySnapshot,
    remoteVersionSkewBanner,
    selection: { selectThread, loadOlderItems },
    mutations: {
      browseWorkspace: onBrowse,
      selectRemoteDir,
      closeRemotePicker,
      saveTagName,
      changeThreadModel,
      changeThreadEffort,
      setThreadMode,
    },
    seams: {
      rpcCall,
      loadFullToolItem,
      // 气泡上的来源环境徽标：与握手/回帧共用同一份标签算法（见 peerRelayHost）。
      // 必须是稳定引用：`ChatView` 把 `environmentLabelOf` 放进 `HistoryWindow`
      // 与每条 `ChatItem` 的 memo 比较器，每轮渲染换个新 lambda 会把整段对话的
      // memo 全部打穿（流式 delta 每帧一次）。依赖只有服务器清单——改名才换引用。
      environmentLabelOf: peerRelayEnvironmentLabelOf,
    },
    composer: {
      send,
      onSlashCommand,
      handleRetryCompact,
      pickAttachments,
      removePendingAttachment,
      installSuperpowers: installSuperpowersForBoard,
      stopTurn,
      stopping,
    },
    live: {
      status,
      statuses,
      unread,
      clientInterrupted: store.getClientInterruptedIds(),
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
    },
    environments: {
      remoteEnabled,
      activeSlot,
      activeRemoteEnvironment,
      environmentServers,
      environmentStatuses,
      pendingApprovalsBySlot,
      remoteNeedsModels,
      setRemoteNeedsModels,
      remotePickerOpen,
      remotePickerSlot,
      setRemotePickerSlot,
      groupsBySlot: sess.groupsBySlot,
      remoteWorkspacesBySlot: sess.remoteWorkspacesBySlot,
      unifiedWorkspaces,
      ensureSlotConnected,
      focusSlot,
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
    },
    kanban: {
      target: kanbanTarget,
      setTarget: setKanbanTargetSafe,
      addedBySlot: kanbanAddedBySlot,
      guideOpen: kanbanGuideOpen,
      setGuideOpen: setKanbanGuideOpen,
      closeKanbanGuide,
      settingsInitialTab,
      setSettingsInitialTab,
      settingsInitialKanbanSlot,
      setSettingsInitialKanbanSlot,
    },
    inference: {
      enabled: inferenceTelemetryEnabled,
      openInferenceTab,
    },
    preview: {
      enabled: effectiveLivePreviewEnabled,
      props:
        effectiveLivePreviewEnabled && sess.currentId !== null
          ? {
              threadId: sess.currentId,
              state: preview,
              processes: proc.processes,
              turnRunning: Boolean(current?.session.turnActive),
            }
          : undefined,
    },
    rail: {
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
    },
    composerView: {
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
      onAddQuote: addPendingQuote,
      onAskSideQuote: askInSideChat,
      onUpdateQuoteComment: updateQuoteComment,
      onDeleteQuote: removePendingQuote,
      onSelectQuote: focusQuote,
      onClearSideQuote: clearSideQuote,
      sideNotice,
      sideStructuralVersionValue,
      sideCanControl,
      onCloseQuoteComment: closeQuoteComment,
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
      draftThread,
      draftError,
      onDismissDraftError: dismissDraftError,
      onDraftModeChange: changeDraftMode,
      onDraftModelChange: changeDraftModel,
      onDraftEffortChange: changeDraftEffort,
      onDraftWorkspaceSelect: selectDraftWorkspace,
      onDraftWorkspaceBrowse: browseDraftWorkspace,
    },
    fsDrag: {
      mainSessionDropRef,
      fileTreeDragOverMain,
      onMainSessionDragOverChange: setFileTreeDragOverMain,
      onDropToMainSession: handleDropFsEntryToMainSession,
    },
    searchbar: { open: searchOpen, input: searchInput, setInput: setSearchInput, query: searchQuery, close: closeSearch },
    sidebar: {
      revealRequest,
      tagNames,
      leadAgentEnabled,
      updater: { state: appUpdater.state, onInstall: () => void appUpdater.installUpdate() },
    },
    workspaceActions,
    misc: {
      tr,
      isMobile,
      activeSlotRef,
      cachedAt,
      rejectImageRead,
      islandEnabled,
      onToggleDynamicIsland,
      onToggleInferenceTelemetry,
      liveStageEnabled: livePreviewEnabled,
      onToggleLiveStage,
      cesDemoEnabled,
      onToggleCesDemo,
      buildKind,
      appVersion,
      restartSidecar,
    },
  };
  // 刻意用对象字面量而不是 `useMemo`：模型里的字段本来就随 state 变，缓存它
  // 只会把陈旧值的窗口拉长一帧。子组件是纯展示层，多一次对象分配远低于它
  // 要做的 DOM diff。

  const body = <MainLayout model={layoutModel} />;

  // 早退分支（配对/重配）必须在**所有** hook 之后才能返回。App 里最后一批
  // hook（环境切换器的订阅、`switchSlot`）就写在这块之前，若让早退先返回，两次
  // 渲染经历的 hook 数不同，React 会报 "Rendered more hooks than during the
  // previous render"。所以早退改成在外层壳里挑视图：`shell`.
  // 整棵树包在 `I18nProvider` 里：配对页、重配页与主界面都要说对语言。
  // Provider 只吃三态偏好、自己做解析与 `<html lang>` 同步，App 不再关心二态。
  // 包裹放在最后统一挑视图处，而不是分别包两层——早退分支就不再需要各写一遍。
  return (
    <I18nProvider language={prefs.language}>
      {/*
        宿主能力表包在**两层视图的外面**：`shell`（配对/重配）与 `body`（主界面）
        都要能读设置页，也得让 App 自己的子树统一走 Context 取接缝，不必逐层透传。
      */}
      <AppServicesProvider value={appServices}>
        <DragDropProvider
          subscribe={subscribeDragDrop}
          isRemote={isRemoteClient()}
          router={dragDropRouterRef.current}
        >
          {browserPairing.checking ? (
            <div className="flex h-screen items-center justify-center bg-surface p-4 text-fg">
              <p role="status" className="text-xs text-fg-muted">
                {tr("pairing.bootstrap")}
              </p>
            </div>
          ) : needsPairing(isIos()) || prefs.repairing ? shell : body}
        </DragDropProvider>
      </AppServicesProvider>
    </I18nProvider>
  );
}

