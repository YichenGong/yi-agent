import type {
  ConnectionContext,
  ContentCacheLedger,
  SelectionLedger,
} from "./appLedgers";
import type { RpcClient } from "../lib/rpc";
import type { SelectPath } from "../lib/handshakePerf";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { useSettingsState } from "./useSettingsState";
import type { useSessionState } from "./useSessionState";
import type { useProcessState } from "./useProcessState";
import type { SubagentRailStore } from "../lib/subagents";
import { SubscriptionWindow } from "../lib/subscriptionWindow";
import { ownsThreadView } from "../lib/slotRouting";
import type { Notification } from "../lib/generated/Notification";
import type { ApprovalRequest } from "../lib/protocol";
import { isSideNotification } from "../lib/sideNotification";
import { parseTheme } from "../lib/theme";
import { parseLanguage } from "../lib/language";
import { notifyModelCapabilitiesChanged } from "../lib/modelCapabilitiesBus";
import { notifyRuntimeSettingsInvalidated } from "../lib/runtimeSettingsBus";
import { notifyPreviewSnapshotAdded, notifyPreviewTurnStarted } from "../lib/previewBus";
import type { PreviewStep } from "../lib/preview";
import type { ReasoningCapabilities } from "../lib/models";
import { applyAvatarChange, applyTagChange, applyTitleChange } from "../lib/threadListUpdate";
import { isRemoteClient } from "../lib/platform";
import { repairRemovedText } from "../lib/repairCopy";
import type { SubagentTraceController } from "./useSubagentTrace";
import type { InferenceTelemetryStore } from "../lib/inferenceTelemetry";

/**
 * 结构化地认一个 `PreviewStepWire`。
 *
 * 路由收到的是**未类型化**的 params（见上面的结构读取）：一个旧宿主、一个被
 * 截断的帧都可能让它缺字段。宁可丢掉这一帧，也不要把半截对象塞进时间轴——
 * 那会让胶囊条渲染出 `undefined` 步号。
 */
function isPreviewStep(v: unknown): v is PreviewStep {
  if (typeof v !== "object" || v === null) return false;
  const s = v as Record<string, unknown>;
  return (
    typeof s.step === "number" &&
    // `turn_id` 在「不归属任何 turn」时是 null；缺字段（旧宿主）则是 undefined。
    // 两者都合法，其余类型说明这帧不是我们认识的形状。
    (s.turn_id === null ||
      s.turn_id === undefined ||
      typeof s.turn_id === "string") &&
    typeof s.timestamp_ms === "number" &&
    Array.isArray(s.files) &&
    // 只认字符串元素：数字/null 混进来会让下游按路径渲染时炸掉。
    s.files.every((f) => typeof f === "string") &&
    typeof s.summary === "string" &&
    typeof s.skipped === "boolean"
  );
}

type SettingsState = ReturnType<typeof useSettingsState>;
type SessionState = ReturnType<typeof useSessionState>;
type ProcessState = ReturnType<typeof useProcessState>;

/**
 * 高频流式通知：同一帧内到达的这些帧可以合并成一次 `store.batch` 应用（spec §2.2）。
 *
 * 只收「纯增量、彼此不可乱序」的帧。任何不在集合里的通知都是 FIFO 屏障：
 * 到达时先把已排队的 delta 同步排空，再处理它自己——`item/delta` 绝不会晚于
 * 对应的 `item/completed` / `turn/completed` 应用（spec §3 不变量 1）。
 */
export const COALESCIBLE_METHODS: ReadonlySet<string> = new Set([
  "item/delta",
  "thread/reasoningDelta",
  "item/updated",
]);

/**
 * 调度一次 flush；返回取消函数。
 *
 * 生产路径是 `requestAnimationFrame`（无 rAF 时退回 `queueMicrotask`）；单测
 * 注入手动调度器以确定性地控制「帧」何时推进。
 */
export type FlushScheduler = (flush: () => void) => () => void;

/** rAF 调度：每帧至多一次 flush，天然与渲染同频。 */
export const rafFlushScheduler: FlushScheduler = (flush) => {
  const id = requestAnimationFrame(() => flush());
  return () => cancelAnimationFrame(id);
};

/** 无 rAF 环境的兜底：微任务排空（仍合并同一同步块里连续到达的帧）。 */
export const microtaskFlushScheduler: FlushScheduler = (flush) => {
  let cancelled = false;
  queueMicrotask(() => {
    if (!cancelled) flush();
  });
  return () => {
    cancelled = true;
  };
};

/**
 * 默认调度器。
 *
 * Vitest（jsdom）下 rAF 由测试时钟控制，而既有 `App.test.tsx` 有大量「派发
 * delta 后立刻断言 DOM」的同步契约；测试环境因此默认同步排空（spec §3.3）。
 * 需要验证合帧语义的单测显式注入手动调度器（{@link FlushScheduler}），不依赖
 * 这个默认行为。
 */
export function defaultFlushScheduler(): FlushScheduler {
  if (typeof import.meta !== "undefined" && import.meta.env?.MODE === "test") {
    return (flush) => {
      flush();
      return () => {};
    };
  }
  if (typeof requestAnimationFrame === "function") return rafFlushScheduler;
  return microtaskFlushScheduler;
}

/**
 * 流式通知的帧合并队列（spec §2.2）。
 *
 * - `push` 把可合批通知排进队列，并在尚未挂起时调度一次 flush；
 * - `flush` 同步作废挂起的调度并排空队列（非合批帧到达前调用，保证 FIFO）；
 * - `dispose` 作废挂起的调度并丢弃队列（连接已死/被替换时用）。
 */
export class NotificationCoalescer {
  private queue: Notification[] = [];
  private pendingCancel: (() => void) | null = null;
  private token = 0;
  private disposed = false;

  constructor(
    private readonly applyBatch: (batch: readonly Notification[]) => void,
    private readonly scheduler: FlushScheduler = defaultFlushScheduler(),
  ) {}

  /** 是否有尚未应用的排队通知。 */
  get hasPending(): boolean {
    return this.queue.length > 0;
  }

  push(n: Notification): void {
    // 已作废的连接（被替换/已退出）不得再入队：否则迟到帧会重新挂起一帧并
    // 在 dispose 之后落地。
    if (this.disposed) return;
    this.queue.push(n);
    if (this.pendingCancel !== null) return;
    this.schedule();
  }

  private schedule(): void {
    const token = ++this.token;
    let ranSync = false;
    const cancel = this.scheduler(() => {
      // 已被 flush/dispose 作废的陈旧回调：忽略。
      if (this.token !== token) return;
      ranSync = true;
      this.pendingCancel = null;
      this.drain();
    });
    // 同步调度器（测试环境默认）会在 scheduler 返回前就跑完回调；此时不能把
    // 取消句柄写回 pendingCancel，否则后续 push 会误以为仍有挂起帧。
    if (!ranSync) this.pendingCancel = cancel;
  }

  /** 同步排空队列：作废挂起调度后按到达顺序把全部排队帧交给 `applyBatch`。 */
  flush(): void {
    this.invalidateScheduled();
    this.drain();
  }

  /** 作废挂起调度并丢弃队列（死连接/被替换的旧连接）。 */
  dispose(): void {
    this.disposed = true;
    this.invalidateScheduled();
    this.queue = [];
  }

  private invalidateScheduled(): void {
    this.token += 1;
    const cancel = this.pendingCancel;
    this.pendingCancel = null;
    if (cancel !== null) cancel();
  }

  private drain(): void {
    if (this.queue.length === 0) return;
    const batch = this.queue;
    this.queue = [];
    this.applyBatch(batch);
  }
}

/**
 * 这条通知应排哪条会话的内容落盘；`null` = 不需要排（无 `thread_id`，或仅有的
 * 两条纯元数据通知——标题/标签在上方已提前返回）。
 */
function persistThreadId(n: Notification): string | null {
  if (!("thread_id" in n.params)) return null;
  if (
    n.method === "thread/readStateChanged" ||
    n.method === "thread/delegationStatus/updated"
  ) {
    return null;
  }
  return n.params.thread_id;
}

/**
 * 通知/审批/状态回调的**全部**接线（原 `App.tsx` 巨型 effect 内 `wireClient`，
 * 221 行，L1727–L1945）。
 *
 * 这里叫「工厂」而不是 hook，差别只在**取值时机**：原代码是
 *
 * ```ts
 * useEffect(() => { const wireClient = (...) => {...}; ... }, [prefs.pairingVersion]);
 * ```
 *
 * 闭包抓到的是**这次 effect 运行那一帧**的 `sess`/`prefs`/`store`。若改成
 * `useMemo`/`useCallback` 形状的 hook，依赖要么写不全（抓旧值，静默错误），
 * 要么写全（每次渲染换新身份，把下游 effect 拖进重跑）。故保留「调用方在
 * effect 里现建」的形式：依赖由参数显式传入，`tsc` 保证一个不漏。
 */
/**
 * `createNotificationRouter` 的依赖 = 领域账本的窄切片 + 本模块专属的渲染快照
 * `/ App` 闭包。
 *
 * `sess` / `prefs` / `proc` 是渲染快照（按帧重建的 state 聚合），不进账本。
 */
export interface NotificationRouterDeps
  extends Pick<
      ConnectionContext,
      "activeSlotRef" | "store" | "subWindow"
    >,
    Pick<SelectionLedger, "toppedUp" | "warm">,
    Pick<
      ContentCacheLedger,
      "schedulePersist" | "markThreadRead"
    > {
  sess: SessionState;
  prefs: SettingsState;
  proc: ProcessState;
  railStore: SubagentRailStore;
  setStatus: (v: string) => void;
  /** 与握手同口径：只存用户覆盖项，默认名由 `App` 按当前 locale 现算。 */
  setTagOverrides: (v: Record<string, string>) => void;
  /**
   * 服务端列表是否已对账（`thread/listAll` 成功）。
   *
   * 连接被判为 `exited` 时复位成「未同步」：新进程不记得任何会话，手上那份列表
   * 与缓存徽标都随之过期（spec §4.5）。
   */
  setListSynced: (v: boolean) => void;
  /**
   * 切（并加载）一个会话，返回它走的那条路径（供握手耗时日志用）。
   *
   * 路由只关心「切过去了」，不读返回值，故这里是宽类型：返回值被丢弃。
   */
  selectThread: (
    id: string,
    opts?: { forceResume?: boolean },
  ) => Promise<SelectPath>;
  /**
   * 该 thread 收到了活动（任意帧），用来给 resume 的停滞检测续命。
   * 只在 `ownsThreadView` 判定之后调用——非活动槽位的帧不写本视图，用它们
   * 续命会掩盖「当前会话真的卡住」的事实（设计 §4.2）。
   */
  notifySyncActivity: (threadId: string) => void;
  /** Targeted, request-correlated transcript completion; runtime may still be preparing. */
  onHistoryReady?: (client: RpcClient, threadId: string, token: string) => void;
  disposed: boolean;
  scheduleReconnect: () => void;
  /**
   * 把一帧旁支通知交给单活旁问 hook（`useSideSession`）。
   *
   * 服务端把 `side/itemUpdated` / `side/turnCompleted` / `side/closed` **定向**
   * 发给 owner 连接，所以这里不需要按连接身份筛选归属：能收到就说明是给我们的。
   * hook 内部再按 `sideId` + `seq` 应用。
   */
  acceptSideNotification: (n: Notification) => void;
  /**
   * 子 agent 轨迹的唯一入口。
   *
   * 通知带着**送它来的那条连接**，所以归属判定在控制器里按 client 身份做，而不是
   * 读「当前打开的任务」。后者是一份 React state 的影子，漏同步一次就会把别的
   * 任务的帧画进这一条视图。
   */
  trace: SubagentTraceController;
  /**
   * 后台槽位（非活动）到达的审批请求。
   *
   * 不弹当前对话框——那会让用户在本地界面上批准一台远端服务器的命令，而对话框
   * 里没有任何地方说明这条请求来自哪台机器。改由这里登记到「按槽位的待审批
   * 队列」，并让环境切换器亮红点；用户切过去时再把队首弹出来。
   */
  onBackgroundApproval?: (slot: Slot, request: ApprovalRequest) => void;
  /**
   * 推理遥测的落点（偏好 `inference_telemetry_enabled`，设置 → 特色功能）。
   *
   * `undefined` 时本路由对遥测帧完全无副作用，协议层行为与改动前等价。
   * `enabled` 是**活**门控（读 ref）而不是建路由那一刻的布尔值：用户会在
   * 运行中拨开关，而路由闭包只建一次，捕获常量会让开关拨完不生效。
   * store 自己按 `threadId` 隔离，路由只负责把帧翻译成 store 的方法调用。
   */
  inferenceTelemetry?: {
    store: InferenceTelemetryStore;
    enabled: () => boolean;
  };
  /**
   * 流式帧的 flush 调度器（spec §2.2 的可注入接缝）。
   *
   * 省略时走 {@link defaultFlushScheduler}：生产用 rAF（无 rAF 退回微任务），
   * Vitest 下同步排空以保既有同步契约。单测注入手动调度器以确定性推进「帧」。
   */
  flushScheduler?: FlushScheduler;
}

export function createNotificationRouter(deps: NotificationRouterDeps) {
  const {
    activeSlotRef,
    sess,
    prefs,
    proc,
    railStore,
    store,
    subWindow,
    toppedUp,
    warm,
    setStatus,
    setTagOverrides,
    markThreadRead,
    notifySyncActivity,
    schedulePersist,
    disposed,
    scheduleReconnect,
    acceptSideNotification,
    trace,
    setListSynced,
    onBackgroundApproval,
    inferenceTelemetry,
  } = deps;

  /**
   * 每条会话里**当前活跃**的 `agentMessage` item id。
   *
   * `item/delta` 被两种帧共用：`agentMessage` 的正文流（LLM 解码输出）与
   * `toolCall` 的实时日志（`ToolOutputDelta`，进程 stdout）。推理遥测只该吃
   * 前者——后者直接送进 `onDelta` 会把 decode 速率、波形、瀑布图全污染掉。
   * 故按 item 生命周期记账，转发前核对 id 是否属于活跃的 `agentMessage`。
   *
   * 记账**不受** `inferenceTelemetry.enabled()` 门控：用户可能在一条消息流到
   * 一半时才拨开开关，若只在开着时记账，那个 `item/started` 就永远补不回来，
   * 后续正文全被误判成非遥测帧。
   */
  const agentMessageIdsByThread = new Map<string, Set<string>>();
  /**
   * 每条连接（按槽位）当前的合并队列。
   *
   * 队列必须是**每条连接一份**：旧连接被替换（重连/换槽位）时它的挂起帧必须
   * 连同队列一起作废，否则旧帧会在新连接建立后才落地（内容重复/陈旧）。按槽位
   * 记还让「换掉某个槽位的客户端」能顺手摘掉上一条连接的队列。
   */
  const coalescersBySlot = new Map<Slot, NotificationCoalescer>();

  return (client: RpcClient, slot: Slot = LOCAL_SLOT) => {
    // 上一条连接（同槽位）若还有挂起的流式帧，先作废：它已经不代表当前连接。
    coalescersBySlot.get(slot)?.dispose();

    /**
     * 把一帧内排队的流式通知合并成**一次** `store.batch` 应用。
     *
     * 批内按到达顺序 `applyNotification`，并合并同一 `thread_id` 的
     * `schedulePersist`（每批每个 thread 至多一次）。批里只可能是
     * {@link COALESCIBLE_METHODS} 的纯增量帧——`turn/completed` / `item/*` 这类
     * 带额外副作用的边界帧是 FIFO 屏障，先排空队列再走直通路径，不会进这里。
     */
    const applyBatch = (batch: readonly Notification[]) => {
      const persistThreads: string[] = [];
      const seenPersist = new Set<string>();
      store.batch(() => {
        for (const n of batch) {
          store.applyNotification(n);
          const threadId = persistThreadId(n);
          if (threadId !== null && !seenPersist.has(threadId)) {
            seenPersist.add(threadId);
            persistThreads.push(threadId);
          }
        }
        for (const threadId of persistThreads) {
          schedulePersist(threadId);
        }
      });
    };

    const coalescer = new NotificationCoalescer(
      applyBatch,
      deps.flushScheduler ?? defaultFlushScheduler(),
    );
    coalescersBySlot.set(slot, coalescer);

    /**
     * 摘掉某个槽位已经失效的瞬态审批弹窗句柄。
     *
     * 审批句柄是「一次性的阻塞推送」：请求只对发出它的那条连接有意义，弹窗背后
     * 那个 `respond` 也只能回到那条连接。本地链路一断，留在界面上的弹窗既点不下
     * 去（点下去是一次必然失败的 RPC），也不再对应远端的真实状态——远端重连后会
     * 重放真正的待审批请求（`PersistUntilResolved`），届时由重放帧重新弹出即可。
     *
     * 只清**来源是这个槽位**的句柄：`sourceSlot` 是路由在收到反向请求时盖上的
     * 来源戳，按它过滤才不会连带抹掉别的槽位仍在等的那一条（`ThreadStore` 是
     * 所有槽位共用的一份，而审批 id 只在各自的 app-server 里有意义）。
     */
    const clearSlotApprovals = (target: Slot) => {
      const stale: string[] = [];
      for (const id of store.ids()) {
        if (store.peek(id)?.approval?.sourceSlot === target) stale.push(id);
      }
      if (stale.length === 0) return;
      store.batch(() => {
        for (const id of stale) store.clearApproval(id);
      });
    };

    client.onNotification((n) => {
      // 非合批帧是 FIFO 屏障：先把已经排队的流式帧同步排空，再处理它自己。
      // 放在最前（先于任何副作用分支）是为了「`item/delta` 绝不晚于对应的
      // `item/completed` / `turn/completed` 应用」这一不变量（spec §3 不变量 1）。
      // 可合批帧本身不在此列——它只排队，等帧触发时合并应用。
      if (!COALESCIBLE_METHODS.has(n.method)) coalescer.flush();
        // 旁支帧先按**连接身份**路由，再做视图归属判定。
        //
        // 顺序反了会有具体后果：`ownsThreadView` 只让活动槽位写视图，而旁支
        // 的归属是「哪条连接送的」。先判归属会把非活动槽位上的旁支帧整条丢掉，
        // 用户切回那个项目时看到的是一份停住的旧视图——而这条连接明明还活着。
        //
        // `side/*` 分支必须**立即 return**：这些帧不属于任何普通会话，喂给
        // `ThreadStore.applyNotification` 会把它当成未知帧而静默无效果，更糟
        // 的是后续的 `schedulePersist` / `markThreadRead` 会把旁支活动记账到
        // 父会话上（父的未读点、内容落盘都被旁支污染）。
        if (isSideNotification(n)) {
          // 定向通知：交给单活 hook 应用。必须**立即 return**，绝不喂给
          // `ThreadStore.applyNotification`——否则后续的 `schedulePersist` /
          // `markThreadRead` 会把旁支活动记账到父会话上（父的未读点、内容
          // 落盘都被旁支污染）。
          acceptSideNotification(n);
          return;
        }
        if (n.method === "settings/changed") {
          // 全局设置通知**没有** thread_id，所以必须在会话过滤之前处理：
          // `ownsThreadView` 会把它当成「不属于活动槽位的会话帧」丢掉，设置页
          // 就再也收不到刷新提示。
          //
          // 按 client 身份路由（而不是全局广播）：桌面可以同时连着多个宿主，
          // 项目 A 的保存不能去刷新另一台主机 B 的设置页。通知只带 revision 和
          // 键名，不缓存值——订阅方自己去 `settings/read`。
          notifyRuntimeSettingsInvalidated(client);
          return;
        }
        if (
          n.method === "thread/listChanged" ||
          n.method === "thread/groupsChanged"
        ) {
          // 列表结构/分组变更：刷新**送这帧来的那个槽位**自己的列表。
          //
          // 必须在 `ownsThreadView` 之前：非活动槽位（用户正在看本机，另一台
          // 机器上的会话被删/分叉/置顶）也会推这两帧，它们是该槽位列表的权威
          // 变更信号。丢掉的话，等用户切过去时看到的是过期列表。刷新写入的是
          // 槽位自己的 `groupsBySlot[slot]`，不碰活动槽位的视图，也不喂 store。
          //
          // 这两帧没有可用的 thread_id，也没有比「整份列表」更小的权威值，
          // 所以只作「该重拉了」的提示；刷新自带 per-slot ETag 与并发去重。
          void sess.refreshThreads(slot);
          return;
        }
        // 统一多槽位侧栏：远端工作区与本机工作区同时可见。起轮（更新 last_input_at）、
        // 远端新建会话、回合收尾都属于「该槽位列表顺序/摘要变化」，必须在
        // `ownsThreadView` 之前按来源 `slot` 刷新，但**不**提前 return——非活动槽位
        // 随后仍会被 `ownsThreadView` 拦下，绝不把内容/状态写入当前活动视图。
        if (n.method === "thread/status/updated") {
          // 任一状态转换都要重拉：**所有**客户端都会收到这条帧（`Delivery::List`），
          // 而槽位列表快照（状态徽章、侧栏排序）只认这份权威值。
          //
          // 不只是 `running`：服务端真正翻回 `idle` 或进入 `awaiting_approval` 的
          // 信号正是这条帧。只在 `running` 上刷新时，非活动槽位的
          // `groupsBySlot[slot]` 会永远停在 `running`——用户切回去看到的是一条
          // 已经跑完却仍显示运行态的会话。`turn/completed` 也不能替代它：服务端
          // 先广播 `turn/completed` 再落盘翻 `idle`，那一刻重拉往往还读到旧的
          // `running`。
          //
          // 不只是「未知 thread」才重拉：看板/远端起轮时 `turn/started`
          // 按订阅过滤（`Delivery::Content`），只有这条帧能全端覆盖；也刻意不在
          // `turn/started` 上重复触发（否则一次发送并发打出多余请求，且绝不能在
          // `turn/started` 上提前 return 跳过 `store.applyNotification`）。
          // `thread/listAll` 走 `ThreadMetaCache`（按 mtime+len 命中），且刷新自带
          // per-slot 并发去重与 ETag，代价可接受。
          void sess.refreshThreads(slot);
        } else if (n.method === "thread/started") {
          // 另一台设备新建了会话：`thread/start` 只广播 `thread/started`（列表层
          // 恒推），帧里的会话本端却从没见过。此时必须重拉列表，否则手机侧栏要等
          // 那条会话跑完一轮（`turn/completed`）才可能长出这一行。
          //
          // 已知会话（`thread/resume` 重新广播、或本端自己刚建的）不重复拉，否则
          // 每次切回会话都白拉一份列表。判据按来源槽位自己的 groups / pinned：
          // 旧单测未注入 `groupsBySlotRef` 时，仅在活动槽位回退 `groupsRef`。
          //
          // **不提前 return**：活动槽位这一帧还要交给 `store.applyNotification`
          // 写入标题/模型等信息并重渲染；非活动槽位由 `ownsThreadView` 拦下。
          const slotGroups =
            sess.groupsBySlotRef?.current[slot] ??
            (slot === activeSlotRef.current ? sess.groupsRef.current : []);
          const slotPinned =
            sess.pinnedBySlotRef?.current[slot] ??
            (slot === activeSlotRef.current ? sess.pinnedRef.current : []);
          const known =
            slotGroups.some((g) =>
              g.threads.some((t) => t.thread_id === n.params.thread_id),
            ) ||
            slotPinned.some((t) => t.thread_id === n.params.thread_id);
          if (!known) {
            void sess.refreshThreads(slot);
          }
        } else if (n.method === "turn/completed") {
          void sess.refreshThreads(slot);
        }
        // 非活动槽位（别的远端项目、或本地而用户正看远端）的通知**不写**本视图。
        //
        // spec §4.6 判据 17：A 项目跑一个多步任务时，B 项目的会话视图里不得
        // 出现 A 的 `turn/*`。所有槽位共用同一个 `ThreadStore`，而 thread id 在
        // 各 app-server 之间没有任何全局唯一性保证——两个项目里都叫 `t-1` 完全
        // 可能。放进来不是「多一行」，而是把两条对话的内容拼进同一份视图。
        //
        // 只丢弃**视图写入**这一层：连接本身仍要收帧，重连/握手/状态记账照常，
        // 否则切到该槽位时会发现它的连接已经半死。
        if (!ownsThreadView(slot, activeSlotRef.current, n.method)) {
          return;
        }
        // 回放帧就是「活动」：续一次命。放在 ownsThreadView 之后是刻意的——
        // 非活动槽位的帧不会写本视图，用它们续命会掩盖「当前会话真的卡住」。
        {
          const params = n.params as { thread_id?: unknown } | null | undefined;
          if (typeof params?.thread_id === "string") {
            notifySyncActivity(params.thread_id);
          }
        }
        // ── 实时预览台（实验开关 `live_preview`）──────────────────────────────
        //
        // `preview/snapshotAdded` 表示「这条会话又落盘了一个可回放节点」。它是
        // 预览专属帧：既不是对话内容，也不该喂给 `store.applyNotification`（那样
        // 只会被当成未知帧，还可能顺手排一次无意义的内容落盘），故处理完立刻
        // return。
        //
        // 按**结构**读取 method 而不是直接比较 `n.method`：生成的 `Notification`
        // 联合由 ts-rs 产出，本帧在 Task 4 落地前可能还不在其中，直接比较会因
        // 「类型不重叠」被 tsc 拒绝。这与路由容忍未知新帧的姿态一致——收到不认得
        // 的帧就当没发生，绝不让类型滞后把整条路由卡死。
        //
        // 不改用 deps 回调：预览状态是**每会话一份**、随面板开合生灭的，塞进路由
        // 依赖等于让路由知道预览挂在哪。`previewBus` 只广播事实
        // `{ thread_id, step }`，`usePreviewState` 自己按会话过滤（与
        // `modelCapabilitiesBus` / `runtimeSettingsBus` 同一形态）。
        if ((n as { method: string }).method === "preview/snapshotAdded") {
          const params = (
            n as unknown as { params?: { thread_id?: unknown; step?: unknown } }
          ).params;
          if (typeof params?.thread_id === "string" && isPreviewStep(params.step)) {
            notifyPreviewSnapshotAdded({
              threadId: params.thread_id,
              step: params.step,
            });
          }
          return;
        }
        // ── 推理遥测（偏好 `inference_telemetry_enabled`）────────────────────
        //
        // 放在槽位归属判定之后：别的项目的遥测帧不该写进这条会话的内存态。
        //
        // 四类 `thread/inference/*` 帧是**纯遥测**，不是对话内容：无论开关
        // 此刻是开是关都必须在这里吞掉。开关关着时不吞，它们会掉进下面
        // `store.applyNotification` 的兜底分支（当成未知帧），还可能顺手排一次
        // 无意义的内容落盘。
        //
        // 四条既有帧（`turn/started`、`turn/completed`、`item/delta`、
        // `thread/reasoningDelta`）只是**取数**：喂给 store 之后仍要走正常落盘
        // 路径，故不 return。
        //
        // `enabled()` 读 ref：路由闭包只建一次，捕获建时的布尔值会让用户
        // 运行中拨开关不生效。
        if (n.method.startsWith("thread/inference/")) {
          const stats = inferenceTelemetry;
          if (stats !== undefined && stats.enabled()) {
            const store = stats.store;
            switch (n.method) {
              case "thread/inference/started":
                store.onCallStarted(n.params.thread_id, {
                  model: n.params.model,
                  prefillEst: n.params.prefill_est,
                  // 序号透传给 store：跨调用的迟到帧靠它来识别并丢弃。
                  callSeq: n.params.call_seq,
                });
                break;
              case "thread/inference/decodeDelta":
                // 工具参数 JSON 流：store 内部已经过 `decodeStreamFormatter`，
                // 这里喂原文，不再重复解转义。
                store.onDelta(n.params.thread_id, "decode", n.params.text, n.params.call_seq);
                break;
              case "thread/inference/completed":
                store.onCallCompleted(n.params.thread_id, {
                  callSeq: n.params.call_seq,
                  outputTokens: n.params.output_tokens ?? null,
                  inputTokens: n.params.input_tokens ?? null,
                  ...(n.params.prefill_tokens !== undefined
                    ? { prefillTokens: n.params.prefill_tokens }
                    : {}),
                  ttftMs: n.params.ttft_ms ?? null,
                  decodeMs: n.params.decode_ms,
                  totalMs: n.params.total_ms,
                  aborted: n.params.aborted,
                });
                break;
              case "thread/inference/toolTiming":
                store.onToolTiming(n.params.thread_id, {
                  durationMs: n.params.duration_ms,
                });
                break;
              default:
                // 未知的 `thread/inference/*` 变体（新宿主）：忽略即可，仍吞掉。
                break;
            }
          }
          return;
        }
        // ── 活跃 agentMessage 记账（遥测过滤的依据，见下）────────────────────
        //
        // 刻意放在 `inferenceTelemetry.enabled()` 门控**之外**：开关可以在一轮
        // 中途拨开，这一帧 `item/started` 若因开关关着被跳过，之后整段正文都
        // 对不上号。
        //
        // `turn/started` 与 `turn/completed` 都清空该会话的集合：回合边界之后
        // 迟到/错配的 item id 不该再被当成活跃正文。
        if (n.method === "item/started" && n.params.item.type === "agentMessage") {
          let ids = agentMessageIdsByThread.get(n.params.thread_id);
          if (!ids) {
            ids = new Set();
            agentMessageIdsByThread.set(n.params.thread_id, ids);
          }
          ids.add(n.params.item.id);
        } else if (n.method === "item/completed" && n.params.item.type === "agentMessage") {
          const ids = agentMessageIdsByThread.get(n.params.thread_id);
          if (ids) {
            ids.delete(n.params.item.id);
            if (ids.size === 0) {
              agentMessageIdsByThread.delete(n.params.thread_id);
            }
          }
        } else if (n.method === "turn/started" || n.method === "turn/completed") {
          agentMessageIdsByThread.delete(n.params.thread_id);
        }
        if (inferenceTelemetry !== undefined && inferenceTelemetry.enabled()) {
          const store = inferenceTelemetry.store;
          switch (n.method) {
            case "turn/started":
              store.onTurnStarted(n.params.thread_id);
              break;
            case "turn/completed":
              store.onTurnCompleted(n.params.thread_id);
              break;
            case "item/delta":
              // 仅将 `agentMessage` 的正文流送入推理遥测；`toolCall` 的实时日志
              // (`ToolOutputDelta`) 也走 `item/delta`，绝不能算作 LLM decode 输出。
              // 注意**不提前 return**：本帧仍要交给 `store.applyNotification`
              // 写进 transcript，过滤只作用于遥测这一侧。
              if (agentMessageIdsByThread.get(n.params.thread_id)?.has(n.params.item_id)) {
                store.onDelta(n.params.thread_id, "text", n.params.delta);
              }
              break;
            case "thread/reasoningDelta":
              // 思考流：`Content` 与 `Summary` 都是模型生成的 token，同属
              // 「推理中」，归到同一个通道。
              store.onDelta(n.params.thread_id, "reasoning", n.params.text);
              break;
            default:
              break;
          }
        }
        // ── 起轮：让预览状态机退回 LIVE ────────────────────────────────────
        //
        // 后端在轮次运行期间拒绝倒带（`cannot rewind preview while a turn is
        // running`）。若前端仍停在历史步号并继续自动回放，只会撞上一串
        // `invalid_params`，画面一动不动。故这里把「起轮」作为事实广播出去，
        // 由 `usePreviewState` 按会话过滤后主动退回 LIVE。
        //
        // 刻意放在 `inferenceTelemetry` 分支**之外**：预览与遥测开关无关，
        // 遥测关着时也必须广播。
        //
        // 刻意**不提前 return**：本帧后面还要交给 `store.applyNotification`
        // 写入状态并重渲染（与 `thread/started` 的处理方式一致）。
        if ((n as { method: string }).method === "turn/started") {
          const params = (n as unknown as { params?: { thread_id?: unknown } }).params;
          if (typeof params?.thread_id === "string") {
            notifyPreviewTurnStarted({ threadId: params.thread_id });
          }
        }
        if (n.method === "thread/historyReady") {
          deps.onHistoryReady?.(client, n.params.thread_id, n.params.request_token);
          return;
        }
        // 全局 subagent 运行数：`thread/listAll` 只给冷启/切换槽位时的快照，
        // 真正的持续更新来自这条 `Delivery::List` 帧（任何端起停 subagent 都会推）。
        // 放在槽位归属判定之后：显示的计数属于**当前活动环境**，别台的帧不能覆盖它。
        if (n.method === "agent/runningCount/updated") {
          sess.setRunningSubagents(n.params.count);
          return;
        }
        // 子 agent 的通知不进 ThreadStore:它们是对话的附属视图,不是对话本身。
        if (n.method === "agent/children/updated") {
          railStore.applyNotification(n.params.threadId, n.params.children);
          // 详情头部的状态徽章读的是同一份行：列表刷新后要把这条任务的最新
          // 状态交给动作记录，否则任务已经失败，头部还停在「运行中」。
          if (trace.getSnapshot().selected !== null) {
            const selected = trace.getSnapshot().selected!;
            trace.updateTask(
              selected,
              railStore
                .get(selected.threadId)
                .find((row) => row.taskId === selected.taskId) ?? null,
            );
          }
          // `railStore.applyNotification` 自己会广播该 thread 的新版本，App 挂着
          // `useSubagentRailVersion` 即可重渲染，故无需手动重渲染。
          return;
        }
        if (n.method === "ui/settings/updated") {
          // 对话（set_theme 工具）改了主题：跟随它。同时标记已触碰，免得仍在途
          // 的首屏 read 用旧值把它覆盖回去。服务端推来的即权威值，记作回退基线。
          prefs.themeTouchedRef.current = true;
          const next = parseTheme(n.params.theme);
          prefs.confirmedThemeRef.current = next;
          prefs.setTheme(next);
          return;
        }
        if (n.method === "ui/language/updated") {
          // 另一台设备（或经 ws 的设置页）改了语言：跟随它。与主题那条同构——
          // 标记已触碰，免得在途的首屏 read 用旧值覆盖；推来的即权威值，记作基线。
          prefs.languageTouchedRef.current = true;
          const next = parseLanguage(n.params.language);
          prefs.confirmedLanguageRef.current = next;
          prefs.setLanguage(next);
          return;
        }
        if (n.method === "model/capabilitiesChanged") {
          // 宿主探测完成的权威结果。桌面端没有全局模型清单 store（设置页与输入区
          // 的模型下拉各自持有一份），所以这里只把「哪条变了」广播出去，由各自
          // 重读 `model/list`。协议字段在生成物里是 `unknown`（runtime 类型没有
          // TS 绑定），这里按线上形状断言一次。
          notifyModelCapabilitiesChanged({
            name: n.params.name,
            capabilities:
              (n.params.reasoning_capabilities as
                ReasoningCapabilities | null | undefined) ?? null,
          });
          return;
        }
        if (n.method === "agent/trace/event") {
          // 帧只在**它所属的那条连接**仍持有该任务的订阅时才落地；控制器按
          // (slot, 服务端绑定代际, thread, task) 逐项核对，换任务/换会话/换连接
          // 之后的迟到帧一律丢弃，而不是拼进眼前这条轨迹。
          const source = trace.connectionFor(client, slot);
          if (source === null) return;
          trace.accept(source, n.params);
          return;
        }
        if (n.method === "process/updated") {
          // 通知只是"该重拉了":它不携带权威数据,重拉 process/list 才是。
          void proc.refreshProcesses(n.params.thread_id);
          return;
        }
        if (n.method === "thread/titleChanged") {
          // 首轮 LLM 标题生成成功后服务端推来的权威标题。通知自带权威值，就地把
          // 它写进本地列表的两份（分组 + 置顶）即可——不必再拉一次全量
          // `thread/listAll`，也与 `thread/modelChanged` 同族。
          const next = applyTitleChange(
            sess.groupsRef.current,
            sess.pinnedRef.current,
            n.params.thread_id,
            n.params.title,
          );
          sess.setGroups(next.groups);
          sess.setPinned(next.pinned);
          // `sess.setGroups`/`setPinned` 是 `useState` setter，本身就驱动重渲染。
          return;
        }
        if (n.method === "thread/tagChanged") {
          // 服务端推来的权威标签（null = 已清除）。就地落笔即可，不必重拉列表。
          const next = applyTagChange(
            sess.groupsRef.current,
            sess.pinnedRef.current,
            n.params.thread_id,
            n.params.tag,
          );
          sess.setGroups(next.groups);
          sess.setPinned(next.pinned);
          return;
        }
        if (n.method === "thread/avatarChanged") {
          // 服务端推来的权威头像（null = 恢复默认）。就地落笔即可，不必重拉列表。
          const next = applyAvatarChange(
            sess.groupsRef.current,
            sess.pinnedRef.current,
            n.params.thread_id,
            n.params.avatar,
          );
          sess.setGroups(next.groups);
          sess.setPinned(next.pinned);
          return;
        }
        if (n.method === "ui/tagNames/updated") {
          // 标签显示名变更（全局帧）：只存**用户覆盖项**，默认名由 `App` 按当前
          // locale 现算。色点 title / 菜单 aria-label / 搜索匹配随之更新。
          // `setTagOverrides` 是 `useState` setter，本身就驱动重渲染。
          setTagOverrides(n.params.tag_names ?? {});
          return;
        }
        // 可合批的流式帧：排进队列，由帧调度器合并成一次 store.batch 应用。
        // 走到这里之前的副作用（续命、遥测、agentMessageIds 记账）已经同步按
        // 到达顺序发生；store 写入与落盘调度交给批，保证合帧不多次重渲染。
        if (COALESCIBLE_METHODS.has(n.method)) {
          coalescer.push(n);
          return;
        }
        // 按 thread_id 路由:后台 thread 的流式输出照常累积,切回去即最新。
        //
        // `ThreadStore.applyNotification` 自己在**真有可见变化**时 `emit`，故这里
        // 不再手动触发整树重渲染。这一点尤其重要：bash 每 4 KiB 输出就推一帧
        // `item/delta`，而基线 UI 不渲染工具流式输出——若无变化也逐帧重渲染，长
        // 命令（构建日志、`cat` 大文件）会把整棵树持续重绘，主线程被占住时连
        // Stop 都点不下去。
        store.applyNotification(n);
        if (n.method === "turn/completed") {
          // 用户正看着的这个会话里跑完了一轮：内容他就读在眼前，本地不会亮蓝点，
          // 但**服务端水位还停在这一轮之前**。不上报的话，重连/刷新后
          // `thread/listAll` 会按旧水位把蓝点算出来——即「读过的东西又变成未读」。
          // 只对当前会话这么做：后台会话跑完理应保持未读，等信息被看到再清。
          if (n.params.thread_id === sess.currentIdRef.current) {
            markThreadRead(n.params.thread_id);
          }
        }
        // `Notification` 是判别联合：只有带 `thread_id` 的通知才有会话内容可落盘
        // （`error` 无归属、由 store 归到当前会话，在此跳过）。其余 `agent/*`、
        // `ui/*` 通知已在上方分支提前返回。
        //
        // `thread/readStateChanged` 与 `thread/delegationStatus/updated` 是仅有的
        // 两条能走到这里的纯元数据通知（标题/标签都在上方提前返回）：两者都不带
        // 会话内容，给它们排一次内容落盘纯属白写一次 IndexedDB。
        if (
          "thread_id" in n.params &&
          n.method !== "thread/readStateChanged" &&
          n.method !== "thread/delegationStatus/updated"
        ) {
          schedulePersist(n.params.thread_id);
        }
      });
      client.onApproval((r) => {
        // 审批是 FIFO 屏障：先把该连接上排队的流式帧同步排空，再登记审批，
        // 保证 delta 不会晚于其后的审批/状态边界落地。
        coalescer.flush();
        // 审批绑定来源槽位：`respond` 必须回到**发出它的那条连接**。审批 id 只在
        // 那条 app-server 里有意义，发到别的槽位是一个必然被拒的请求（甚至可能
        // 撞上另一个槽位里同 id 的请求）。
        const owned = { ...r, sourceSlot: slot };
        // 只有活动槽位直接弹框。非活动槽位的请求若也弹，用户会在「本机」界面上
        // 批准一台 SSH 服务器的命令，而对话框里没有任何东西说明来源。
        if (ownsThreadView(slot, activeSlotRef.current, "thread/approval")) {
          // `store.setApproval` 已自行 `emit`，App 的 store 订阅会重渲染。
          store.setApproval(owned);
          return;
        }
        onBackgroundApproval?.(slot, owned);
      });
      client.onStatus((s) => {
        const isActiveSlot = slot === activeSlotRef.current;
        // 只有活动槽位更新顶栏/全局连接状态：后台槽位断线或重连时不能把当前
        // 正在看的槽位顶栏状态覆盖成 disconnected / exited。
        if (isActiveSlot) {
          setStatus(s.state);
        }
        // 直连时服务端用 4401 明确拒绝这个 token（ws.rs 的 close_unauthorized）：
        // 重试一万次也不会有别的结局，直接把用户送上重配界面。中继路径不会出现
        // 4401（中继不校验手机 token），故该分支只在直连生效。
        //
        // 守卫只用 ref 判断"是否已在重配界面"：`setStatus` 刚把状态置为 exited，
        // 用 status 判断此刻恒真；闭包里的 status 也是旧快照。普通断线（1006 等）
        // 不在此分支，继续走既有退避重连。
        if (
          isRemoteClient() &&
          s.code === 4401 &&
          !prefs.repairingRef.current &&
          !prefs.repairDismissedRef.current
        ) {
          // 在**发射时**取文案：这条通知可能发生在一台已切到英文的设备上，
          // 模块加载时冻结的中文串会让它突兀地冒中文。
          prefs.setRepairNotice(repairRemovedText());
          prefs.setRepairing(true);
        }
        // 远端槽位断连 ≠ 进程没了：远端 app-server 现在是独立于 SSH 链路的常驻
        // 进程，这条 `disconnected` 只说明**本地链路**断了（spec §4.3）。
        //
        // 所以这里刻意什么都不重置：不标 `sidecar_exited`、不清列表对账结论、
        // 不清订阅窗口与 push 状态（远端那些都还成立），也不重连——远端会话在
        // 重连后由 `thread/listAll` 的 `running` / `awaiting_approval` 与重放的
        // `item/toolCall/requestApproval` 权威覆写。唯一要动的是该槽位那些已经
        // 失效的瞬态审批弹窗句柄：用户此刻离线，点它只会发出一个必然失败的响应。
        if (s.state === "disconnected" && !disposed && slot !== LOCAL_SLOT) {
          clearSlotApprovals(slot);
        }
        // sidecar 退出后宿主会自动重启它(bridge 的监管循环)。重连不能依赖用户
        // 重启 App:等新进程起来、状态回到 connecting 时重新握手。断开时清掉
        // warm 缓存,免得切回旧对话时跳过 resume(新进程并不记得任何会话)。
        if (s.state === "exited" && !disposed) {
          // 先让轨迹知道这条连接没了：它的在途 watch 与预览都随连接作废，
          // 但已读到的历史与草稿留着——用户没走，等重连后手动 retry 即可。
          const traceSource = trace.connectionFor(client, slot);
          if (traceSource !== null) trace.disconnected(traceSource);
          // 这个客户端已经死了：立刻注销它的 transport 监听。Tauri 的
          // `app-server://message` 是全局事件名，宿主拉起新侧车后，陈旧监听照样
          // 会收到新进程的帧——不摘掉就会与重连后的新客户端各应用一遍（逐字流
          // 重复，直到 item/completed 按 id 整条替换才"收敛"）。
          // 同一时刻作废这条连接的合并队列：挂起的 rAF 若还在，会把死连接上
          // 积压的 delta 在重连后才落地（陈旧帧/重复内容）。
          coalescer.dispose();
          if (coalescersBySlot.get(slot) === coalescer) coalescersBySlot.delete(slot);
          client.dispose();
          // 下面几项（listSynced / warm / pushStatuses / subWindow / toppedUp /
          // scheduleReconnect）全部描述**活动槽位**的当前视图与重连器。非活动
          // 槽位退出时绝不能清空活动槽位的状态，也不能去重连当前活动槽位。
          if (!isActiveSlot) return;
          // 这条连接的列表对账结论到此作废：新进程还没给过列表（spec §4.5）。
          setListSynced(false);
          // 新进程不记得任何 subagent，旧计数会一直挂在那里直到下一次 listAll；
          // 立刻归零，免得侧栏显示一个已经不存在的运行数。
          sess.setRunningSubagents(0);
          // 这次握手已经废了:重新从 base 起算退避(handshake 成功时本就会归零,
          // 这里针对的是"连上后立刻断"——attempt 不能被永久抬到高位)。
          warm.current.clear();
          // sidecar 退出时仍有会话处于 running / awaiting_approval：新进程不会
          // 替它们收尾（旧进程里的 memory agent 已随进程消失），本地必须留下
          // 「未恢复中断」的痕迹并把提示写进已打开的会话。在 forgetPushStatuses
          // 之前扫描——那之后 push 状态作废，就看不出谁「原本在跑」了。
          //
          // **仅限本地槽位**（spec §4.3）：`exited` 的语义是「宿主进程没了，内存
          // agent 全没了」，而远端那台常驻 app-server 不随本地链路消失——把远端
          // 会话按本地 sidecar 退出处理会写下一个假的 `sidecar_exited`，把一条其实
          // 还在远端跑的 turn 永久标成「中断未恢复」。桥接层也不再给远端槽位发
          // `exited`（统一用 `disconnected`），这里只是把契约钉死在类型之外。
          const affectedIds =
            slot === LOCAL_SLOT
              ? store.ids().filter((id) => {
                  const st = store.peek(id)?.status;
                  return st === "running" || st === "awaiting_approval";
                })
              : [];
          if (affectedIds.length > 0) {
            // 合并成一次通知：中断集合与各会话横幅同时落定。
            store.batch(() => {
              store.markThreadsInterrupted(affectedIds);
              // 已打开（在客户端 views 里）的会话复用 Task 5 的本地化 warning
              // 横幅：`lastInterruptedReason` 优先于普通 `lastError` 渲染，且
              // `lastStatus = "interrupted"` 让横幅落到 warning 色调。
              for (const id of affectedIds) {
                store.mutateSession(id, (session) => {
                  session.lastStatus = "interrupted";
                  session.lastInterruptedReason = "sidecar_exited";
                });
              }
            });
          }
          // 推送来的运行状态同样不再成立：新进程对任何会话都没有内存 agent。
          // 不清它的话，一条崩溃前正在跑、而 `listAll` 现已报 `idle` 的会话会
          // 停在 `running`，`selectThread` 会因此跳过 resume，新进程里那个 agent
          // 永远不被重建，之后发送撞上 `-32011` 且无法自愈。详见
          // `ThreadStore.forgetPushStatuses`。
          store.forgetPushStatuses();
          // 同样的理由:新进程不记得任何订阅,窗口必须清空,否则重连后
          // 返回"看起来还 warm"的会话时不会再发 subscribe,内容通知被静默过滤。
          subWindow.current = new SubscriptionWindow();
          // 新连接要为「none 缓存会话」重补一次尾部（见 `toppedUp` 的说明）。
          toppedUp.current.clear();
          scheduleReconnect();
        }
      });
  };
}
