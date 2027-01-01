import { Session } from "./session";
import { reconcileLinksAfterTextChange, type DraftInlineLink } from "./inlineLinks";
import { delegationWarningFor } from "./delegationStatus";
import type { DelegationWarning } from "./delegationStatus";
import type { ApprovalRequest, Notification, ThreadStatus, ThreadSummary } from "./protocol";
import type { ThreadMode } from "./threadPermissionMode";
import type { ActivationErrorKind } from "./errorMessage";

export type { ActivationErrorKind };

/**
 * 一条会话的运行环境激活状态（见 `ThreadView.runtimeState`）。
 *
 * 放在这里而不是 `App.tsx`：`ThreadView` 是它的归属容器，分页/懒激活的几个
 * 调用点（`App.tsx`、`ChatView` 的宿主接线）都需要这个类型。
 */
export type RuntimeState = "cold" | "activating" | "active";

/** Two draft-link lists carry the same ranges/urls (ids included). */
function sameDraftLinks(a: DraftInlineLink[], b: DraftInlineLink[]): boolean {
  if (a.length !== b.length) return false;
  return a.every(
    (l, i) =>
      l.id === b[i].id &&
      l.start === b[i].start &&
      l.end === b[i].end &&
      l.label === b[i].label &&
      l.url === b[i].url,
  );
}

/** 活跃态判定：running / awaiting_approval 都意味着这一轮还活着（未被中断）。 */
function isActiveStatus(status: ThreadStatus): boolean {
  return status === "running" || status === "awaiting_approval";
}

/** 单个 thread 的客户端视图：会话 + 服务端权威状态 + 未读 + 待处理审批。 */
export interface ThreadView {
  session: Session;
  status: ThreadStatus;
  /**
   * 是否有未读的回合结束。**派生值**，不是独立状态：
   * `unread = lastCompletedAt > lastReadAt`。
   *
   * 由服务端下发的两个水位算出，故任一端点开会话（服务端推进已读水位并广播
   * `thread/readStateChanged`）都会让其余端的蓝点同时消失。旧实现把它当成
   * 「收到 turn/completed 就置真」的本地布尔位，于是离线跑完的回合永远补不
   * 回来、一端读过另一端仍亮。
   */
  unread: boolean;
  /** 服务端权威的已读水位（epoch 毫秒）；0 = 从未读过。 */
  lastReadAt: number;
  /** 服务端权威的完成水位（epoch 毫秒）；0 = 从未完成过回合。 */
  lastCompletedAt: number;
  approval: ApprovalRequest | null;
  /**
   * 审批请求到达的本地时刻；`null` = 没有审批在等。
   *
   * 为什么记本地时间：协议里的审批请求不带创建时刻，而排序需要「卡了多久」。
   * 后果是重启后计时归零、排序可能重排一次——不影响显示与否（spec §4.4）。
   *
   * 必须与 `approval` 同生共死：只在 `clearApproval` 里清会漏掉「状态帧离开
   * awaiting_approval」（审批超时、用户决定、本轮中断都走那条），于是岛会留下
   * 一条点进去什么都没有的「待审批」。
   */
  awaitingSince: number | null;
  /** 会话身份信息；`model_ref` 为会话的模型引用（null = 跟随全局默认）。 */
  info: { cwd: string; model: string; model_ref: string | null } | null;
  /** 服务端权威权限模式；null = 未知,勿当作 normal。 */
  mode: ThreadMode | null;
  /**
   * 本会话最近一次上报的 reasoning effort：`thread/setReasoningEffort` 回包与
   * `thread/reasoningEffortChanged` 推送给的是**覆盖值**（`null` = 已清除覆盖），
   * `thread/start` / `thread/resume` 回包给的是**生效值**（无覆盖时即条目默认）。
   * 两者在协议上不可区分，故这里如实存下服务端的值，由控件（`ModelPicker`）用清单
   * 条目默认与之比对折回覆盖、决定打勾与「继承 X」标签。纯客户端元数据，不是转录内容。
   */
  reasoningEffort: string | null;
  /**
   * 本会话是否开启长跑持久模式（`persistent_mode` 实验特性）。
   *
   * 纯会话态：不写全局默认、不跨会话继承、不落盘。由 `thread/persistentModeChanged`
   * 推送（或 `thread/setPersistentMode` 回包后的推送）驱动；关闭时同时清空
   * {@link sleeping}。默认 `false`。
   */
  persistentMode: boolean;
  /**
   * 当前正在定时休眠时的显示信息；`null` = 未在休眠。
   *
   * `startedAt` 记本地到达时刻（epoch 毫秒），只用于 tooltip 展示；`seconds`
   * 是服务端告知的目标时长，`reason` 可缺省。`turn/completed`、`status === "idle"`
   * 与持久模式关闭都会把它清空。
   */
  sleeping: { seconds: number; reason?: string; startedAt: number } | null;
  /**
   * 输入框中尚未发送的草稿。**按 thread 隔离**：切走时留下、切回时原样出现，
   * 否则一处未发出的文字会跟着用户跑到另一个会话里（那不是它要发去的地方）。
   * 纯客户端、纯 UI：不上协议，服务端不知道它的存在。
   */
  draft: string;
  /**
   * 草稿里的行内链接（UTF-16 偏移，覆盖前导 `@` 的整段 token）。与 `draft` 一起
   * **按会话隔离**：切走时留在原处、切回时原样出现；草稿置空时一并清空。
   * 发送时由 `useComposerActions.send` 转为 UTF-8 `InlineLink[]` 上协议。
   */
  draftLinks: DraftInlineLink[];
  /**
   * 本会话是否正在执行 `/compact`（按会话隔离，不阻塞其他会话）。
   *
   * 压缩是一次长 provider 调用（生成摘要），期间本会话的 `MessageInput` 把发送
   * 按钮切成「压缩中…」并拦截重复提交，但**不冻结输入框**——用户可以先草拟下一条。
   * 之所以按会话存而不是全局锁：一个会话压缩不该让另一个会话的 Send 变灰。
   */
  compacting: boolean;
  /**
   * Whether this thread's transcript has been reconciled with the server on
   * this connection. `syncing` means the catch-up (resume / readItems) is in
   * flight: the content on screen may be the cached one, so the UI must say so
   * and must not let the user send against it (spec §5).
   *
   * `failed` 是本次新增：对账**失败**（服务端拒绝、或者连续一段时间收不到
   * 任何帧被判停滞）。它与 `syncing` 的区别是「已经不用等了」，必须给用户
   * 一个显式重试入口，且同样不许发送——屏上的内容可能与服务端不一致。
   *
   * 注意：`failed` 不只在手机端出现。`thread/resume` 的收尾是两种客户端
   * 共享的代码，桌面端失败时也会置成 `failed`（见设计文档 §6.1）。
   */
  syncState: "syncing" | "synced" | "failed";
  /**
   * 上次对账失败的原因（已格式化，可直接上屏）。
   *
   * 门控契约：**只在 `syncState === "failed"` 时被读取**（`App.tsx` 传给
   * `ChatView` 的 `syncError` 与 `ChatView` 内部的占位判定都先看 `failed`）。
   * 因此其余状态下本字段的值**不保证被清空**——失败后重试会把它带进
   * `syncing` 态，而那时它已不代表当前状态。
   *
   * 之所以用门控而不是「每次离开 failed 都清空」：清零点在六处状态转移上，
   * 任何一处漏掉都会让「只读本字段」的新调用点显示过期文案，而门控只有一个
   * 判据、不会漏。新增消费者请照同样的门控写，不要直接拿它描述当前状态。
   */
  syncError?: string | null;
  /** Project preparation or runtime activation failed; never invalidates the transcript. */
  activationError?: string | null;
  /** Semantic category for `activationError`; drives banner formatting without string matching. */
  activationErrorKind?: ActivationErrorKind | null;
  /**
   * 这一条会话的运行环境（服务端内存里的 agent）当前的激活状态。
   *
   * 手机端冷开只看尾部历史时**不建运行环境**——那是「打开即慢」的主因。只有在
   * 用户真正要做依赖它的事（发消息、看 diff、看视图帧、看子任务）时才轻量激活。
   * 桌面端恒为 `"active"`：stdio 本地模式没有冷开路径，也不需要懒激活。
   *
   * - `cold`：服务端可能没有这条会话的内存 agent（重连后一律保守回到这里）。
   * - `activating`：`thread/resume` 在途。
   * - `active`：服务端已持有 agent，可以直接 `turn/start`。
   */
  runtimeState: RuntimeState;
  /**
   * 当前已加载历史的前面是否还有更早的条目（服务端 `hasOlder`）。
   *
   * 老服务端不返回 `hasOlder`，故缺字段一律当作 `false`：不显示「加载更早」，
   * 行为与第一阶段完全一致。裁剪缓存（`trimmed`）命中时由调用方置 `true`。
   */
  hasOlder: boolean;
  /** 当前已加载的最旧一条**服务端** item 的 id，作为 `beforeItemId` 翻页锚点。 */
  oldestItemId: string | null;
  /** 向上翻页是否在途（防重入，同时驱动顶部状态条）。 */
  loadingOlder: boolean;
  /** 上次向上翻页失败的原因（已格式化）；非空时顶部状态条显示「重试」。 */
  olderError: string | null;
  /**
   * 本会话最近一次"委派不可用"的原因（已格式化成可上屏的一句话）。
   *
   * 与 `activationError` 分开：那个说的是"运行环境没就绪"，这个说的是
   * "这个会话不能派活"。混成一个字段，用户就分不清哪种问题该按哪个按钮。
   */
  delegationWarning?: DelegationWarning | null;
}

/**
 * 按 thread 隔离的客户端状态机。通知按 `params.thread_id` 路由到各自的
 * `Session`，因此后台 thread 的流式输出照常累积，切回去即最新。
 *
 * 可变实例，但自带订阅：每次变更由 `emit()` 递增版本号并同步通知订阅者，
 * React 侧通过 `useSyncExternalStore` 读取版本号驱动重渲染（见
 * `hooks/useThreadStore.ts`）。`batch()` 可把一连串变更合并成一次通知。
 */
export class ThreadStore {
  private views = new Map<string, ThreadView>();
  private readonly defaultRuntimeState: RuntimeState;

  /** 全局单调递增版本号：`useThreadStoreVersion` 的快照（legacy 兼容频道）。 */
  private version = 0;
  /**
   * 列表/摘要版本号：只反映侧栏、状态徽标、审批等元状态变更。
   *
   * 高频文本增量（`item/delta`、`thread/reasoningDelta`）与输入草稿写入不
   * 递增它，因此订阅它的 `App` 不会因打字或流式输出整树重渲染。
   */
  private summaryVersion = 0;
  /**
   * 按 thread 的版本号：`useThreadVersion` 的快照（会话内容频道）。
   *
   * 只为**有订阅者**的 thread 维护计数（`emit`/`flushNotifications` 遍历
   * `threadListeners` 而非全部视图），否则一份万级列表每次变更都要写一万条。
   */
  private threadVersions = new Map<string, number>();
  /** 按 thread 的草稿版本号：`useThreadDraftVersion` 的快照。 */
  private draftVersions = new Map<string, number>();
  private listeners = new Set<() => void>();
  private summaryListeners = new Set<() => void>();
  private threadListeners = new Map<string, Set<() => void>>();
  private draftListeners = new Map<string, Set<() => void>>();
  /** 嵌套 `batch` 的深度；最外层归零时统一派发。 */
  private batchDepth = 0;
  private pendingGlobalNotify = false;
  private pendingSummaryNotify = false;
  private pendingThreadNotifies = new Set<string>();
  private pendingAllThreadsNotify = false;
  private pendingDraftNotifies = new Set<string>();
  /**
   * Which source last wrote each thread's `status`: `"live"` for the
   * `thread/status/updated` push stream (authoritative), `"snapshot"` for a
   * `thread/listAll` listing (a point-in-time read that can be stale), or
   * absent when no status has been learned yet. `seed` uses this to avoid
   * rolling a live status back.
   */
  private statusSource = new Map<string, "live" | "snapshot">();
  /**
   * Client-side "was interrupted and not yet acknowledged" marks.
   *
   * The server's `ThreadSummary.has_interrupted_turn` comes from a `listAll`
   * snapshot and only reflects a leftover partial turn on disk. A sidecar exit
   * during this connection is client-observed (the old process is gone and the
   * new one reports idle) so it needs a separate, in-memory mark until the
   * server catches up or the user opens the thread / a new turn starts.
   * ThreadSidebar takes the union of both: a thread is interrupted when
   * `thread.has_interrupted_turn === true` OR this set contains its id.
   */
  private clientInterruptedIds = new Set<string>();
  currentId: string | null = null;

  constructor(defaultRuntimeState: RuntimeState = "active") {
    this.defaultRuntimeState = defaultRuntimeState;
  }

  /** 订阅任意会话变更（全局版本，legacy 兼容频道）。返回取消订阅函数。 */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** 订阅摘要/列表元状态变更（侧栏、状态徽标、审批）。 */
  subscribeSummary(listener: () => void): () => void {
    this.summaryListeners.add(listener);
    return () => {
      this.summaryListeners.delete(listener);
    };
  }

  /** 订阅单个会话的内容变更。返回取消订阅函数。 */
  subscribeThread(id: string, listener: () => void): () => void {
    let set = this.threadListeners.get(id);
    if (!set) {
      set = new Set();
      this.threadListeners.set(id, set);
    }
    set.add(listener);
    return () => {
      const cur = this.threadListeners.get(id);
      if (!cur) return;
      cur.delete(listener);
      if (cur.size === 0) this.threadListeners.delete(id);
    };
  }

  /** 订阅单个会话的草稿变更（输入框）。返回取消订阅函数。 */
  subscribeDraft(id: string, listener: () => void): () => void {
    let set = this.draftListeners.get(id);
    if (!set) {
      set = new Set();
      this.draftListeners.set(id, set);
    }
    set.add(listener);
    return () => {
      const cur = this.draftListeners.get(id);
      if (!cur) return;
      cur.delete(listener);
      if (cur.size === 0) this.draftListeners.delete(id);
    };
  }

  /** 全局版本号；`useSyncExternalStore` 的快照函数。 */
  getVersion(): number {
    return this.version;
  }

  /** 摘要/列表版本号；`useThreadStoreSummaryVersion` 的快照函数。 */
  getSummaryVersion(): number {
    return this.summaryVersion;
  }

  /** 某会话的内容版本号（无订阅者时恒为 0）；`useThreadVersion` 的快照函数。 */
  getThreadVersion(id: string): number {
    return this.threadVersions.get(id) ?? 0;
  }

  /** 某会话的草稿版本号；`useThreadDraftVersion` 的快照函数。 */
  getDraftVersion(id: string): number {
    return this.draftVersions.get(id) ?? 0;
  }

  /**
   * 把 `fn` 内的一连串变更合并成一次通知。
   *
   * 支持嵌套：只有最外层退出时才递增版本并派发，故内部可以放心调用同样带
   * `batch` 的写方法。返回值与异常原样透传。
   */
  batch<T>(fn: () => T): T {
    this.batchDepth += 1;
    try {
      return fn();
    } finally {
      this.batchDepth -= 1;
      if (this.batchDepth === 0) {
        this.flushNotifications();
      }
    }
  }

  /**
   * 登记一次变更并（不在 `batch` 中时）立即派发。
   *
   * `scope` 决定通知哪些频道：
   * - `summary`（缺省）：元状态/结构变化。递增 `summaryVersion`（通知摘要监听者），
   *   同时递增目标（或全部）会话的内容版本并通知 thread 监听者，保持旧行为。
   * - `content`：会话正文增量（`item/delta`、`thread/reasoningDelta`）。只递增目标
   *   会话的内容版本并通知 thread 监听者，**不**递增 `summaryVersion`。
   * - `draft`：输入草稿。只递增目标会话的草稿版本并通知 draft 监听者，既不影响
   *   `summaryVersion` 也不影响 thread 内容版本。
   *
   * 所有写入都保留 legacy 全局 `version` 递增与全局 `subscribe` 通知，供尚未迁移
   * 的调用方使用。
   *
   * 传 `threadId` 表示「只影响这一条会话」；不传表示「影响整份列表/全部会话」，
   * 此时所有内容订阅者都会被通知（仅 `summary`/`content` 范围）。
   */
  private emit(threadId?: string, scope: "summary" | "content" | "draft" = "summary"): void {
    if (this.batchDepth > 0) {
      this.pendingGlobalNotify = true;
      if (scope === "draft") {
        if (threadId !== undefined) this.pendingDraftNotifies.add(threadId);
        return;
      }
      if (scope === "summary") this.pendingSummaryNotify = true;
      if (threadId !== undefined) {
        this.pendingThreadNotifies.add(threadId);
      } else {
        this.pendingAllThreadsNotify = true;
      }
      return;
    }
    this.version += 1;
    if (scope === "draft") {
      if (threadId !== undefined) {
        this.draftVersions.set(threadId, (this.draftVersions.get(threadId) ?? 0) + 1);
        const set = this.draftListeners.get(threadId);
        if (set) {
          for (const fn of [...set]) fn();
        }
      }
    } else {
      if (scope === "summary") {
        this.summaryVersion += 1;
        for (const fn of [...this.summaryListeners]) fn();
      }
      if (threadId !== undefined) {
        this.threadVersions.set(threadId, (this.threadVersions.get(threadId) ?? 0) + 1);
        const set = this.threadListeners.get(threadId);
        if (set) {
          for (const fn of [...set]) fn();
        }
      } else {
        for (const id of this.threadListeners.keys()) {
          this.threadVersions.set(id, (this.threadVersions.get(id) ?? 0) + 1);
        }
        for (const set of [...this.threadListeners.values()]) {
          for (const fn of [...set]) fn();
        }
      }
    }
    for (const fn of [...this.listeners]) fn();
  }

  /** 最外层 `batch` 退出时的一次性派发：各频道各一次。 */
  private flushNotifications(): void {
    if (!this.pendingGlobalNotify) return;
    const notifyAll = this.pendingAllThreadsNotify;
    const summary = this.pendingSummaryNotify;
    const ids = [...this.pendingThreadNotifies];
    const draftIds = [...this.pendingDraftNotifies];
    this.pendingGlobalNotify = false;
    this.pendingSummaryNotify = false;
    this.pendingAllThreadsNotify = false;
    this.pendingThreadNotifies.clear();
    this.pendingDraftNotifies.clear();

    this.version += 1;
    if (notifyAll) {
      for (const id of this.threadListeners.keys()) {
        this.threadVersions.set(id, (this.threadVersions.get(id) ?? 0) + 1);
      }
      for (const set of [...this.threadListeners.values()]) {
        for (const fn of [...set]) fn();
      }
    } else {
      for (const id of ids) {
        this.threadVersions.set(id, (this.threadVersions.get(id) ?? 0) + 1);
        const set = this.threadListeners.get(id);
        if (set) {
          for (const fn of [...set]) fn();
        }
      }
    }
    if (summary) {
      this.summaryVersion += 1;
      for (const fn of [...this.summaryListeners]) fn();
    }
    for (const id of draftIds) {
      this.draftVersions.set(id, (this.draftVersions.get(id) ?? 0) + 1);
      const set = this.draftListeners.get(id);
      if (set) {
        for (const fn of [...set]) fn();
      }
    }
    for (const fn of [...this.listeners]) fn();
  }

  private create(): ThreadView {
    return {
      session: new Session(),
      status: "idle",
      unread: false,
      lastReadAt: 0,
      lastCompletedAt: 0,
      approval: null,
      awaitingSince: null,
      info: null,
      mode: null,
      reasoningEffort: null,
      persistentMode: false,
      sleeping: null,
      draft: "",
      draftLinks: [],
      compacting: false,
      syncState: "synced",
      delegationWarning: null,
      // 桌面端默认 active（stdio 本地模式恒能 resume）；远端构造时传 "cold"，
      // 避免命中本地缓存（cache_none）的冷会话被误判成已激活而跳过懒激活。
      runtimeState: this.defaultRuntimeState,
      hasOlder: false,
      oldestItemId: null,
      loadingOlder: false,
      olderError: null,
    };
  }

  /** 取（必要时创建）某 thread 的视图。 */
  view(id: string): ThreadView {
    let v = this.views.get(id);
    if (!v) {
      v = this.create();
      this.views.set(id, v);
    }
    return v;
  }

  /** 只读查询，不创建。 */
  peek(id: string): ThreadView | undefined {
    return this.views.get(id);
  }

  current(): ThreadView | null {
    return this.currentId ? this.view(this.currentId) : null;
  }

  /** 切到某 thread 并立即清除其未读（服务端水位由调用方另行上报）。 */
  select(id: string): void {
    const prev = this.currentId;
    this.currentId = id;
    const v = this.view(id);
    // 本地立刻清点，保留「打开即清」的手感；App 随后发 `thread/markRead`
    // 让服务端水位跟上——否则重连后 `seed` 会按旧水位把蓝点算回来。
    const hadUnread = v.unread;
    v.unread = false;
    v.lastReadAt = Math.max(v.lastReadAt, v.lastCompletedAt);
    // 用户点开会话即视为「已经看到」这条中断：客户端侧标记随之清掉。服务端
    // 的 `has_interrupted_turn` 由服务端在读取/续跑时自己清，不在这里动。
    const hadInterrupted = this.clientInterruptedIds.delete(id);
    // 只有真正发生了什么才通知：重复点同一条已读会话不该引发一次重渲染。
    if (prev !== id || hadUnread || hadInterrupted) {
      if (prev !== null && prev !== id) {
        // 两条会话都受影响（旧的失去选中态，新的获得），合并成一次通知。
        this.batch(() => {
          this.emit(prev);
          this.emit(id);
        });
      } else {
        this.emit(id);
      }
    }
  }

  /**
   * 记下「客户端观测到的中断」会话集合（sidecar 退出时由通知路由器调用）。
   *
   * 与服务端 `has_interrupted_turn` 取并集：客户端集合只覆盖本次连接里
   * sidecar 退出时仍处于 `running` / `awaiting_approval` 的会话。只通知真正
   * 新加入的会话（没有新增就不打扰订阅者）；传空数组是 no-op。
   */
  markThreadsInterrupted(threadIds: string[]): void {
    const added: string[] = [];
    for (const id of threadIds) {
      if (this.clientInterruptedIds.has(id)) continue;
      this.clientInterruptedIds.add(id);
      added.push(id);
    }
    if (added.length === 0) return;
    this.batch(() => {
      for (const id of added) this.emit(id);
    });
  }

  /**
   * 清除某会话的客户端侧中断标记。会话不在集合里时是 no-op（不通知）。
   *
   * 调用时机：用户点开会话（`select`）或该会话开始了新一轮（`turn/started`）。
   */
  clearThreadInterrupted(threadId: string): void {
    if (!this.clientInterruptedIds.delete(threadId)) return;
    this.emit(threadId);
  }

  /** 该会话是否被客户端侧标记为「未恢复中断」（不含服务端 `has_interrupted_turn`）。 */
  isClientInterrupted(threadId: string): boolean {
    return this.clientInterruptedIds.has(threadId);
  }

  /** 只读视图：客户端侧中断集合（供宿主并入侧栏 props）。 */
  getClientInterruptedIds(): ReadonlySet<string> {
    return this.clientInterruptedIds;
  }

  /**
   * 清空「当前选中会话」，回到无选中态（草稿态/空首页）。
   *
   * 与 `select(id)` 不同：不创建也不触碰任何视图；与 `reset()` 不同：不清内容。
   * 只有原本存在选中项时才通知订阅者（`null` 下重复调用是 no-op）。
   */
  clearSelection(): void {
    const prev = this.currentId;
    if (prev === null) return;
    this.currentId = null;
    this.emit(prev);
  }

  /** 返回当前 thread 的 id 列表（供侧栏派生状态用）。 */
  ids(): string[] {
    return [...this.views.keys()];
  }

  /**
   * 正文已装进内存（`items.length > 0`）的会话数。
   *
   * 供 `evictIdleTranscripts` 的快速门槛使用：未超过驻留预算时整段扫描与淘汰
   * 选择都可以跳过，避免每次切会话都遍历全部线程（热路径）。
   */
  hydratedCount(): number {
    let n = 0;
    for (const v of this.views.values()) {
      if (v.session.items.length > 0) n += 1;
    }
    return n;
  }

  /**
   * Seeds status, cwd/model and the permission mode from a `thread/listAll`
   * snapshot. **Does not touch session content** — sessions are accumulated from
   * notifications only.
   *
   * The snapshot is a point-in-time read that can be stale: the server writes
   * `turn/completed` *before* it persists the turn and flips the thread back to
   * `idle`, and the app re-lists the moment it sees `turn/completed`. A listing
   * issued inside that window still reports `running`. So the snapshot only
   * *seeds* a status the client has never had one for; once the push stream has
   * written one, the snapshot must not roll it back. A default `idle` from a
   * merely-created view is not "written by the push stream" — `statusSource`
   * records which it is. A snapshot that restores `idle` likewise clears the
   * `sleeping` badge: the sleep-end push may never reach this client while the
   * thread was in an inactive slot.
   *
   * The mode seed is likewise a fill-in-when-missing: a snapshot that does not
   * carry the field (an older server, or a thread it no longer lists) leaves the
   * existing value alone, and can *never* roll a known one back to `null` — that
   * unconditional overwrite was the bug fixed in `8ef49300`. A push
   * (`thread/permissionModeChanged`) and the `thread/resume` / `thread/start`
   * responses stay the higher authority.
   */
  seed(threads: ThreadSummary[]): void {
    if (threads.length === 0) return;
    this.batch(() => {
      for (const t of threads) {
        const v = this.view(t.thread_id);
        const fromSnapshot = this.statusSource.get(t.thread_id) !== "live";
        if (fromSnapshot) {
          v.status = t.status ?? "idle";
          this.statusSource.set(t.thread_id, "snapshot");
          // 快照把状态翻回 `idle` 就是「已经不在睡」的更强证据（与
          // `thread/status/updated(idle)` / `turn/completed` 同一口径）：
          // 后台期间休眠结束的通知不会送到本端，徽章不能靠它才清掉。
          if (v.status === "idle") {
            v.sleeping = null;
          }
        }
        // 权威状态为活跃态（例如重启后自动续跑成功）：快照本身就证明这一轮还活着，
        // 不等 `turn/started`，立刻清掉客户端侧红点与陈旧中断横幅。判定看生效后的
        // `v.status` 且不设 `statusSource` 守卫：live 的 `idle` 不会被旧快照翻成
        // `running`（赋值已守卫），而活跃快照总能清标记。
        if (isActiveStatus(v.status)) {
          this.clientInterruptedIds.delete(t.thread_id);
        }
        if (fromSnapshot || isActiveStatus(v.status)) {
          v.session.syncTurnActiveFromStatus(v.status);
        }
        v.info = { cwd: t.cwd, model: t.model, model_ref: t.model_ref ?? null };
        // 已读/完成水位按 max 合入：快照是**点读**，可能比推送晚到（一次旧的
        // listAll 回来时水位更小），按 max 合入才不会被回滚——与 `statusSource`
        // 护住 live 状态同一个道理。缺字段（旧服务端）按 0 处理。
        //
        // 这一步是「离线期间跑完的回合」唯一的复活路径：那时没人在听推送，
        // 只有落盘的 `last_completed_at` 记得它跑完了。
        this.mergeWatermarks(t.thread_id, t.last_read_at ?? 0, t.last_completed_at ?? 0);
        // 权限模式同样从快照补：只补「未知」，绝不把已确定的值打回 null（`8ef49300`
        // 修的正是后者）。清单里缺该字段（旧服务端/该会话不在快照中）⇒ 保持未知，
        // 交给 resume 回包或 `thread/permissionModeChanged` 推送定案。
        if (t.permission_mode !== undefined) v.mode = t.permission_mode;
        this.emit(t.thread_id);
      }
    });
  }

  /**
   * 把服务端下发的两个水位按 `max` 合入视图，并重算 `unread`。
   *
   * 按 `max` 而非直接赋值：已读/完成都是**单调**的事实（时间只会往前走），
   * 而到达顺序不保证——一次晚到的旧快照、一次重放的推送都不该把「已经读过」
   * 打回未读，也不该让「已经跑完」消失。这也让多处来源（listAll / 推送 /
   * markRead 回包）无需区分优先级，各自合入即收敛。
   *
   * 非当前会话才亮蓝点：用户正看着的那条不该有未读角标，这也与 `select()`
   * 的「打开即清」保持一致。
   */
  private mergeWatermarks(id: string, read: number, completed: number): void {
    const v = this.view(id);
    v.lastReadAt = Math.max(v.lastReadAt, read);
    v.lastCompletedAt = Math.max(v.lastCompletedAt, completed);
    v.unread = id !== this.currentId && v.lastCompletedAt > v.lastReadAt;
  }

  /**
   * 按 `thread_id` 路由一条通知。
   *
   * 返回「是否有可见变化」：调用方据此决定要不要重渲染（见 `Session.apply`）。
   * 只有会话内容本身的变化才算——路由到 `views` 之外的元数据（审批框、状态）
   * 由各自的调用点负责刷新。
   */
  applyNotification(n: Notification): boolean {
    // agent/* notifications belong to a conversation's附属视图 (the subagent
    // rail), not to its transcript; `ui/*` is app chrome (theme, tag-name
    // overrides) handled by App's own notification branch. None is folded into a
    // Session.
    if (
      n.method === "agent/children/updated" ||
      n.method === "agent/trace/event" ||
      // 全局 subagent 运行数：无 thread 归属（`thread_key()` = None），由 App 的
      // 通知分支写入侧栏指示器。掉进下面的 `n.params.thread_id` 兜底分支既过不了
      // 类型收窄（该臂没有 `thread_id`），运行期还会把计数错记到 `undefined` 这个
      // 假会话上。
      n.method === "agent/runningCount/updated" ||
      n.method === "ui/settings/updated" ||
      n.method === "ui/language/updated" ||
      // 标签显示名是宿主级偏好，无 thread 归属（`thread_key()` = None），
      // 由 App 的通知分支处理；这条提前返回同时也让下方的 `n.params.thread_id`
      // 收窄仍然成立（TS 否则会因该臂无 `thread_id` 而报错）。
      n.method === "ui/tagNames/updated" ||
      // `item/toolCall/approvalResolved` 是**无 thread 归属**的广播：Rust 侧的载荷
      // 只有 `perm_id` / `by` / `decision`（`protocol.rs` 的
      // `ToolCallApprovalResolved`）。若任其落到下面的 `n.params.thread_id`，类型上
      // 会失败，运行期则会把这条广播错记到当前 thread。它不属于任何 transcript，
      // 显式忽略。
      n.method === "item/toolCall/approvalResolved"
    ) {
      return false;
    }
    if (n.method === "thread/status/updated") {
      const v = this.view(n.params.thread_id);
      v.status = n.params.status;
      v.session.syncTurnActiveFromStatus(v.status);
      this.statusSource.set(n.params.thread_id, "live");
      // 与 `seed()` 同一口径：权威状态为活跃态即清掉客户端侧中断红点
      // （`syncTurnActiveFromStatus` 已同时清掉陈旧的重启中断横幅）。
      if (isActiveStatus(n.params.status)) {
        this.clientInterruptedIds.delete(n.params.thread_id);
      }
      // 状态推送是比「某条 turn/completed 有没有到」更强的证据：服务端说这条
      // thread 已经不在跑了，那本地的 Stop 就是过期的。
      if (n.params.status === "idle") {
        // 会话空闲则不可能还在休眠：睡着的回合随 idle 结束一起收尾。
        v.sleeping = null;
      }
      // 离开 awaiting_approval（决定 / 超时 / 中断）即清掉可能残留的审批框，
      // 否则超时后前端会留下一个点不掉的模态。
      if (n.params.status !== "awaiting_approval") {
        v.approval = null;
        v.awaitingSince = null;
      }
      this.emit(n.params.thread_id);
      return true;
    }
    if (n.method === "thread/delegationStatus/updated") {
      const v = this.view(n.params.thread_id);
      // 每次通知都覆盖，包括 `ready: true` 的清除：粘住旧警告会让用户看着
      // 一条已经消失的问题。
      v.delegationWarning = delegationWarningFor(n.params.ready, n.params.failure ?? null);
      this.emit(n.params.thread_id);
      return true;
    }
    if (n.method === "thread/modelChanged") {
      // 跨客户端同步通道：另一个客户端（如手机）改了某会话的生效模型，服务端广播
      // 到这里。只更新 `model`——通知带的是解析后的**生效模型**，不含引用名；引用
      // （`model_ref`）由本客户端的下拉写入成功后自行落笔，这里不能替它猜。
      const v = this.view(n.params.thread_id);
      if (v.info) v.info = { ...v.info, model: n.params.model };
      this.emit(n.params.thread_id);
      return true;
    }
    if (n.method === "thread/reasoningEffortChanged") {
      // 跨客户端同步通道：另一个客户端切了该会话的 effort，服务端广播到这里。
      // `null`（或缺失）= 已清除覆盖，回落条目默认——按「无覆盖」记录，别当作
      // 「未设置」：控件要显示的是本会话可能正跑着的条目默认档。
      this.view(n.params.thread_id).reasoningEffort = n.params.effort ?? null;
      this.emit(n.params.thread_id);
      return true;
    }
    if (n.method === "thread/readStateChanged") {
      // 跨端同步通道：另一个客户端（如手机）点开了这个会话，服务端推进已读
      // 水位后广播到这里。**这就是「手机读过、桌面蓝点同时消失」的唯一入口。**
      // 两个值一起按 max 合入——即便本次只推了已读，完成时间也可能是别的端
      // 后来才看到的，合并后重算才不会漏掉「读完又跑完一轮」的情形。
      this.mergeWatermarks(
        n.params.thread_id,
        n.params.last_read_at,
        n.params.last_completed_at,
      );
      this.emit(n.params.thread_id);
      return true;
    }
    if (n.method === "thread/permissionModeChanged") {
      // 跨客户端同步通道：另一个客户端（如桌面）切换了该会话的权限模式，服务端
      // 广播到这里（列表层恒推）。`mode` 是服务端权威值，直接采纳——修复前没有
      // 这条通道，手机上的 chip 只能靠打开会话那一刻的 listAll 快照，桌面之后改
      // 的 YOLO 就永远同步不过来。
      this.view(n.params.thread_id).mode = n.params.mode;
      this.emit(n.params.thread_id);
      return true;
    }
    if (n.method === "thread/persistentModeChanged") {
      // 长跑持久模式的会话态（`thread/setPersistentMode` 或总开关关闭时的自动
      // 退场都会广播）。关闭时连休眠显示一起清掉——没开持久模式就不可能还在睡。
      const v = this.view(n.params.threadId);
      v.persistentMode = n.params.enabled;
      if (!n.params.enabled) v.sleeping = null;
      this.emit(n.params.threadId);
      return true;
    }
    if (n.method === "turn/sleepStarted") {
      // `sleep` 工具进入定时休眠：记下目标时长与原因（可缺省）供状态栏徽章展示。
      // `startedAt` 取本地到达时刻，只用于 tooltip 文案。
      const v = this.view(n.params.threadId);
      const sleeping: ThreadView["sleeping"] = {
        seconds: n.params.seconds,
        startedAt: Date.now(),
      };
      if (n.params.reason !== undefined) sleeping.reason = n.params.reason;
      v.sleeping = sleeping;
      this.emit(n.params.threadId);
      return true;
    }
    if (n.method === "turn/sleepEnded") {
      // 休眠结束（时长到 / 被用户插话唤醒 / 回合中断）。
      this.view(n.params.threadId).sleeping = null;
      this.emit(n.params.threadId);
      return true;
    }
    if (n.method === "model/capabilitiesChanged") {
      // 机器级清单属性，不属于任何 thread（App 另有一条总线把它分发给模型相关
      // 组件）。在这里必须显式吞掉：下面那行按 `n.params.thread_id` 取会话，
      // 该变体没有这个字段，落进兜底分支会往 `undefined` 这个假会话里写正文。
      return false;
    }
    if (n.method === "thread/groupsChanged") {
      // 目录级通知：它改的是侧栏的组表，不属于任何会话正文。App 另有分支
      // 重拉 `thread/listAll`，这里只负责别把它漏到下面的兜底分支里。
      return false;
    }
    if (n.method === "thread/listChanged") {
      // 列表**结构**变更（删除/分叉/置顶/重排/工作区增删）：它同样不带
      // thread_id，属于整份列表。App/router 收到后会重拉 `thread/listAll`；
      // 这里只需挡住它，别让它落进下面那个按 `n.params.thread_id` 取会话的
      // 兜底分支——那等于往 `undefined` 这个假会话里写正文。
      return false;
    }
    if (n.method === "error") {
      // 无 thread 归属的全局错误归当前 thread。
      const changed = this.current()?.session.apply(n) ?? false;
      if (changed) this.emit(this.currentId ?? undefined);
      return changed;
    }
    if (
      n.method === "side/itemUpdated" ||
      n.method === "side/turnCompleted" ||
      n.method === "side/closed"
    ) {
      // 旁支通知**定向**发给 owner 连接，没有 `thread_id`。路由层已经把它们
      // 交给 `useSideSession` 并提前 return，这里再显式吞掉一次：掉进下面的
      // 兜底分支会去读一个不存在的字段,把正文写进 `undefined` 这个假会话。
      return false;
    }
    if (n.method === "settings/changed") {
      // 全局设置通知，没有 `thread_id`：它由 `runtimeSettingsBus` 按 client 身份
      // 单独路由，绝不能掉进下面的兜底分支去读一个不存在的字段。
      return false;
    }
    const id = n.params.thread_id;
    const v = this.view(id);
    const visible = v.session.apply(n);
    let changed = visible;
    if (n.method === "turn/started") {
      // `turn/started` is a live push: it is at least as authoritative as
      // `thread/status/updated` for "a turn is running". Record it as a live
      // status source so a `thread/listAll` snapshot issued around the same
      // moment (still reporting `idle`) cannot roll the Stop button away.
      v.status = "running";
      this.statusSource.set(id, "live");
      changed = true;
    }
    if (n.method === "thread/started") {
      v.info = { cwd: n.params.cwd, model: n.params.model, model_ref: n.params.model_ref ?? null };
      // 新会话开启即不可能是「上次中断未恢复」。
      this.clientInterruptedIds.delete(id);
      changed = true;
    }
    if (n.method === "turn/started") {
      // 新一轮开始：上一轮的「意外中断」提示已被这次运行取代。客户端侧标记
      // 一并清掉（服务端 `has_interrupted_turn` 由服务端落盘时自己清）。
      if (this.clientInterruptedIds.delete(id)) changed = true;
    }
    if (n.method === "turn/completed") {
      // A matching completion ends the turn (Session already guarded stale
      // completions for an older turn: `turnActive` stays true in that case).
      // Mark idle as a live status so a late `running` snapshot cannot revive
      // a stale Stop button.
      if (!v.session.turnActive) {
        v.status = "idle";
        this.statusSource.set(id, "live");
      }
      // 崩溃回放标记（`turn_id === "crashed"`）不是一轮「跑完了」的回合：
      // 仅用于收敛运行态与展示重启中断横幅，绝不推进未读水位。
      if (n.params.turn_id !== "crashed") {
        // 广播发生在服务端落盘**之前**，随后的 `thread/listAll` 可能还读到旧的
        // `last_completed_at`。故通知自带 `completed_at`（旧服务端没有：退回本地
        // 时钟），按 max 合入即可收敛，不必另造一套「哪个来源更权威」的机制。
        const completedAt = n.params.completed_at ?? Date.now();
        v.lastCompletedAt = Math.max(v.lastCompletedAt, completedAt);
        // 用户正看着的那个会话不算未读；后台跑完的才算。
        v.unread = id !== this.currentId && v.lastCompletedAt > v.lastReadAt;
      }
      // 回合结束就不该再显示休眠徽章（sleep 结束的 `turn/sleepEnded` 可能被
      // 丢弃/晚到，回合边界是更强的「已经不在睡」的证据）。
      v.sleeping = null;
      this.emit(id);
      return true;
    }
    if (changed) {
      // Content deltas only touch the per-thread content channel; they must not
      // wake the summary channel (and thus App's list/badge subscribers).
      const scope =
        n.method === "item/delta" || n.method === "thread/reasoningDelta"
          ? "content"
          : "summary";
      this.emit(id, scope);
    }
    return changed;
  }

  /**
   * 对账状态（`syncing` / `synced` / `failed`）与失败原因。
   *
   * 两笔一起写：`syncError` 的契约是「只在 `failed` 时被读取」，分开写会留下
   * 「状态已恢复正常、错误文案还挂着」的中间态。`error` 省略表示「保持现状」，
   * 显式传 `null` 才是「清空」。
   */
  setSyncState(id: string, state: ThreadView["syncState"], error?: string | null): void {
    const v = this.view(id);
    v.syncState = state;
    if (error !== undefined) v.syncError = error;
    this.emit(id);
  }

  /** 运行环境激活状态；`activationError` 省略表示保持现状。 */
  setRuntimeState(
    id: string,
    state: RuntimeState,
    activationError?: string | null,
    activationErrorKind?: ActivationErrorKind | null,
  ): void {
    const v = this.view(id);
    v.runtimeState = state;
    if (activationError !== undefined) {
      v.activationError = activationError;
      if (activationErrorKind !== undefined) {
        v.activationErrorKind = activationErrorKind;
      } else if (activationError === null) {
        v.activationErrorKind = null;
      }
    } else if (activationErrorKind !== undefined) {
      v.activationErrorKind = activationErrorKind;
    }
    this.emit(id);
  }

  /** `/compact` 在途标志。值没变就不通知——它是长任务的守卫位，重写不携带新信息。 */
  setCompacting(id: string, compacting: boolean): void {
    const v = this.view(id);
    if (v.compacting === compacting) return;
    v.compacting = compacting;
    this.emit(id);
  }

  /** 会话身份（cwd / model / model_ref）。 */
  setInfo(id: string, info: ThreadView["info"]): void {
    this.view(id).info = info;
    this.emit(id);
  }

  /** 服务端权威权限模式。值没变就不通知。 */
  setMode(id: string, mode: ThreadMode | null): void {
    const v = this.view(id);
    if (v.mode === mode) return;
    v.mode = mode;
    this.emit(id);
  }

  /** 本会话的 reasoning effort（见 `ThreadView.reasoningEffort` 的语义）。 */
  setReasoningEffort(id: string, effort: string | null): void {
    const v = this.view(id);
    if (v.reasoningEffort === effort) return;
    v.reasoningEffort = effort;
    this.emit(id);
  }

  /** 「本会话不能派活」的原因。 */
  setDelegationWarning(id: string, warning: DelegationWarning | null): void {
    this.view(id).delegationWarning = warning;
    this.emit(id);
  }

  /** 会话运行状态徽标。 */
  setStatus(id: string, status: ThreadStatus): void {
    const v = this.view(id);
    v.status = status;
    v.session.syncTurnActiveFromStatus(status);
    this.emit(id);
  }

  /** 向上翻页失败的原因；`null` 表示清除。 */
  setOlderError(id: string, error: string | null): void {
    this.view(id).olderError = error;
    this.emit(id);
  }

  /**
   * 往某会话的 `Session` 上写一条错误（`null` 清除）。
   *
   * 供 `setCurrentError` 使用：它原先直接裸写 `session.lastError`，靠 App 的
   * `force` 才被看见；现在写入即通知该会话的订阅者。
   */
  setSessionError(id: string, msg: string | null): void {
    const v = this.view(id);
    v.session.lastError = msg;
    // 写新错误或清除提示时一并清掉「意外中断原因」：否则横幅关掉后仍会按
    // lastInterruptedReason 重新渲染本地化警告，看起来像关不掉；而后续的
    // 普通业务错误也不该继续沿用旧的 crashed / sidecar_exited 文案。
    v.session.lastInterruptedReason = null;
    this.emit(id);
  }

  /**
   * 遍历全部会话，按 `clearFn` 清理连接类错误；有实际清理才通知一次。
   *
   * 返回「是否清掉了至少一条」。走 `batch`：断线重连时通常一次清掉多条，
   * 订阅者只该被惊动一次。
   */
  clearConnectionErrors(clearFn: (session: Session) => boolean): boolean {
    let cleared = false;
    this.batch(() => {
      for (const [id, v] of this.views) {
        if (clearFn(v.session)) {
          cleared = true;
          this.emit(id);
        }
      }
    });
    return cleared;
  }

  /**
   * 组合写入的统一入口：把 `fn` 里的多处字段改动当一次变更通知。
   *
   * `fn` 返回 `false` 表示「其实什么都没变」，此时不通知。返回 `void` 或 `true`
   * 都视为已变更——绝大多数调用点不需要显式 `return true`。
   */
  mutateThread(id: string, fn: (view: ThreadView) => boolean | void): void {
    const res = fn(this.view(id));
    if (res !== false) this.emit(id);
  }

  /** `Session` 写操作（`apply` / `reset` / `clearTurn` / `prependOlder` …）的统一入口。 */
  mutateSession(id: string, fn: (session: Session) => boolean | void): void {
    const res = fn(this.view(id).session);
    if (res !== false) this.emit(id);
  }

  setApproval(r: ApprovalRequest): void {
    const v = this.view(r.params.thread_id);
    v.approval = r;
    // 同一请求重复推送不重置计时：否则岛上的排序会在每次重推时跳动。
    if (v.awaitingSince === null) v.awaitingSince = Date.now();
    this.emit(r.params.thread_id);
  }

  /**
   * 记下某 thread 输入框里未发送的草稿。
   *
   * 每次击键都写：这是「切走时草稿留在原处」的唯一真相来源，而不是在切走那一刻
   * 去猜上一屏的文本（此刻输入框已换成新 thread 的 value）。写入即通知该会话的
   * 订阅者；文本框本身由视图的 `draft` 驱动，值没变就不必打扰任何人。
   */
  setDraft(id: string, draft: string): void {
    const v = this.view(id);
    // 文本变了但链接是相对旧文本的偏移：用 reconcile 自动平移/清洗，保证
    // 所有只改文本的调用点（拖放插路径、清空草稿、slash 命令）也保持偏移一致。
    const nextLinks =
      draft === "" ? [] : reconcileLinksAfterTextChange(v.draft, draft, v.draftLinks);
    if (v.draft === draft && sameDraftLinks(v.draftLinks, nextLinks)) return;
    v.draft = draft;
    v.draftLinks = nextLinks;
    this.emit(id, "draft");
  }

  /**
   * 同时写入草稿文本与行内链接（`MessageInput` 的权威状态，链接已按文本算好）。
   *
   * `links` 是相对 `draft` 的 UTF-16 区间，这里只做不变量校验/清洗（越界、标签
   * 不再匹配的链接丢弃）并去重；当 `draft` 为空时强制清空链接。值没有任何变化
   * 时不通知订阅者。
   */
  setDraftState(id: string, draft: string, links: DraftInlineLink[]): void {
    const v = this.view(id);
    const nextLinks =
      draft === "" ? [] : reconcileLinksAfterTextChange(draft, draft, links);
    if (v.draft === draft && sameDraftLinks(v.draftLinks, nextLinks)) return;
    v.draft = draft;
    v.draftLinks = nextLinks;
    this.emit(id, "draft");
  }

  clearApproval(threadId: string): void {
    const v = this.views.get(threadId);
    if (!v) return;
    // 已经空着就没有变化可通知：这个方法是「清空待审批」，不是「刷新」。
    if (v.approval === null && v.awaitingSince === null) return;
    v.approval = null;
    v.awaitingSince = null;
    this.emit(threadId);
  }

  /**
   * 重置某会话的向上翻页窗口：世代变化、`/clear`、`compact`、`anchorMissing`
   * 之后调用（spec §3.1「重置规则」统一收口在这里，避免每个调用点各写一遍
   * 而漏掉某一项）。
   *
   * **不动会话内容**——重置的是游标与加载态，不是用户正在读的消息。也不创建
   * 视图：对一个不存在的会话「重置分页」没有任何意义，凭空建一个反而会让它
   * 出现在 `ids()` 里。
   */
  resetPagination(id: string): void {
    const v = this.views.get(id);
    if (!v) return;
    v.hasOlder = false;
    v.oldestItemId = null;
    v.loadingOlder = false;
    v.olderError = null;
    this.emit(id);
  }

  /**
   * 把所有会话的 `runtimeState` 统一置成给定值。
   *
   * 唯一的生产用途是断线重连：新建 client 后服务端内存里的 `state.threads` 可能
   * 已经随旧进程消失，任何「我以为它已激活」的记忆都不可信，故远端一律保守
   * 回到 `"cold"`，下次操作再按需轻量激活。桌面端传 `"active"`。
   *
   * **不动分页态与内容**：那两者描述的是本地已经拿到的历史，与运行环境是两回事。
   *
   * 同时清掉 `activationError`：它是旧连接上一次激活失败的记录，留着会让新连接上
   * 的后台静默预热被永久短路（预热只对无失败记录的冷态会话发起），故随重置一并清空。
   */
  resetAllRuntimeStates(state: RuntimeState): void {
    // 只为真有变化的会话发通知：本来就在目标态且没有失败记录的会话不产生
    // 任何变更，不该惊动它的订阅者。`batch` 把整批合并成一次通知。
    this.batch(() => {
      for (const [id, v] of this.views) {
        if (
          v.runtimeState === state &&
          v.activationError === null &&
          v.activationErrorKind == null
        ) {
          continue;
        }
        v.runtimeState = state;
        v.activationError = null;
        v.activationErrorKind = null;
        this.emit(id);
      }
    });
  }

  /** 待确认、且不是当前查看的 thread（供全局横幅）。 */
  pendingApprovalsElsewhere(): ApprovalRequest[] {
    const out: ApprovalRequest[] = [];
    for (const [id, v] of this.views) {
      if (v.approval && id !== this.currentId) out.push(v.approval);
    }
    return out;
  }

  /** 删除某 thread 的全部客户端状态。 */
  drop(id: string): void {
    this.views.delete(id);
    this.statusSource.delete(id);
    this.clientInterruptedIds.delete(id);
    if (this.currentId === id) this.currentId = null;
    // 版本号只在还有订阅者时才有意义：没有订阅者就一并清掉，避免为已删除的
    // 会话永久留一条计数；有订阅者时保留（版本必须单调，否则订阅方会看到
    // 版本倒退而不重渲染）。
    if (!this.threadListeners.has(id)) this.threadVersions.delete(id);
    if (!this.draftListeners.has(id)) this.draftVersions.delete(id);
    this.emit(id);
  }

  /**
   * 清空全部会话视图，回到刚构造的状态。
   *
   * 重配到另一台电脑时用：`sess`/`proc` 持有的是**这个实例**的引用
   * （`store` 在 `App.tsx` 被解构成常量后传下去），换实例不会让它们换，
   * 只能就地清。`statusSource` 必须一起清——留着的 `"live"` 标记会让下一份
   * `listAll` 的快照被忽略，新机器的会话被当成「仍在跑，别 resume」。
   */
  reset(): void {
    this.views.clear();
    this.statusSource.clear();
    this.clientInterruptedIds.clear();
    this.currentId = null;
    this.emit();
  }

  /**
   * 作废所有「来自推送」的运行状态与待处理审批：宿主进程已死，其推送不再成立。
   *
   * 侧车退出后新进程对任何会话都不再持有内存 agent（全部退化为冷会话）。
   * `statusSource` 却会活过这次重连：`seed()` 不覆盖 `"live"` 的值，于是一条
   * 崩溃前正在跑、`listAll` 现在已报 `idle` 的会话会**一直停在 `running`**。
   * 后果不只是状态徽标骗人——它会让 `selectThread` 误以为该会话仍活着而跳过
   * `thread/resume`（本 card 正是为此不再打断运行中的会话），于是新进程里
   * 那个 agent 永远不会被重建，随后的发送撞上 `-32011 unknown thread` 且无法
   * 自愈（`sendMethodMismatchCode` 只认 `-32013/-32012`）。
   *
   * 清 `statusSource` 而非直接改 `status`：清除后 `seed()` 会按下一份
   * `listAll` 快照重新落值，真实仍活着的会话也会随之从 `running` 复位——因为
   * 新进程会把它们真正重建（resume 或首次发送），此后推送再把状态标回 `"live"`。
   *
   * `approval` / `awaitingSince` 同样必须一起清，理由与上面**完全一致**，而且
   * 比状态更严重：审批请求是一次性的反向**阻塞**推送（`turn_driver` 发完即停等
   * 用户决定，客户端断开就作废本轮），主进程重启后没有任何 `thread/resume` /
   * `listAll` / `subscribe` 会重放它。留着这条，岛会永久显示一条 `⏸ … 待审批`；
   * 而 `IslandSnapshot::contains()` 认它，所以点击能跳转，跳进去却没有审批框。
   * 新进程对那条会话又没有内存 agent，不会再有状态帧把它带离
   * `awaiting_approval`，于是用户只能靠拨开关或重启 App 才能摆脱它。
   *
   * 遍历全部 view：崩溃重启让**所有**会话的审批一起失效，与当前选中哪一个无关。
   */
  forgetPushStatuses(): void {
    this.statusSource.clear();
    for (const v of this.views.values()) {
      v.approval = null;
      v.awaitingSince = null;
    }
    this.emit();
  }
}
