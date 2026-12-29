/**
 * `App.tsx` 与五个编排模块（`useThreadSelection` / `useComposerActions` /
 * `useThreadMutations` / `handshakeRecovery` / `notificationRouter`）共享的
 * **领域账本**。
 *
 * 此前同一批 ref（`warm` / `inFlightResume` / `pendingResumes` / `selectionRevision`
 * / `syncWatchdogs` / `cacheMetaRef` / …）在 `App` 与这五个模块之间三层手抄：
 * 每个模块各自声明一遍字段，`App` 各传一遍，新增一份记账要改六处。这里按领域
 * 把稳定的可变引用收拢成三个职责正交的账本类型，模块用 `Pick<...>` 按需取用。
 *
 * 三条硬约束：
 * 1. **只放稳定引用**（ref、store、注册表、回调）。渲染快照一律不进账本——
 *    尤其是 `sess.pinned`，它按渲染取值（`useThreadMutations` 的注释讲得很清楚），
 *    必须继续作为显式参数传入。
 * 2. **按领域切分，绝不合成一个全局 ref bag**：连接/槽位、会话选择/在途回放、
 *    内容缓存各占一份，模块只 Pick 自己真正读写的那些。
 * 3. **构造只负责持有引用**：`useSelectionLedger` 只建 ref 并给出重置函数，不
 *    承载业务逻辑；其余两个账本是普通对象字面量，由 `App.tsx` 组装一次。
 */
import { useCallback, useMemo, useRef } from "react";

import type { ClientRegistry } from "../lib/clientRegistry";
import type { ContentMetaItem } from "../lib/contentMetaIndex";
import type {
  AsyncContentStore,
  PersistOptions,
  PersistOutcome,
} from "../lib/contentStore";
import type { TranslateFn } from "../lib/i18n";
import type { RpcClient } from "../lib/rpc";
import type { Session } from "../lib/session";
import type { Slot } from "../lib/slots";
import type { SubscriptionWindow } from "../lib/subscriptionWindow";
import type { SyncAction } from "../lib/syncPlan";
import type { Watchdog } from "../lib/syncWatchdog";
import type { ThreadStore } from "../lib/threadStore";
import type { TranscriptResidencyTracker } from "../lib/transcriptEviction";
import type { SubagentTraceController } from "./useSubagentTrace";

/** 在途激活登记：`pendingResumes` 的值。 */
export interface PendingResume {
  token: string;
  client: RpcClient;
  historyReady: () => void;
  activation: Promise<boolean>;
}

/** 一条 `syncPlan` 决策（`initialize` 响应里的 `sync_plan[*]`）。 */
export interface SyncPlanEntry {
  action: SyncAction;
  epoch: number;
}

/**
 * 连接与槽位上下文：连接/槽位核心的稳定引用。
 *
 * 也是 `SelectionLedger` / `ContentCacheLedger` 的注入来源（`store` / `clientRef`
 * / `activeSlotRef` 同时被两个账本的构造使用）。
 */
export interface ConnectionContext {
  store: ThreadStore;
  /** 当前活动槽位的客户端（ref：切槽/重连时替换）。 */
  clientRef: { current: RpcClient | null };
  /** 按槽位持有客户端（实例恒定，只在内部换条目）。 */
  registryRef: { current: ClientRegistry<RpcClient> };
  /** 当前活动槽位（ref 是判据；`activeSlot` state 仅用于渲染）。 */
  activeSlotRef: { current: Slot };
  /** 当前连接的订阅窗口（远端 only；重连时整体换新）。 */
  subWindow: { current: SubscriptionWindow };
  /** 服务端列表是否已对账（远端闸门）。 */
  listSyncedRef: { current: boolean };
  /** 当前语言的翻译函数。 */
  tr: TranslateFn;
  /** 子 agent 轨迹句柄（`useSubagentTrace()` 的窄视图：只放控制器）。 */
  trace: { controller: SubagentTraceController };
}

/**
 * 会话选择与在途回放账本。
 *
 * 由 `App.tsx` 构造一次，直接供连接生命周期、重连重置与 `useThreadSelection`
 * 共享——消除了「传进 hook 再原样透出回 App」的循环桥接。
 */
export interface SelectionLedger {
  /** 已在本连接完成 resume 的会话（切回不再重放）。 */
  warm: { current: Set<string> };
  /** 在途 resume 请求（挡住快速连点的交错回放）。 */
  inFlightResume: { current: Set<string> };
  /** 在途运行环境激活登记（发送要等它）。 */
  pendingResumes: { current: Map<string, PendingResume> };
  /** 选择代数：每次切会话 +1，用来判掉迟到回包。 */
  selectionRevision: { current: number };
  /** 每个全量回放会话一个停滞看门狗。 */
  syncWatchdogs: { current: Map<string, Watchdog> };
  /** 本连接已为「plan 判 none 的缓存会话」补过尾部只读 read 的集合。 */
  toppedUp: { current: Set<string> };
  /**
   * 配对成功/重配时的内存重置：停看门狗并清空上述在途记账。
   *
   * 只清「在途跟踪」：正文缓存、指纹与 plan 的清理归调用方（它们各有自己的
   * reset 语义）。看门狗必须 stop 再清，否则 15s 后它们会对着一个已经重置的
   * store 报失败（设计 §6 不变量 5）。
   */
  resetSelectionState: () => void;
}

/**
 * 内容缓存与持久化账本。
 *
 * 成员均来自 `useContentCache`（`cachedAt` 另被 `MainLayout` 与
 * `useComposerActions` 直接读）。渲染快照不在此列。
 */
export interface ContentCacheLedger {
  getContentStore: () => AsyncContentStore;
  cacheMetaRef: { current: Map<string, ContentMetaItem> };
  cachedAt: { current: Map<string, number> };
  persistedFp: { current: Map<string, string> };
  confirmedHistory: { current: WeakSet<Session> };
  evictedTranscripts: { current: Set<string> };
  syncPlanRef: { current: Map<string, SyncPlanEntry> };
  residencyRef: { current: TranscriptResidencyTracker };
  persistTimers: { current: Map<string, number> };
  syncMetaIndex: () => void;
  flushContent: (
    id: string,
    options?: PersistOptions,
  ) => Promise<PersistOutcome | null>;
  prefillFromCache: (id: string) => void;
  markThreadRead: (id: string) => void;
  schedulePersist: (id: string) => void;
  /** 握手 `initialize` 的 resume hints 来源（`useContentCache` 的归档摘要）。 */
  buildResumeHints: () => unknown;
  deleteCachedContent: (id: string) => void;
}

/** `SelectionLedger` 的在途跟踪子集：`useComposerActions` 只需要这些。 */
export type SelectionTracking = Pick<
  SelectionLedger,
  "warm" | "inFlightResume" | "pendingResumes" | "selectionRevision"
>;

/**
 * 构造一份新的 `SelectionLedger`（`App.tsx` 调用一次）。
 *
 * 每份 ref 的身份在整个 App 生命周期内不变，连接生命周期、重连重置与
 * `useThreadSelection` 读写的是同一份。
 */
export function useSelectionLedger(): SelectionLedger {
  const warm = useRef(new Set<string>());
  const inFlightResume = useRef(new Set<string>());
  const pendingResumes = useRef(new Map<string, PendingResume>());
  const selectionRevision = useRef(0);
  const syncWatchdogs = useRef(new Map<string, Watchdog>());
  const toppedUp = useRef(new Set<string>());
  const resetSelectionState = useCallback((): void => {
    warm.current.clear();
    inFlightResume.current.clear();
    pendingResumes.current.clear();
    selectionRevision.current += 1;
    for (const wd of syncWatchdogs.current.values()) wd.stop();
    syncWatchdogs.current.clear();
  }, [warm, inFlightResume, pendingResumes, selectionRevision, syncWatchdogs]);
  // 对象身份也固定：每次渲染新建一个薄壳虽然不改任何 ref，但会让
  // `selectionLedger.xxx` 的调用方多一次无谓的引用比较失败。
  return useMemo<SelectionLedger>(
    () => ({
      warm,
      inFlightResume,
      pendingResumes,
      selectionRevision,
      syncWatchdogs,
      toppedUp,
      resetSelectionState,
    }),
    [
      warm,
      inFlightResume,
      pendingResumes,
      selectionRevision,
      syncWatchdogs,
      toppedUp,
      resetSelectionState,
    ],
  );
}
