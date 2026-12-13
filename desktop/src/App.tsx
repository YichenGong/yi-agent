import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { ReactNode } from "react";
import { isIos, isRemoteClient } from "./lib/platform";
import { type StorageLike, storedRemoteConfig } from "./lib/remoteConfig";
import { useIsMobile } from "./lib/useIsMobile";
import { SearchBar } from "./components/SearchBar";
import { SessionErrorBanner } from "./components/SessionErrorBanner";
import {
  useTranscriptSearch,
  SEARCH_DEBOUNCE_MS,
} from "./hooks/useTranscriptSearch";
import { useEscapeKey } from "./ui/useEscapeKey";
import { createHeightBook } from "./lib/heightBook";
import { DEFAULT_LIMITS } from "./lib/transcriptWindow";
import type { TranscriptWindowApi } from "./hooks/useTranscriptWindow";
import type { RpcCall } from "./lib/rpcCall";
import type { KanbanSettingsCall } from "./lib/kanbanSettings";
import { useDiffState } from "./hooks/useDiffState";
import { createNotificationRouter } from "./hooks/useNotificationRouter";
import {
  createHandshakeRecovery,
  type PrefetchedTail,
} from "./hooks/useHandshakeRecovery";
import { createConnectionLifecycle } from "./hooks/connectionLifecycle";
import { useProcessState } from "./hooks/useProcessState";
import { useSessionState } from "./hooks/useSessionState";
import { useSubagentRailVersion, useThreadStoreVersion } from "./hooks/useThreadStore";
import { useSubagentTrace } from "./hooks/useSubagentTrace";
import { useSettingsState } from "./hooks/useSettingsState";
import { I18nProvider, t as translate } from "./lib/i18n";
import {
  EMPTY_INFERENCE_SNAPSHOT,
  InferenceTelemetryStore,
  INFERENCE_TELEMETRY_FLAG,
  type ThreadTelemetrySnapshot,
} from "./lib/inferenceTelemetry";
import { resolveLanguage } from "./lib/language";
import { RpcClient, type RequestFn } from "./lib/rpc";
import { defaultRedeem } from "./pairing";
import { ThreadStore, type ThreadView as ThreadView_ } from "./lib/threadStore";
import { canRunSlashDuringTurn, SLASH_COMMANDS } from "./lib/slash";
import { ClientRegistry } from "./lib/clientRegistry";
import { useSideSession } from "./hooks/useSideSession";
import { parseSideCapability, SideCapabilityRegistry } from "./lib/sideCapability";
import { describeCloseReason, type SideCommand } from "./lib/sideCommands";
import { LOCAL_SLOT, type Slot } from "./lib/slots";
import type { ApprovalRequest as ApprovalRequest_ } from "./lib/protocol";

import { transportFactory } from "./transportFactory";
import { ChatView } from "./components/ChatView";
import { ProjectKanban } from "./components/ProjectKanban";
import { KanbanGuideModal } from "./components/KanbanGuideModal";
import {
  hasSeenKanbanGuide,
  markKanbanGuideSeen,
  superpowersInstallPrompt,
} from "./lib/kanbanGuide";
import { SideBackBar } from "./components/SideBackBar";
import { TranscriptPlaceholder } from "./components/TranscriptPlaceholder";
import { ErrorBoundary } from "./ui/ErrorBoundary";
import { CacheNotice } from "./components/CacheNotice";
import { MessageInput } from "./components/MessageInput";
import { ModelPicker } from "./components/ModelPicker";
import { StatusBar } from "./components/StatusBar";
import { ApprovalDialog } from "./components/ApprovalDialog";
import { ApprovalBanner } from "./components/ApprovalBanner";
import { ThreadSidebar } from "./components/ThreadSidebar";
import {
  EnvironmentSwitcher,
  type EnvironmentServer,
  type StatusEventPayload,
} from "./components/EnvironmentSwitcher";
import { RemoteDirPicker } from "./components/RemoteDirPicker";
import { ThreadDetailPanel } from "./components/ThreadDetailPanel";
import type { Tab as ThreadDetailTab } from "./components/ThreadDetailPanel";
import { HomeHero } from "./components/HomeHero";
import type {
  Item,
  ThreadContextStatus,
  ThreadStatus,
  ThreadCompactResult,
  ThreadSummary,
  TurnStatus,
  WireTotals,
  WireUsage,
  WorkspaceGroup,
} from "./lib/protocol";
import {
  NO_SUBAGENTS,
  wireTotalsToTotals,
  wireUsageToUsage,
} from "./lib/protocol";
import {
  activeSubagentCount,
  childrenOf,
  parentOf,
  SubagentRailStore,
} from "./lib/subagents";
import { activeProcessCount, aggregateProcessStatus } from "./lib/processes";
import { traceTargetKey } from "./lib/subagentTraceSubscription";
import { resolveTagNames, type TagId } from "./lib/threadTags";
import { SubscriptionWindow } from "./lib/subscriptionWindow";
import { TranscriptResidencyTracker } from "./lib/transcriptEviction";
import type { UsageTotals } from "./lib/protocol";
import type { CurrentConversation } from "./lib/currentConversation";
import type { ImageReadCall } from "./lib/useImageData";
import type { ViewAnchor } from "./lib/viewAnchor";
import { sideItemsForChat } from "./lib/sideItems";
import { createWatchdog, SYNC_IDLE_TIMEOUT_MS, type Watchdog } from "./lib/syncWatchdog";
import { ConnectionError } from "./lib/connectionError";
import { formatError } from "./lib/errorMessage";
import { applyAvatarChange } from "./lib/threadListUpdate";
import {
  ATTACHMENT_EXTENSIONS,
  attachmentProblem,
  fileNameOf,
  imageAttachmentProblem,
  imageSizeProblem,
  IMAGE_EXTENSIONS,
  pendingKindFromPath,
  type PendingAttachment,
} from "./lib/attachmentLimits";
import { writeSelectedThread } from "./lib/selectedThread";
import { onRuntimeSettingsInvalidated } from "./lib/runtimeSettingsBus";
import { uploadImage, isHeic } from "./lib/imageUpload";
import { pickImageFiles } from "./lib/imagePicker";
import { projectPaths } from "./lib/projectPaths";
import { writeDynamicIsland } from "./lib/dynamicIsland";
import { collectIslandInputs } from "./lib/islandBridge";
import { buildIslandModel, type IslandModel } from "./lib/island/model";
import { islandModelsEqual } from "./lib/island/report";
import { threadStartParams, usesLocalPaths } from "./lib/threadStart";
import {
  permissionModeFromResponse,
  setPermissionModeParams,
  type ThreadMode,
} from "./lib/threadPermissionMode";
import { configReadParams } from "./lib/configRequest";
import { buildUsageReport } from "./lib/usageCommand";
import {
  SettingsDialog,
  type SettingsTabId,
} from "./components/SettingsDialog";
import { PairingScreen, needsPairing } from "./components/PairingScreen";
import { OnboardingWizard } from "./components/OnboardingWizard";
import { readListCache, DESKTOP_THREAD_LIST_CACHE_KEY } from "./lib/sessionCache";
import type { Session, CompactStats } from "./lib/session";
import { resetCacheScope } from "./lib/cacheScope";
import {
  contentFingerprintOf,
  createContentStore,
  normalizeForCache,
  persistContent,
  type AsyncContentStore,
  type PersistOptions,
  type PersistOutcome,
} from "./lib/contentStore";
import {
  contentMetaKeyFor,
  readContentMetaIndex,
  toContentMetaItem,
  writeContentMetaIndex,
  type ContentMetaItem,
} from "./lib/contentMetaIndex";
import { resolveSyncPlan, type SyncAction } from "./lib/syncPlan";
import {
  derivePaginationFromRead,
  REMOTE_HISTORY_LIMITS,
  type ReadItemsResponse,
} from "./lib/remoteHistory";
import type { SelectPath } from "./lib/handshakePerf";
import {
  AppServicesProvider,
  type AppServices,
} from "./contexts/AppServicesContext";
import {
  WorkspaceActionsProvider,
  type WorkspaceActions,
} from "./contexts/WorkspaceActionsContext";
import { defaultHostInvoke } from "./RemoteSettings";
import { useDragDropPaths } from "./hooks/useDragDropPaths";
import { DelegationWarningNotice } from "./components/DelegationWarningNotice";
import { SubagentStatusIcon } from "./components/SubagentStatusIcon";
import { ProcessStatusIcon } from "./components/ProcessStatusIcon";
import { subscribeDragDrop } from "./lib/dragDropSubscribe";
import { insertDroppedPaths } from "./lib/droppedPaths";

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
 * `-32013` means `turn/interject` arrived with no turn running; `-32012` means
 * `turn/start` arrived while one was. Both say "the other method was the right
 * one" — the server resolves the disagreement, so the code is read from the raw
 * rejection (`formatError` would drop it).
 */
function sendMethodMismatchCode(e: unknown): number | null {
  const code = (e as { code?: unknown } | null)?.code;
  return code === -32013 || code === -32012 ? code : null;
}

/**
 * 会话是否正忙、不能接受 `/compact`（无论首次还是重试）。
 *
 * `runCompact` 内部拦截门与 `<ChatView compactRetryDisabled>` 共用这一条判据，
 * 保证「门会静默拒绝时，按钮必然同步置灰」——两份手写谓词一旦分叉就会留下
 * 点下去毫无反馈的死按钮。
 */
function isCompactBlockedByTurn(view: ThreadView_): boolean {
  return (
    view.session.turnActive ||
    view.status === "running" ||
    view.status === "awaiting_approval"
  );
}

/**
 * `thread/compact` 响应里的量化对比，**只在四个字段全都是非负有限数**时返回。
 *
 * 老服务端不返回这些字段（全部 `undefined`），或某个版本只回了一部分。此时返回
 * `undefined` 让卡片走「已完成历史摘要整理」的无数字降级形态——绝不把
 * `undefined` / `NaN` 当数字用（那会渲染出 `NaN → NaN`、`NaN%`）。
 */
function extractCompactStats(r: ThreadCompactResult): CompactStats | undefined {
  const { beforeMessages, afterMessages, beforeTokens, afterTokens } = r;
  const ok = [beforeMessages, afterMessages, beforeTokens, afterTokens].every(
    (v) => typeof v === "number" && Number.isFinite(v) && v >= 0,
  );
  return ok
    ? {
        beforeMessages: beforeMessages as number,
        afterMessages: afterMessages as number,
        beforeTokens: beforeTokens as number,
        afterTokens: afterTokens as number,
      }
    : undefined;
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

/** 读不到全局 storage 时的空实现（隐私模式等），与 `lib/platform.ts` 同形。 */
const emptyStorageLike: StorageLike = {
  getItem: () => null,
  setItem: () => {},
  removeItem: () => {},
};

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
  // "active" 会让首次发送/看 diff/压缩跳过懒激活直接撞 unknown_thread。
  const storeRef = useRef<ThreadStore | null>(null);
  if (storeRef.current === null) {
    storeRef.current = new ThreadStore(isRemoteClient() ? "cold" : "active");
  }
  const store = storeRef.current;
  // Per-thread state lives in a mutable store; these two version hooks are how
  // React learns that a view changed (the views are mutated in place). 每个裸写
  // 点都改成了会通知订阅者的 store 写方法，故不再需要手动的 `force` tick。
  useThreadStoreVersion(store);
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
   * 这道函数只是 `ImageReadCall` 类型上必填的那个接缝。绝不传父的 `imageCall`
   * ——那会拿宿主去读一张属于父会话、在旁支进程里根本不存在的图。
   */
  const rejectImageRead = useMemo<ImageReadCall>(
    () => () => Promise.reject(new Error(translate("app.sideImageReadForbidden"))),
    [],
  );

  const clientRef = useRef<RpcClient | null>(null);
  /** 当前活动槽位：本地是 `local`，切到某台 SSH 服务器时换成它的 server id。 */
  const activeSlotRef = useRef<Slot>(LOCAL_SLOT);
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
   * 环境切换器的数据源：`remote_list` 的服务器清单与 `remote_status` 的状态。
   *
   * 只在远端闸门开着时加载；闸门关着时两者都为空，切换器整块不渲染（本地会话的
   * 侧栏逐像素不变）。
   */
  const [environmentServers, setEnvironmentServers] = useState<EnvironmentServer[]>(
    [],
  );
  const [environmentStatuses, setEnvironmentStatuses] = useState<
    Record<string, string>
  >({});
  /**
   * 远端目录选择器的开合。远端槽位下「打开项目」不能弹本机对话框，改由服务端
   * `fs/listDir` 浏览（那台机器上的路径本机根本不存在）。
   */
  const [remotePickerOpen, setRemotePickerOpen] = useState(false);
  /**
   * 远端闸门是否开着。闸门关着时整块环境 UI 不渲染，本地会话的界面逐像素不变。
   */
  const [remoteEnabled, setRemoteEnabled] = useState(false);
  /**
   * 远端槽位的连接状态（`remote_status` + `app-server://status/<slot>` 事件）。
   *
   * 键是**服务器 id**，与 `activeSlot` 同一命名空间。值只用 `connected` /
   * `installing` / `connecting` / `disconnected` / `error` 这一小撮串，与
   * `EnvironmentSwitcher` 的分档一一对应。
   */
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
   * 供附属视图的读取（diff）当接缝：拿不到客户端就静默返回——附属视图断线读不到，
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
  // Threads whose history has already been replayed (resumed) this session;
  // switching back to them must not replay again.
  const warm = useRef(new Set<string>());
  // Resume requests currently on the wire, so a rapid second click cannot
  // interleave two histories into one session.
  const inFlightResume = useRef(new Set<string>());
  // Transcript readiness is independent of tool/runtime readiness. Keep the
  // activation barrier even after historyReady allows reading and navigation.
  const selectionRevision = useRef(0);
  const pendingResumes = useRef(new Map<string, {
    token: string;
    client: RpcClient;
    historyReady: () => void;
    activation: Promise<boolean>;
  }>());
  const notifyHistoryReady = useRef<(client: RpcClient, id: string, token: string) => void>(() => {});
  // Remote-only (S2): the LRU of threads we keep warm via `thread/subscribe`.
  // Content notifications are only delivered for subscribed threads, so the
  // window bounds how many histories stream live; the rest stay cold and are
  // caught up on demand with `thread/readItems`.
  const subWindow = useRef(new SubscriptionWindow());
  // 每个正在全量回放的会话一个看门狗：连续收不到该 thread 的任何帧就判停滞。
  // key 是 thread id；resume 落定（成功/失败）时删条目并 stop。
  const syncWatchdogs = useRef(new Map<string, Watchdog>());
  // 通知回调（effect 内）→ 组件体的续命入口。两者不在同一作用域，用 ref 桥接
  // （与 captureTranscriptRef / storeRef 同一模式）。
  const notifySyncActivity = useRef<(threadId: string) => void>(() => {});
  // 本连接里已为「plan 判 none 的缓存会话」补过尾部只读 readItems 的会话。按**连接**
  // 记账（`connect()` 建新客户端时清空）：这样任何一次重连——sidecar 重启、或 socket
  // 掉了但进程还在（经中继的瞬断、切回前台）——都会为这些会话重补一次；而同一连接内
  // 切回它们不再重复发请求。若改用 `subWindow`（订阅窗口）判定则漏掉后一种重连
  // （窗口只在 `exited` 时清），正是「warm idle 会话永远停在缓存尾部」的残留缺口。
  const toppedUp = useRef(new Set<string>());
  // 非当前会话正文的 LRU 记账：超过 `MAX_RESIDENT_TRANSCRIPTS` 后，最旧的空闲
  // 会话正文被脱水（正文可透明重拉，几十个会话的全文没必要一直占着 JS 堆）。
  const residencyRef = useRef(new TranscriptResidencyTracker());
  // Approvals the user has dismissed from the banner; keyed by approval id.
  const dismissedApprovals = useRef(new Set<string>());
  // 划掉横幅只改动上面那个 ref（多了条目的集合），React 看不见 ref 的变化；
  // 用一个小计数器把那一次「用户操作」翻译成一次重渲染，banner 的过滤随之重算。
  const [, setBannerTick] = useState(0);
  // 旁支能力注册表是 ref（按连接实例存），自愈重握手 `initialize` 回来时会原地
  // 更新它。同样需要一个 tick 把「注册表变了」翻译成一次重渲染，`sideSupported`
  // 才会在下一帧读到新能力（否则要多等一次无关的重渲染才生效）。
  const [, setSideCapTick] = useState(0);
  // 每个会话待发送的附件。按会话隔离，与草稿同理：切走时留在原会话、切回时
  // 原样出现，绝不会把 A 的附件发到 B 上。
  const [pending, setPending] = useState<Record<string, PendingAttachment[]>>(
    {},
  );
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
   * 灵动岛开关（`ui/settings/read` 的 `dynamic_island_enabled`）。`null` = 还不知道。
   *
   * 它已从实验开关毕业成 `preferences.json` 里的普通偏好：release 版同样可用，
   * 缺省关。只有 `=== true` 才算开，`null` 时不创建浮窗（fail-closed，与 Rust
   * 侧 `load_dynamic_island_enabled` 同口径）。
   */
  const [islandEnabled, setIslandEnabled] = useState<boolean | null>(null);
  /**
   * 推理速度可视化的实验开关（`flags/list` 里的 `inference_telemetry`）。
   *
   * 只有 `true` 才算开，其余一律按关渲染：这是实验特性，release 构建的 `flags/list`
   * 根本没有这一行，缺失即关（fail-closed）。开关打开时状态栏出现 `tok/s`
   * 徽章、右侧栏出现「推理速度」Tab，通知路由开始喂 `InferenceTelemetryStore`。
   */
  const [inferenceTelemetryEnabled, setInferenceTelemetryEnabled] = useState<boolean>(
    false,
  );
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
   * 推理面板的演示态（临时把右栏扩到演示宽度）。
   *
   * 进程级 UI 态、**不持久化**：重启即回到日常克制态。也不随会话切换而保留在
   * 别的 Tab 上——`changeDetailTab` 切走推理 Tab 时会关掉它。
   */
  const [inferenceDemoMode, setInferenceDemoMode] = useState(false);
  /**
   * 路由闭包读的活门控：路由只建一次，用户运行中拨开关必须立刻生效。
   */
  const inferenceTelemetryEnabledRef = useRef(inferenceTelemetryEnabled);
  useEffect(() => {
    inferenceTelemetryEnabledRef.current = inferenceTelemetryEnabled;
  }, [inferenceTelemetryEnabled]);
  /**
   * 用户是否已拨过灵动岛开关。
   *
   * 拨过之后，在途的 `ui/settings/read`（重启重放的握手）回来时不能再把开关
   * 拨回旧值——用户的选择才是当前选择。
   */
  const islandTouchedRef = useRef(false);
  /**
   * 正在看的项目看板（项目根绝对路径）。`null` = 主视图照常显示会话。
   *
   * 由用户从侧栏右键（或项目下方那条常驻行）点名打开，占满主区域（会话页里
   * 那条折叠看板栏已于 2026-11-26 删除，这是桌面端唯一的看板视图）。看板是
   * 项目级队列，用户想看的是一个项目的板，不是某条会话的板。
   */
  const [kanbanProject, setKanbanProject] = useState<string | null>(null);
  /**
   * 哪些项目装了看板（`<项目>/.yi-agent/superpowers-kanban/added.json` 存在）。
   *
   * 这是**唯一**的入口判据：未添加的项目不该有任何看板痕迹，也不该起进程。
   * 从宿主读，不在前端自己推断——推断会与磁盘真相分叉。
   */
  const [kanbanAdded, setKanbanAdded] = useState<string[]>([]);
  /**
   * 新手引导弹窗是否打开。
   *
   * 它有自己的开关而不是挂在 `kanbanProject` 上：引导讲的是「看板怎么用」，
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
  // 正文快照：本地 desktop 与配对 remote 分库。非 local 槽位不缓存。
  const contentStoreRef = useRef<AsyncContentStore | null>(null);
  const getContentStore = (): AsyncContentStore =>
    (contentStoreRef.current ??= createContentStore({ desktop: !isRemoteClient() }));
  const canCacheContent = useCallback(
    () => isRemoteClient() || activeSlotRef.current === LOCAL_SLOT,
    [],
  );
  const cacheLocal = useCallback(() => activeSlotRef.current === LOCAL_SLOT, []);
  // 防抖落盘定时器，按 thread 隔离：一个会话的写入不能被另一个的盖掉。
  const persistTimers = useRef(new Map<string, number>());
  // 内容来自缓存、尚未被服务端覆盖的会话 → 其 `savedAt`（供离线提示）。
  const cachedAt = useRef(new Map<string, number>());
  /**
   * 每个会话的缓存元数据（epoch / 游标 / 是否被裁剪），用于组装 hints 与裁决。
   *
   * 值类型是 `ContentMetaItem`（hints 真正需要的五个字段），不是整条
   * `ContentEntry`：它同时是 `localStorage` 同步索引的镜像，两边必须同形。
   *
   * **挂载时同步读 `localStorage`**：首次 `initialize` 的 `resumeHints` 必须与建连
   * 在同一拍带上，而下面的 IDB 遍历是异步的。借 `useState` 惰性初始化保证只在
   * 挂载时解析一次（直接写在 `useRef(...)` 参数里会在每次渲染都重跑 JSON.parse）。
   * 读不到就退回空表（见 contentMetaIndex）。
   */
  const [initialContentMeta] = useState(() => {
    const seeded = new Map<string, ContentMetaItem>();
    if (isRemoteClient() || activeSlotRef.current === LOCAL_SLOT) {
      for (const m of readContentMetaIndex(
        localStorage,
        contentMetaKeyFor(!isRemoteClient()),
      )) {
        seeded.set(m.threadId, m);
      }
    }
    return seeded;
  });
  const cacheMetaRef = useRef(initialContentMeta);

  /**
   * 把内存镜像整份写回同步索引。
   *
   * 每次内存镜像变化后都必须调用：漏掉一处，冷启的 `resumeHints` 就会少一条，
   * 那条会话退化为全量 `thread/resume`（缓存快路径失效，但不会出错）。
   */
  const syncMetaIndex = () => {
    writeContentMetaIndex(
      localStorage,
      cacheMetaRef.current.values(),
      contentMetaKeyFor(!isRemoteClient()),
    );
  };
  // Once authority has spoken, even an empty transcript beats a late disk read.
  const confirmedHistory = useRef(new WeakSet<Session>());
  /**
   * 正文被 LRU 回收过、还没重新加载的会话。
   *
   * `evictTranscript` 留下的是一条「空正文 + 盘上有缓存」的会话，光看内存分不清
   * 它和「服务端真的没有内容」。远端 plan 判 `none` 时会把 `lastServerItemId`
   * 当作续读起点发差量读，而锚点之前的历史已经不在内存里；这个集合让那次判读
   * 降级成完整的尾部读。确认重新加载成功后即摘除。
   */
  const evictedTranscripts = useRef(new Set<string>());
  /**
   * 这条会话是否「正文因 LRU 被清空、且仍未重新加载」。
   *
   * 标记只是提示，内存为空才是事实：标记可能在磁盘预填把它填回来之后仍然留着，
   * 那时它已经不成立。判据合并两者，标记就**自愈**——任何一次把正文补回来的读
   * 都让它自动失效，不必依赖每条成功/失败路径各自记得摘除。
   */
  const isEvictedAndEmpty = (id: string): boolean =>
    evictedTranscripts.current.has(id) &&
    (store.peek(id)?.session.items.length ?? 0) === 0;
  /**
   * 「盘上是什么」的内存镜像：threadId → 内容指纹。
   *
   * 与 `cacheMetaRef`（盘上条目的元数据，供 hints 用）职责不同，不要合并。
   * **只能在写成功之后更新**：先记指纹再写，一次 IndexedDB 失败就会把该会话
   * 永久标记为「已落盘」，此后 flushAll 都判「没变」而不再重试——静默永久丢缓存。
   */
  const persistedFp = useRef(new Map<string, string>());
  /** 本连接的 syncPlan（`initialize` 的响应），按 threadId 索引。 */
  const syncPlanRef = useRef(
    new Map<string, { action: SyncAction; epoch: number }>(),
  );

  /**
   * 从内容缓存预填某会话的对话。服务端 item 到达后按 id 就地替换，
   * 所以这里的旧内容只会短暂停留；若服务端已先填好了内容则整段跳过。
   *
   * 预填**不**置 warm：那会让连上后的 `thread/resume` 被跳过，服务端历史
   * 永远合不进来。缓存（cachedAt）与 warm 是两套东西，必须分开。
   */
  const prefillFromCache = (id: string) => {
    if (!canCacheContent()) return;
    const slot = activeSlotRef.current;
    const session = store.peek(id)?.session;
    const store0 = getContentStore();
    void store0
      .read(id)
      .then((entry) => {
        if (!entry || entry.items.length === 0 || slot !== activeSlotRef.current ||
            store.peek(id)?.session !== session ||
            (session && confirmedHistory.current.has(session))) return;
        // 记下元数据供 hints 与裁决使用（即使本次不注入内容）。
        // 投影成 `ContentMetaItem`（不带 items/bytes），并同步回写索引：下一次
        // 冷启的首帧 hints 就靠这份同步镜像。
        cacheMetaRef.current.set(entry.threadId, toContentMetaItem(entry));
        syncMetaIndex();
        const v = store.peek(id);
        if (!v) return;
        // 已被判过过期（世代变化）⇒ 绝不把旧内容注回（spec §6.4）。
        if (v.session.epochInvalidated) return;
        if (v.session.items.length > 0) return; // 服务端已经填过
        cachedAt.current.set(id, entry.savedAt);
        // 内容与分页状态一起落在一次 `mutateThread` 里：两者同属「缓存预填」这一
        // 次变更，分两次通知会让首帧多渲染一遍。
        store.mutateThread(id, (view) => {
          view.session.upsertItems(entry.items);
          view.session.lastServerItemId =
            view.session.lastServerItemId ?? entry.lastServerItemId;
          // 从一条被裁过的缓存恢复：头部缺口是分页的事，与「缓存是否过期」无关。
          // 这里也置一次（不只是 `none` 裁决路径），因为增量补齐的会话不会经过那一支；
          // 冷开在 readItems 回来后会按服务端 `hasOlder` 覆盖它（spec §3.2 第 2 点）。
          if (entry.trimmed) {
            view.hasOlder = true;
            view.oldestItemId = view.oldestItemId ?? view.session.firstServerItemId();
          }
        });
      })
      .catch(() => {
        // 预填是附加能力：读失败保留空态，由 resume 兜底。
      });
  };

  /**
   * Declare what this client holds, on the very first frame (spec §4.1).
   * Only remote clients send it; the desktop path stays byte-identical.
   */
  const buildResumeHints = () => {
    const metas = [...cacheMetaRef.current.values()];
    return metas
      .sort((a, b) => b.savedAt - a.savedAt)
      .slice(0, 20)
      .map((e) => ({
        threadId: e.threadId,
        contentEpoch: e.contentEpoch ?? 0,
        lastItemId: e.lastServerItemId,
        cachedAt: e.savedAt,
      }));
  };

  // 冷启首帧：把缓存里已有的条目读进内存元数据，供首次 initialize 的 hints 使用。
  // `contentStore.keys()` 已存在；读失败静默跳过（hints 是优化，不能挡住握手）。
  useEffect(() => {
    if (!canCacheContent()) return;
    const cs = getContentStore();
    // 快照挂载时从 `localStorage` 播种进来的条目引用：遍历完 IDB 后，若某条在
    // IDB 中已不存在、且遍历期间没有被新的写入替换掉，说明是僵尸条目，必须剪掉。
    const seededAtMount = new Map(cacheMetaRef.current);
    void (async () => {
      try {
        const seenInIdb = new Set<string>();
        for (const id of await cs.keys()) {
          const entry = await cs.read(id);
          if (entry) {
            seenInIdb.add(entry.threadId);
            cacheMetaRef.current.set(entry.threadId, toContentMetaItem(entry));
            // 用盘上条目反算指纹，而不是留空。留空的话冷启后第一次 flushAll
            // 会把每个有缓存的会话都重写一遍、savedAt 全部抬到当下，又一次
            // 抹平 LRU。entry.items 已是归一化后的写入结果，与写入时记下的
            // 指纹天然同源。
            persistedFp.current.set(
              entry.threadId,
              contentFingerprintOf(entry.items, entry.lastServerItemId, entry.contentEpoch),
            );
          }
        }
        // IDB 是权威、索引只是镜像：删掉只在旧索引里残留、IDB 已不存在且未被本轮
        // 新写入覆盖的僵尸条目，再整份写回 `localStorage`。
        for (const [id, seededItem] of seededAtMount) {
          if (!seenInIdb.has(id) && cacheMetaRef.current.get(id) === seededItem) {
            cacheMetaRef.current.delete(id);
          }
        }
        syncMetaIndex();
      } catch {
        /* hints 是优化：读失败就按"没有缓存"声明 */
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  /**
   * 把「这个会话已读到最新」上报给服务端（共享已读水位）。
   *
   * 未读由服务端两个水位派生（`last_completed_at > last_read_at`），所以「清本地
   * 蓝点」和「让别的端也不再亮」是两件事：前者是 `store.select()`，后者必须走这个
   * RPC。服务端推进水位后会向**所有**客户端广播 `thread/readStateChanged`，桌面与
   * 手机的蓝点因此同时消失。
   *
   * 刻意 fire-and-forget：已读是幂等的收敛动作，失败最坏让蓝点多留一会儿，不该
   * 阻塞切会话或让 UI 报错。
   */
  const markThreadRead = (id: string) => {
    void clientRef.current
      ?.request("thread/markRead", { threadId: id })
      .catch(() => {});
  };

  /** 节流：内容变更后延迟落盘，避免逐字 delta 每次都写 IndexedDB。 */
  const CONTENT_PERSIST_DEBOUNCE_MS = 800;
  const schedulePersist = (id: string) => {
    if (!canCacheContent()) return;
    const timers = persistTimers.current;
    const existing = timers.get(id);
    if (existing !== undefined) window.clearTimeout(existing);
    const slot = activeSlotRef.current;
    const timer = window.setTimeout(() => {
      timers.delete(id);
      if (slot === activeSlotRef.current) void flushContent(id);
    }, CONTENT_PERSIST_DEBOUNCE_MS);
    timers.set(id, timer);
  };
  /**
   * 落盘一条会话，并维护 `persistedFp`。
   *
   * 返回「动了盘上什么」，而不是 boolean：`written` 与 `deleted` 都算「没失败」，
   * 但 `persistedFp` 要做相反的操作（set / delete）。`skipped` 表示盘上没动过。
   * 抛错或前置条件不满足 → 返回 null，表示什么都没记，下次自然重试。
   */
  const flushContent = async (
    id: string,
    options?: PersistOptions,
  ): Promise<PersistOutcome | null> => {
    if (!canCacheContent()) return null;
    const v = store.peek(id);
    if (!v) return null;                      // 会话已不存在（如刚被 drop）
    try {
      // 内存里只持有尾部时也要让条目带上 `trimmed`（见 `PersistOptions.hasOlder`）：
      // 否则下次冷启会误以为头部齐全，永远不显示「加载更早消息」，用户静默看到一段
      // 从中间开始的会话（spec §3.2 第 3 点）。
      const outcome = await persistContent(getContentStore(), id, v.session, {
        ...options,
        hasOlder: v.hasOlder === true,
      });
      // 只有 persistContent 成功返回才更新「盘上是什么」；顺序不可颠倒。
      if (outcome.action === "deleted") {
        persistedFp.current.delete(id);
        cacheMetaRef.current.delete(id);
        syncMetaIndex();
      } else if (outcome.action === "written") {
        persistedFp.current.set(id, outcome.fingerprint);
        // 元数据用 `persistContent` 真正写下去的那份（含它算出的 savedAt 与
        // trimmed）：在这里重新组装必然与盘上不一致，hints 就会与缓存对不上。
        cacheMetaRef.current.set(id, outcome.meta);
        // LRU 被淘汰的会话已从盘上消失，指纹与元数据都必须跟着删。留着的话，
        // `flushAll` 会判「它与盘上一致、没变过」而跳过，它再也写不回来；
        // 而 hints 会为一条盘上并不存在的缓存做声明。
        for (const gone of outcome.evicted) {
          persistedFp.current.delete(gone);
          cacheMetaRef.current.delete(gone);
        }
        syncMetaIndex();
      }
      // skipped：盘上没动过，persistedFp 保持原值。
      return outcome;
    } catch {
      return null;                            // 写失败：不抛给调用方，也不记指纹
    }
  };
  /** 删除当前缓存域中某会话的正文。 */
  const deleteCachedContent = (id: string) => {
    if (!canCacheContent()) return;
    cacheMetaRef.current.delete(id);
    cachedAt.current.delete(id);
    persistedFp.current.delete(id);      // 新增：否则指纹会永久偏旧
    syncMetaIndex();
    void getContentStore().delete(id).catch(() => {});
  };

  /**
   * 往当前会话的 `Session` 写一条错误。
   *
   * 走 `store.setSessionError` 而不是裸写 `session.lastError`：后者只有靠 App 的
   * 全局 `force` 才会被看见，而 `force` 正在被逐批移除。store 的写方法会在写入后
   * 通知该会话的订阅者，故错误始终能上屏。
   */
  const setCurrentError = (msg: string) => {
    if (store.currentId) store.setSessionError(store.currentId, msg);
  };

  // 设置关注点（设置页/配对界面开合、首启引导、本机中继地址、主题、重配提示）
  // 整体搬进 hook，见 `hooks/useSettingsState.ts`。跨关注点的编排不在这里：
  // 生命周期 effect 里那几处（跟随 `ui/settings/updated`、采纳首屏 read、4401
  // 进重配、握手成功重新武装提示）与 JSX（`SettingsDialog`/`PairingScreen`/
  // `OnboardingWizard`，后者的 `onDone` 还要 `restartSidecar`/`modelCall`）都留在
  // App，只把引用改成 `prefs.*`。`changeTheme` 的写失败要落一条对话红字并强制
  // 重渲染，故 `force`/`setCurrentError` 作为参数注入。
  //
  // **必须排在 `sess` 之前**：`useSessionState` 要拿 `prefs.pairingVersion` 判断
  // 「服务端换了没有」，写在后面会踩 TDZ。反过来 `useSettingsState` 只依赖
  // `rpc`/`force`/`setCurrentError`，三者此刻都已可用，不依赖 `sess`/`proc`/
  // `diff`——两者没有循环，只是原先的书写顺序恰好相反。
  // `isMobile` 决定字号偏好的归属：两个平台各占 preferences.json 里的一个键，
  // 默认档也不同（手机 small、桌面 standard）。`isMobile` 在本函数开头就已求值
  // （`useIsMobile()`），故这里不踩 TDZ。
  const prefs = useSettingsState({
    // 全局偏好只写本机；见 `localRpc`。
    rpc: localRpc,
    setCurrentError,
    isMobile,
  });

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
  // 只把引用改成 `sess.*`。顺序：`sess` 必须排在 `proc`/`diff` 之前——
  // `proc` 取它的 `currentId`、`diff` 取它的 `currentIdRef`，二者都是「此刻
  // 选中谁」的判据，而这份状态正是本 hook 持有的。
  const sess = useSessionState({
    rpc,
    store,
    setCurrentError,
    railStore,
    initialListCache,
    cacheLocal,
    pairingVersion: prefs.pairingVersion,
  });

  // 子 agent 暂留区也有自己的版本流：`useSessionState.refreshSubagents` 与
  // 通知路由都会往 `railStore` 里写，写后自行广播。挂上它，那些写入就不再需要
  // App 层的 `force` 才能上屏（`railStore` 是可变实例，读到的永远是当前值）。
  useSubagentRailVersion(railStore, sess.currentId);

  /**
   * 当前会话的遥测快照（实验开关 `inference_telemetry`）。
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
   * `sess.detailTab` 的 ref 影子。
   *
   * `flagsCall` 的依赖是空的（它只闭合 ref 与稳定 setter），拿不到最新渲染帧
   * 里的 `sess.detailTab`。关开关时「是否正停在推理 Tab」必须按**此刻**判定，
   * 读到建回调那一刻的值会导致该切回去却不切。
   */
  const detailTabRef = useRef(sess.detailTab);
  useEffect(() => {
    detailTabRef.current = sess.detailTab;
  }, [sess.detailTab]);
  /**
   * `changeDetailTab` 的 ref 影子（理由同上）：`flagsCall` 依赖为空，却在
   * 关开关时要把 Tab 切回默认值，而切 Tab 的副作用只应有一处实现。
   */
  const changeDetailTabRef = useRef<(tab: ThreadDetailTab) => void>(() => {});
  /** 草稿编辑写回父会话（`useSideSession` 首问失败时要把原问题还回输入框）。 */
  const changeDraftRef = useRef<(text: string, id?: string | null) => void>(() => {});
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
    onRestoreDraft: (question) => changeDraftRef.current(question, sess.currentIdRef.current),
    onClosed: (reason) => {
      // 服务端主动关闭（父被 clear/delete、开关关闭、owner 断连……）：立刻回到
      // 主视图由 hook 完成，这里只把**原因**说出来。不能说成父会话的错误——
      // 那会把「你问的那条旁问没了」读成「父会话出问题了」。
      closedReason.current = reason;
      // `setSideNotice` 是 `useState` setter，本身就驱动重渲染。
      setSideNotice(describeCloseReason(reason));
    },
  });
  const sideSessionRef = useRef(sideSession);
  sideSessionRef.current = sideSession;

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
      // 点卡片即回到右栏：打开栏并把 Tab 拨回「子 agent」（它可能正停在 Git Diff）。
      sess.setPanelOpen(true);
      sess.setDetailTab("subagents");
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
   * 合成一个动作会让「返回」顺手把整个栏收起来，`Git Diff` 的入口也随之消失。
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
   * Tab 的唯一入口：离开「子 agent」先让预览/确认失效，其它副作用按目标 Tab 收尾。
   *
   * UI 点击、router 的程序跳转（`ui/gitDiff/focus`）都走这里；只要有一处直接调
   * `sess.setDetailTab`，两条路的行为就会分叉。
   */
  const changeDetailTab = useCallback(
    (tab: ThreadDetailTab) => {
      trace.controller.tabChanged(tab === "subagents");
      sess.setDetailTab(tab);
      // 演示态只属于「推理速度」Tab：切走它就退出演示（连带把临时宽度还原），
      // 否则用户会在 diff/子 agent 这些日常视图里看到一个被放大的侧栏。
      if (tab !== "inference") setInferenceDemoMode(false);
      if (tab === "diff" && sess.currentIdRef.current !== null) {
        void diff.loadThreadDiff(sess.currentIdRef.current, diff.diffBase);
      }
      // 切走进程 tab 即离开当前进程详情:留着会让详情盖住别的 tab 的列表。
      if (tab !== "processes") {
        proc.setOpenProcessId(null);
        proc.setProcessOutput(null);
      }
      // eslint-disable-next-line react-hooks/exhaustive-deps
    },
    [trace.controller],
  );
  changeDetailTabRef.current = changeDetailTab;

  /**
   * 状态栏 `tok/s` 徽章的点击动作：打开详情栏并落在「推理速度」Tab。
   *
   * 与 `openSubagentTask` 同一形态——先开栏再切 Tab，两步都在同一个回调里，
   * 否则用户会看到栏先闪一下默认 Tab。走 `changeDetailTab` 而不是直接
   * `sess.setDetailTab`：Tab 的副作用只能有一处。
   */
  const openInferenceTab = useCallback(() => {
    sess.setPanelOpen(true);
    changeDetailTab("inference");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [changeDetailTab]);

  // 会话级后台进程关注点（列表/详情 id/增量输出 + 详情轮询与列表重拉）整体搬进
  // hook，见 `hooks/useProcessState.ts`。详情 Tab 的开合不在这里：它属会话关注点，
  // 由下面切 Tab 与 `selectThread` 几处调用点自己收起详情。
  const proc = useProcessState({
    rpc,
    store,
    currentId: sess.currentId,
  });
  // 会话级 diff 关注点（快照/加载态/错误/下钻态 + 归属判据）整体搬进 hook，
  // 见 `hooks/useDiffState.ts`。面板开合不在这里：它属会话关注点，由下面几处
  // 调用点在重置 diff 的同一现场自己收起。
  // `ensureRuntimeActive` 定义在本函数更靠后的位置（它要读 `selectThread` 那一片的
  // 状态）；而 `diff` 必须早在这里创建。用 ref 桥接拿到最新实现——与
  // `notifySyncActivity` / `sideApiRef` 同一模式，避免 const 的 TDZ。
  const ensureRuntimeActiveRef = useRef<(threadId: string) => Promise<boolean>>(
    async () => true,
  );
  const diff = useDiffState({
    rpc,
    currentIdRef: sess.currentIdRef,
    activeSlotRef,
    // 手机端在只读态打开 Diff/视图帧时先轻量激活运行环境：那些 RPC 在服务端先过
    // `require_known_thread`，冷会话会被拒（spec §3.5 触发点清单）。桌面端不注入
    // ——stdio 本地模式没有冷开路径，行为逐字节不变。
    ensureActive: isRemoteClient()
      ? (threadId: string) => ensureRuntimeActiveRef.current(threadId)
      : undefined,
  });
  /**
   * 宿主级设置的 RPC 接缝（供灵动岛开关等使用）。必须稳定：它只闭合
   * `clientRef`（一个 ref），所以空依赖即可。若每次渲染都换新函数身份，
   * 消费方为它建立的重试/加载 effect 会跟着重跑。
   */
  const hostCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
  );

  /**
   * 模型 Tab 的宿主接缝。理由同 `hostCall`：只闭合 `clientRef`，空依赖即稳定；
   * 若每次渲染换新身份，「模型」面板的读取 effect 会跟着重跑，把用户没保存的
   * 编辑冲掉。
   */
  const modelCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
  );

  /**
   * 「技能」Tab 的宿主接缝。理由同 `hostCall`：只闭合 `clientRef`，空依赖即稳定；
   * 若每次渲染换新身份，技能面板的读取 effect 会跟着重跑，把已展开的正文与滚动
   * 位置一起冲掉。
   */
  const skillsCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
  );

  /**
   * 「MCP」Tab 的宿主接缝。理由同 `hostCall`：只闭合 `clientRef`，空依赖即稳定；
   * 若每次渲染换新身份，MCP 面板的读取 effect 会跟着重跑，把已展开的工具清单与
   * 折叠状态一起冲掉。
   */
  const mcpCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
  );

  /**
   * 「网页搜索」Tab 的宿主接缝。理由同 `modelCall`：只闭合 `clientRef`，空依赖
   * 即稳定；若每次渲染换新身份，面板的读取 effect 会跟着重跑，把用户没保存的
   * 编辑冲掉。
   */
  const websearchCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
  );

  /**
   * 「运行参数」Tab 的宿主接缝。理由同 `websearchCall`：只闭合 `clientRef`，空
   * 依赖即稳定；换新身份会让面板的读取 effect 重跑，把用户没保存的编辑冲掉。
   */
  const runtimeSettingsCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
  );

  /**
   * 「看板」面板的宿主接缝。理由同 `websearchCall`：只闭合 `clientRef`，空依赖
   * 即稳定。稳定身份在这里尤其重要——`useKanbanBoard` 把 `call` 存进 ref，若
   * 每次渲染都换新身份，面板的读取 effect 会跟着重跑并重复读盘。
   */
  const kanbanCall = useCallback(
    ((method: string, params: unknown) => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    }) as RpcCall,
    [],
  );

  /**
   * 「看板」设置页的宿主接缝。与 `kanbanCall` 同理只闭合 `clientRef`、空依赖即
   * 稳定：否则「看板」Tab 的读取 effect 会随每次渲染重跑。
   */
  const kanbanSettingsCall = useCallback<KanbanSettingsCall>(
    (method, params) => {
      const client = clientRef.current;
      if (!client) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return client.request(method, params ?? {});
    },
    [],
  );

  /**
   * 重读「哪些项目装了看板」。
   *
   * 只问**侧栏里真实存在的项目**（`sess.groups` 的 workspace），不自行推断（推断
   * 会与磁盘真相分叉）。用 `groups` 而不是 `workspaces`：看板入口挂在项目组头
   * 上，而组头来自 `thread/listAll`；`workspace/list` 只是「最近目录」，可能为空
   * 或缺少登记在册的项目，用它会让入口凭空不出现。
   *
   * 读失败就当没有：不显示一个未确认的入口，比显示一个点了会失败的入口好。
   *
   * 读的是 `sess.groupsRef` 而不是 `sess.groups`，因此本函数依赖数组为空、身份
   * 稳定。这一点是必须的：它被 `addKanban` / `removeKanban` 以稳定身份引用，
   * 也被下面那条「分组变化即重读」的 effect 依赖。若这里闭包的是渲染期的
   * `sess.groups`，就会捕获首帧那一版（那时分组通常还是空数组），把已添加项目
   * 全部判成未添加——右键菜单清一色「添加看板」。
   */
  const refreshKanbanAdded = useCallback(async () => {
    const projects = sess.groupsRef.current.map((group) => group.workspace);
    if (projects.length === 0) {
      setKanbanAdded([]);
      return;
    }
    const c = clientRef.current;
    if (!c) {
      setKanbanAdded([]);
      return;
    }
    try {
      const result = await c.request<{ installed?: string[] }>("kanban/installed", {
        projects,
      });
      setKanbanAdded(result.installed ?? []);
    } catch {
      setKanbanAdded([]);
    }
  }, []);

  /**
   * 给某个项目装配看板。
   *
   * 宿主负责落 `added.json`、写监督清单并拉起该项目的看板进程——**只这一个
   * 项目**。失败要把原因原样给用户看，否则点了没反应。
   */
  const addKanban = async (cwd: string) => {
    const c = clientRef.current;
    if (!c) return;
    try {
      await c.request("kanban/add", { project: cwd });
      await refreshKanbanAdded();
      // 首次装配看板是最自然的上手时机：板子刚建好、下一眼就要看到四列。
      // 只在**成功之后**弹，失败时用户该先看错误，不该再叠一层引导。
      if (!hasSeenKanbanGuide()) {
        setKanbanProject(cwd);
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
  const removeKanban = async (cwd: string) => {
    const c = clientRef.current;
    if (!c) return;
    try {
      await c.request("kanban/remove", { project: cwd });
      // 移除的正是当前打开的那个项目时，把看板关掉，别留一块读不到数据的空板。
      if (kanbanProject === cwd) setKanbanProject(null);
      await refreshKanbanAdded();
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

  /**
   * 「实验功能」Tab 的宿主接缝。理由同 `hostCall`：只闭合 `clientRef`，空依赖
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
        // 推理遥测：回灌**权威值**（与握手同口径）。开关关掉时必须立刻收拾
        // 本地资源——不清空的话，用户「关掉实验功能」后旧读数仍挂在面板上，
        // 而服务端已经停发新帧，界面看起来像卡死。
        const nextInference = read(INFERENCE_TELEMETRY_FLAG);
        setInferenceTelemetryEnabled(nextInference);
        if (!nextInference) {
          telemetryStoreRef.current?.clearAll();
          // 演示态会临时扩宽右栏：开关关掉后连入口都没有了，宽度必须还原。
          setInferenceDemoMode(false);
          // 正停在「推理速度」Tab 就切回默认 Tab，否则用户会看着一张
          // 没有任何入口能回到的空面板。
          // 走 `changeDetailTab` 而不是直接 `sess.setDetailTab`：切 Tab 的副作用
          // （恢复 trace 可见性、退出演示态）只能有一处实现，绕过去会让用户
          // 关掉开关后 trace 面板再也回不来，直到手动再切一次 Tab。
          if (detailTabRef.current === "inference") changeDetailTabRef.current("subagents");
        }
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
          // 进程已经被杀，留着的监听只会把死帧应用一遍。
          registryRef.current.removeRemotes();
          // 清单/状态跟着开关走：关掉之后切换器要整块消失，而不是留一排灰点。
          void refreshRemoteEnvironments();
          syncActiveClientRef.current();
        }
        return result;
      });
    },
    [],
  );

  /**
   * 图片读取的宿主接缝（`image/read`）。理由同 `hostCall`：只闭合 `clientRef`，
   * 空依赖即稳定。`ChatView` 把它透传给每个气泡/工具卡的 `useImageData`，而那个
   * effect 依赖 `call`——一旦每次渲染换新函数身份，每张图都会重新分片拉取。
   */
  const imageCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
  );

  /**
   * 取回一条被 `compactToolCalls` 截断的 toolCall 的**全文**。
   *
   * 手机端首屏只要摘要（大 `write` 的 50 KB 正文不该跟着首屏过一遍跨境中继），
   * 用户展开卡片时再按 id 补全文。这里用 `replaceItemInPlace` 原地替换该条目：
   * `truncated` 变假、卡片切回完整 `Input`/`Result`，同时**不倒退
   * `lastServerItemId`、不打断正在流式的推理块**。
   *
   * **依赖只闭合稳定的 ref 与 `store`**：`sess` 是 `useSessionState` 每次渲染
   * 返回的新对象，放进依赖数组会让回调每次渲染都换身份，击穿 `ChatItem` 与
   * `HistoryWindow` 的 `memo`。
   */
  const currentIdRef = sess.currentIdRef;
  const loadFullToolItem = useCallback(
    async (itemId: string): Promise<void> => {
      const c = clientRef.current;
      const id = currentIdRef.current;
      if (!c || !id) {
        throw new ConnectionError("disconnected", "not connected");
      }
      const res = await c.request<{ item: Item }>("thread/readItem", {
        threadId: id,
        itemId,
      });
      // 会话已被删时丢弃；期间切到别的会话时仍允许把全文写回旧会话（切回来
      // 不必再拉一次），但只在仍是当前会话时触发重渲染。
      // `mutateSession` 只在真的替换成功（返回非 false）时通知订阅者；
      // 「切到别的会话」时仍写回旧会话，但只有当前会话的订阅者会被唤醒。
      store.mutateSession(id, (session) => {
        const replaced = session.replaceItemInPlace(res.item);
        return replaced && currentIdRef.current === id;
      });
    },
    [currentIdRef, store],
  );

  /**
   * 「远程访问」Tab 的宿主接缝。理由同 `modelCall`：只闭合 `clientRef`，空依赖
   * 即稳定。此前它是在 `<SettingsDialog>` 的 JSX 里内联的箭头函数——每次渲染
   * 一个新身份，面板的读取 effect 跟着重跑；接进 Context 后必须挪出来。
   */
  const remoteCall = useCallback(
    (method: string, params: unknown): Promise<unknown> => {
      const c = clientRef.current;
      if (!c) return Promise.reject(new ConnectionError("disconnected", "not connected"));
      return c.request(method, params);
    },
    [],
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
      remoteCall,
      hostInvoke: defaultHostInvoke,
      modelCall,
      skillsCall,
      mcpCall,
      websearchCall,
      runtimeSettingsCall,
      runtimeSettingsSubscribe,
      kanbanSettingsCall,
      flagsCall,
      imageCall,
      loadFullToolItem,
    }),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 见上：引用恒定
    [],
  );

  const current = sess.currentId ? store.view(sess.currentId) : null;

  /**
   * 会话内搜索（Cmd+F）的三份状态。
   *
   * `searchInput` 是输入框原文，`searchQuery` 是**防抖后**真正喂给 `ChatView` 的
   * 值——每次敲字都会让可见消息重解析 markdown，不防抖长会话会卡。
   */
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchInput, setSearchInput] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  /**
   * 转录**真正的滚动容器**句柄，由 `ChatView` 的 `scrollerRef` 回填。
   *
   * 不能用 App 自己那层 `relative` 容器：它不滚动，`scrollTop` 恒为 0，
   * `initialActiveIndex` 的"视口"会退化成"内容最顶端"，每次打开都跳第一个命中。
   */
  const transcriptRef = useRef<HTMLDivElement>(null);
  const captureTranscriptRef = useRef<(() => void) | null>(null);

  /**
   * 搜索的估算高度簿记。**独立于** `ChatView` 里那本：搜索只需要「未挂载区间
   * 大致在哪」，不需要与渲染的容差收敛同步，分开可避免两处互相干扰。
   */
  const [searchBook] = useState(() => createHeightBook());
  /** `ChatView` 回填的窗口 API：搜索跳转要在事件处理器里命令式开窗。 */
  const transcriptWindowRef = useRef<TranscriptWindowApi | null>(null);

  const search = useTranscriptSearch({
    containerRef: transcriptRef,
    open: searchOpen,
    query: searchQuery,
    // 计数必须覆盖全量历史：窗口化后 DOM 里只有一页。
    items: current?.session.items ?? [],
    structuralVersion: current?.session.structuralVersion ?? 0,
    book: searchBook,
    // 命中多半不在挂载区，必须请求开窗；`ChatView` 那边负责等待挂载后对位。
    onJump: (index) => {
      transcriptWindowRef.current?.requestFocus({
        index,
        before: DEFAULT_LIMITS.buffer,
        after: 3 * DEFAULT_LIMITS.buffer,
      });
    },
  });

  // 输入防抖：只有停手 120ms 才让 ChatView 重新解析 markdown。
  useEffect(() => {
    if (!searchOpen) return;
    const id = setTimeout(
      () => setSearchQuery(searchInput),
      SEARCH_DEBOUNCE_MS,
    );
    return () => clearTimeout(id);
  }, [searchInput, searchOpen]);

  // mark 落地后按视口选当前命中。用 rAF 等一帧，确保 rehype 的输出已在 DOM。
  useEffect(() => {
    if (!searchOpen || searchQuery.trim() === "") return;
    const id = requestAnimationFrame(() => search.reselect());
    return () => cancelAnimationFrame(id);
  }, [searchOpen, searchQuery, search.reselect]);

  const closeSearch = useCallback(() => {
    setSearchOpen(false);
    setSearchInput("");
    setSearchQuery("");
  }, []);

  // 切换会话即关闭：旧 DOM 的命中序号没有意义。
  useEffect(() => {
    closeSearch();
  }, [sess.currentId, closeSearch]);

  /**
   * Cmd/Ctrl+F 的进入条件，收敛进 ref。
   *
   * 监听器只装一次；直接闭包读 state 会读到**首次渲染**时的值（那时会话还
   * 没选上），于是进了会话 Cmd+F 仍然没反应。
   */
  const canSearchRef = useRef(false);
  canSearchRef.current =
    sess.currentId !== null &&
    !prefs.settingsOpen &&
    current?.approval == null;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.key.toLowerCase() !== "f") return;
      if (!canSearchRef.current) return;
      // 拦掉 webview 自带的查找：我们要的是会话内查找条，不是整页查找。
      e.preventDefault();
      setSearchOpen(true);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  // Esc 关闭并清空。
  useEscapeKey(searchOpen, closeSearch);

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
   * `thread/listAll` 的分组变化或连接就绪时重读「哪些项目装了看板」。
   *
   * 这里必须显式依赖 `sess.groups`：`refreshKanbanAdded` 读的是 `groupsRef`、
   * 身份稳定（依赖数组为空），只依赖它是不会在分组变化时重跑的。`sess.workspaces`
   * （`workspace/list`）不参与：入口挂在组头上，而组头只来自 `thread/listAll`。
   *
   * 同时依赖 `status`：手机冷启动先用本地缓存渲染分组，此时连接尚未就绪，首次
   * `kanban/installed` 会失败并把 `kanbanAdded` 置空；随后握手成功且 `thread/listAll`
   * 命中 ETag 返回 `unchanged: true` 时，`sess.groups` 引用不变，若不监听
   * `status === "connected"`，侧栏看板入口就会一直不出现。
   */
  useEffect(() => {
    void refreshKanbanAdded();
  }, [refreshKanbanAdded, sess.groups, status]);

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
   * 把一次尾部/差量读的结果装进视图的分页、用量与总量槽位。
   *
   * 两条路径共用它：握手的**首屏预取**（`applyPrefetchedTail`，`listAll` 还扣着
   * 时就要把内容画上去）与 `selectThread` 的冷开 `readonly_tail`。抄两份注释和
   * 判据迟早会漂，而这里每一条都是踩过的坑（差量不该重建分页、总量只从服务端
   * 来、`hasOlder` 缺省要降级）。
   */
  const adoptReadItems = (
    id: string,
    v: ThreadView_,
    mode: "tail" | "after",
    r: ReadItemsResponse,
  ): void => {
    v.session.upsertItems(Array.isArray(r.items) ? r.items : []);
    // 冷开不会有 live 用量通知（不 resume）：不垫上服务端回传的上一轮快照，
    // `/usage` 就永远显示「没有用量」。
    v.session.adoptPersistedUsage(wireUsageToUsage(r.usage));
    v.session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
    if (mode === "after") {
      // 差量补齐命中时服务端只回增量，分页状态不动（与 `silentTopUp` 同口径）；
      // 只有它明确退化成了尾部窗口才重建。
      if (r.hasOlder === true) {
        const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
        store.mutateThread(id, (view) => {
          view.hasOlder = pg.hasOlder;
          view.oldestItemId = pg.oldestItemId;
        });
      } else {
        // 正文与用量已就地写进 `v`，仍要通知一次：否则首屏预取的内容画不出来。
        store.mutateThread(id, () => {});
      }
      return;
    }
    const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
    store.mutateThread(id, (view) => {
      view.hasOlder = pg.hasOlder;
      view.oldestItemId = pg.oldestItemId;
    });
  };

  /**
   * 把超出预算的空闲会话正文从内存里脱水。
   *
   * 只清正文与分页锚点，`ThreadView` 的元数据（草稿、未读、权限模式、用量、
   * 状态……）与 `Session` 的会话级字段全部保留；下次切回按冷开路径从缓存预填、
   * 再由 resume/readItems 补齐，与冷启动打开该会话完全一致。
   *
   * `keepIds` 是显式豁免：当前会话与**刚切走的**会话。后者必须豁免——它可能还有
   * 在途的 `flushContent` 未落盘，早一步清掉会让下次切回少一份瞬显快照。
   */
  const evictIdleTranscripts = (keepIds: readonly string[]): void => {
    const residentIds: string[] = [];
    const protectedIds = new Set<string>(keepIds);
    if (store.currentId !== null) protectedIds.add(store.currentId);
    for (const id of store.ids()) {
      const v = store.peek(id);
      if (!v) continue;
      if (v.session.items.length > 0) residentIds.push(id);
      // 运行中 / 待审批 / 回合未收尾 / 正在压缩：正文此刻仍在被写入或读取。
      if (
        v.status === "running" ||
        v.status === "awaiting_approval" ||
        v.session.turnActive ||
        v.compacting
      ) {
        protectedIds.add(id);
      }
    }
    // 全量回放进行中的会话：清掉正文会让随后到达的回放帧拼出半截对话。
    for (const id of inFlightResume.current) protectedIds.add(id);
    // 远端：订阅窗口内的会话仍在接收内容帧，淘汰了会留下半截消息流。
    if (isRemoteClient()) {
      for (const id of subWindow.current.current()) protectedIds.add(id);
    }

    for (const victimId of residencyRef.current.selectEvictions({ residentIds, protectedIds })) {
      const v = store.peek(victimId);
      if (!v) {
        residencyRef.current.forget(victimId);
        continue;
      }
      // 返回 false 说明正文本来就是空的（只剩游标/回放位），没有「被清空」可言：
      // 此时记标记会让它谎称有内容被回收，且只能靠后续一次读来消退。
      if (!v.session.evictTranscript()) continue;
      // `confirmedHistory` 的语义是「权威已对过账，迟到的磁盘读不该再注入」。
      // 正文被清空后这个结论不再成立：内存里什么都没有，而盘上还有一份完整快照。
      // 不摘掉它，`prefillFromCache` 会在下面的冷开判据处直接早退，「瞬显快照」
      // 就永远回不来——用户切回被回收的会话会先白屏等一次完整回放。
      confirmedHistory.current.delete(v.session);
      // 远端 plan 判 `none` 时会把缓存游标当续读起点发差量读。锚点之前的历史已经
      // 不在内存里了，这一条差量补不上缺口；记下「刚被回收」，让下次选择退化成
      // 完整尾部读。
      evictedTranscripts.current.add(victimId);
      // 内存里已经没有消息，旧游标指向一段不再存在的历史。
      store.resetPagination(victimId);
      // 移出 warm：下次切回必须走冷开，重新预填 + 对账。
      warm.current.delete(victimId);
      toppedUp.current.delete(victimId);
      residencyRef.current.forget(victimId);
    }
  };

  /**
   * 切（并加载）一个会话。
   *
   * 返回值是**走了哪条路径**（`SelectPath`），只用于握手耗时日志：服务端快路径
   * 是否真的命中，靠 `cache_none` / `full_resume` 的比例就能看出来。
   */
  const selectThread = async (
    id: string,
    opts?: {
      forceResume?: boolean;
      reveal?: boolean;
      /**
       * 握手阶段提前发出的那次 `thread/readItems`（spec §3.1 阶段 3）。
       *
       * 只在这一条会话上生效：`threadId` 不符时一律忽略，按常规路径重读，免得
       * 等一条不相干的读、把本该显示的会话拖成空白。
       */
      prefetched?: PrefetchedTail;
    },
  ): Promise<SelectPath> => {
    // 切会话 = 离开看板。看板是项目级视图、不持有任何会话状态，关掉它不丢数据；
    // 而"点了会话却停在看板上"会让用户以为点击没生效。
    // 放在这个唯一入口而不是侧栏每个点击处：旁支切换、搜索跳转、看板卡片跳转
    // 都复用 `selectThread`，不会漏掉某条路径。
    if (kanbanProject !== null) setKanbanProject(null);
    const prevId = store.currentId;
    if (prevId !== id) {
      selectionRevision.current += 1;
    }
    if (prevId !== id) captureTranscriptRef.current?.();
    // 只有**换了会话**才清附属视图：清空是为了「别把 A 的数据画在 B 上」，
    // 会话没变时（重连重放、点已选中的那一行）不存在错配，清掉纯属打断用户。
    const changed = prevId !== null && prevId !== id;
    store.select(id);
    // 记为最近使用：LRU 淘汰据此决定谁先被回收。
    residencyRef.current.touch(id);
    // 把「已读」上报给服务端：`store.select` 只清了本地蓝点，服务端水位不知道。
    // 不上报的话，下一次 `thread/listAll`（或重连后的 `seed`）会按旧水位把蓝点
    // 重新算回来；另一端也永远收不到 `thread/readStateChanged`，会一直亮着——
    // 那正是用户报的「手机读过、电脑仍亮」。不 await、失败即忽略：已读是一次
    // 幂等收敛，掉一次只会让蓝点多留一会儿，不该阻塞切会话。
    markThreadRead(id);
    sess.setCurrentId(id);
    // 只有调用点声明「这次是用户从侧栏外部导航过来」时才揭示：见函数上方注释。
    if (opts?.reveal === true) {
      revealNonce.current += 1;
      setRevealRequest({ threadId: id, nonce: revealNonce.current });
    }
    // 记到最后看的那条：下次冷启动据此复位（服务端列表仍是否存在的裁决者）。
    writeSelectedThread(localStorage, id);
    // 冷会话先拿缓存内容垫上（有则显示、无则空），随后 resume/readItems 覆盖。
    // 判据是 warm 与在途 resume，与「是否有缓存」无关：预填**不**置 warm，所以
    // 这里不会因为命中缓存而跳过 resume。这里刻意放在下方的早退分支（running
    // 会话走 readItems 而非 resume）之前——那条路径同样要先垫上缓存。
    if (!warm.current.has(id) && !inFlightResume.current.has(id))
      prefillFromCache(id);
    // 切走即把上一条会话的在途内容落盘（切回时预填的就是它）。
    if (prevId && prevId !== id) void flushContent(prevId);
    // 摘要：当前会话与刚切走的那条都豁免（后者可能还有落盘在途）。
    evictIdleTranscripts(prevId ? [id, prevId] : [id]);
    // 用户显式换会话 = 一次真实导航：退出并销毁当前旁问，递增导航代数，迟到的
    // `side/open` 回包不得再把用户拽回已离开的旁问（spec §6.1）。
    sideSessionRef.current.closeSide("session-switch");
    bumpNavRev();
    // 手机端选中会话即收起抽屉，把宽度让回聊天区。
    if (isMobile) sess.setSidebarOpen(false);
    if (changed) {
      // 换会话 = 换视图：轨迹的选中、watch 与草稿之外的一切都随之作废。
      // 先失效再收栏，任何在途回包都不会落进新会话的视图。
      trace.controller.close();
      sess.setPanelOpen(false);
      diff.resetThreadDiff();
    }
    // 换会话的落盘（`store.select` 与各 `setX`）已各自通知订阅者；
    // `sess.setPanelOpen` 是 `useState` setter。故无需全局 `force`。
    // 该对话的子 agent 列表:重进对话时重新拉取,免得依赖"通知一定到过"。
    void sess.refreshSubagents(id);
    // 该对话的后台进程:重进对话时重新拉取。
    void proc.refreshProcesses(id);
    if (changed) {
      // 切对话即关闭详情:详情属于特定进程,留着会指向别的对话的运行结果。
      proc.setOpenProcessId(null);
      proc.setProcessOutput(null);
    }
    // 服务端对本次会话的裁决（spec §4.2）。注意 plan 以 threadId 为键直接查：
    // 被删除的会话不会出现在 listAll 里，靠 summary 反查必然查不到它的 `drop`。
    // `noneNeedsCatchUp`：裁决为 none 的缓存会话仍**可能落后于服务端尾部**——
    // none 只表示「缓存不必作废」，不是「已是最新」（spec §4.2）。锁住这一点后
    // 由下方的只读 readItems 补齐（不打断在途回合），否则会永远停在缓存尾部。
    let noneNeedsCatchUp = false;
    if (isRemoteClient()) {
      const planEntry = syncPlanRef.current.get(id);
      const cached = cacheMetaRef.current.get(id) ?? null;
      // 这条会话的正文刚被 LRU 回收过（见 `evictIdleTranscripts`）。它内存里是空的，
      // 但盘上有完整快照；此时**不能**把缓存游标当成续读起点——锚点之前的历史已经
      // 不在内存里，差量读补不回那段缺口，界面会只剩缓存之后的新帧。
      const wasEvicted = isEvictedAndEmpty(id);
      const view = store.peek(id);
      if (view) {
        const summary =
          sess.pinned.find((t) => t.thread_id === id) ??
          sess.groups
            .flatMap((g) => g.threads)
            .find((t) => t.thread_id === id) ??
          null;
        // 先取服务端裁决（plan 覆盖该会话时以它为准，否则按 listAll 版本兜底）。
        const resolved =
          planEntry?.action ??
          resolveSyncPlan({ plan: syncPlanRef.current, summary, cached });
      // 第二阶段（spec §3.2）删掉了这里唯一的客户端例外：过去「缓存被裁过 ⇒ 即使
        // 服务端正确判 none 也强升 full」。那条规则让每个长会话的冷开都要整段重放，
        // 正是本阶段要消除的最大开销。头部的缺口改由分页承载——缓存尾部直接渲染，
        // 缺的头在下方按 `hasOlder` + `beforeItemId` 按需补（见 `loadOlderItems`）。
        // 故裁决重新只回答一个问题：缓存内容是否仍属于服务端当前世代。
        const action: SyncAction = resolved;
        // 把缓存条目的已知世代先记为本地已知世代：否则本会话首见时
        // `session.contentEpoch` 仍是 null，`full`（世代已变）会被 adoptEpoch
        // 当作"首见"只记录、不作废，幽灵内容留在屏上（spec §4.2）。
        // 老条目缺 `contentEpoch`（未知）时不播种 ⇒ 保持 null ⇒ 只记录不作废，
        // 「缺字段=保守」且不误删内容。
        if (
          cached?.contentEpoch != null &&
          view.session.contentEpoch === null
        ) {
          view.session.contentEpoch = cached.contentEpoch;
        }
        if (action === "drop") {
          // 会话已不存在：丢掉本地状态与缓存，回落第一条。
          store.drop(id);
          residencyRef.current.forget(id);
          evictedTranscripts.current.delete(id);
          // 会话已删：它名下若还有在途回放的看门狗，必须一并停机，防定时器泄漏。
          syncWatchdogs.current.get(id)?.stop();
          syncWatchdogs.current.delete(id);
          cacheMetaRef.current.delete(id);
          void getContentStore().delete(id);
          cachedAt.current.delete(id);
          persistedFp.current.delete(id);   // store.peek 已为 undefined，
                                            // flushContent 会提前返回，不会自己清
          syncMetaIndex();                  // 同上：flushContent 不会替它清索引
          if (sess.currentIdRef.current === id) {
            const first =
              sess.pinned[0] ?? sess.groups.flatMap((g) => g.threads)[0];
            if (first) return selectThread(first.thread_id);
            return "empty";
          }
          return "unknown";
        }
        const epoch = planEntry?.epoch ?? summary?.content_epoch ?? 0;
        if (action === "none" && cached && !wasEvicted) {
          // 缓存有效：不必整段重放，但**不表示已是最新**——用户手上的内容很可能
          // 落后于服务端尾部（两端并存的常态，spec §4.2/§7.2）。置 `warm` 让下方
          // 的 resume 守卫接管，同时**置位补齐标记**：下方会为它做一次只读
          // `thread/readItems`（不打断任何在途回合），把落后的尾部补回来。
          // 注意这一支只在 `wasEvicted === false` 时进来：被回收过的会话内存里
          // 是空的，沿用缓存游标发差量读会留下「锚点之前的缺口」。
          view.session.adoptEpoch(epoch, cached.lastServerItemId);
          warm.current.add(id);
          noneNeedsCatchUp = true;
          // 被裁过的缓存：头部本来就不在盘上。把这一事实投影成分页态，冷开即可
          // 显示「加载更早消息」并按需补头（spec §3.2 第 2 点）。游标必须是
          // **服务端** id，故取 `firstServerItemId()`（跳过 notice/reasoning/local-*）
          // 而不是首条 item——那段可能正是本地伪项。README:在 adoptEpoch 之后取，
          // 这样 `lastServerItemId` 已经是缓存锚点。
          if (cached.trimmed) {
            view.hasOlder = true;
            view.oldestItemId = view.session.firstServerItemId();
          }
        } else {
          // full：按世代作废。epoch 取服务端的权威值（0 仅表示"未知"，用于触发作废）。
          view.session.adoptEpoch(epoch, null);
          // 内容整段作废 ⇒ 分页游标也失效：留着旧游标会去翻一段已不存在的历史。
          // `forceResume`（stale_context）同样走这里，符合 spec §3.3 第 3 点。
          store.resetPagination(id);
        }
      }
    }
    // **看**一个运行中的会话绝不走 `thread/resume`：resume 会先中断在跑的
    // turn（服务端 `interrupt_and_wait_for_persist`），而「点开看一眼」是纯
    // 被动动作，不该有把别人打断的副作用。改用只读的 `thread/readItems` 补齐
    // 内容，之后靠既有的通知流继续跟新。这对桌面端同样成立——桌面端过去没有
    // 这层保护（它被 `isRemoteClient()` 关在远端分支里），于是点开一张正在跑
    // 的看板卡就会把它打断。
    const curView = store.peek(id);
    const running =
      curView?.status === "running" || curView?.status === "awaiting_approval";

    // Remote-only (S2): keep this thread in the warm subscription window.
    // Desktop (stdio) never subscribes: its single client receives everything.
    //
    // `forceResume`（stale_context 重同步）：锚点失效意味着服务端内容已整段变化，
    // 必须走**全量** resume 重新对账。此前的 warm / 订阅窗口 / running 三道早退都会
    // 让 resume 永不发生（当前会话必在订阅窗口内），故置位时全部跳过（spec §7.3）。
    if (isRemoteClient()) {
      const inWindow = subWindow.current.has(id);
      const win = subWindow.current.touch(id);
      const c0 = clientRef.current;
      // 握手的首屏预取已经为这条会话发过一次读（`mode: "tail" | "after"`）。下面
      // 几条补齐分支若各自再发一遍，重连就会把「每连接一次」变成两三次，故先
      // 记下来供各分支复用。只认同一条会话：换了目标就是在补另一条。
      const prefetchedHere: PrefetchedTail | undefined =
        opts?.prefetched && opts.prefetched.threadId === id
          ? opts.prefetched
          : undefined;
      // 预取已经被上面的补齐分支收下（`catchingUp` / `silentTopUp`）：下面的
      // warm 早退别再收第二遍——同一条回包落地两次虽然幂等，但会让「谁负责这条
      // 读」变成两处，日后改一处必然漏另一处。
      let prefetchConsumed = false;
      if (c0) {
        void c0.request("thread/subscribe", { threadIds: win }).catch(() => {});
        // 冷+在跑（原逻辑）：内容确定要被替换，收紧门槛。
        const catchingUp = !inWindow && running && !opts?.forceResume;
        // plan 判 none 的缓存会话：服务端已判缓存有效（spec §4.2），落后是正常
        // 并存形状（§7.2）——故补齐是**静默**的，不挂「正在同步」也不拦发送，
        // 但仍要补一次尾部，否则用户永远停在缓存尾部却以为内容是最新的。
        // 每连接每会话只补一次：`toppedUp` 在 `connect()` 建新客户端时清空，故任何
        // 一次重连都会重补；`forceResume` 例外（那是 stale_context 触发的全量重放，
        // 另行会发 `thread/resume`，再补一次只读 `readItems` 是多余的）。
        const silentTopUp =
          noneNeedsCatchUp &&
          !catchingUp &&
          !toppedUp.current.has(id) &&
          !opts?.forceResume;
        if (silentTopUp) toppedUp.current.add(id);
        if (catchingUp || silentTopUp) {
          const after = store.peek(id)?.session.lastServerItemId ?? null;
          // 对账开始：内容随时可能是旧的，UI 与发送门槛据此收紧（spec §5.1）。
          if (curView && !silentTopUp) store.setSyncState(id, "syncing");
          // 握手已经为**这条会话**发过一次读（首屏预取）：静默补齐是对同一件事
          // 的第二遍，复用它即可。重复一遍不会错（`upsertItems` 幂等），但重连
          // 路径会把每连接的补齐读从一条变成两条——`toppedUp` 的「每连接一次」
          // 契约就名存实亡了。只认同一条会话：换了目标就是在补另一条。
          const reusedTopUp = prefetchedHere;
          // 复用预取的**尾部**读时，分页必须按它重建（尾部窗口给的是权威边界）；
          // 差量读则与下面的 `after` 判定同口径。
          const reuseMode = reusedTopUp?.mode;
          if (reusedTopUp) prefetchConsumed = true;
          void (async () => {
            let failed: unknown = null;
            try {
              const r = await (reusedTopUp
                ? reusedTopUp.promise
                : c0.request<ReadItemsResponse>(
                    "thread/readItems",
                    // 这个分支只在 `isRemoteClient()` 内（见上方 `if`），故一律带
                    // `compactToolCalls`：首屏补差量时大 toolCall 只回摘要。
                    after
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
                        },
                  ));
              if (store.peek(id)) {
                store.mutateThread(id, (v) => {
                  v.session.upsertItems(r.items);
                  // 远端的补齐读一律有界（`initialSize`）。`after` 正常命中时服务端只
                  // 回增量，分页状态不动；否则 `after` 缺失或锚点失效退化成了尾部
                  // 窗口，`v.hasOlder`/`v.oldestItemId` 必须按这次回包重建，否则用户
                  // 拿到一段被截断的尾部却翻不到更早的历史。
                  if (reuseMode === "tail" || !after || r.hasOlder === true) {
                    const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
                    v.hasOlder = pg.hasOlder;
                    v.oldestItemId = pg.oldestItemId;
                  }
                  // 这条路径上不会有 live 用量通知（会话在跑、只读补齐、不 resume）：
                  // 不垫上服务端回传的上一轮快照，`/usage` 就永远显示「没有用量」。
                  v.session.adoptPersistedUsage(wireUsageToUsage(r.usage));
                  // 累计值同理：它是会话历史之和，只从服务端来，本地无从推导。
                  v.session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
                });
              }
            } catch (e) {
              // 补齐是附加能力：读失败就保留已有内容。但要记下来——否则下面那个
              // `finally` 会把它当成「已对账」，用户看到的是「既不加载也不报错」。
              failed = e;
            } finally {
              // 无论成败都必须收敛，否则用户会永久卡在"正在同步"（spec §11 风险 3）。
              if (store.peek(id)) {
                if (!silentTopUp) {
                  if (failed === null) {
                    store.setSyncState(id, "synced");
                    // 该会话已与服务端对过账：去掉"这是缓存"的标注（spec §5.3）。
                    // 静默补齐保留标注：内容仍源自缓存，离线时理应继续标注（§5.3）。
                    cachedAt.current.delete(id);
                  } else if ((store.peek(id)?.session.items.length ?? 0) === 0) {
                    // 没补到任何内容又失败了：这才是真的没东西可看。
                    // 有内容时不打扰——用户手上至少不是一片空白。
                    store.setSyncState(id, "failed", formatError(failed));
                  } else {
                    // 有内容但补齐失败：既不显示失败占位（有内容不打扰），也不能
                    // 说「已对账」。取 synced 是为了不让发送被永久拦住——内容已经
                    // 能看，用户发送是合理的。
                    store.setSyncState(id, "synced");
                  }
                }
              }
            }
          })();
        }
      }
      // Already warm, or caught up via readItems above → view-only swap.
      // `forceResume` 例外：全量重同步必须落到下面的 resume 分支（spec §7.3）。
      if ((inWindow || running) && !opts?.forceResume) {
        // 预取的是这条会话、而它已经在订阅窗口里：这条读就是它「落后于服务端
        // 尾部」的那一截（`noneNeedsCatchUp` 的缓存会话，或一条差量）。过去这里
        // 直接早退、由上面的静默补齐另发一条，等于同一次补齐打两遍线。现在把
        // 预取的结果收下，不再等第二条。
        if (prefetchedHere && curView && !prefetchConsumed) {
          void prefetchedHere.promise
            .then((r) => {
              // 期间切了会话/换了连接：这条结果不再属于当前视图。
              if (store.peek(id) !== curView || clientRef.current !== c0) return;
              adoptReadItems(id, curView, prefetchedHere.mode, r);
              cachedAt.current.delete(id);
              store.setSyncState(id, "synced");
            })
            // 预取失败：保留缓存内容，交给下一次重连或用户手动重试。不在这里
            // 翻成失败态——有内容时不该打扰（与所有补齐分支同口径）。
            .catch(() => {});
        }
        return running ? "running_read" : noneNeedsCatchUp ? "cache_none" : "warm";
      }

      // 第二阶段（spec §3.3）：冷开一个远端会话**不再 resume**。resume 会在服务端
      // 建出完整 agent 运行环境（系统提示词、工具、MCP、工作区）并把整条长历史切片
      // 回放——用户只是想看一眼最近几条消息，却要等完整初始化 + 全量中继传输。
      // 改为只读尾部：一条有界的 `thread/readItems({ limit })`，零运行环境开销；
      // 运行环境留到用户真正要发消息/看 diff 时再轻量激活（`ensureRuntimeActive`）。
      //
      // 只有**真正冷**的会话走这里：命中缓存（`none`）的会话上方已置 warm 并做过
      // 静默尾部补齐，不能再被这里当成冷开——那会用一次范围受限的尾部读覆盖掉
      // 缓存已经渲染好的内容与其 `hasOlder`（裁剪缓存的头部缺口就丢了）。
      // `forceResume` 例外：它必须重新读一次尾部（spec §3.3 第 3 点）。
      //
      // 块 A 已为 full/forceResume 做过 adoptEpoch + resetPagination，这里只补内容。
      const tailClient = clientRef.current;
      if (tailClient && (!warm.current.has(id) || opts?.forceResume)) {
        const v = store.view(id);
        const slot = activeSlotRef.current;
        store.setSyncState(id, "syncing");

        // 停掉该会话可能残留的旧看门狗，避免旧计时器误伤本次冷开。
        syncWatchdogs.current.get(id)?.stop();
        let settled = false;
        const currentAttempt = () =>
          !settled &&
          clientRef.current === tailClient &&
          store.peek(id) === v &&
          activeSlotRef.current === slot;
        const clearWatchdog = (wd: Watchdog) => {
          wd.stop();
          if (syncWatchdogs.current.get(id) === wd) {
            syncWatchdogs.current.delete(id);
          }
        };
        const watchdog = createWatchdog(SYNC_IDLE_TIMEOUT_MS, () => {
          if (!currentAttempt()) return;
          settled = true;
          clearWatchdog(watchdog);
          if (v.session.items.length === 0) {
            failSync(id, tr("app.loadTimeout"));
          } else {
            store.setSyncState(id, "synced");
          }
        });
        syncWatchdogs.current.set(id, watchdog);
        store.setSyncState(id, "syncing");
        // 握手时已经提前发出过一次读（spec §3.1 阶段 3）：复用那个**在途**
        // promise，不顺着 `listAll` 重发一遍。这是首屏省掉一个中继 RTT 的全部
        // 意义所在——**无论**它是否已在早落地分支里装过内容都要复用：早落地只
        // 负责「列表还没回来就先画出来」，`warm`/`confirmedHistory`/落盘这些
        // 对账后的记账仍由这里统一完成，重发则是纯浪费。
        //
        // 只认 `threadId` 相符的那条：目标被删/用户换了会话时，等一条不相干的
        // 读会把本该显示的会话拖成空白。
        const reused = prefetchedHere;
        // 预取读的形态决定分页口径（差量不该重建分页）；这里现发的读恒为尾部。
        const readMode: "tail" | "after" = reused ? reused.mode : "tail";
        void (async () => {
          try {
            const r = await (reused
              ? reused.promise
              : tailClient.request<ReadItemsResponse>("thread/readItems", {
                  threadId: id,
                  limit: REMOTE_HISTORY_LIMITS.initialSize,
                  // 手机端冷开首屏：这一条是省流量的主战场。
                  compactToolCalls: true,
                }));
            // 快照校验：切了客户端、会话被换掉或删掉、已换到别的槽位、或已超时 ⇒ 丢弃。
            if (!currentAttempt()) return;
            settled = true;
            clearWatchdog(watchdog);
            adoptReadItems(id, v, readMode, r);
            cachedAt.current.delete(id);
            confirmedHistory.current.add(v.session);
            warm.current.add(id);
            // 完整尾部读已把内存与盘上内容对齐：这条会话不再处于「被回收」状态。
            evictedTranscripts.current.delete(id);
            // 当服务端明确告知没有更早历史时，本次尾部读就是权威快照：若会话已在
            // 服务端被清空（items 为空），`authoritative: true` 会清掉本地残留缓存。
            const authoritative = !(v.hasOlder === true);
            // 收尾的两笔状态一起写：分两次通知会让首屏多渲染一遍。
            store.mutateThread(id, (view) => {
              view.syncState = "synced";
              // 只读态：服务端可能没有这条会话的内存 agent。但若会话正在跑/待审批，
              // 服务端必然已持有它（否则无从运行），故记 active——这样 `send()` 不会
              // 去清掉一条合法设置的 activationError，也不会白发一次 skipHistory。
              view.runtimeState = running ? "active" : "cold";
            });
            void flushContent(id, { authoritative });
          } catch (e) {
            if (!currentAttempt()) return;
            settled = true;
            clearWatchdog(watchdog);
            // 失败态与 resume 路径同口径：有内容不打扰（保留已渲染的缓存/实时尾巴），
            // 一片空白才显示失败占位，并给用户一个重试入口。
            if (v.session.items.length === 0) {
              failSync(id, formatError(e));
            } else {
              store.setSyncState(id, "synced");
            }
          }
        })();
        return "readonly_tail";
      }
    }
    if (running && !isRemoteClient()) {
      // A concurrent full read must not reset the resume's replay-id collector.
      if (inFlightResume.current.has(id)) return "running_read";
      // 桌面端同样成立：**看**一个运行中的会话绝不走 `thread/resume`（resume 会先
      // 中断在跑的 turn），改用只读的 `thread/readItems` 补齐内容。
      // 快照仅是提示；首次确认必须取全量，不能把先到的 live tail 当成完整历史。
      // （远端 running 已在上面的远端分支内处理并早退；唯一走到这里的远端情形是
      // `forceResume`——那是 stale_context 触发的全量重放，必须落到 resume。）
      const c0 = clientRef.current;
      if (c0) {
        // A bounded snapshot may contain only the tail: an incremental cursor
        // would permanently skip its missing head. Keep this read-only (no resume).
        const target = store.peek(id)?.session;
        const slot = activeSlotRef.current;
        const fullSnapshot = !target || !confirmedHistory.current.has(target) ||
          cacheMetaRef.current.get(id)?.trimmed === true;
        const after = fullSnapshot ? null : target?.lastServerItemId ?? null;
        void (async () => {
          try {
            const r = await c0.request<{
              items: Item[];
              usage?: WireUsage | null;
              totals?: WireTotals | null;
            }>(
              "thread/readItems",
              after ? { threadId: id, afterItemId: after } : { threadId: id },
            );
            const v = store.peek(id);
            if (v && v.session === target && clientRef.current === c0 && activeSlotRef.current === slot &&
                !inFlightResume.current.has(id)) {
              confirmedHistory.current.add(v.session);
              evictedTranscripts.current.delete(id);
              store.mutateThread(id, (view) => {
                if (fullSnapshot) {
                  // Re-establish server order without deleting live items that
                  // arrived while the read-only snapshot was in flight.
                  view.session.beginReplay();
                  view.session.apply({ method: "items/completed", params: { thread_id: id, items: r.items } });
                  view.session.endReplay();
                } else view.session.upsertItems(r.items);
                // 同远端分支：这是运行中会话唯一的数据来源。
                view.session.adoptPersistedUsage(wireUsageToUsage(r.usage));
                view.session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
              });
            }
          } catch {
            // 补齐是附加能力:读失败就保留已有内容,不改动会话状态。
          }
        })();
      }
      return "running_read";
    }
    if (
      (warm.current.has(id) || inFlightResume.current.has(id)) &&
      !opts?.forceResume
    ) {
      // warm → 只切视图。其中 plan 判 `none` 的缓存会话单独记成 `cache_none`：
      // 那正是快路径命中的样本，与「本来就在订阅窗口里」的 warm 不是一回事。
      return noneNeedsCatchUp ? "cache_none" : "warm";
    }
    const c = clientRef.current;
    if (!c) return "unknown";
    const slot = activeSlotRef.current;
    const localPreparation = !isRemoteClient() && usesLocalPaths(slot);
    const coldView = store.view(id);
    // 原语义：重置激活错误；只有它本来就非空时才顺带清 `lastError`（业务错误
    // 与激活失败无关，不能被这次冷开顺手抹掉）。
    if (coldView.activationError !== null) {
      store.mutateThread(id, (view) => {
        view.session.lastError = null;
        view.activationError = null;
      });
    }
    inFlightResume.current.add(id);
    // Preparing the project is not replaying history. Start the history idle
    // budget only when the resume request actually leaves this client.
    let watchdog: Watchdog | undefined;
    let replayStarted = false;
    const replaySession = coldView.session;
    // A correlation token is not a credential. Older WebViews may lack randomUUID.
    let token: string;
    try { token = globalThis.crypto?.randomUUID?.() ?? ""; } catch { token = ""; }
    if (!token) token = `history-${Date.now()}-${Math.random().toString(16).slice(2)}`;
    let releaseHistory: () => void = () => {};
    const historyReady = new Promise<void>((resolve) => { releaseHistory = resolve; });
    let reconciled = false;
    let authoritative = false;
    const currentAttempt = () => clientRef.current === c &&
      store.peek(id)?.session === replaySession &&
      pendingResumes.current.get(id)?.token === token;
    // 失败句子的**动作提示只在这里写一次**：运行环境激活失败后没有就地重试的
    // 控件（通知条与 `retryCurrentActivation` 已随托管控制面删除），用户能做的
    // 只有重新选一次会话。`reason` 因此只描述事实，不再自带「请重试准备」这类
    // 指向已删除操作的措辞。
    const activationFailed = (reason: string) => {
      if (!currentAttempt()) return;
      store.mutateThread(id, (view) => {
        view.activationError = reason;
        view.session.lastError = tr("app.runtimeNotReady", { reason });
      });
      warm.current.delete(id);
    };
    const finishHistory = (confirmed = false) => {
      if (!replayStarted || reconciled || !currentAttempt()) return;
      reconciled = true;
      confirmedHistory.current.add(replaySession);
      watchdog?.stop();
      const replayed = replaySession.endReplay();
      // A correlated completion explicitly confirms even an empty transcript.
      // Legacy servers without that signal keep the no-frames safety guard.
      authoritative = replayed !== null && (confirmed || replayed.size > 0);
      if (authoritative && replayed !== null) replaySession.dropStale(replayed);
      store.setSyncState(id, "synced");
      cachedAt.current.delete(id);
      void flushContent(id, { authoritative });
      releaseHistory();
    };
    // Defer execution one microtask so even a synchronous transport reply sees
    // its barrier registered. The promise always resolves: background failures
    // are rendered below, never left as unhandled rejections.
    const activation = Promise.resolve().then(async (): Promise<boolean> => {
      try {
        if (!currentAttempt()) return false;
        store.setSyncState(id, "syncing");
        replayStarted = true;
        replaySession.beginReplay();
        watchdog = createWatchdog(SYNC_IDLE_TIMEOUT_MS, () => {
          if (currentAttempt()) failSync(id, tr("app.loadTimeout"));
        });
        syncWatchdogs.current.set(id, watchdog);
        const resumed = await c.request<{
          permission_mode?: ThreadMode;
          reasoning_effort?: string | null;
        }>("thread/resume", {
          threadId: id,
          ...(!isRemoteClient() ? { historyFirst: true, historyToken: token } : {}),
        });
        finishHistory();
        if (clientRef.current !== c || pendingResumes.current.get(id)?.token !== token) return false;
        // 删除竞态:resume 在途时用户可能已删掉该冷 thread,此时不能再把它
        // 加回 warm(会复活已删 id)。peek 不创建视图,仅判断是否仍存在。
        const view = store.peek(id);
        if (!view || view.session !== replaySession) return false;
        warm.current.add(id);
        // 全量 resume 已重建正文（含盘上快照），「被回收」标记到此失效。
        evictedTranscripts.current.delete(id);
        // 子 agent 列表必须**在这里**再拉一次。
        //
        // `selectThread` 开头的那次 `refreshSubagents` 跑在 resume 之前，而服务端的
        // `agent/children/list` 先过 `require_known_thread`，`threads` 表又只在
        // resume/start 时插入——那次请求必被 `-32011` 拒，拒绝被静默吞掉。服务端
        // 现在会在 resume 里自己建守望者，所以推送链路已经通了；但推送只在列表
        // **变化**时才发生（首帧被跳过，因为同一份表已经同步返回给调用方），因此
        // 首屏这份列表仍得由客户端自己拉一次，否则右侧栏要等到下一次状态变化才
        // 有内容。现在会话已登记，这一次拿得到真表。
        void sess.refreshSubagents(id);
        // 对账完成：内容已是服务端权威，解禁发送并去掉"这是缓存"的标注（spec §5.1/§5.3）。
        store.setSyncState(id, "synced");
        cachedAt.current.delete(id);
        // 不要挪进 `if (authoritative)`：false 时仍然要落盘（那是预填内容），
        // 只是不授权删除。
        void flushContent(id, { authoritative });
        // 响应直接带权威 mode：一次请求即定,不受 listAll 快照的竞态/失败影响
        // （「手机上打开会话时 YOLO 概率性没同步过来」的修复点）。
        const fromResponse = permissionModeFromResponse(resumed);
        // effort 同样以 resume 回包为权威：服务端报的是**实际建出**的 agent 的生效
        // **值**（清过覆盖时 meta 是 null，但工厂已回落条目默认，故回包仍是实际值）。
        // 这个值是「生效值」而非「覆盖值」——无覆盖时它就等于条目默认，本字段便
        // 无法自己区分两者。控件（ModelPicker）拿清单里的条目默认与之比对折回覆盖：
        // 相等即当「无覆盖」，显示「未设置（继承 X）」，不会把默认档错误打勾。故这里
        // 如实记下服务端报告的值即可（旧服务端不带该字段时记 null）。
        store.mutateThread(id, (updated) => {
          if (fromResponse !== null) updated.mode = fromResponse;
          updated.reasoningEffort =
            typeof resumed.reasoning_effort === "string"
              ? resumed.reasoning_effort
              : null;
        });
        // listAll 只是附属兜底，不能阻塞内容同步收尾或连接握手。
        // 重连/删除后晚到的列表也不能再修改旧视图。
        void sess.refreshThreads().then((gs) => {
          if (gs !== null && clientRef.current === c && store.peek(id) === view) {
            store.setMode(id, modeForThread(gs, sess.pinned, id) ?? view.mode);
          }
        }).catch(() => {
          // 内容已成功加载；附属刷新失败不能将其标为同步失败。
        });
        return true;
      } catch (e) {
        if (clientRef.current !== c || pendingResumes.current.get(id)?.token !== token) return false;
        replaySession.endReplay();
        // A runtime failure is not a transcript failure once replay is confirmed.
        const view = store.peek(id);
        if (view?.session === replaySession) {
          if (reconciled || !replayStarted) {
            activationFailed(
              localPreparation ? tr("app.activationFailed") : formatError(e),
            );
          } else {
            failSync(id, formatError(e));
            // Disposal may reject replay before the replacement client is
            // created. Preserve the same local recovery gate even after this
            // attempt's finally removes its pending entry.
            if (localPreparation && e instanceof ConnectionError) {
              activationFailed(tr("app.activationFailed"));
            }
          }
        }
        return false;
      } finally {
        // 停机是硬要求：不停的话，一次成功的加载会被这个定时器在 15s 后
        // 反向判成失败。
        watchdog?.stop();
        // 只摘**自己这条**条目。重试路径允许「上一趟仍在途」时再发一趟
        // （`forceResume` 跳过全部早退），若无条件 `delete(id)`，先落定那趟会
        // 把后起那趟的条目删掉，后者的续命信号就此丢失、健康回放被 15s 判死。
        if (syncWatchdogs.current.get(id) === watchdog) {
          syncWatchdogs.current.delete(id);
        }
        if (pendingResumes.current.get(id)?.token === token) {
          pendingResumes.current.delete(id);
          inFlightResume.current.delete(id);
        }
      }
    });
    pendingResumes.current.set(id, {
      token, client: c,
      historyReady: () => finishHistory(true), activation,
    });
    store.setSyncState(id, "syncing");
    await Promise.race([activation, historyReady]);
    // 走到这里说明这是一次全量 resume（缓存快路径的早退都在上面）。
    return "full_resume";
  };

  /**
   * 向上翻页：补拉当前已加载历史**前面**的那一页（spec §3.4 第 2 点）。
   *
   * 与冷开尾部读取互补：尾部读只拿 `initialSize`（60）条，头部更早的历史按需
   * 用 `beforeItemId` 分页补（`pageSize` 100）。这是一次纯只读读，**绝不**建运行
   * 环境，也绝不碰 `lastServerItemId`（`prependItems` 只动头部）。
   *
   * 竞态防护就是快照三件套：发起时的 `(client, epoch, cursor)`。返回后任一变化
   * （换了连接、世代被作废、游标已被别的流程推进）都说明这一页已经不该落进当前
   * 视图——静默丢弃比错拼一段历史安全得多。
   */
  const loadOlderItems = async (id: string): Promise<void> => {
    const v = store.peek(id);
    const client = clientRef.current;
    const remote = isRemoteClient();
    // 页长按客户端取值：远端经 relay 走 `REMOTE_HISTORY_LIMITS`（20/10），桌面本地
    // 仍用 `DEFAULT_LIMITS`（100/60）。桌面目前被下面的 `!remote` 早退挡在分页之外，
    // 但 `else` 分支必须留成桌面口径——否则一旦那道门被放松，桌面会静默拿到远端的
    // 小页长，正是 spec §3 非目标（"桌面行为必须不变"）要防的。
    const pageLimit = remote
      ? REMOTE_HISTORY_LIMITS.pageSize
      : DEFAULT_LIMITS.pageSize;
    const tailLimit = remote
      ? REMOTE_HISTORY_LIMITS.initialSize
      : DEFAULT_LIMITS.initialSize;
    if (!remote || !v || !client) return;
    if (!v.hasOlder || v.loadingOlder || !v.oldestItemId) return;
    const epoch = v.session.contentEpoch;
    const cursor = v.oldestItemId;
    store.mutateThread(id, (view) => {
      view.loadingOlder = true;
      view.olderError = null;
    });
    // 仍是「同一次翻页」的判据：连接、会话实例、世代、游标四者未变。
    const stillCurrent = () =>
      clientRef.current === client && store.peek(id) === v &&
      v.session.contentEpoch === epoch && v.oldestItemId === cursor;
    try {
      const r = await client.request<ReadItemsResponse>("thread/readItems", {
        threadId: id,
        beforeItemId: cursor,
        limit: pageLimit,
        // 走到这里必然 `remote`（上方早退），故一律压缩。
        compactToolCalls: true,
      });
      if (!stillCurrent()) return;
      if (r.anchorMissing) {
        // 锚点已不在服务端日志里（期间被压缩/重写）：游标作废，重置分页并按尾部
        // 重新拉一次，用户仍能继续往前翻（spec §3.4）。
        store.resetPagination(id);
        await readTailIntoView(id, v.session, tailLimit);
        return;
      }
      const added = v.session.prependItems(Array.isArray(r.items) ? r.items : []);
      const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
      // 空页却仍说「还有更早」：服务端异常，若照信就会永远重发同一条空请求。
      const hasOlder =
        added === 0 && (r.items?.length ?? 0) === 0 ? false : pg.hasOlder;
      store.mutateThread(id, (view) => {
        view.hasOlder = hasOlder;
        view.oldestItemId = pg.oldestItemId;
        view.olderError = null;
      });
    } catch (e) {
      if (!stillCurrent()) return;
      store.setOlderError(id, formatError(e));
    } finally {
      // 只清**当前那个**视图的在途标记：会话被换掉时新视图有自己的状态。
      if (clientRef.current === client && store.peek(id) === v) {
        store.mutateThread(id, (view) => {
          view.loadingOlder = false;
        });
      }
    }
  };

  /**
   * 把尾部 `limit` 条读进某个视图（供 anchorMissing 重拉与冷开共用口径）。
   *
   * 只负责内容与分页元数据；调用方自己决定 `syncState` / `runtimeState`。快照
   * 判据同样在返回后复查，任何更换都丢弃。
   */
  const readTailIntoView = async (
    id: string,
    target: Session,
    limit: number,
  ): Promise<void> => {
    const client = clientRef.current;
    if (!client) return;
    const v = store.peek(id);
    if (!v || v.session !== target) return;
    const r = await client.request<ReadItemsResponse>("thread/readItems", {
      threadId: id,
      limit,
      // 桌面端与手机端共用这条函数：只有手机端经中继，才值得压缩。桌面的
      // 响应必须与加参数前逐字节一致（spec §3 非目标）。
      ...(isRemoteClient() ? { compactToolCalls: true } : {}),
    });
    if (clientRef.current !== client || store.peek(id) !== v || v.session !== target) return;
    const items = Array.isArray(r.items) ? r.items : [];
    const pg = derivePaginationFromRead(r, v.session.firstServerItemId());
    store.mutateThread(id, (view) => {
      view.session.upsertItems(items);
      view.hasOlder = pg.hasOlder;
      view.oldestItemId = pg.oldestItemId;
    });
  };

  /**
   * 轻量激活运行环境（spec §3.5）。
   *
   * 手机端冷开只读历史时**不**建 agent；只有用户真正要做依赖它的动作（发消息、
   * 看 diff、看子任务）时才发一次 `thread/resume({ skipHistory: true })`——建环境
   * 但**跳过历史回放**，避免把已经读过的那段再传一遍。
   *
   * 返回 `true` 表示服务端现在持有这条会话的 agent，可以直接 `turn/start`。
   *
   * 并发复用走 `pendingResumes`：连点两次只发一条 resume，也顺带让 `send()` 里既有
   * 的那套等待块（提示语、保留草稿、切会话取消、就绪自动续发）原样接管。
   */
  const ensureRuntimeActive = async (id: string): Promise<boolean> => {
    if (!isRemoteClient()) return true;
    const existingView = store.peek(id);
    if (!existingView) return false;
    if (existingView.runtimeState === "active") return true;
    // 正在跑/待审批的会话，服务端必然已持有 agent（否则无从运行）；顺手记成
    // active，后续调用直接命中上面的快速路径。
    if (existingView.status === "running" || existingView.status === "awaiting_approval") {
      existingView.runtimeState = "active";
      return true;
    }
    // 已有一次在途激活（可能是另一个调用点发起的）：复用同一个结果，不重发。
    const pending = pendingResumes.current.get(id);
    if (pending) return pending.activation;
    const c = clientRef.current;
    if (!c) return false;
    const view = existingView;
    let resolveActivation: (ok: boolean) => void = () => {};
    const activation = new Promise<boolean>((res) => { resolveActivation = res; });
    let token: string;
    try { token = globalThis.crypto?.randomUUID?.() ?? ""; } catch { token = ""; }
    if (!token) token = `activation-${Date.now()}-${Math.random().toString(16).slice(2)}`;
    // 先登记再发请求：`send()` 紧随其后读 `pendingResumes`，必须当场拿到这一条。
    // `historyReady` 是空实现——轻量激活不回放任何历史，没有「历史就绪」这回事；
    // `send()` 只用 `activation`，不碰 `historyReady`（见其等待块）。
    pendingResumes.current.set(id, {
      token, client: c,
      historyReady: () => {}, activation,
    });
    store.setRuntimeState(id, "activating", null);
    let timer: number | undefined;
    try {
      const resumed = await Promise.race([
        c.request<{ permission_mode?: ThreadMode; reasoning_effort?: string | null }>(
          "thread/resume",
          { threadId: id, skipHistory: true },
        ),
        new Promise<"timeout">((resolve) => {
          timer = window.setTimeout(() => resolve("timeout"), SYNC_IDLE_TIMEOUT_MS);
        }),
      ]);
      if (resumed === "timeout") throw new Error("timeout");
      // 期间会话被换掉/删掉/换了连接：不覆盖更新的状态，按观察到的事实作答。
      if (clientRef.current !== c || pendingResumes.current.get(id)?.token !== token) {
        resolveActivation(false);
        return false;
      }
      const now = store.peek(id);
      if (now !== view) {
        // 视图被替换：新视图自己会重算。回复 true，因为服务端此刻确实已持有它。
        resolveActivation(true);
        return true;
      }
      // 轻量激活只建运行环境、**不回放历史**（`skipHistory: true`），它不是一次
      // 对账。会话若因 LRU 被清空（或清理恰好发生在这次 resume 在途期间），
      // 置 warm 会让下次切回在 warm 早退处直接返回——既不预填缓存、也不补读，
      // 屏上就一直空着；摘掉「被回收」标记则会让远端退回缓存游标差量读，锚点
      // 之前的缺口永远补不回来。故这两件事只对「本轮连接已完成对账」的会话做。
      if (!isEvictedAndEmpty(id)) {
        warm.current.add(id);
      }
      const fromResponse = permissionModeFromResponse(resumed);
      store.mutateThread(id, (updated) => {
        updated.runtimeState = "active";
        updated.activationError = null;
        if (fromResponse !== null) updated.mode = fromResponse;
        updated.reasoningEffort =
          typeof resumed.reasoning_effort === "string" ? resumed.reasoning_effort : null;
      });
      resolveActivation(true);
      return true;
    } catch (e) {
      const timedOut = e instanceof Error && e.message === "timeout";
      if (clientRef.current === c && pendingResumes.current.get(id)?.token === token) {
        const now = store.peek(id);
        // 等待期间会话开跑了（别的端启动）：服务端已持有它，不当作失败。
        if (now === view && !(now.status === "running" || now.status === "awaiting_approval")) {
          store.setRuntimeState(
            id,
            "cold",
            timedOut ? tr("app.activationTimeout") : formatError(e),
          );
        } else if (now === view) {
          store.setRuntimeState(id, "active");
          resolveActivation(true);
          return true;
        }
      }
      resolveActivation(false);
      return false;
    } finally {
      window.clearTimeout(timer);
      // 只摘**自己**这条：另一趟并发的激活（token 不同）不得被本趟删掉。
      if (pendingResumes.current.get(id)?.token === token) {
        pendingResumes.current.delete(id);
      }
    }
  };

  ensureRuntimeActiveRef.current = ensureRuntimeActive;

  /**
   * 后台静默预热冷态远端会话（仅在开始输入非空草稿或选图后调用）。
   *
   * 护栏：
   * - 仅远端在线且列表已对账时触发；
   * - 只针对 `runtimeState === "cold"` 且无上次失败记录（`activationError == null`）的会话，
   *   避免预热失败后在每次击键上形成重试风暴；
   * - 运行中/待审批或正文尚在加载/加载失败的会话不预热。
   */
  const maybePrewarmRuntime = (id: string): void => {
    if (!isRemoteClient()) return;
    if (offline || !listSyncedRef.current || !clientRef.current) return;
    const view = store.peek(id);
    if (!view) return;
    if (view.runtimeState !== "cold") return;
    if (view.activationError) return;
    if (view.status === "running" || view.status === "awaiting_approval") return;
    if (view.syncState === "syncing" || view.syncState === "failed") return;
    void ensureRuntimeActive(id);
  };

  /**
   * 新建会话。`cwd` 只在**本地**槽位下发送（见 `threadStartParams`）：远端
   * 模式下本机路径在远端机器上不存在，送过去只会让 `canonicalize` 失败。
   *
   * 返回新会话 id（失败或未连接为 `null`）。返回值是给「一键安装 Superpowers」
   * 用的：那条路径必须拿到**这一条**新会话的 id 才能把安装指令发进去，光靠
   * React state 追赶不上 `refreshThreads()` 的异步窗口。既有调用点全部忽略
   * 返回值，所以这次改签名对它们零影响。
   */
  const newThread = async (cwd?: string): Promise<string | null> => {
    const c = clientRef.current;
    if (!c) return null;
    try {
      const t = await c.request<{
        thread_id: string;
        cwd: string;
        model: string;
        permission_mode?: ThreadMode;
        reasoning_effort?: string | null;
      }>("thread/start", threadStartParams(cwd));
      warm.current.add(t.thread_id);
      // 新建即已建出运行环境 ⇒ 免激活（spec §3.5 触发点清单）。
      store.view(t.thread_id).runtimeState = "active";
      store.view(t.thread_id).info = {
        cwd: t.cwd,
        model: t.model,
        model_ref: null,
      };
      // 新会话无覆盖 ⇒ 回包报的是实际**生效值**（解析出的条目默认，或条目/配置都没有
      // 时的 null）。与 resume 同款：值本身分不出「覆盖」与「条目默认」，交给控件按
      // 清单条目默认比对折回覆盖。
      store.view(t.thread_id).reasoningEffort =
        typeof t.reasoning_effort === "string" ? t.reasoning_effort : null;
      // 新会话恒 normal，但以响应字段为准（服务端是权威），缺失时回退 normal。
      store.view(t.thread_id).mode = permissionModeFromResponse(t) ?? "normal";
      captureTranscriptRef.current?.();
      store.select(t.thread_id);
      sess.setCurrentId(t.thread_id);
      writeSelectedThread(localStorage, t.thread_id);
      // 新会话同样是「当前会话变了」：旧 diff 与旧轨迹都必须退场。
      trace.controller.close();
      sess.setPanelOpen(false);
      diff.resetThreadDiff();
      // 新建会话也是导航：用户要看到的是新会话，而不是仍占满主区域的看板。
      // `newThread` 与 `deleteThread` 都不经过 `selectThread`（那里是清看板的
      // 唯一入口），所以这两条路径必须各自显式退出看板。
      setKanbanProject(null);
      // Remote-only (S2): register the fresh thread in the subscription window
      // *now*. It picks a new id (not previously warm) and gets `warm` below, so
      // selectThread would skip it — yet without a subscription its content
      // notifications would be filtered out and the turn would appear to crawl
      // in from `thread/listAll` reads alone.
      if (isRemoteClient()) {
        const win = subWindow.current.touch(t.thread_id);
        void clientRef.current
          ?.request("thread/subscribe", { threadIds: win })
          .catch(() => {});
      }
      // 新会话的子 agent 列表：这条路径从不经过 `selectThread`，不在这里拉一次，
      // 新会话里派出的子 agent 要等到下一次列表变化才会由推送带出来（服务端在
      // `thread/start` 里已建好守望者，推送只在变化时发）。
      void sess.refreshSubagents(t.thread_id);
      const gs = await sess.refreshThreads();
      if (gs !== null) {
        const v = store.view(t.thread_id);
        store.setMode(t.thread_id, modeForThread(gs, sess.pinned, t.thread_id) ?? v.mode);
      }
      // 新建会话后揭示该行：若所属工作区处于收起态，自动展开并计入持久化状态，
      // 避免用户新建后在侧栏看不到刚创建的会话。必须在 refreshThreads 之后发出，
      // 这样侧栏才能在最新 groups 里定位到新会话的所属工作区。
      revealNonce.current += 1;
      setRevealRequest({ threadId: t.thread_id, nonce: revealNonce.current });
      return t.thread_id;
    } catch (e) {
      setCurrentError(formatError(e));
      return null;
    }
  };

  /** 打开原生文件夹选择器,返回选中的绝对路径(取消则 null)。 */
  const pickDirectory = async (): Promise<string | null> => {
    // 远程(iOS)构建没有 Tauri dialog 插件:不动态 import,直接当作取消。
    if (isRemoteClient()) return null;
    const { open } = await import("@tauri-apps/plugin-dialog");
    const picked = await open({ directory: true, multiple: false });
    return typeof picked === "string" ? picked : null;
  };

  const addWorkspace = async (path: string): Promise<boolean> => {
    try {
      await clientRef.current?.request("workspace/add", { path });
      return true;
    } catch (e) {
      setCurrentError(formatError(e));
      return false;
    }
  };

  /**
   * 打开目录选择器 → 加入最近目录 → 在该目录新建对话。
   *
   * 远端槽位**不能**弹本机对话框：它列的是这台机器的磁盘，选出的绝对路径在
   * SSH 那台机器上并不存在，用户看到的是「新建会话失败」。所以远端改开
   * `RemoteDirPicker`，由服务端 `fs/listDir` 浏览它自己的目录。
   */
  const onBrowse = async () => {
    if (!usesLocalPaths(activeSlotRef.current)) {
      setRemotePickerOpen(true);
      return;
    }
    try {
      const dir = await pickDirectory();
      if (!dir) return;
      // add 失败(-32602 等)时不再建对话,错误已写入 lastError。
      if (!(await addWorkspace(dir))) return;
      await newThread(dir);
      await sess.refreshWorkspaces();
    } catch (e) {
      setCurrentError(formatError(e));
    }
  };

  /** 侧栏入口:带 cwd 直接在该目录新建;无 cwd 时退化为弹原生选择器。 */
  const onNew = async (cwd?: string) => {
    if (cwd) {
      await newThread(cwd);
      // thread/start 会顺带把该目录写入最近目录索引。
      await sess.refreshWorkspaces();
    } else {
      await onBrowse();
    }
  };

  /**
   * 重新拉一次环境清单与各槽位状态。
   *
   * 两个来源：`remote_list`（配置里的服务器）与 `remote_status`（内存里的真实
   * 连接状态）。**失败一律保留旧值**：设置页短暂读不到不该把切换器清空，那会
   * 让用户正在看的服务器凭空消失一次。闸门关着时两者都归零——切换器整块消失
   * 才是「远端没开」的正确表达。
   */
  const refreshRemoteEnvironments = useCallback(async () => {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const on = await invoke<boolean>("remote_enabled");
      setRemoteEnabled(on);
      if (!on) {
        // 同样要保引用：`[]` / `{}` 每次都是新对象，而这个函数会被下面那个以
        // `environmentServers` 为依赖的订阅 effect 调用——无条件换新引用就是
        // 「刷新 → 依赖变 → 再刷新」的自激循环。
        setEnvironmentServers((prev) => (prev.length === 0 ? prev : []));
        setEnvironmentStatuses((prev) =>
          Object.keys(prev).length === 0 ? prev : {},
        );
        return;
      }
      const listed = await invoke<{
        enabled: boolean;
        servers: EnvironmentServer[];
      }>("remote_list");
      // **只在内容真的变了才换新数组**。这份清单是下面那个订阅 effect 的依赖：
      // 每次刷新都 `set([...])` 一个新引用，effect 就会「重跑 → 再刷新 → 再换
      // 引用」无限循环（表现为某个等 promise 的用例永不落定、整个文件超时）。
      // 按 id+label+host 比较，语义上「服务器配置没变」就保持引用稳定。
      const nextServers = listed.servers ?? [];
      setEnvironmentServers((prev) =>
        sameServers(prev, nextServers) ? prev : nextServers,
      );
      const state = await invoke<{
        slots: Record<string, { status: string; errorCode?: string }>;
      }>("remote_status");
      const next: Record<string, string> = {};
      for (const [id, row] of Object.entries(state.slots ?? {})) {
        next[id] = toneOfStatusRow(row);
      }
      setEnvironmentStatuses((prev) => (sameStatuses(prev, next) ? prev : next));
    } catch {
      // `remote_list` 在闸门关时也返回 `{enabled:false}`，走到这里说明是宿主
      // 层面的失败（IPC 断了）。保留旧值。
    }
  }, []);

  /**
   * 侧栏「移除项目」。
   *
   * 两个槽位都走 `workspace/remove`，但**发给不同的服务端**：本机槽位发给本机
   * 侧车，远端槽位发给那台服务器上的侧车（`registry.get(activeSlot)` 即该槽位
   * 的连接）。v2 里槽位就是服务器，一台服务器可以挂任意多个项目目录，所以
   * 「移除这个分组」绝不能翻译成删掉服务器配置——那会把该机器的其它项目一起
   * 带走，是不可撤销的数据丢失。
   */
  const removeWorkspace = async (path: string) => {
    if (!usesLocalPaths(activeSlotRef.current)) {
      try {
        await registryRef.current
          .get(activeSlotRef.current)
          ?.request("workspace/remove", { path });
      } catch (e) {
        setCurrentError(formatError(e));
      }
      // 远端侧栏的两个列表都在那台机器上，刷新也要经该槽位的连接。
      await sess.refreshWorkspaces();
      await sess.refreshThreads();
      return;
    }
    try {
      await clientRef.current?.request("workspace/remove", { path });
    } catch (e) {
      setCurrentError(formatError(e));
    }
    // 「移除」只是视图操作,不删数据:目录离开索引后 thread/listAll 不再扫描它,
    // 分组随之从侧栏消失,但 <dir>/.yi-agent/ 下的对话文件仍然保留。
    // 失败时也刷新,保证 UI 与服务端状态一致。
    await sess.refreshThreads();
    await sess.refreshWorkspaces();
  };

  /**
   * 关联文件夹：原生选目录 → `workspace/link` → 刷新分组与最近目录。
   *
   * 关联只在**新建会话时**快照进 `ThreadMeta.extra_roots`，所以这里不需要碰任何
   * 已在跑的会话：它们的根集在设计上就固定了（改关联只影响之后新建的会话）。
   */
  const linkFolder = async (primary: string) => {
    let child: string | null = null;
    try {
      child = await pickDirectory();
      if (!child) return;
      await clientRef.current?.request("workspace/link", { primary, child });
    } catch (e) {
      setCurrentError(formatError(e));
      return;
    }
    // 成功后刷新：附属根要从顶层分组挪进主根的嵌套小节，两份数据都得重新拉。
    await sess.refreshThreads();
    await sess.refreshWorkspaces();
  };

  /** 解除关联。失败也刷新，保证 UI 与服务端一致（与 removeWorkspace 同口径）。 */
  const unlinkFolder = async (child: string) => {
    try {
      await clientRef.current?.request("workspace/unlink", { child });
    } catch (e) {
      setCurrentError(formatError(e));
    }
    await sess.refreshThreads();
    await sess.refreshWorkspaces();
  };

  const renameThread = async (id: string, title: string) => {
    const c = clientRef.current;
    if (!c) return;
    try {
      await c.request("thread/rename", { threadId: id, title });
    } catch (e) {
      setCurrentError(formatError(e));
    }
    await sess.refreshThreads();
  };

  /**
   * 复制一份会话，源会话不动。
   *
   * **刻意不切会话**：从侧栏复制一个会话，用户的注意力不该被抢走。新条目靠
   * `(fork)` 标题 + 更新时间出现在列表顶部，这本身就是反馈（桌面端没有 toast）。
   */
  const forkThread = async (id: string) => {
    const c = clientRef.current;
    if (!c) return;
    try {
      await c.request("thread/fork", { threadId: id });
    } catch (e) {
      setCurrentError(formatError(e));
      return;
    }
    await sess.refreshThreads();
  };

  /**
   * 删除一条会话的完整流程，**不发刷新、不重渲染**。
   *
   * 单条删除与批量删除共用它：拆出来是为了让批量路径也拿到确认流程、worktree
   * 残留在 `window.alert` 里的告知、本地清理与 `currentId` 复位这一整套语义。
   * 刷新与 `force` 交给调用方——批量只该在整批落定后各做一次。
   *
   * `cancelled` 只表示用户在确认框上拒绝了：什么都没删，调用方不得据此刷新。
   */
  const deleteThreadInternal = async (
    id: string,
  ): Promise<{ status: "deleted" | "cancelled" } | { status: "error"; message: string }> => {
    const c = clientRef.current;
    if (!c) return { status: "cancelled" };
    // 删除成功后若 worktree 回收失败，会话本身已经没了、无法在应用内再删一次；
    // 若不在这里弹给用户，残留在磁盘上的那个目录就成了他永远看不见的孤儿。
    // 于是把「删除失败」的成功响应记下来，等确认流程走完再统一告知。
    let failed: { path: string; reason: string } | null = null;
    try {
      // 删除是不可逆的，而这个会话可能还有子代理在跑、或挂着一张卡片 worktree。
      // 服务端在未 force 时只回答「还有几个子代理 / worktree 将删还是留」，不动
      // 任何东西；据此问一句，用户同意后才带 force 重发。子代理活在项目 daemon
      // 里，worktree 是不可逆的磁盘目录，都不能不问自删。
      const first = await c.request<{
        status?: string;
        active_children?: number;
        worktree?: {
          path: string;
          action: "remove" | "keep";
          reason: string;
          removed?: boolean;
        };
      }>("thread/delete", { threadId: id });
      if (first?.worktree?.removed === false) {
        failed = { path: first.worktree.path, reason: first.worktree.reason };
      }
      if (first?.status === "needs_confirmation") {
        const count = first.active_children ?? 0;
        const lines: string[] = [];
        if (count > 0) {
          lines.push(tr("app.delete.childrenRunning", { count }));
        }
        if (first.worktree) {
          lines.push(
            first.worktree.action === "remove"
              ? tr("app.delete.worktreeRemove", {
                  path: first.worktree.path,
                  reason: first.worktree.reason,
                })
              : tr("app.delete.worktreeKeep", { reason: first.worktree.reason }),
          );
        }
        // 兜底：后端返回了需要确认、却没给出任何可读原因时，绝不弹空框。
        if (lines.length === 0) lines.push(tr("app.delete.irreversible"));
        lines.push(tr("app.delete.continue"));
        const ok = window.confirm(lines.join("\n"));
        if (!ok) return { status: "cancelled" };
        const forced = await c.request<{
          worktree?: {
            path: string;
            action: "remove" | "keep";
            reason: string;
            removed?: boolean;
          };
        }>("thread/delete", { threadId: id, force: true });
        if (forced?.worktree?.removed === false) {
          failed = {
            path: forced.worktree.path,
            reason: forced.worktree.reason,
          };
        }
      }
    } catch (e) {
      return { status: "error", message: formatError(e) };
    }
    if (failed) {
      // 会话已删除，应用内无法重删；这里把残留的 worktree 路径与 git 报错原样
      // 告诉用户，让他能自己去处理，而不是让目录无声地留在磁盘上。
      window.alert(
        tr("app.delete.worktreeLeft", {
          path: failed.path,
          reason: failed.reason,
        }),
      );
    }
    // dismissedApprovals 以 approval id 为键;删除 thread 前先摘掉它名下那条
    // 审批,否则按 thread id delete 是 no-op 且会留下永不过期的条目。
    const v = store.peek(id);
    if (v?.approval) dismissedApprovals.current.delete(v.approval.id);
    store.drop(id);
    residencyRef.current.forget(id);
    evictedTranscripts.current.delete(id);
    // 删除会话：先停掉可能仍在计时的回放看门狗（设计 §6 不变量 5）。
    syncWatchdogs.current.get(id)?.stop();
    syncWatchdogs.current.delete(id);
    warm.current.delete(id);
    sess.forgetView(id);
    // 这条会话不存在了：它的轨迹记录（含草稿与令牌）一并丢弃。按槽位 + 绑定
    // 代际定点删除，别的绑定上同名的 thread id 不受影响。
    trace.controller.dropThread(
      activeSlotRef.current,
      serverBindingGeneration(activeSlotRef.current),
      id,
    );
    // 会话已删:内容缓存与在途的落盘/预填登记一并清掉,否则下次冷启会把一个
    // 服务端已经没有的会话画回侧栏里。
    deleteCachedContent(id);
    persistTimers.current.delete(id);
    cachedAt.current.delete(id);
    if (id === sess.currentId) {
      bumpNavRev();
      sideSession.closeSide();
      sess.setCurrentId(null);
      // 记住值也一并清掉：否则下次冷启动会去找一个已经不存在的会话。
      writeSelectedThread(localStorage, null);
      // 没有当前会话了，面板与它的 diff 也必须退场：留着就是一片无主的旧内容。
      trace.controller.close();
      sess.setPanelOpen(false);
      diff.resetThreadDiff();
      // 删掉当前会话也是导航：主区域若还占着项目看板，用户会以为删除没生效。
      // 与 `newThread` 同理，这条路径不经过 `selectThread`。
      setKanbanProject(null);
    }
    return { status: "deleted" };
  };

  /** 单条删除：保持既有外部行为——出错写错误位并重渲染，取消则什么都不做。 */
  const deleteThread = async (id: string) => {
    const result = await deleteThreadInternal(id);
    if (result.status === "error") {
      setCurrentError(result.message);
      return;
    }
    if (result.status === "cancelled") return;
    // 删除已从 store 里摘掉视图（`store.drop` 会通知），这里只需重拉列表。
    await sess.refreshThreads();
  };

  /** 置顶 / 取消置顶；成功后重拉列表，以服务端顺序为权威。 */
  const onTogglePin = async (id: string, next: boolean) => {
    const c = clientRef.current;
    if (!c) return;
    try {
      await c.request("thread/setPinned", { threadId: id, pinned: next });
      await sess.refreshThreads();
    } catch (e) {
      setCurrentError(formatError(e));
      // 失败也要重拉：本地不做乐观更新，UI 不能停在"看起来置顶了"的状态。
      await sess.refreshThreads();
    }
  };

  /**
   * 设置 / 恢复组长头像（`null` = 恢复默认）。
   *
   * 与置顶/标签不同，这里做**乐观更新**：头像切换要求即时反馈，等一次 RPC 往返
   * 就会「点了没反应」。先把本地 `groups`/`pinned` 里该会话的 `avatar` 改掉，
   * 失败再回滚到旧值并提示错误。服务端随后广播 `thread/avatarChanged`，届时
   * 通知路由会用权威值再落一次笔（幂等）。
   */
  const handleSetLeadAvatar = async (id: string, avatar: string | null) => {
    const c = clientRef.current;
    if (!c) return;
    const prevGroups = sess.groupsRef.current;
    const prevPinned = sess.pinnedRef.current;
    const optimistic = applyAvatarChange(prevGroups, prevPinned, id, avatar);
    // 两个 `useState` setter 各自驱动重渲染，无需额外的 `force`。
    sess.setGroups(optimistic.groups);
    sess.setPinned(optimistic.pinned);
    try {
      await c.request("thread/setAvatar", { threadId: id, avatar });
    } catch (e) {
      // 回滚到点击前的快照（不是「再改回旧头像」：这期间别处可能已改动列表）。
      sess.setGroups(prevGroups);
      sess.setPinned(prevPinned);
      setCurrentError(tr("app.avatarFailed", { error: formatError(e) }));
    }
  };

  /** 设置 / 清除某会话的颜色标签；成功后重拉列表，以服务端为权威。 */
  const onSetTag = async (id: string, tag: TagId | null) => {
    const c = clientRef.current;
    if (!c) return;
    try {
      await c.request("thread/setTag", { threadId: id, tag });
      await sess.refreshThreads();
    } catch (e) {
      setCurrentError(formatError(e));
      // 失败也要重拉：本地不做乐观更新，UI 不能停在「看起来打上了」的状态。
      await sess.refreshThreads();
    }
  };

  /**
   * 批量动作的失败汇总：全批只有一条失败时原样说，否则报「几项里失败几项」。
   *
   * 逐条弹窗会让一批 10 条的错误糊满屏幕，只报最后一条又会让用户以为前面的
   * 都成功了。首条错误足以让用户判断原因（同一批往往是同一个原因，如会话正
   * 在跑），其余由「N/M」给出规模。
   */
  const summarizeBatchErrors = (errors: string[], total: number): string =>
    errors.length === 1 && total === 1
      ? errors[0]
      : tr("app.batchErrors", { failed: errors.length, total, first: errors[0] });

  /**
   * 批量删除：**串行**逐条走完整删除流程。
   *
   * 不能并行——每条都可能弹一个阻塞确认框，多个 `window.confirm` 叠在一起
   * 用户根本分不清回答的是哪一条。串行也让每条的处理顺序与服务端所见一致。
   * 整批结束后只刷一次列表、只重渲染一次：逐条刷会让侧栏闪动 N 次。
   */
  const batchDeleteThreads = async (ids: string[]) => {
    if (ids.length === 0) return;
    const errors: string[] = [];
    let touched = false;
    for (const id of ids) {
      const result = await deleteThreadInternal(id);
      if (result.status === "error") {
        errors.push(result.message);
        touched = true;
      } else if (result.status === "deleted") {
        touched = true;
      }
      // `cancelled` 什么都没删：不刷新，也不影响其余条目。
    }
    if (errors.length > 0) setCurrentError(summarizeBatchErrors(errors, ids.length));
    if (!touched) return;
    await sess.refreshThreads();
  };

  /**
   * 批量 fork / 置顶 / 打标签：三者都是彼此独立的幂等写，可以并行。
   *
   * 用 `allSettled` 而不是 `all`：一条失败不该把其余已成功的回包丢掉——它们
   * 在服务端已经生效，列表刷新会把结果带回来。失败的只汇总成一条错误。
   */
  const runBatchWrites = async (
    ids: string[],
    write: (id: string) => Promise<unknown>,
  ): Promise<void> => {
    if (ids.length === 0) return;
    const results = await Promise.allSettled(ids.map(write));
    const errors = results
      .filter((r): r is PromiseRejectedResult => r.status === "rejected")
      .map((r) => formatError(r.reason));
    if (errors.length > 0) setCurrentError(summarizeBatchErrors(errors, ids.length));
    await sess.refreshThreads();
  };

  const batchForkThreads = (ids: string[]) => {
    const c = clientRef.current;
    if (!c) return Promise.resolve();
    return runBatchWrites(ids, (id) =>
      c.request("thread/fork", { threadId: id }),
    );
  };

  const batchTogglePin = (ids: string[], next: boolean) => {
    const c = clientRef.current;
    if (!c) return Promise.resolve();
    return runBatchWrites(ids, (id) =>
      c.request("thread/setPinned", { threadId: id, pinned: next }),
    );
  };

  const batchSetTag = (ids: string[], tag: TagId | null) => {
    const c = clientRef.current;
    if (!c) return Promise.resolve();
    return runBatchWrites(ids, (id) =>
      c.request("thread/setTag", { threadId: id, tag }),
    );
  };

  /**
   * 保存单个颜色标签的显示名。
   *
   * 只提交改动的那一个键（服务端按键合并），成功后用**服务端**读回的覆盖项重建
   * 本地映射——服务端是权威，本端不自行猜测合并结果。广播随后到达，两端一致。
   */
  const saveTagName = async (tagId: TagId, name: string) => {
    // 全局设置一律写**本机**槽位（CONTRACTS「Frontend slot semantics」）：
    // 用户在这里改的是本机的标签显示名，不是某台服务器的。
    const c = registryRef.current.get(LOCAL_SLOT) ?? clientRef.current;
    if (!c) return;
    try {
      await c.request("ui/settings/write", { tag_names: { [tagId]: name } });
      // 服务端随后广播 `ui/tagNames/updated`，由路由里的 `setTagOverrides` 落笔并
      // 触发重渲染；这里不再本地兜底。
    } catch (e) {
      setCurrentError(formatError(e));
    }
  };

  /** 置顶分区内拖拽排序落盘；乐观更新 + 失败回滚重拉。 */
  const onReorderPinned = async (orderedIds: string[]) => {
    const c = clientRef.current;
    if (!c) return;
    const prev = sess.pinned;
    const byId = new Map(prev.map((t) => [t.thread_id, t]));
    // 乐观：先按落点顺序重排，`pin_seq` 的权威值仍由服务端在重拉时给出。
    sess.setPinned(
      orderedIds
        .map((id) => byId.get(id))
        .filter((t): t is ThreadSummary => !!t),
    );
    try {
      await c.request("thread/reorderPinned", { threadIds: orderedIds });
    } catch (e) {
      setCurrentError(formatError(e));
      sess.setPinned(prev);
      await sess.refreshThreads();
    }
  };

  /** 切换当前 thread 的权限模式;仅当 RPC 成功后才更新本地状态。 */
  const setThreadMode = async (next: ThreadMode) => {
    const c = clientRef.current;
    const id = store.currentId;
    if (!c || !id) return;
    try {
      await c.request(
        "thread/setPermissionMode",
        setPermissionModeParams(id, next),
      );
      store.setMode(id, next);
    } catch (e) {
      setCurrentError(formatError(e));
    }
  };

  useEffect(() => {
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
    // `hooks/useNotificationRouter.ts` / `hooks/useHandshakeRecovery.ts`。
    // 依赖由参数显式传入：这与原来「闭包直接抓 effect 局部量」等价，但把
    // 「漏抓一个就静默失效」变成 tsc 编译错误。
    const wireClient = createNotificationRouter({
      activeSlotRef,
      sess,
      prefs,
      diff,
      proc,
      railStore,
      store,
      subWindow,
      toppedUp,
      warm,
      setStatus,
      setTagOverrides,
      markThreadRead,
      notifySyncActivity: (id) => notifySyncActivity.current(id),
      onHistoryReady: (client, id, token) => notifyHistoryReady.current(client, id, token),
      schedulePersist,
      selectThread,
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
      changeDetailTab,
      setListSynced: updateListSynced,
      // 遥测落点只在开关打开时才真的被喂数据；`enabled` 读 ref，用户运行中
      // 拨开关立刻生效（路由闭包只建一次，不能捕获建时的布尔值）。
      inferenceTelemetry: {
        store: telemetryStore,
        enabled: () => inferenceTelemetryEnabledRef.current,
      },
    });
    const handshake = createHandshakeRecovery({
      clientRef,
      registryRef,
      syncPlanRef,
      sess,
      prefs,
      store,
      isMobile,
      setStatus,
      setTagOverrides,
      setCurrentError,
      setBuildKind,
      setLeadAgentEnabled,
      setInferenceTelemetryEnabled,
      setIslandEnabled,
      islandTouchedRef,
      selectThread,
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
        // `view()` 而不是 `peek()`：冷启首屏这一刻 store 里可能还没有这条会话
        // （列表缓存为空、或那条缓存里没有它），而预取的内容正是要画出来的东西。
        const v = store.view(threadId);
        adoptReadItems(threadId, v, mode, res);
        store.setSyncState(threadId, "synced");
        cachedAt.current.delete(threadId);
      },
      scheduleReconnect: () => scheduleReconnectRef(),
      resetAttempt: () => {
        attempt.current = 0;
      },
      setListSynced: updateListSynced,
      buildResumeHints,
      sideCapability: sideCapabilityRef.current,
      // 按 client 的握手 epoch：同一条连接上后一轮握手会让前一轮的「就绪」失效。
      onTraceHandshakeStart: (client) => handshakeEpochFor(client),
      onTraceHandshakeReady: (client, epoch) => {
        // 只有该 client 的最新一轮可以宣布就绪：旧回包的 epoch 必然小于当前值。
        if (handshakeEpoch.current.get(client) !== epoch) return;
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
            v.session.upsertItems(r.items);
            // 同 selectThread 的补齐分支：`after` 缺失或服务端退化成尾部窗口时，
            // 分页状态必须跟着这次回包走，否则上翻入口与实际内容脱节。
            const pg = remote && (!after || r.hasOlder === true)
              ? derivePaginationFromRead(r, v.session.firstServerItemId())
              : null;
            store.mutateThread(id, (view2) => {
              if (pg) {
                view2.hasOlder = pg.hasOlder;
                view2.oldestItemId = pg.oldestItemId;
              }
              view2.session.adoptPersistedUsage(wireUsageToUsage(r.usage));
              view2.session.adoptPersistedTotals(wireTotalsToTotals(r.totals));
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
        initialized = await raw("initialize", {});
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
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [prefs.pairingVersion]);

  /**
   * 执行一次 `/compact`，并把**同一张卡片**从 `running` 就地演进到终态。
   *
   * `onSlashCommand` 的首次调用与失败卡上的「重试」共用这一条路径：
   * - `submittedDraft` 只在首次调用给：受理即刻清稿（重试时输入框可能已有用户
   *   正在草拟的新内容，绝不能清）。
   * - `retryNoticeId` 只在重试时给：复用那张旧卡，而不是在下面再插一张。
   *
   * 返回 `true` 仅代表「压缩已被受理」。注意**受理与结果无关**：解构后无论
   * `compacted` / `not_reduced` / `failed`，走的是卡片上的终态而不是返回值——
   * `onSlashCommand` 早退即委托本函数，所以共享末尾的「accepted 就清稿」不会
   * 二次执行（那会清掉用户在压缩期间新敲的草稿）。
   */
  const runCompact = useCallback(
    async (
      id: string,
      opts?: { submittedDraft?: string; retryNoticeId?: string },
    ): Promise<boolean> => {
      const c = clientRef.current;
      if (!c) return false;
      const view = store.peek(id);
      if (!view) return false;
      if (view.compacting) return false;
      const session = view.session;
      const retryId = opts?.retryNoticeId;
      const isRetry = retryId !== undefined;

      // 压缩要动服务端正在跑的上下文：运行中/待审批时拒绝，提示与其它命令同款。
      if (isCompactBlockedByTurn(view)) {
        if (!isRetry) {
          store.mutateSession(id, (sess2) => {
            sess2.notice(tr("app.compactBusy"));
          });
        }
        return false;
      }

      // 远端冷会话先轻量激活：只读态直接发会被 -32011 拒。失败时的收尾与首次
      // 调用不同——重试必须把旧卡切成 `failed`，否则那颗按钮会永远停在「重试」上，
      // 看不出这一趟已经结束。
      if (isRemoteClient() && !(await ensureRuntimeActiveRef.current(id))) {
        if (retryId !== undefined) {
          const startedAt = Date.now();
          session.updateNoticeBody(retryId, {
            kind: "compact",
            phase: "failed",
            startedAt,
            finishedAt: startedAt,
            error: tr("app.compactNotReady"),
          });
        } else {
          store.mutateSession(id, (sess2) => {
            sess2.notice(tr("app.compactNotReady"));
          });
        }
        // 重试路径就地改了旧卡，也要让订阅者看到。
        if (isRetry) store.mutateSession(id, () => {});
        return false;
      }

      // 受理即刻清稿。放在请求**之前**：一次压缩可能挂十几秒，让 /compact 文本
      // 一直躺在输入框里像还没发出去。仍按「正文与提交时一致」判定，期间用户
      // 敲的新草稿（哪怕就是刚清空后重新输入）不会被这里误清。
      if (
        opts?.submittedDraft !== undefined &&
        store.peek(id)?.draft === opts.submittedDraft
      ) {
        store.setDraft(id, "");
      }

      const startedAt = Date.now();
      const running = { kind: "compact", phase: "running", startedAt } as const;
      // 重试优先复用旧卡：`updateNoticeBody` 返回 `false` 说明那张卡已不存在
      // （压缩期间被 `/clear` 清掉了），此时退回新插一张，别让重试「点下去没反应」。
      const reused =
        retryId !== undefined ? session.updateNoticeBody(retryId, running) : false;
      const cardId =
        reused && retryId !== undefined ? retryId : session.noticeBody(running);
      // 先渲染再等：running 卡与「压缩中…」按钮必须在请求回包前就上屏。
      store.mutateThread(id, (v2) => {
        v2.compacting = true;
      });

      try {
        const r = await c.request<ThreadCompactResult>("thread/compact", {
          threadId: id,
        });
        const finishedAt = Date.now();
        if (r.status === "compacted") {
          // 压缩会重写历史，旧的 `oldestItemId` 锚点已失效，必须重置分页状态。
          store.resetPagination(id);
          session.updateNoticeBody(cardId, {
            kind: "compact",
            phase: "compacted",
            startedAt,
            finishedAt,
            stats: extractCompactStats(r),
          });
        } else if (r.status === "not_reduced") {
          // 历史太短不是错误：中性完成态，不置红。
          session.updateNoticeBody(cardId, {
            kind: "compact",
            phase: "not_reduced",
            startedAt,
            finishedAt,
          });
        } else {
          session.updateNoticeBody(cardId, {
            kind: "compact",
            phase: "failed",
            startedAt,
            finishedAt,
            error: r.error ?? tr("app.unknownResult"),
          });
        }
      } catch (e) {
        session.updateNoticeBody(cardId, {
          kind: "compact",
          phase: "failed",
          startedAt,
          finishedAt: Date.now(),
          error: formatError(e),
        });
      } finally {
        // 解锁放到最后，且**不**在这里清稿：草稿已在上面的受理点按提交时正文
        // 精确清过一次，收尾再清会误伤压缩期间新敲的内容。
        store.setCompacting(id, false);
      }
      return true;
    },
    [store],
  );

  /**
   * 失败卡上的「重试」：按**当前**会话解析 id 再走同一条 `runCompact`，并把那张
   * 卡的 notice id 传进去，让它原地切回 `running`，而不是另起一张。
   */
  const handleRetryCompact = useCallback(
    (noticeId: string) => {
      const id = store.currentId;
      if (!id) return;
      void runCompact(id, { retryNoticeId: noticeId });
    },
    // `runCompact` 自身的依赖只剩稳定的 `store`，所以这里也能保持稳定：传进
    // `ChatView` 的回调不能每次渲染换身份，否则会击穿 `ChatItem` 的 memo。
    [store, runCompact],
  );

  /**
   * Run a slash command. Commands never reach the agent: their output is a
   * `notice` on the current session, mirroring the TUI's Separator cells.
   */
  const onSlashCommand = async (name: string, args: string | null): Promise<boolean> => {
    const id = store.currentId;
    const c = clientRef.current;
    if (!id || !c) return false;
    const view = store.view(id);
    const session = view.session;
    const submittedDraft = view.draft;
    const known = SLASH_COMMANDS.some(command => command.name === name);
    if (known && !isMobile &&
        (session.turnActive || view.status === "running" || view.status === "awaiting_approval") &&
        !canRunSlashDuringTurn(name)) {
      store.mutateSession(id, (sess2) => {
        sess2.notice(tr("app.slashBusy", { name }));
      });
      return false;
    }
    let accepted = true;
    switch (name) {
      case "help":
        // 目录/详情由 `HelpCard` 呈现；`text` 留空，卡片就是输出。
        session.noticeBody({ kind: "help", target: args, error: null });
        break;
      case "usage": {
        const u = session.usage;
        if (!u) {
          session.notice(tr("app.noUsageYet"));
          break;
        }
        // 上下文上限按**当前会话**取（与 `/config` 同一条路）：进程级快照的
        // compact_threshold 来自 sidecar 启动配置，与这个会话实际生效的模型无关。
        let threshold: number | null = null;
        try {
          const cfg = await c.request<Record<string, unknown>>(
            "config/read",
            configReadParams(id),
          );
          const v = cfg.compact_threshold;
          threshold = typeof v === "number" && v > 0 ? v : null;
        } catch {
          // 读配置失败不该吞掉用量：分母未知就只显示 token 数。
        }
        // 累计值是 `/usage` 的主体；没有（老服务端）时报告内部退回快照并改标题。
        // subagent 用量单独成组：它与主会话是两笔账，混在一起看不出谁花得多。
        session.noticeBody({
          kind: "usage",
          report: buildUsageReport(
            u,
            session.usageTotals,
            session.subagentTotals,
            {
              compactThreshold: threshold,
            },
          ),
        });
        break;
      }
      case "config":
        try {
          // 传当前会话 id：进程级快照的 workdir/model/provider 与会话无关。
          const cfg = await c.request<Record<string, unknown>>(
            "config/read",
            configReadParams(id),
          );
          session.noticeBody({ kind: "config", data: cfg, error: null });
        } catch (e) {
          accepted = false;
          session.noticeBody({
            kind: "config",
            data: null,
            error: formatError(e),
          });
        }
        break;
      case "context":
        // 纯只读快照：turn 运行中也能查（`availableDuringTurn: true`）。与 `/config`
        // 同一套错误语义：读失败把 `formatError` 塞进卡片，不算命令被拒。
        try {
          const data = await c.request<ThreadContextStatus>("thread/context/read", {
            threadId: id,
          });
          session.noticeBody({ kind: "context", data, error: null });
        } catch (e) {
          accepted = false;
          session.noticeBody({
            kind: "context",
            data: null,
            error: formatError(e),
          });
        }
        break;
      case "fork": {
        // Capture the optional seed before the first await. Accepted-command
        // cleanup below is tied to the source id, not the fork's new thread.
        const seed = args;
        let newId: string;
        try {
          const r = await c.request<{ thread_id: string; title?: string | null }>(
            "thread/fork",
            { threadId: id },
          );
          newId = r.thread_id;
        } catch (e) {
          accepted = false;
          session.notice(
            (e as { code?: number })?.code === -32012
              ? tr("app.forkRunning")
              : tr("app.forkFailed", { error: formatError(e) }),
          );
          break;
        }
        // `thread/fork` 不发通知，侧栏行只能来自 listAll。先刷新再切，否则
        // 用户会短暂看到一个「列表里不存在」的会话。
        await sess.refreshThreads();
        // 预先写进**新会话**的草稿：输入框 value 直接读 view(id).draft，先写好
        // 才能在新会话首帧就显示。此刻 currentId 仍指向源会话，不能用 changeDraft。
        if (seed) store.setDraft(newId, seed);
        await selectThread(newId, { reveal: true });
        break;
      }
      case "clear":
        // 服务端 `thread/clear` 查 `state.threads`，只读冷态会报 unknown_thread；
        // 先轻量激活，失败就明确告知并保留界面。
        if (isRemoteClient() && !(await ensureRuntimeActive(id))) {
          accepted = false;
          session.notice(tr("app.clearNotReady"));
          break;
        }
        try {
          await c.request("thread/clear", { threadId: id });
          session.reset();
          // 历史已清空：分页状态随之作废，否则顶部会残留「加载更早消息」按钮。
          store.resetPagination(id);
          // 清空是服务端权威的「历史没了」:本地内容缓存也必须跟着删,否则下次
          // 冷启预填会把刚清掉的内容画回来。
          deleteCachedContent(id);
          cachedAt.current.delete(id);
          session.notice(tr("app.cleared"));
        } catch (e) {
          accepted = false;
          // 失败绝不清界面:否则会出现"看着清了、服务端还记得"的假象。
          session.notice(tr("app.clearFailed", { error: formatError(e) }));
        }
        break;
      case "compact":
        // 压缩是长请求：受理即刻清稿、先插 running 卡再等回包、同一张卡原地演进。
        // 整条路径都在 `runCompact` 里（失败卡的重试也复用它）。这里**直接 return**，
        // 不落到共享末尾——那句「accepted 就按 submittedDraft 清稿」会在压缩结束后
        // 二次执行，把用户在压缩期间新敲的草稿一并清掉。
        return await runCompact(id, { submittedDraft });
      default:
        accepted = false;
        // 与 `/help <unknown>` 同一张卡：错误行 + 完整目录。
        session.noticeBody({
          kind: "help",
          target: null,
          error: tr("app.unknownCommand", { name }),
        });
        break;
    }
    // Clearing by captured thread prevents a late command response (including
    // fork, which switches threads) from erasing another thread's draft.
    if (accepted && store.peek(id)?.draft === submittedDraft) store.setDraft(id, "");
    // 各分支都是就地往 `session` 上写 notice/card（可读性强、避免每处都包一层），
    // 收尾统一发一次通知：命令输出的上屏时机本来就是「命令执行完这一刻」。
    store.mutateSession(id, () => {});
    return accepted;
  };

  /**
   * 发一条用户消息。`threadIdOverride` 只给「刚建好会话、马上要往里发」的
   * 调用方用（一键安装 Superpowers）。
   *
   * 不加这个参数时行为与从前完全一致：读 `store.currentId`。之所以还要留这个
   * 口子，是因为 `newThread` 末尾的 `await sess.refreshThreads()` 是一个真实的
   * 异步窗口——用户在这期间切了会话，`store.currentId` 就不再是新建那一条，
   * 安装指令会落进别人家。把 id 显式带进来，比事后比对 state 更可靠。
   */
  const send = async (
    text: string,
    threadIdOverride?: string,
  ): Promise<boolean> => {
    const id = threadIdOverride ?? store.currentId;
    const c = clientRef.current;
    if (!id || !c) return false;
    // 离线时不发：缓存内容可以看，但不能对着它发消息（服务端根本收不到）。
    // 只提示、保留草稿，交给用户连上后再发——不排队、不自动重发。
    // 同样地，会话尚在对账中（syncing）也不能发：屏上可能还是旧缓存，此刻发出去
    // 的上下文与服务端实际上下文可能不一致（spec §5.1）。
    // **失败态（failed）同样要拦**：它比 syncing 更危险——用户以为自己已经看到了
    // 完整上下文，其实一条都没到。这是加 failed 时最容易漏的一处。
    const connecting = !isRemoteClient() && status !== "connected";
    if (offline || connecting) {
      store.setSessionError(id, tr("app.connectingWait"));
      return false;
    }
    // 已连上但列表还没对过账（spec §4.5）：屏上是缓存快照，此刻发出去的消息会
    // 落进一个可能已被别的端删掉的会话。**只拦远端**：桌面端本地模式下没有这层
    // 不一致，保持原有行为。
    if (isRemoteClient() && !listSyncedRef.current) {
      store.setSessionError(id, tr("app.syncingWait"));
      return false;
    }
    // 冷态首次发送：先轻量激活运行环境（不重放历史）。**先清掉**上次失败留下的
    // `activationError`，这样紧随其后的早退不会挡住重试（spec §3.5：再次点击发送
    // 会自动重试激活）。`ensureRuntimeActive` 同步登记 `pendingResumes`，下面的等待
    // 块因此能原样接管「等待提示 + 保留草稿 + 切会话/改草稿取消 + 就绪自动续发」。
    // running 的会话 `runtimeState` 已是 active（冷开分支与快速路径都保证），
    // 不会走到这里。
    if (isRemoteClient() && store.peek(id)?.runtimeState === "cold") {
      store.view(id).activationError = null;
      void ensureRuntimeActive(id);
    }
    const activationError = store.peek(id)?.activationError;
    if (activationError) {
      store.setSessionError(
        id,
        tr("app.runtimeNotReady", { reason: activationError }),
      );
      return false;
    }
    const activating = pendingResumes.current.get(id);
    if (activating) {
      const target = store.peek(id);
      const revision = selectionRevision.current;
      const submittedDraft = target?.draft;
      const preparing = tr("app.preparingSend");
      // 「这次等待还作数吗」的**唯一**判据。延迟提示与超时分支都要用它：窗口内
      // 换了会话/改了草稿/换了连接/进了旁支，就不该再弹等待条，也不该续发。
      const isStillWaiting = () =>
        clientRef.current === c &&
        selectionRevision.current === revision &&
        store.currentId === id &&
        store.peek(id) === target &&
        target?.draft === submittedDraft &&
        sideSessionRef.current.active === null;

      // 不立刻写提示：绝大多数唤醒在 100ms 量级，同步上屏再清掉只会闪一下。
      // 只有拖过 `PREPARING_NOTICE_DELAY_MS` 仍在等，才把长提示摆出来。
      let noticeShown = false;
      const noticeTimer = window.setTimeout(() => {
        if (!isStillWaiting() || !pendingResumes.current.has(id)) return;
        if (target) {
          store.setSessionError(id, preparing);
          noticeShown = true;
        }
      }, PREPARING_NOTICE_DELAY_MS);

      let waitTimer: number | undefined;
      const activated = await Promise.race([
        activating.activation,
        new Promise<"timeout">((resolve) => {
          waitTimer = window.setTimeout(() => resolve("timeout"), SYNC_IDLE_TIMEOUT_MS);
        }),
      ]);
      // 两边都清：激活先到就别再弹等待条，超时先到就别再留一个空转的等待定时器。
      window.clearTimeout(noticeTimer);
      window.clearTimeout(waitTimer);

      if (activated === "timeout") {
        // 超时前没来得及弹提示（窗口内就超时了）也要说一句，否则用户只看到
        // 什么都没发生；已经弹过提示的就换成「本次发送已取消」。
        if (
          store.peek(id) === target &&
          target &&
          (target.session.lastError === preparing || (!noticeShown && isStillWaiting()))
        ) {
          store.setSessionError(id, tr("app.sendCancelledNotReady"));
        }
        return false;
      }
      if (noticeShown && target?.session.lastError === preparing) {
        store.setSessionError(id, null);
      }
      if (!activated) {
        // 400ms 内唤醒就失败了：等待条还没来得及出现，若不在这里说原因，用户
        // 会以为点击发送毫无反应。草稿原样保留，重试走点击发送那条路。
        if (isStillWaiting() && target?.activationError) {
          store.setSessionError(
            id,
            tr("app.runtimeNotReady", { reason: target.activationError }),
          );
        }
        return false;
      }
      if (!isStillWaiting() || pendingResumes.current.has(id)) return false;
    }
    const syncState = store.peek(id)?.syncState;
    if (syncState === "syncing" || syncState === "failed") {
      store.setSessionError(
        id,
        syncState === "failed" ? tr("app.contentNotLoaded") : tr("app.syncingWait"),
      );
      return false;
    }
    // 这个会话待发送的附件。发送前先取快照：成功要清空它，失败要**留着**重试。
    const files = pending[id] ?? [];
    // 按类别分组：文档走清单 block，图片走内容 block，协议形态不同。
    const images = files.filter((f) => f.kind === "image");
    const documents = files.filter((f) => f.kind !== "image");
    // 附件本身即消息：纯附件(文本框为空)也允许发送。
    if (!text.trim() && files.length === 0) return false;

    const view = store.view(id);
    const session = view.session;
    if (files.length > 0 &&
        (session.turnActive || view.status === "running" || view.status === "awaiting_approval")) {
      store.setSessionError(id, tr("app.sendBlockedAttachment"));
      return false;
    }
    // 乐观回显只带**文档**：图片由服务端在回显的 item 上带 `images` 引用
    // （元数据来自摄取后的落盘），本地此刻并不知道 media_type/size。
    // 乐观回显写进 store 并立即通知：用户点发送的这一刻就看得到自己那条。
    store.mutateSession(id, (sess2) => {
      sess2.addUserMessage(
        text,
        documents.map((f) => ({ name: f.name, path: f.path, size: f.size })),
      );
    });
    // The cached status can be stale: `turn/completed` reaches us before the
    // server flips the thread back to idle, and a listing read inside that
    // window keeps the old value. Send the method the cache implies, then let
    // the server's error code say where it disagreed and switch to the other
    // one. Each direction is tried once, so two mismatches cannot ping-pong.
    //
    // 附件/图片 block 必须排在文本 block **之前**：服务端按顺序读，附件先入场，
    // 文本里只留问题本身，不放任何附件清单。
    //
    // 图片有两种引用形态，按待发项有没有 `uploadId` 分派：远端（iOS）的图已经分片
    // 上传落盘，只能按句柄引用；桌面端的图在本地盘上，交给服务端自己按路径读。
    const params = {
      threadId: id,
      input: [
        ...images.map((f) =>
          f.uploadId
            ? { type: "uploaded_image" as const, uploadId: f.uploadId }
            : { type: "image" as const, path: f.path },
        ),
        ...documents.map((f) => ({
          type: "attachment" as const,
          path: f.path,
        })),
        { type: "text" as const, text },
      ],
    };
    // `turn/interject` 的入参只认文本——附件会被服务端静默丢掉——所以带附件时
    // 只能走 `turn/start`，纯文本才沿用上面那次方法自愈。
    const hasFiles = files.length > 0;
    let method: "turn/interject" | "turn/start" =
      !hasFiles && (session.turnActive || view.status === "running" || view.status === "awaiting_approval")
        ? "turn/interject"
        : "turn/start";
    // 上下文锚点（spec §7.1）：客户端声明它以为的会话世代与游标。只在 `turn/start`
    // 上发（`turn/interject` 是并入在途回合，不重开上下文），且仅手机端发；桌面端
    // 字节不变。`contentEpoch` 未知（null）时不发——缺字段=保守，服务端就不校验。
    const withAnchor = (m: "turn/interject" | "turn/start") =>
      isRemoteClient() && session.contentEpoch !== null && m === "turn/start"
        ? {
            ...params,
            contextAnchor: {
              contentEpoch: session.contentEpoch,
              lastItemId: session.lastServerItemId,
            },
          }
        : params;
    let lastError: unknown = null;
    for (let hop = 0; hop < 2; hop += 1) {
      try {
        await c.request(method, withAnchor(method));
        // 成功才清空该会话的待发附件（本地路径），服务端已把它们落库。
        setPending((prev) => ({ ...prev, [id]: [] }));
        if (store.peek(id)?.draft === text) store.setDraft(id, "");
        // 侧栏顺序的键是「用户最后一次输入」，服务端在 `prepare_turn_core` /
        // `turn/interject` 里就落了盘，此刻重拉即读到新顺序（尤其 `turn/interject`
        // 时会话已在 running，不再重推 `thread/status/updated`）。
        void sess.refreshThreads();
        return true;
      } catch (e) {
        // 锚点已失效（会话在别处被清空）：绝不自动重发——用户的意图不该落到一个
        // 他没看过的上下文上。置 syncing、清掉两道会挡住重同步的守卫、走全量 resume
        // （spec §7.3）。先于既有的错误处理，否则会被当成普通失败。
        if (
          isRemoteClient() &&
          (e as { data?: { code?: string } } | undefined)?.data?.code ===
            "stale_context"
        ) {
          const v = store.peek(id);
          if (v) {
            // `0` 只是「强制作废」的哨兵：清掉 warm 后 selectThread 会走 resume 全量
            // 回放，回放中 upsertItems 会以真实世代覆盖它。
            store.mutateThread(id, (view) => {
              view.syncState = "syncing";
              view.session.adoptEpoch(0, null);
            });
          }
          warm.current.delete(id);
          inFlightResume.current.delete(id);
          store.setSessionError(id, tr("app.clearedElsewhere"));
          // 发送没有成功：乐观回声必须回滚，否则转录里会留下一条「已发出」的幽灵
          // 消息（与下方的普通失败路径一致）。草稿与待发附件保留，用户确认后可重发
          //（spec §7.3「草稿保留」）。
          store.mutateSession(id, (sess2) => {
            sess2.dropLocalUserMessage(text);
          });
          void selectThread(id, { forceResume: true });
          return false;
        }
        lastError = e;
        const code = sendMethodMismatchCode(e);
        // 带附件时没有可换的方法：换到 turn/interject 只会丢掉附件。就地失败，
        // 把错误交给用户，附件留着重试。纯文本才做那一次方法互换。
        if (hasFiles || code === null) break;
        // Adopt the server's view so the next send (and the button) is right.
        method = method === "turn/interject" ? "turn/start" : "turn/interject";
        session.turnActive = method === "turn/interject";
        const view = store.peek(id);
        if (view)
          view.status = method === "turn/interject" ? "running" : "idle";
      }
    }
    store.setSessionError(id, formatError(lastError));
    // Roll back the optimistic bubble so a rejected send does not leave a
    // phantom user message. (The server echoes the opening item on success, so
    // this only ever removes *our* pending copy.) The attachments stay pending:
    // the user's files must survive a failed send for a retry.
    store.mutateSession(id, (sess2) => {
      sess2.dropLocalUserMessage(text);
    });
    return false;
  };

  /**
   * 「一键安装 Superpowers」：起一个新会话，把安装指令发给 agent 去执行。
   *
   * 为什么不自己 `git clone`：安装要落到用户的磁盘上，必须走正常会话，让安装
   * 过程可见、按当前权限模式照常审批（spec 非目标第二条）。界面只负责把「去哪
   * 个目录、发什么指令」讲清楚。
   *
   * 顺序是有意的：先建会话、拿到 id，**然后**才记已读并关弹窗。反过来写的话，
   * 会话建失败时引导已经关掉了，用户既没装成也没有入口再点一次。
   */
  const installSuperpowers = async () => {
    // 优先用用户正在看的看板所属项目：安装是把 skill 放进 `~/.yi-agent/skills`
    // （与项目无关），但会话要有 cwd，落在看板项目里最符合用户当下的心智。
    const targetProject = kanbanProject ?? current?.info?.cwd ?? undefined;
    const threadId = await newThread(targetProject);
    if (!threadId) {
      // 抛给弹窗内联展示：弹窗不关，用户还能重试或改用手动命令。
      throw new Error(tr("app.installSessionFailed"));
    }
    markKanbanGuideSeen();
    setKanbanGuideOpen(false);
    // 显式带上 `threadId`：`newThread` 末尾还有一次 `refreshThreads()`，期间用户
    // 切了会话的话 `store.currentId` 已经不是这一条了。
    // 指令是要**发出去的消息内容**：按发送时的界面语言取，而不是模块加载时的。
    const sent = await send(superpowersInstallPrompt(), threadId);
    if (!sent) {
      store.setSessionError(threadId, tr("app.installSendFailed"));
    }
  };

  /**
   * 附件入口（桌面端）：一次「原生多选 → 逐个预检 → 入待发列表」。
   *
   * 文档与图片**共用一个选择器**：`filters` 给出并集（默认项）与两个收窄项，用户不必
   * 先判断文件属于哪一类；分类由路径扩展名决定（两个白名单互斥，见
   * `pendingKindFromPath`），再按类选各自的预检函数（上限不同：文档 50 MB、图片
   * 20 MB）。发送时的协议形态仍由 `kind` 决定，本入口只负责带对 `kind` 入列。
   *
   * 逐个本地预检：不合格的就地报错（写进会话错误）并丢弃，合格的才进待发列表。
   * 报错与加入互不影响——一次多选里混着好坏文件是常态，不能因为一个坏文件把
   * 整次选择作废。
   */
  const pickIntoSession = async (): Promise<void> => {
    const id = store.currentId;
    if (!id) return;
    // iOS/远端没有原生选择器：桌面端能力，在别处不假装有。远端图片走自己的路
    // （见 `pickImagesOnRemote`），同样不碰这里。
    if (isRemoteClient()) return;
    const { open } = await import("@tauri-apps/plugin-dialog");
    const picked = await open({
      directory: false,
      multiple: true,
      filters: [
        // 默认项是并集：一次选择里文档与图片都能选。
        {
          name: tr("app.filter.all"),
          extensions: [...ATTACHMENT_EXTENSIONS, ...IMAGE_EXTENSIONS],
        },
        { name: tr("app.filter.documents"), extensions: [...ATTACHMENT_EXTENSIONS] },
        { name: tr("app.filter.images"), extensions: [...IMAGE_EXTENSIONS] },
      ],
    });
    // 多选回数组；单选/取消回字符串或 null。统一成数组再处理。
    const paths = Array.isArray(picked) ? picked : picked ? [picked] : [];
    if (paths.length === 0) return;

    const problems: string[] = [];
    const accepted: PendingAttachment[] = [];
    for (const p of paths) {
      const name = fileNameOf(p);
      // 桌面端拿不到 file size（dialog 只给路径）：大小交给服务端权威校验，
      // 这里只做扩展名预检——传 size=0 意为"未知"，不会误判为超限，避免把
      // 注定被拒的类型发出去。
      //
      // 分类先于预检：扩展名决定走哪套白名单/上限。文档与图片的白名单互斥，
      // 故一个路径只会落到其中一支。
      const kind = pendingKindFromPath(p);
      const problem =
        kind === "image"
          ? imageAttachmentProblem(p, 0)
          : attachmentProblem(p, 0);
      if (problem) {
        problems.push(tr("app.attachmentProblem", { name, problem }));
        continue;
      }
      accepted.push({ path: p, name, size: 0, kind });
    }
    if (accepted.length > 0) {
      setPending((prev) => ({
        ...prev,
        [id]: [...(prev[id] ?? []), ...accepted],
      }));
    }
    if (problems.length > 0) {
      store.setSessionError(id, problems.join("；"));
    }
  };

  /**
   * 附件入口：桌面端打开一次原生多选（文档与图片混选，按扩展名分流）；远端
   * （iOS）没有共享文件系统，回落为图片专用选择器（那里本就不支持文档附件）。
   */
  const pickAttachments = (): Promise<void> =>
    isRemoteClient() ? pickImagesOnRemote() : pickIntoSession();

  /**
   * 远端（iOS）的图片选择器：webview 自带的 `<input type="file">`。
   *
   * 这里没有 Tauri dialog（那是桌面端能力），也不该有：iOS 上相册由系统选择器
   * 交付，`accept="image/*"` 让系统只显示图片，`multiple` 允许多选。选中的是
   * `File`（字节在本地内存里，iOS 与桌面不共享文件系统），故必须分片上传。
   *
   * 选择器是**当场造、用完即摘**的：没有任何 UI 依赖它长期存在，挂一个隐藏 input
   * 在 DOM 里只会多一份要维护的状态。
   *
   * 与 `pickIntoSession` 同一套「逐个处理、好坏互不影响」的语义：坏的（预检不过、
   * 或上传失败）就地报错并丢弃，好的照常入列；一次多选里混着好坏是常态，不能因为
   * 一个坏文件把整次选择作废。
   */
  const pickImagesOnRemote = async (): Promise<void> => {
    const id = store.currentId;
    if (!id) return;
    // 注意：`pickImageFiles()` 必须在**用户手势的同一个任务**里被调用（它内部
    // `input.click()` 才会打开系统选择器）。所以它之前不许插入任何 `await`——加了
    // 一个就会让 iOS 静默地什么都不弹。
    const files = await pickImageFiles();
    if (files.length === 0) return;
    // 预热与随后的分片上传并行：用户还在等上传时，运行环境已经在建了。
    // 放在这里而不是 `pickImageFiles()` 之前——那会插入一次多余调用，干扰 iOS
    // 系统选择器必须在用户手势同一任务里被打开这条约束（见上）。
    maybePrewarmRuntime(id);

    const problems: string[] = [];
    const accepted: PendingAttachment[] = [];
    for (const file of files) {
      // 预检用本地就能知道的字节数与文件名：不合格的不必先花带宽传上去再被拒。
      //
      // HEIC/HEIF 是唯一例外——`IMAGE_EXTENSIONS` 白名单里没有它，但那条路**正是**
      // 要给 `uploadImage` 去转码的（iOS 相册默认就是 HEIC，在这里拦下等于这个功能
      // 永远走不到）。所以对 HEIC 只保留 20 MB 上限，扩展名白名单交给转码那一步：
      // 转不动就由 `uploadImage` 抛明确的 HEIC 错误。非 HEIC 仍走完整预检。
      const problem = isHeic(file)
        ? imageSizeProblem(file.size)
        : imageAttachmentProblem(file.name, file.size);
      if (problem) {
        problems.push(`${file.name}：${problem}`);
        continue;
      }
      try {
        // 上传成功即以服务端返回的**工作区相对路径**入列：`image/read` 以会话 cwd
        // 为根，只有这个路径能读回缩略图（OS 对话框给的绝对路径做不到）。
        const { uploadId, path } = await uploadImage(imageCall, id, file);
        accepted.push({
          path,
          name: file.name,
          size: file.size,
          kind: "image",
          uploadId,
        });
      } catch (e) {
        problems.push(
          tr("app.attachmentReadError", { name: file.name, error: formatError(e) }),
        );
      }
    }
    if (accepted.length > 0) {
      setPending((prev) => ({
        ...prev,
        [id]: [...(prev[id] ?? []), ...accepted],
      }));
    }
    if (problems.length > 0) {
      store.setSessionError(id, problems.join("；"));
    }
  };

  /** 从当前会话的待发列表里移除一个附件（用户点了 chip 上的叉）。 */
  const removePendingAttachment = (path: string): void => {
    const id = store.currentId;
    if (!id) return;
    setPending((prev) => ({
      ...prev,
      [id]: (prev[id] ?? []).filter((a) => a.path !== path),
    }));
  };

  const interrupt = () => {
    const id = store.currentId;
    if (!id) return;
    clientRef.current
      ?.request<{ alreadyIdle?: boolean }>("turn/interrupt", { threadId: id })
      .then((resp) => {
        // 服务端说「本来就没在跑」：本地那枚 Stop 是过期状态（`turn/completed`
        // 在出站队列被灌满时丢了）。立刻纠正，否则按钮会一直显示 Stop，用户
        // 以为没点到，反复点也只是空转。不清 items——历史内容本身没有错。
        if (resp?.alreadyIdle) {
          store.mutateSession(id, (sess2) => {
            sess2.clearTurn();
          });
        }
      })
      .catch((e) => {
        store.setSessionError(id, formatError(e));
      });
  };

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
    if (!id) return;
    store.setDraft(id, text);
    // 冷态远端会话：第一个非空字符就后台预热运行环境，把唤醒开销挪到打字阶段
    // （spec §3.1）。空白字符不触发；旁支草稿走 `sideSessionRef.setDraft`，不经过这里。
    if (text.trim().length > 0) {
      maybePrewarmRuntime(id);
    }
  };
  // `useSideSession` 首问失败时把原问题还回输入框（避免吞掉用户输入）。
  changeDraftRef.current = (text, id) => changeDraft(text, id ?? store.currentId);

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
   * 把拖入的路径插进**当前会话**的草稿。
   *
   * 与 `changeDraft` 同一条通路（写 `view(id).draft` + `force`）：草稿属于会话，
   * 所以切走再切回，路径仍在原会话的输入框里。没有当前会话时无处可放，忽略——
   * 与输入框的 `disabled` 护栏一致，不留"拖进去却静默丢路径"的死路。
   */
  const dropPathsIntoDraft = (paths: string[]): void => {
    const id = store.currentId;
    if (!id) return;
    const { text, caret } = insertDroppedPaths(
      store.view(id).draft,
      composerCaret.current,
      paths,
    );
    store.setDraft(id, text);
    composerCaret.current = caret;
    setCaretSeek({ seq: ++seekSeq.current, pos: caret });
  };

  const dragDrop = useDragDropPaths({
    subscribe: subscribeDragDrop,
    isRemote: isRemoteClient(),
    targetRef: composerCardRef,
    onDrop: dropPathsIntoDraft,
  });

  /**
   * 记下某会话下拉写入成功后的模型结果。
   *
   * 只更新**那个**会话的 `info.model_ref` / `info.model`：写的是哪个会话，就更新
   * 哪个——切换会话的瞬间下拉可能已不指向当前会话，按 id 落笔才不会把结果写到
   * 别人头上。写入方（ModelPicker）已确认 RPC 成功，这里不做乐观更新。
   */
  const changeThreadModel = (
    id: string,
    ref: string | null,
    model: string | null,
  ) => {
    const view = store.peek(id);
    if (!view) return;
    if (view.info) {
      const prevInfo = view.info;
      store.setInfo(id, {
        ...prevInfo,
        model_ref: ref,
        model: model ?? prevInfo.model,
      });
    }
  };

  /**
   * 记下某会话 effort 控件写入成功后的**已应用**档位（`null` = 已清除覆盖）。
   *
   * 与 `changeThreadModel` 同理：只更新被点名的那条会话，写入在途时用户可能已切走，
   * 按 id 落笔才不会落到别人头上。写入方（ModelPicker）已确认 RPC 成功、并以服务端
   * 回包为准，这里不再乐观推断。跨客户端改的走 `thread/reasoningEffortChanged`。
   */
  const changeThreadEffort = (id: string, effort: string | null) => {
    if (!store.peek(id)) return;
    store.setReasoningEffort(id, effort);
  };

  /**
   * 切换灵动岛。不做乐观更新：写盘成功才改本地状态并让壳建/销毁浮窗，
   * 失败时开关保持原状并把原因摆到主界面——静默会让人以为已经生效。
   *
   * 顺序不能反：先标记已触碰，再发写入。此刻若还有一趟 `ui/settings/read`
   * 在途（重启重放的握手），它回来时必须让位给用户这次选择。
   */
  const onToggleDynamicIsland = async (next: boolean) => {
    islandTouchedRef.current = true;
    try {
      await writeDynamicIsland(hostCall, next);
    } catch (e) {
      // `setCurrentError` 现在经 `store.setSessionError` 写入并广播，红条会自己出现。
      setCurrentError(formatError(e));
      return;
    }
    setIslandEnabled(next);
    // 立即建/销毁浮窗（设计文档「改完立即生效」）。只改 state 的话用户拨完
    // 界面毫无变化——窗口不会自己出现，关掉后旧窗口也不会自己消失。
    // `ensure_window` / `destroy_window` 都是幂等的；浏览器与手机端没有这条
    // 命令，静默跳过。
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("island_set_enabled", { enabled: next });
      } catch {
        // 浏览器环境（vitest / 纯 web）没有这条命令，静默跳过。
      }
    })();
  };

  // Sidebar badges: server-authoritative status per thread + unread marker for
  // threads that finished a turn while the user was looking elsewhere.
  const statuses = new Map<string, ThreadStatus>();
  const unread = new Map<string, TurnStatus>();
  // 离线时不画未读点（spec §3.2）：此时列表来自本地缓存，两个水位都是上次同步
  // 的快照。缓存里「未读」可能早就被另一台设备读掉了，画出来是在误导用户；而
  // 手机离线时的蓝点尤其容易与桌面矛盾——那正是要修的现象。宁可少画一个点。
  const hideUnread = isMobile && (offline || syncStale);
  for (const g of sess.groups)
    for (const t of g.threads) {
      const v = store.peek(t.thread_id);
      if (!v) continue;
      statuses.set(t.thread_id, v.status);
      if (!hideUnread && v.unread && t.thread_id !== sess.currentId)
        unread.set(t.thread_id, v.session.lastStatus ?? "completed");
    }

  const approval = current?.approval ?? null;
  const bannerItems = store
    .pendingApprovalsElsewhere()
    .filter((r) => !dismissedApprovals.current.has(r.id));

  // 浮窗的跳转监听只注册一次，但 selectThread 每轮重绘都是新函数。
  // 用 ref 转发，避免监听器捕获第一帧的旧实现。
  const selectThreadRef = useRef(selectThread);
  useEffect(() => {
    selectThreadRef.current = selectThread;
  }, [selectThread]);

  /**
   * 浮窗上报：模型变了才发。
   *
   * **刻意不写依赖数组。** 这不是漏写：`status` / `unread` / `lastCompletedAt`
   * 全挂在 `ThreadStore` 这个可变对象上，React 看不见它们的写入（store 的订阅是
   * 通过 `useThreadStoreVersion` 订阅**版本号**，不是这些字段的引用）。
   * `turn/completed` 只改 store 并通知订阅者，而 `groups` / `pinned` 两个数组的
   * 引用**不会变**。所以写成 `useEffect(..., [sess.groups, sess.pinned])` 会让
   * 「任务跑完」这个核心事件永远不进 effect——岛不再报告完成。要加依赖就必须先
   * 把 store 的变更提升成 state，那是另一个量级的改动，不在本期。
   *
   * 每帧的代价已经量过：`collectIslandInputs` 是一次 `Map` 构建 + N 次
   * `store.peek`（O(N)，N = 会话条数，量级几十到几百），微秒级。真正贵的是
   * IPC，而 IPC 由下面的 `islandModelsEqual` 挡掉了（设计文档 §7.3）。
   * 所以这里接受「每帧算一遍、变了才发」，不要再用 `useMemo` 包一层——
   * 包了反而会因为依赖不全而漏掉完成事件。
   */
  const islandModelRef = useRef<IslandModel | null>(null);
  useEffect(() => {
    // 开关没开就不上报：甚至不该让 Rust 侧多做一次比较。
    // 手机端同样不上报：它可能连着已开灵动岛的桌面主机（那里 read 回来 `true`），
    // 但浮窗在主机上，手机没有任何 IPC 可发——每帧白试一次 `island_report`。
    if (isMobile || islandEnabled !== true) {
      islandModelRef.current = null;
      return;
    }
    const next = buildIslandModel(
      // 侧栏列表描述的是**当前活动槽位**的会话（非活动槽位的帧不写视图，见
      // `ownsThreadView`），故每一条都带当前槽位。浮窗跳转据此先切回来。
      collectIslandInputs(sess.groups, sess.pinned, store, activeSlotRef.current),
      sess.currentId,
      activeSlotRef.current,
    );
    if (islandModelsEqual(islandModelRef.current, next)) return;
    // 先认下这一版再发：发不出去时下一帧会重算同一个模型，若这里不回退就会
    // 判定「没变」而永不重试。所以 catch 里把它清空（等价于「没发成功」）。
    islandModelRef.current = next;
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("island_report", { model: next });
      } catch {
        // 上报失败不该影响对话：浮窗是附属视图，下次模型变化会再试。
        if (islandModelRef.current === next) islandModelRef.current = null;
      }
    })();
  });

  /**
   * 浮窗要求打开某条会话。
   *
   * 复用 `selectThread` 而不是自己拼：它负责 markRead、按 running/warm/cold
   * 选 readItems 或 resume、清旁支视图。漏任何一步都会让用户看到旧内容
   * （设计文档 §5）。
   */
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        // payload 有两种形状：新的 `{ slot, threadId }`（远端行必须带槽位，
        // 否则在那台机器上找不到这条会话），以及旧的裸字符串（兼容已发布的
        // 浮窗）。字符串一律按「当前槽位」处理——旧浮窗只会报本机会话。
        const stop = await listen<unknown>("island://open-thread", (event) => {
          const raw = event.payload;
          let slot: string | null = null;
          let threadId: string | null = null;
          if (typeof raw === "string") {
            threadId = raw;
          } else if (raw !== null && typeof raw === "object") {
            const p = raw as { slot?: unknown; threadId?: unknown };
            if (typeof p.slot === "string" && p.slot.length > 0) slot = p.slot;
            if (typeof p.threadId === "string" && p.threadId.length > 0)
              threadId = p.threadId;
          }
          if (threadId === null) return;
          const id = threadId;
          void (async () => {
            // 跨槽位：先切过去再选会话。顺序反了 `selectThread` 会用当前槽位的
            // 客户端去读一个属于另一台机器的 thread id。
            if (slot !== null && slot !== activeSlotRef.current) {
              await switchSlotRef.current(slot);
            }
            await selectThreadRef.current(id, { reveal: true });
          })();
        });
        if (disposed) stop();
        else unlisten = stop;
      } catch {
        // 浏览器环境（vitest / 纯 web）没有 Tauri 事件，静默跳过。
      }
    })();
    return () => {
      disposed = true;
      unlisten?.();
    };
    // selectThread 每轮重建，但监听只注册一次：用 ref 读最新实现，
    // 否则每次通知都会重装监听器。
  }, []);

  // 首启的 iOS 没有远端配置时先配对：此时 transportFactory 会退回
  // tauriTransport()，而 iOS 上根本没有 Tauri IPC——继续往下渲染就是死路。
  // 桌面永远不会进这个分支（isIos 为 false）。
  //
  // **不用早退 `return`**：这个组件下方还有 hook（环境订阅、`switchSlot`），
  // 早退会让两次渲染经历的 hook 数不同（React 报 "Rendered more hooks than
  // during the previous render"）。改成先算出 `shell`，最后统一挑视图。
  const shell = (needsPairing(isIos()) ? (
      <PairingScreen
        // PairingScreen 保证这个回调发生在 saveRemoteConfig 之后，所以此刻
        // 存储里已经有 {url, token}；版本号让上面的 effect 重跑，这一次
        // transportFactory 选中的是 ws。
        onPaired={() => {
          void resetCacheScope().catch(() => {
            /* 清理失败：scope 键保持旧值，下次启动会重试。
               不能让配对本身失败——否则用户卡在配对界面连不上。 */
          });
          prefs.setPairingVersion((v) => v + 1);
        }}
        redeem={defaultRedeem}
      />
    ) : prefs.repairing ? (
      <PairingScreen
        // 预填当前已存地址（用户可改可重扫）；读不到时留空，不影响提交。
        initialUrl={
          storedRemoteConfig(
            (globalThis.localStorage as StorageLike | undefined) ??
              emptyStorageLike,
          )?.url
        }
        notice={prefs.repairNotice ?? undefined}
        onCancel={() => {
          prefs.setRepairing(false);
          prefs.setRepairNotice(null);
          // 记住"用户已经答过"：退避重连再撞 4401 也不得把他弹回来。
          prefs.repairDismissedRef.current = true;
        }}
        onPaired={() => {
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
          warm.current.clear();
          inFlightResume.current.clear();
          pendingResumes.current.clear();
          selectionRevision.current += 1;
          cacheMetaRef.current.clear();
          cachedAt.current.clear();
          syncPlanRef.current.clear();
          persistTimers.current.clear();
          toppedUp.current.clear();
          persistedFp.current.clear();
          // SubscriptionWindow 没有 clear()，整体换新（与该重连路径保持一致）。
          subWindow.current = new SubscriptionWindow();
          // 所有在途回放已被丢弃：看门狗的定时器必须一并停掉，否则它们会在
          // 15s 后对着一个已经重置的 store 报失败（设计 §6 不变量 5）。
          for (const wd of syncWatchdogs.current.values()) wd.stop();
          syncWatchdogs.current.clear();
          void resetCacheScope().catch(() => {});
          prefs.setRepairing(false);
          prefs.setRepairNotice(null);
          prefs.setPairingVersion((v) => v + 1);
        }}
        redeem={defaultRedeem}
      />
    ) : null);

  /** 当前活旁问；`null` 表示主视图。 */
  const activeSide = sideSession.active;

  /**
   * 当前会话的完整身份，只用于隔离输入框的本地提交锁。
   *
   * 旁支以 `sideId` 区分：同一父下重开旁问会得到新的 `sideId`，上一代的在途
   * 回包不能解开新一代的锁（spec §5.2「双击或重复 Enter 不重复发送」）。
   */
  const composerConversationKey =
    activeSide !== null
      ? JSON.stringify(["side", activeSide.sideId])
      : JSON.stringify(["main", activeSlotRef.current, sess.currentId]);

  /**
   * 当前会话的**单一判别投影**（spec §5.1）。
   *
   * 正文、输入、动作三者的身份必须来自这同一份值：它们曾经是三处各自 `if
   * (side)` 拼出来的，于是「界面显示旁支、发出去却进了父」这种错配只需要一处
   * 漏判就能发生。这里只做一次判别，下面所有分支都从它读。
   */
  const conversation: CurrentConversation =
    activeSide !== null
      ? { kind: "side", view: activeSide }
      : {
          kind: "main",
          hostKey: activeSlotRef.current,
          parentId: sess.currentId,
        };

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
  if (conversation.kind === "side") {
    const key = composerConversationKey;
    const shape = `${conversation.view.items.length}:${conversation.view.items.map((i) => i.id).join(",")}`;
    if (sideLastShape.current.get(key) !== shape) {
      sideLastShape.current.set(key, shape);
      sideStructuralVersion.current.set(
        key,
        (sideStructuralVersion.current.get(key) ?? 0) + 1,
      );
    }
  }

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
    activeSide === null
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
    if (activeSide !== null) {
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
    if (activeSide === null) return null;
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
    view: (activeSide !== null ? "side" : "main") as "main" | "side",
    supported: sideSupported,
    canControl: sideCanControl,
  };

  /**
   * 打开当前连接上的旁问（可带首问）。
   *
   * `parentId` 由 hook 自己按「发起那一刻」捕获，迟到回包由 `navRev` 比对丢弃，
   * 所以这里不需要再定格一次。
   */
  const openSide = async (question: string): Promise<boolean> => {
    const ok = await sideSessionRef.current.open(question);
    // open 阶段失败时 hook 把原因记在自己的 `error` 上，它在渲染期即被读到；
    // 无需额外的全局 tick。
    return ok;
  };

  /**
   * 旁支作用域内的状态命令。
   *
   * 两条都不读父会话：`/usage` 只算旁支自己那一份；`/config` 在新契约里没有
   * 独立读取入口（旁问固定用创建时的配置），只给一句说明。读父的实现会让用户
   * 以为父的模型/费用就是旁支的。
   */
  const runSideScopedSlash = (name: string, args: string | null): void => {
    const a = sideSessionRef.current.active;
    if (a === null) return;
    if (name === "help") {
      // 文案必须把**后果**写在前面：`/back` 与 `/side-close` 都会停止回答并
      // 丢弃本次旁问（spec §6.1），没有「返回但保留」这条路。
      setSideNotice(
        tr("app.side.help") +
          (args ? tr("app.side.helpArgSuffix", { command: args }) : ""),
      );
      return;
    }
    if (name === "config") {
      setSideNotice(tr("app.side.config"));
      return;
    }
    if (name === "usage") {
      const totals = a.usage.total;
      setSideNotice(
        tr("app.side.usage", {
          input: totals.input,
          output: totals.output,
          cacheCreation: totals.cache_creation,
          cacheRead: totals.cache_read,
          reasoning: totals.reasoning,
        }) +
          (a.usage.complete
            ? tr("app.side.usageComplete")
            : tr("app.side.usageInProgress")),
      );
    }
  };

  /**
   * 关闭旁问（`/side-close` 与返回按钮共用）。
   *
   * 单活模型里关闭就是退出即销毁：`closeSide()` 立刻退回主视图并异步发
   * `side/close`，不设重入屏障。主视图也能关后台旁问。
   */
  const beginSideClose = (): void => {
    if (sideSessionRef.current.active === null) {
      setSideNotice(tr("app.side.noneOpen"));
      return;
    }
    sideSessionRef.current.closeSide("command");
  };

  /**
   * 执行一条旁支命令。
   *
   * 返回 `false` 表示「没执行」（能力不足、没有连接等），输入框据此保留草稿。
   * **所有分支都在这里落地**，`MessageInput` 只管把决定交过来——它不该知道
   * 旁支怎么开、怎么关。
   */
  const runSideCommand = async (command: SideCommand): Promise<boolean> => {
    switch (command.kind) {
      case "invalid":
        setCurrentError(command.message);
        return false;
      case "command":
        // help/config/usage：走旁支作用域的实现，绝不溜回父会话的
        // `onSlashCommand`（那会读到父的配置与父的用量）。
        runSideScopedSlash(command.name, command.args);
        return true;
      case "back":
        // 主视图里 `/back` 是空操作，但**必须说一句**：否则用户敲了之后既没
        // 换视图也没有反馈，会以为没生效。
        if (sideSessionRef.current.active === null) {
          setSideNotice(tr("app.side.alreadyMain"));
        } else {
          sideSessionRef.current.closeSide("back");
        }
        return true;
      case "close":
        beginSideClose();
        return true;
      case "open":
        return await openSide(command.question);
    }
  };

  /**
   * 切到另一个环境（本机 ↔ 某台 SSH 服务器）的**唯一**入口。
   *
   * 为什么必须收口成一个函数：槽位是「这一屏所有内容属于哪台机器」这个前提，
   * 它牵动的不只是一个 ref——活动客户端、diff 归属、审批归属、记住的会话、
   * 侧栏列表、模型清单，任何一处漏改，用户就会在一台机器上看到另一台的会话。
   * 分散在几个点击处理里改，漏一处不会有编译错误，只会有「切过去看到别人的
   * 对话」。所以这里按依赖顺序一次做完。
   *
   * 幂等：target 已经是活动槽位时直接返回（点一下自己不该清 diff、不该重拉）。
   */
  const switchSlot = useCallback(
    async (target: Slot): Promise<void> => {
      if (target === activeSlotRef.current) return;
      const previous = activeSlotRef.current;
      // 本次切换的序号。建连/握手都要 `await`（远端可能等安装），期间用户完全
      // 可能又切到第三个槽位。没有这个序号的话，先发起的那一次会在 await 之后
      // **照旧**执行第 3~7 步：`syncActiveClient` 读的是「现在的」ref，于是把
      // clientRef 指向新槽位的连接，却又去恢复旧目标槽位记住的会话——结果是
      // 拿 B 的连接去打开 A 的 thread id。这正是这个函数存在的意义（防止在
      // 一台机器上看到另一台机器的会话）要挡的事，所以每一步之后都要核对。
      const run = ++switchRunRef.current;

      // 1) 先记下旧槽位正看着哪条会话，再把 ref/state/注册表一起改成新槽位。
      //    顺序：先写 ref 再写 state——`state` 只是渲染影子，逻辑判据一律读 ref，
      //    这样即使中间有 await，后面的判定也已经看到新槽位。
      slotThreadMemory.current.set(previous, sess.currentIdRef.current);
      activeSlotRef.current = target;
      setActiveSlot(target);
      registryRef.current.setActive(target);
      // 运行中的 subagent 数属于旧环境：切走的瞬间归零，新环境的快照由
      // 第 3 步之后的 `refreshThreads()`（`thread/listAll`）带回来，避免在
      // 新槽位上先闪一眼旧环境的计数。
      sess.setRunningSubagents(0);

      // 2) 目标槽位还没有客户端就建一条并握手。远端要先让宿主把 ssh 通道拉起来
      //    （`remote_connect` 负责安装/上传/监管），否则建出来的 client 发什么
      //    都落空。连不上不该把用户卡在一条死连接上：错误进 banner，槽位切过去，
      //    连接由既有退避（握手失败路径）继续重试。
      if (registryRef.current.get(target) === undefined) {
        try {
          if (target !== LOCAL_SLOT) {
            const { invoke } = await import("@tauri-apps/api/core");
            await invoke("remote_connect", { serverId: target });
          }
          // 期间用户可能又切走了：那这次建连属于一个已经离开的槽位，仍要建
          // （它自己的连接），但**不能**让它把 clientRef 抢回去。
          const client = connectSlotRef.current(target);
          await handshakeRef.current(client);
        } catch (e) {
          setCurrentError(formatError(e));
        }
      }

      // 建连属于「用户点过的那一次」，即使他已经切走也照建（那是它自己的连接，
      // 下次切回来直接可用）；但**视图相关**的收尾动作只归最后一次切换。
      if (run !== switchRunRef.current) return;

      // 3) 活动客户端指向新槽位。必须在刷新列表**之前**：`refreshWorkspaces` /
      //    `refreshThreads` / `model/list` 都经 `rpc()` 读 `clientRef`。
      syncActiveClientRef.current();
      // 4) diff 是有主的（槽位 + 会话）：切槽位即清空，否则新槽位会先闪一眼旧
      //    槽位的 diff。
      diff.resetThreadDiff();
      //    正文 LRU 与回收标记同样有主：旧槽位的 id 在新槽位上是**另一条**会话
      //    （甚至不存在），留着旧槽位的顺序或标记只会错裁新槽位的正文或误降级读路径。
      residencyRef.current.clear();
      evictedTranscripts.current.clear();
      // 5) 恢复目标槽位记住的会话。目标槽位没有记忆就置空——绝不保留旧槽位那条
      //    会话：它的 id 在新机器上可能是**另一条**对话。
      const remembered = slotThreadMemory.current.get(target) ?? null;
      if (remembered !== null) {
        store.select(remembered);
        sess.setCurrentId(remembered);
      } else {
        // `ThreadStore` 没有「取消选中」的 API（`reset()` 会连内容一起清，太狠）。
        // 新建一条空会话视图再 `select` 它，等价于「当前无会话」：视图为空、没有
        // 任何 id 对应的真实 thread，界面走空态，也不会误把旧槽位的会话画出来。
        const emptyId = `::empty-slot::${target}`;
        store.select(emptyId);
        sess.setCurrentId(null);
      }
      // 6) 刷新目标槽位的三份列表：最近目录、会话列表、模型清单。都吞错——
      //    它们失败不该让切换本身失败（切换已经生效了）。
      await Promise.all([
        sess.refreshWorkspaces(),
        sess.refreshThreads(),
        (async () => {
          const c = registryRef.current.get(target);
          if (!c) return;
          try {
            const listed = await c.request<{ models?: unknown[] }>(
              "model/list",
              {},
            );
            // 空清单 = 那台机器还没配过模型：切过去后请一次引导（文案指向
            // 服务器，不复制本机密钥）。本机槽位不走这条分支。
            if (run !== switchRunRef.current) return;
            if (Array.isArray(listed?.models) && listed.models.length === 0) {
              setRemoteNeedsModels(true);
            } else {
              // 这台机器配好了模型：清掉上一次远端留下的「待引导」。不清的话，
              // 换到另一台已配好的服务器时会平白弹出一次向导。
              setRemoteNeedsModels(false);
            }
          } catch (e) {
            if (run !== switchRunRef.current) return;
            // `-32027 model_not_configured` 也是「没配」：同样请出引导。
            if (formatError(e).includes("-32027")) setRemoteNeedsModels(true);
            // 其余失败不影响切换；输入区的下拉会按空清单降级。
          }
        })(),
      ]);
      // 本机槽位没有「远端模型未配置」这回事：切回来时清掉，别让标记跨槽位残留。
      if (target === LOCAL_SLOT) setRemoteNeedsModels(false);

      // 7) 目标槽位若有后台审批，切过来后把队首弹出来。先移除再 `setApproval`：
      //    留在队列里会让切换器一直亮红点。从 live ref + 函数式 updater 取队首，
      //    避免 `await` 期间新入队的审批被旧闭包快照覆盖丢失。
      let popped: ApprovalRequest_ | null = null;
      const latestQueue = pendingApprovalsRef.current[target];
      if (latestQueue && latestQueue.length > 0) {
        popped = latestQueue[0];
        const poppedId = popped.id;
        setPendingApprovalsBySlot((prev) => {
          const cur = prev[target];
          if (!cur || cur.length === 0) return prev;
          const rest = cur.filter((item) => item.id !== poppedId);
          const next = { ...prev };
          if (rest.length > 0) next[target] = rest;
          else delete next[target];
          pendingApprovalsRef.current = next;
          return next;
        });
        store.setApproval(popped);
      }
    },
    [diff, sess, store],
  );
  /**
   * 切换器红点要的是「条数」，而队列存的是「请求」。派生在这里，不在渲染处
   * 每次 `.length`——那样切换器一重绘就得遍历整个队列。
   */
  const pendingApprovalCounts = useMemo(() => {
    const out: Record<string, number> = {};
    for (const [slot, queue] of Object.entries(pendingApprovalsBySlot)) {
      if (queue.length > 0) out[slot] = queue.length;
    }
    return out;
  }, [pendingApprovalsBySlot]);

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

  /**
   * 状态点分档的唯一判据：宿主报告的 `errorCode` 存在时就按「连接失败」画。
   *
   * 为什么不能只看 `status`：主机指纹变更、ssh 认证失败这类错误，宿主会先发
   * `disconnected` 再带一个 `errorCode`（见 `bridge.rs` 的 `status_payload`）。
   * 只读 `status` 的话，一台**连不上**的服务器会被画成「已断开」的灰点，用户
   * 看不出必须去点「信任主机」——这正是验收标准里「不谎报绿灯」的另一面：
   * 也不能把失败画得像正常离线。
   */
  const toneOfStatusRow = (row: {
    status: string;
    errorCode?: string;
  }): string => (row.errorCode ? "error" : row.status);

  /**
   * 清单/状态的「内容相同」判定：为的是**保住引用稳定**。
   *
   * 两者都是 `useEffect` 的依赖（订阅 effect 依赖 `environmentServers`），而且
   * 刷新由挂载时触发。如果每次刷新都无条件换新对象，effect 会自己把自己重新
   * 触发一遍，形成无限刷新——单看界面还正常，代价是测试里任何「等一个 promise
   * 落定」的断言永远等不到。比较用业务字段而非 `===`：服务端返回的是新对象。
   */
  function sameServers(a: EnvironmentServer[], b: EnvironmentServer[]): boolean {
    if (a.length !== b.length) return false;
    return a.every((x, i) => x.id === b[i].id && x.label === b[i].label && x.host === b[i].host);
  }

  function sameStatuses(
    a: Record<string, string>,
    b: Record<string, string>,
  ): boolean {
    const keys = Object.keys(a);
    if (keys.length !== Object.keys(b).length) return false;
    return keys.every((k) => a[k] === b[k]);
  }

  /**
   * 环境清单与连接状态的订阅。
   *
   * 三件事：
   * 1. 挂载时拉一次 `remote_list` + `remote_status`（切换器要有初始数据）；
   * 2. 订阅每台服务器的 `app-server://status/<id>`，把真实状态（含安装阶段、
   *    SSH 报错）写进 `environmentStatuses`——不订阅就只能显示「上次拉取时」的
   *    快照，用户点「连接」之后状态永远停在旧值；
   * 3. `remote_ssh` 开关变化时重拉/清空。
   *
   * 监听器只为**当前已配置的服务器**注册：不按 id 建通配监听（Tauri 的事件名
   * 必须逐条 listen），也不为不存在的服务器留监听。
   */
  useEffect(() => {
    let disposed = false;
    let stops: Array<() => void> = [];
    void (async () => {
      await refreshRemoteEnvironments();
      if (disposed) return;
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const registered: Array<() => void> = [];
        for (const server of environmentServers) {
          const stop = await listen<StatusEventPayload>(
            `app-server://status/${server.id}`,
            (event: { payload?: StatusEventPayload }) => {
              const payload = event.payload;
              const state = payload?.state;
              if (typeof state !== "string") return;
              setEnvironmentStatuses((prev) => ({
                ...prev,
                [server.id]: toneOfStatusRow({
                  status: state,
                  errorCode: payload?.errorCode,
                }),
              }));
            },
          );
          if (disposed) {
            stop();
            return;
          }
          registered.push(stop);
        }
        stops = registered;
      } catch {
        // 纯 web / vitest 环境没有 Tauri 事件：状态保持上次拉取的快照即可。
      }
    })();
    return () => {
      disposed = true;
      for (const stop of stops) stop();
    };
  }, [refreshRemoteEnvironments, environmentServers]);

  // 生命周期闭包在 effect 里现建（见 `createConnectionLifecycle` 的说明），而
  // `switchSlot` 要在任意时刻调用它们。用 ref 转发，避免 `useCallback` 依赖一个
  // 每轮 effect 都换新身份的对象。
  const switchSlotRef = useRef<(slot: Slot) => Promise<void>>(async () => {});
  switchSlotRef.current = switchSlot;
  // 生命周期闭包的转发 ref：见 effect 里 `scheduleReconnectRef` 的同一说明。
  const connectSlotRef = useRef<(slot: Slot) => RpcClient>(() => {
    throw new Error("connection lifecycle not ready");
  });
  const syncActiveClientRef = useRef<() => void>(() => {});
  const handshakeRef = useRef<(client: RpcClient) => Promise<void>>(async () => {});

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
   */
  const isHomeEmpty =
    kanbanProject === null &&
    conversation.kind === "main" &&
    (current?.session.items.length ?? 0) === 0 &&
    !mainSyncing &&
    mainSyncError === null &&
    // 重试横幅（`ChatView` 内的 `retrying`）与本地缓存提示都只活在转录分支里。
    // 零条消息时它们唯一可能出现的位置就是这里，漏掉守卫会把「正在重试」与
    // 「离线读缓存」两种状态静默吞成一张干净的首页。
    (current?.session.retrying ?? null) === null &&
    !(sess.currentId !== null && offline && cachedAt.current.has(sess.currentId)) &&
    approval === null;

  /*
   * 右侧详情栏（子 agent + Git Diff）的**常驻**入口：收起动作够不着的地方必须
   * 留一条回去的路，否则收起就成了单向操作。常驻图标在收起后仍在，故栏的开合
   * 可逆（面板的「关闭」是另一条路，两者都走 panelOpen）。手机端栏是抽屉、由
   * 媒体查询收口，入口不适用（与侧栏一致）。标签用「会话详情面板」而非
   * 「收起/展开…」，以免与控件内文案的无障碍名撞车（两个同名控件会让人/测试都
   * 选不准）。
   *
   * 它挂在主区顶部拖拽条的右端（`[data-main-topbar]`），不再占用状态栏：
   * 状态栏是窗口级信息，面板开关属于会话区。
   */
  const detailPanelToggleButton: ReactNode =
    sess.currentId && !isMobile ? (
      <button
        type="button"
        aria-label={tr("app.aria.detailPanelToggle")}
        aria-expanded={sess.panelOpen}
        title={sess.panelOpen ? tr("app.detail.collapse") : tr("app.detail.expand")}
        onClick={() => {
          sess.setPanelOpen((v) => !v);
          // 每次打开都拿一份当前 diff：面板可能开着很久，快照会过期。
          if (!sess.panelOpen)
            void diff.loadThreadDiff(sess.currentId!, diff.diffBase);
        }}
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
   * 输入区（反馈行 + 错误条 + 输入卡 + 会话级提示）。
   *
   * 两种主布局共用同一份 JSX：`MessageInput` 的 props 近百行，复制一份就意味着
   * 以后每加一个输入相关的能力都要记得改两处。形态差异只由 `variant` 承担。
   */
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
      {composerFeedback !== null && (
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
            : (current?.session.lastError ?? null)
        }
        onDismiss={
          conversation.kind === "side" && conversation.view.error !== null
            ? () => sideSessionRef.current.dismissError()
            : conversation.kind === "main" && current?.session.lastError
              ? () => {
                  // `current` 就是当前会话的视图；id 取「此刻选中谁」。
                  if (sess.currentId) store.setSessionError(sess.currentId, null);
                }
              : undefined
        }
      />
      <MessageInput
        // 空会话首页用无明显底栏的 home 形态；对话态保持停靠底部。
        variant={isHomeEmpty ? "home" : "chat"}
        // 侧栏里「这一轮在跑」指**当前显示的那条**会话在跑。
        turnActive={
          conversation.kind === "side"
            ? conversation.view.running
            : (current?.session.turnActive ?? false)
        }
        onSend={send}
        onInterrupt={
          conversation.kind === "side"
            ? () => void sideSessionRef.current.stop()
            : interrupt
        }
        // 模式属于父会话的权限设置。旁支只读、没有自己的权限模式，
        // 传 `null` 让 chip 自身置灰（不是「继承父的 YOLO」）。
        mode={conversation.kind === "side" ? null : (current?.mode ?? null)}
        onModeChange={setThreadMode}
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
        value={
          conversation.kind === "side"
            ? conversation.view.draft
            : (current?.draft ?? "")
        }
        onDraftChange={
          conversation.kind === "side"
            ? (text) => sideSessionRef.current.setDraft(text)
            : changeDraft
        }
        cardRef={composerCardRef}
        // 拖放落点判定的是父输入卡片的矩形；旁支没有附件入口，
        // 因此不在旁支里高亮（也不接 drop）。
        dropActive={conversation.kind === "main" && dragDrop.active}
        caretSeek={caretSeek}
        onCaretChange={(caret) => {
          composerCaret.current = caret;
        }}
        // 待发附件按会话取：切会话时 chip 行随当前会话变，绝不会串。
        // 旁支**不显示任何附件**（spec §4.2），父的保持原位。
        attachments={
          conversation.kind === "side"
            ? []
            : sess.currentId
              ? (pending[sess.currentId] ?? [])
              : []
        }
        onPickAttachments={() => void pickAttachments()}
        onRemoveAttachment={removePendingAttachment}
        threadId={conversation.kind === "side" ? null : sess.currentId}
        // 稳定的 `imageCall`（见上）：待发图片 chip 的缩略图也经它读取，
        // 内联箭头会让每张缩略图每次渲染都重拉。
        call={imageCall}
        disabled={conversation.kind === "main" && current === null}
        isMobile={isMobile}
        // 本会话压缩中时把 Send 切成「压缩中…」并拦提交；旁支没有压缩，
        // 恒为 false（否则旁支里会借父会话的锁把自己锁住）。
        compacting={
          conversation.kind === "main"
            ? (current?.compacting ?? false)
            : false
        }
        // 模型切换改的是父会话的落盘配置，旁支里不提供（spec §4.2）。
        modelPicker={
          conversation.kind === "main" &&
          current !== null &&
          sess.currentId !== null ? (
            <ModelPicker
              call={modelCall}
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
      {/*
        会话级提示：只说「这条会话」的事，因此随会话分支一起卸载。
        它曾经跟在三元之外，于是一个后台会话的委派降级横幅会悬在
        项目看板页底部，让用户以为是看板在报错。
      */}
      <DelegationWarningNotice warning={current?.delegationWarning ?? null} />
    </>
  );

  /**
   * 侧栏动作表：**只放回调，不放数据**。
   *
   * `groups` / `currentId` / `statuses` 这类高频变化的数据仍是 props——它们每次
   * 列表刷新都换身份，塞进 Context 会让整棵订阅子树跟着重渲染，正是这次重构要
   * 消除的模式。这里只收「用户意图」回调。
   *
   * **为什么还要一层 ref 转发**：这些回调有的闭包了会变的渲染态（最典型的是
   * `selectThread` 读 `kanbanProject`：点会话要顺手关看板）。若把回调本身塞进
   * `useMemo(..., [])`，value 的身份是稳了，但其中每个函数都被冻在**首帧**的
   * 闭包里，之后 `kanbanProject` 再变它也读不到——表现为「打开看板后点会话，
   * 看板不关」。故这里每帧把最新实现写进 ref，稳定代理只做转发：身份恒定
   * （不级联重渲染），语义又永远是最新的（不读陈旧闭包）。
   */
  const workspaceActionsImpl: WorkspaceActions = {
    onSelect: selectThread,
    onRename: renameThread,
    onDelete: deleteThread,
    onFork: (id) => void forkThread(id),
    onTogglePin,
    onReorderPinned,
    onSetTag,
    onSetLeadAvatar: handleSetLeadAvatar,
    onBatchDelete: batchDeleteThreads,
    onBatchFork: (ids) => void batchForkThreads(ids),
    onBatchTogglePin: batchTogglePin,
    onBatchSetTag: batchSetTag,
    onCreateGroup: sess.createGroup,
    onUpdateGroup: sess.updateGroup,
    onSetGroupMembers: sess.setGroupMembers,
    onDeleteGroup: sess.deleteGroup,
    onError: setCurrentError,
    onNew,
    onRemoveWorkspace: removeWorkspace,
    onBrowse,
    // 右键项目 →「打开看板」：看板是项目级特性，入口就该在项目上。首次打开也
    // 要弹一次引导：用户可能先「添加看板」但没当场看，也可能是从旧版本升上来。
    onOpenKanban: (cwd: string) => {
      setKanbanProject(cwd);
      if (isMobile) sess.setSidebarOpen(false);
      if (!hasSeenKanbanGuide()) setKanbanGuideOpen(true);
    },
    onAddKanban: addKanban,
    onRemoveKanban: removeKanban,
    onOpenSettings: () => prefs.setSettingsOpen(true),
    onLinkFolder: linkFolder,
    onUnlinkFolder: unlinkFolder,
  };
  // 每帧刷新「最新实现」；赋值发生在 render 期是刻意的：子组件的 effect 里第一次
  // 调它时（挂载后立刻点会话）必须已经指向本帧实现，用 `useEffect` 会晚一帧。
  const workspaceActionsRef = useRef(workspaceActionsImpl);
  workspaceActionsRef.current = workspaceActionsImpl;

  const workspaceActions = useMemo<WorkspaceActions>(
    () => ({
      onSelect: (id) => workspaceActionsRef.current.onSelect(id),
      onRename: (id, title) => workspaceActionsRef.current.onRename(id, title),
      onDelete: (id) => workspaceActionsRef.current.onDelete(id),
      onFork: (id) => workspaceActionsRef.current.onFork(id),
      onTogglePin: (id, pinned) => workspaceActionsRef.current.onTogglePin(id, pinned),
      onReorderPinned: (orderedIds) =>
        workspaceActionsRef.current.onReorderPinned(orderedIds),
      onSetTag: (id, tag) => workspaceActionsRef.current.onSetTag(id, tag),
      onSetLeadAvatar: (id, avatar) =>
        workspaceActionsRef.current.onSetLeadAvatar?.(id, avatar),
      onBatchDelete: (ids) => workspaceActionsRef.current.onBatchDelete?.(ids),
      onBatchTogglePin: (ids, pinned) =>
        workspaceActionsRef.current.onBatchTogglePin?.(ids, pinned),
      onBatchSetTag: (ids, tag) =>
        workspaceActionsRef.current.onBatchSetTag?.(ids, tag),
      onBatchFork: (ids) => workspaceActionsRef.current.onBatchFork?.(ids),
      onCreateGroup: (workspace, name, description, threadIds) =>
        workspaceActionsRef.current.onCreateGroup(workspace, name, description, threadIds),
      onUpdateGroup: (workspace, groupId, patch) =>
        workspaceActionsRef.current.onUpdateGroup(workspace, groupId, patch),
      onSetGroupMembers: (workspace, groupId, threadIds) =>
        workspaceActionsRef.current.onSetGroupMembers(workspace, groupId, threadIds),
      onDeleteGroup: (workspace, groupId) =>
        workspaceActionsRef.current.onDeleteGroup(workspace, groupId),
      onError: (msg) => workspaceActionsRef.current.onError(msg),
      onNew: (cwd) => workspaceActionsRef.current.onNew(cwd),
      onRemoveWorkspace: (cwd) => workspaceActionsRef.current.onRemoveWorkspace(cwd),
      onBrowse: () => workspaceActionsRef.current.onBrowse(),
      onOpenKanban: (cwd) => workspaceActionsRef.current.onOpenKanban?.(cwd),
      onAddKanban: (cwd) => workspaceActionsRef.current.onAddKanban?.(cwd),
      onRemoveKanban: (cwd) => workspaceActionsRef.current.onRemoveKanban?.(cwd),
      onOpenSettings: () => workspaceActionsRef.current.onOpenSettings(),
      onLinkFolder: (primary) => workspaceActionsRef.current.onLinkFolder(primary),
      onUnlinkFolder: (child) => workspaceActionsRef.current.onUnlinkFolder(child),
    }),
    [],
  );

  const body = (
    <>
      {/*
       * 远端目录选择器：只在远端槽位下由 `onBrowse` 打开。`client` 传活动槽位
       * 的连接——`null`（刚断开）时组件自己内联提示，不崩。
       */}
      <RemoteDirPicker
        open={remotePickerOpen}
        serverLabel={activeRemoteEnvironment?.label ?? activeSlot}
        client={registryRef.current.get(activeSlot) ?? null}
        onSelect={async (path) => {
          // 与本地 `onBrowse` 同一条路：先加进该机器的最近目录，再在那里新建。
          // 两个动作都经该槽位的连接（`clientRef` 此刻已指向它）。
          await clientRef.current?.request("workspace/add", { path });
          await newThread(path);
          await sess.refreshWorkspaces();
          setRemotePickerOpen(false);
        }}
        onClose={() => setRemotePickerOpen(false)}
      />
      {prefs.onboarding.needed && (
        <OnboardingWizard
          reasons={prefs.onboarding.reasons}
          call={(m, p) => (clientRef.current as RpcClient).request(m, p)}
          onDone={() => {
            prefs.setOnboarding({ needed: false, reasons: [] });
            // 新配置要重启侧车才生效（cfg/清单在启动时读入）。宿主重启后会经
            // 既有 exited → 重新握手路径刷回来；顺带尽力刷一次模型清单。
            void restartSidecar();
            void modelCall("model/list", {}).catch(() => {});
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
          call={(m, p) => (clientRef.current as RpcClient).request(m, p)}
          onDone={() => {
            setRemoteNeedsModels(false);
            // 远端侧车在每次新会话时读清单，无需重启；刷一次下拉即可。
            void modelCall("model/list", {}).catch(() => {});
          }}
        />
      )}
      <div className="app-shell flex h-screen flex-col bg-surface text-fg">
        <div className="flex min-h-0 flex-1 flex-row">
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
          <div
            className={
              isMobile
                ? `app-sidebar flex min-h-0 shrink-0${sess.sidebarOpen ? " sidebar-open" : ""}`
                : "flex min-h-0 shrink-0"
            }
          >
            <WorkspaceActionsProvider value={workspaceActions}>
              <ThreadSidebar
                // 只传数据 / UI 状态；26 个动作回调由 Context 提供（见上）。
                groups={sess.groups}
                workspaces={sess.workspaces}
                currentId={sess.currentId}
                revealRequest={revealRequest}
                pinned={sess.pinned}
                statuses={statuses}
                runningSubagents={sess.runningSubagents}
                unread={unread}
                tagNames={tagNames}
                // 已添加的项目才显示「打开看板」与常驻行；未添加的只给「添加看板」。
                kanbanAdded={kanbanAdded}
                // 侧栏那行要能标出「当前看的就是这个项目的板」。
                activeKanbanProject={kanbanProject}
                isMobile={isMobile}
                statusStale={offline || syncStale}
                leadAgentEnabled={leadAgentEnabled === true}
                // 闸门关着时整块不渲染：本地会话的侧栏逐像素不变。
                environmentSwitcher={
                  remoteEnabled ? (
                    <EnvironmentSwitcher
                      servers={environmentServers}
                      statuses={environmentStatuses}
                      activeSlot={activeSlot}
                      pendingApprovalsBySlot={pendingApprovalCounts}
                      onSelectSlot={(slot) => void switchSlot(slot)}
                      onManageServers={() => prefs.setSettingsOpen(true)}
                    />
                  ) : null
                }
              />
            </WorkspaceActionsProvider>
          </div>
          <div className="app-main relative flex min-w-0 flex-1 flex-col">
            {/*
              通顶壳层的主区拖拽条：`titleBarStyle: "Overlay"` 下窗口没有系统标题栏，
              可拖拽区只能自绘。高度与左侧栏那条对齐（h-9），无底边框，融进
              `bg-surface`。右端是详情面板开关：Tauri 只在拖拽区空白处起拖，按钮
              自身仍可点击。

              移动端由 `[data-mobile="true"] .app-titlebar { display: none }` 收掉，
              与侧栏那条同时隐藏；`.app-main` 的 48px 上内边距仍为抽屉按钮让位。
            */}
            <div
              data-main-topbar=""
              data-tauri-drag-region
              className="app-titlebar relative flex h-9 shrink-0 items-center justify-end px-3"
            >
              {detailPanelToggleButton}
            </div>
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
                  if (clientRef.current !== null && status === "connected") {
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
            {kanbanProject !== null ? (
              // 看板顶栏（项目名、筛选、刷新、关闭）由 `ProjectKanban` 内部的
              // `KanbanHeader` 负责，这里不再套一层「项目名 + 关闭看板」。
              <ProjectKanban
                enabled
                isMobile={isMobile}
                project={kanbanProject}
                call={kanbanCall}
                onOpenThread={(threadId) => {
                  setKanbanProject(null);
                  void selectThread(threadId, { reveal: true });
                }}
                // 「使用说明」是用户主动重看引导的入口，与「首次自动弹出」
                // 无关：看过一次之后，自动弹窗不会再出现，只能从这里回来。
                // 「并发设置」：一步进到设置的「看板」页，比让人自己找分类快。
                onOpenSettings={() => {
                  setSettingsInitialTab("kanban");
                  prefs.setSettingsOpen(true);
                }}
                onOpenGuide={() => setKanbanGuideOpen(true)}
                onClose={() => setKanbanProject(null)}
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
              <div
                className={
                  isHomeEmpty
                    ? "relative flex min-h-0 flex-1 flex-col items-center justify-center px-6 pb-12"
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
                            // 换 resetKey 才能真的清掉 hasError；只 force 重渲染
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
                            // 稳定的**拒绝**函数：绝不传父 `imageCall`。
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
                          <ChatView
                            items={current?.session.items ?? []}
                            error={null}
                            retrying={current?.session.retrying ?? null}
                            threadId={sess.currentId}
                            // 稳定的 `imageCall`（见上），别在这里内联箭头：它会进
                            // `useImageData` 的依赖数组，换身份即等于每次渲染重拉图片。
                            call={imageCall}
                            // 展开被 `compactToolCalls` 截断的工具卡时按 id 补全文。
                            // 只给主视图：旁支是只读快照，不能调 `thread/readItem`。
                            onLoadFullItem={loadFullToolItem}
                            structuralVersion={current?.session.structuralVersion ?? 0}
                            // 折叠态 CoT 走马灯只驱动「仍在流式思考」的那一块：只有尾部
                            // 且 id 命中 activeReasoningId 的块会拿到 streaming=true，
                            // 历史块恒为 false，保持 HistoryWindow 冻结不重绘。
                            activeReasoningId={current?.session.activeReasoningId ?? null}
                            // 纯文本增长（流式 delta / CoT 摘要）不会动结构版本，但
                            // 跟随贴底必须知道它：回答被 CoT 块或工具卡顶到非尾部时，
                            // 「尾部文本」信号恒为空，视口会冻住（真机可复现）。
                            textVersion={current?.session.textVersion ?? 0}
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
                            hasOlder={current?.hasOlder}
                            loadingOlder={current?.loadingOlder}
                            olderError={current?.olderError}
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
                              current && (current.compacting || isCompactBlockedByTurn(current)),
                            )}
                            scrollerRef={transcriptRef}
                            captureViewRef={captureTranscriptRef}
                          />
                        )}
                      </ErrorBoundary>
                      {/*
                       会话内搜索只覆盖**父**的转录：旁支正文不在搜索索引里
                       （不进 ThreadStore/搜索/未读/排序，spec §5.1）。在旁支里
                       还显示一条父的搜索栏会让用户以为在搜旁支。
                      */}
                      {searchBar}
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
                                registryRef.current.get(
                                  approval.sourceSlot ?? activeSlotRef.current,
                                ) ?? clientRef.current;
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
                {isHomeEmpty ? searchBar : null}
                <div
                  key="composer"
                  className={isHomeEmpty ? "w-full max-w-3xl" : "w-full px-4"}
                >
                  <div
                    data-composer-inner=""
                    className={isHomeEmpty ? "w-full" : "mx-auto w-full max-w-3xl"}
                  >
                    {composerSection}
                  </div>
                </div>
              </div>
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
              cwd={current?.info?.cwd ?? null}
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
                activeSide !== null
                  ? NO_SUBAGENTS
                  : (current?.session.subagentTotals ?? NO_SUBAGENTS)
              }
              subagentCount={activeSide !== null ? 0 : sess.railRows.length}
              // 旁支没有「最后一轮快照」这个概念，也不该拿父的去兜底。
              fallbackUsage={activeSide !== null ? null : (current?.session.usage ?? null)}
              // 切换会话（含旁支换代）时数字直接跳终值，不从上一个会话滚过来。
              usageId={activeSide !== null ? composerConversationKey : sess.currentId}
              // 推理速率徽章：实验开关打开、且不在旁支视图里才给（旁支没有
              // 自己的遥测，拿父会话的读数会指认错对象）。
              // `tokPerSec` 取本会话展示用的 Decode 速率（跨回合保留上次测出的值）；
              // 从未测出有效速率时为 null，徽章整体不渲染，状态栏不会出现 `-- tok/s`。
              inferenceBadge={
                inferenceTelemetryEnabled && activeSide === null
                  ? {
                      tokPerSec: telemetrySnapshot?.decodeTokPerSec ?? null,
                      active:
                        (telemetrySnapshot?.liveTokPerSec ?? null) !== null &&
                        telemetrySnapshot?.phase !== "idle",
                      onClick: openInferenceTab,
                    }
                  : null
              }
            />
          </div>
          {/*
          右侧详情栏：`[子 agent | Git Diff]`，与左侧会话侧栏同级的独立列。
          它取代了此前的两处——底部的详情面板、以及独立的子 agent 栏；子 agent 的
          卡片列表与轨迹详情都收在这个栏的「子 agent」Tab 内。
          可见性由主区顶部拖拽条右端那颗图标管（`panelOpen`）；手机端不渲染（窄屏
          上它会挤没聊天区，与侧栏同一理由）。
        */}
          {sess.currentId && sess.panelOpen && !isMobile && (
            <ThreadDetailPanel
              tab={sess.detailTab}
              onTabChange={changeDetailTab}
              onClose={() => closeSubagentPanel()}
              // 实验开关与演示态都在这里一次性交给面板：面板本身不持有开关，
              // 也不决定何时可用——门控只有一个来源。
              inferenceTelemetryEnabled={inferenceTelemetryEnabled}
              inferenceProps={
                inferenceTelemetryEnabled && activeSide === null
                  ? {
                      // 旁支没有自己的遥测：快照是主会话的，旁支视图下同样
                      // 不给（与状态栏徽章同一判据，两处不能各说一套）。
                      // `telemetrySnapshot` 在开关刚开、快照还没到时可能为
                      // null：空快照让面板渲染 `--` 空态，而不是崩溃。
                      snapshot: telemetrySnapshot ?? EMPTY_INFERENCE_SNAPSHOT,
                      demoMode: inferenceDemoMode,
                      onToggleDemoMode: () => setInferenceDemoMode((v) => !v),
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
              diffProps={{
                // 只为**本会话**持有的快照发画面（`diffOwnerRef` 是判据，不是
                // `currentId` 的影子）。在途响应回来时人可能已经切走，届时即使
                // state 里还留着上一条，也不许它冒充当前会话的 diff。
                diff:
                  diff.diffOwnerRef.current === sess.currentId
                    ? diff.threadDiff
                    : null,
                loading: diff.diffLoading,
                // 错误是**具名**的：服务端文案里没有会话标识，错了会话谁都不知道，
                // 故与快照同门——非本会话的错误宁可不显示。
                error:
                  diff.diffOwnerRef.current === sess.currentId
                    ? diff.diffError
                    : null,
                activeCommit: diff.activeCommit,
                note: diff.diffNote,
                // 帧与快照同门：非本会话的帧不许冒充当前视图（`viewOwnerRef` 是判据）。
                frame:
                  diff.viewOwnerRef.current === sess.currentId
                    ? diff.viewFrame
                    : null,
                onRefresh: () => {
                  // 刷新要两样都重取：帧重跑模型那条命令，快照重算 commits/files。
                  void diff.loadViewFrame(sess.currentId!, true);
                  void diff.loadThreadDiff(sess.currentId!, diff.diffBase);
                },
                onOpenCommit: (sha) =>
                  void diff.openCommit(sess.currentId!, sha),
                onCloseCommit: () => diff.setActiveCommit(null),
                // D1 单文件懒加载：正文缺席时按 path 取一次正文并并进快照。
                onLoadFile: (path) => void diff.loadFile(sess.currentId!, path),
              }}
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
                    await clientRef.current?.request("process/kill", {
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
            />
          )}
        </div>
      </div>
      {/*
        新手引导弹窗与设置页同级挂在顶层：它是全屏遮罩，必须盖住主区域的看板
        与会话，挂在看板内部会被布局裁掉。`open` 控制显隐，关闭时组件不渲染。
      */}
      <KanbanGuideModal
        open={kanbanGuideOpen}
        // 检测 superpowers 时问的是「这个项目下装了哪些 skill」：项目级与用户级
        // 根都要算，所以带上当前看板项目（没有看板时回落到当前会话的 cwd）。
        project={kanbanProject ?? current?.info?.cwd ?? null}
        skillsCall={skillsCall}
        onClose={closeKanbanGuide}
        onInstallSuperpowers={installSuperpowers}
      />
      <SettingsDialog
        open={prefs.settingsOpen}
        // 「切换到此服务器」：面板自己切不了槽位（牵动活动客户端、diff、
        // 审批归属与三份列表），交回唯一的 `switchSlot`，并顺手关掉对话框
        // ——用户要的是去那台机器上工作，不是继续看设置。
        onSwitchSlot={(slot) => {
          // 这也是关闭设置的一条路径：不清掉的话，下次普通打开会莫名落到「看板」页。
          setSettingsInitialTab(undefined);
          prefs.setSettingsOpen(false);
          void switchSlot(slot);
        }}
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
        dynamicIslandEnabled={isMobile ? undefined : islandEnabled === true}
        onToggleDynamicIsland={isMobile ? undefined : onToggleDynamicIsland}
        // 看板顶栏来时落到「看板」页；关闭时清掉，下次普通打开仍回通用页。
        initialTab={settingsInitialTab}
        onClose={() => {
          setSettingsInitialTab(undefined);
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
        // 桌面（当前 transport 有侧车及其宿主）才给保存接缝；iOS 是个 ws 客户端。
        saveRelayUrl={isRemoteClient() ? undefined : prefs.saveRelayUrl}
        tagNames={tagNames}
        saveTagName={saveTagName}
        // `null`（尚未读到）按 undefined 传：Tab 不出现，读回来是 dev 才出现。
        buildKind={buildKind ?? undefined}
      />
    </>
  );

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
        {needsPairing(isIos()) || prefs.repairing ? shell : body}
      </AppServicesProvider>
    </I18nProvider>
  );
}

