import {
  NO_SUBAGENTS,
  type Attachment,
  type InlineLink,
  type Item,
  type Notification,
  type RetryCause,
  type SubagentTotals,
  type TextQuote,
  type ThreadContextStatus,
  type ThreadStatus,
  type TurnStatus,
  type TurnTiming,
  type Usage,
  type UsageTotals,
} from "./protocol";
import type { UsageReport } from "./usageCommand";

export type { TurnTiming } from "./protocol";

/**
 * `Notification` 的 `turn/retry` 载荷里 `cause` 的类型是 `string`——那就是线形状
 * （`protocol.rs` 发的是普通 `String`，值为 `"idle_stall"` 等）。但 `retrying.cause`
 * 是前端自己的窄联合 `RetryCause`，而 `ChatView` 的 `RETRY_CAUSE_LABELS` 要拿它查表。
 *
 * 所以在这个赋值边界上做一次**真实的**检查（而不是 `as RetryCause` 那种只让编译器
 * 闭眼的断言）：认得的原因原样透传；认不得的（服务端将来新增原因、前端还没跟上）
 * 归到 `network_error`，其文案「Provider unreachable」对任何非特定的重试都成立。
 * 这样最坏情况是文案退化，而不是 `RETRY_CAUSE_LABELS[undefined]` 静默渲染成空标签。
 */
const RETRY_CAUSES: readonly RetryCause[] = [
  "idle_stall",
  "request_timeout",
  "rate_limited",
  "server_error",
  "network_error",
];

function toRetryCause(cause: string): RetryCause {
  return RETRY_CAUSES.includes(cause as RetryCause) ? (cause as RetryCause) : "network_error";
}

let localSeq = 0;
const nextLocalId = () => `local-${++localSeq}`;

/**
 * A slash-command output line. Not part of the wire protocol: the app-server
 * knows nothing about it. It mirrors the TUI's `HistoryCell::Separator`, which
 * is how the TUI renders command output without pretending the agent said it.
 */
export interface NoticeItem {
  type: "notice";
  id: string;
  text: string;
  /**
   * 服务端 `thread/notice`（通道回退 / effort 降级）的级别，用来给 Warn 变体换色调。
   * 本地 `/命令` 提示没有级别（缺省），渲染成既有的中性胶囊。**PascalCase**：照抄
   * 线形状（core 的 `NoticeLevel` 无 `rename_all`）。
   */
  level?: "Info" | "Warn";
  /**
   * 结构化载荷：`ChatView` 按 `kind` 分派渲染成对应卡片，缺省即普通文本 notice。
   *
   * 判别联合而不是两个并列的可选字段（`config?` + `help?`）：一张卡片只有一种
   * 载荷，并列字段会允许「两个都填」这种无意义状态。
   */
  body?: NoticeBody;
}

/**
 * 一次成功压缩前后的量化对比。四个字段都来自服务端 `thread/compact` 响应的
 * 增量统计；服务端不返回时调用方传 `undefined`（见 `CompactNoticeBody`）。
 */
export interface CompactStats {
  beforeMessages: number;
  afterMessages: number;
  beforeTokens: number;
  afterTokens: number;
}

/**
 * `/compact` 卡片的四态载荷。同一张卡从 `running` 就地演进到某个终态
 * （`Session.updateNoticeBody`），所以四种形态共享 `kind: "compact"` 与
 * `startedAt`，终态再补 `finishedAt`。
 *
 * `compacted` 的 `stats` 可选：老服务端不返回统计字段，卡片降级为不带量化数字的
 * 完成态（设计 §5.2 的「已完成历史摘要整理」）。
 */
export type CompactNoticeBody =
  | { kind: "compact"; phase: "running"; startedAt: number }
  | {
      kind: "compact";
      phase: "compacted";
      startedAt: number;
      finishedAt: number;
      stats?: CompactStats;
    }
  | { kind: "compact"; phase: "not_reduced"; startedAt: number; finishedAt: number }
  | {
      kind: "compact";
      phase: "failed";
      startedAt: number;
      finishedAt: number;
      error: string;
    };

/**
 * notice 携带的卡片载荷。
 *
 * - `config`：`/config` 的 `config/read` 原始结果（或读取错误）。
 * - `help`：`/help` 的目录/详情；`error` 非空时先显示错误行（未知目标、未知命令）。
 * - `usage`：`/usage` 的用量报告。数据由 `buildUsageReport` 算好，卡片只摆版。
 * - `compact`：`/compact` 的四态进度卡（`CompactNoticeBody`）。
 */
export type NoticeBody =
  | { kind: "config"; data: Record<string, unknown> | null; error: string | null }
  | { kind: "help"; target: string | null; error: string | null }
  | { kind: "usage"; report: UsageReport }
  | { kind: "context"; data: ThreadContextStatus | null; error: string | null }
  | CompactNoticeBody;

/**
 * notice 里哪些 kind 渲染成**卡片**（正文不是 `text`）。
 *
 * 存在理由：`ChatView` 按这张表分派卡片，`itemText` 据此决定该 notice 能否被搜索。
 * 两处若各写一份判据，将来加第 4 种 kind 时渲染层会落到"文本胶囊"分支画出
 * `item.text`，而搜索层仍返回空串——**看得见、搜不到**，且类型系统不报错。
 *
 * 所以这里用 `Record<NoticeBody["kind"], true>` 而不是数组：漏写新 kind 会编译失败。
 */
const CARD_KINDS: Record<NoticeBody["kind"], true> = {
  config: true,
  help: true,
  usage: true,
  context: true,
  compact: true,
};

/** 该 notice 是否渲染成卡片（正文不是 `text`，因此不可搜索）。 */
export function noticeRendersAsCard(notice: NoticeItem): boolean {
  return notice.body !== undefined && CARD_KINDS[notice.body.kind];
}

/**
 * 一段累积的思维链（CoT）。**本地展示条目，不是 wire `Item`**：服务端在实时期间
 * 只以 `thread/reasoningDelta` 流式推送，好让前端保留流式手感；一旦块级
 * `item/thinking`（服务端权威条目）到达，本块即被**就地接管**（见 `apply`）。
 * 回放期则直接由 `Item::Thinking` 驱动，本类型不出场。它同样绝不回灌进后续轮次。
 *
 * 连续 delta 合并进**同一个**块——与 TUI 的单 `HistoryCell::Reasoning` 同一契约，
 * 否则一个 token 一个块会把转录刷屏。
 */
export interface ReasoningItem {
  type: "reasoning";
  id: string;
  text: string;
}

/**
 * Accumulates the client-side view of one app-server thread.
 *
 * `apply` folds each incoming notification into `items` / turn / usage state.
 * Items are keyed by their protocol `id`, so `item/completed` replaces the
 * placeholder created by `item/started`, and `item/delta` appends streamed
 * agent text to the existing item in place.
 */
export class Session {
  /**
   * 服务端未能消费、已回推的追加消息 id。空数组表示没有待恢复的文本。
   *
   * 只存 id：文本仍留在服务端的请求记录与本地输入框草稿里，回推的语义是
   * "这次追加没生效，请把它还给用户"。渲染层据此提示用户重新提交。
   */
  returnedInterjections: string[] = [];
  items: (Item | NoticeItem | ReasoningItem)[] = [];
  turnActive = false;
  /**
   * 当前进行中回合的服务端 id（`turn/started.turn_id`），没有进行中回合时为
   * `null`。`TurnProcessFold` 分组时用它把本地乐观用户气泡绑定到活跃回合
   * （见 `turnProcessGroup.ts` 的 `activeTurnId`）。
   */
  activeTurnId: string | null = null;
  /**
   * 按 `turn_id` 索引的每回合耗时表（实时通知与 `thread/readItems` 历史快照
   * 汇合于此）。
   *
   * **写时复制**：每次写入换一个新 `Map`。`ThreadStore` 只靠 `emit()` 让
   * React 重渲染，而组件侧对耗时表做 `useMemo`/`memo` 依赖时比较的是引用；
   * 原地 `set` 会让同一引用看起来"没变"，折叠栏的耗时就不会刷新。每回合
   * 最多写两次（started / completed），拷贝开销可忽略。
   *
   * 属于**转录层**内存：`reset()` 与 `evictTranscript()` 都清空（spec §3.3）。
   */
  turnTimings: Map<string, TurnTiming> = new Map();
  lastStatus: TurnStatus | null = null;
  lastError: string | null = null;
  /**
   * 非用户主动中断的原因；`null` 表示最近一次回合结束不是「意外中断」，或尚未发生。
   *
   * 纯状态模块不耦合 i18n：这里只记原因码，`MainLayout` 把原因码映射成对应语言的
   * 警告文案（`chat.interrupted.serverRestarted` / `chat.interrupted.sidecarExited`），
   * 因此服务端原始错误串不会直接展示给用户。
   *
   * - `"crashed"`：`turn/completed` 的 `turn_id === "crashed"`（app-server 重启前
   *   未完成的回合在 resume 时回放）；
   * - `"sidecar_exited"`：桌面端检测到 sidecar 进程意外退出时由通知路由器写入。
   */
  lastInterruptedReason: "crashed" | "sidecar_exited" | null = null;
  usage: Usage | null = null;

  /**
   * 会话累计用量（服务端算好的 `total_*`）。
   *
   * 与 `usage` 是两套数：`usage` 是「最后一次 provider 调用」的快照，用来算上下文
   * 占用；这里是该 thread 所有调用之和，才是 `/usage` 与状态栏要展示的东西。
   * 老服务端不回传时为 `null`，界面回退到快照。
   */
  usageTotals: UsageTotals | null = null;

  /**
   * 本会话所有 subagent 的累计用量，与 `usageTotals` 分开存。
   *
   * 初值是全零而不是 `null`：服务端恒发具体数字（没有 subagent 就是 0），
   * 所以客户端不需要「缺失」这一种额外状态。`> 0` 才是「有没有 subagent」的判据。
   */
  subagentTotals: SubagentTotals = NO_SUBAGENTS;
  /**
   * 是否已经收到过 live `thread/tokenUsage/updated` 里的 subagent 数字。
   *
   * 只读路径（`thread/readItems`）捎带的汇总只是「服务端此刻的副本」，可能比
   * 实时推送旧；一旦有 live 值，就不允许再被它覆盖。
   */
  private hasLiveSubagentTotals = false;
  retrying: { attempt: number; max: number; cause: RetryCause } | null = null;

  /**
   * 仍处于「流式累积」中的那个推理块，或 `null`（没有打开的块）。
   *
   * 连续 delta 合并进它；一旦有任何**服务端项**落到它之后（本轮开项的 agentMessage、
   * 下一轮的 userMessage、工具卡……），运行即被打断——见 {@link breakReasoningRun}。
   * 不能用「数组末尾是不是推理块」来判断：服务端项经
   * {@link insertAfterLastServerItem} 插在最后一个服务端项之后，会把推理块甩到
   * 它自己的答案后面。
   */
  private openReasoning: ReasoningItem | null = null;

  /**
   * 当前 step 中曾打开并接收过 `thread/reasoningDelta`、随后被 `agentMessage` 或
   * `toolCall` 打断但尚未被服务端 `thinking` 项接管的本地推理块。
   *
   * 上游（如 Responses 网关）晚发 `ThinkingBlock` 时，用它就地认领该本地块，
   * 避免「回复前一个本地块 + 回复后一个服务端块」的重复与乱序。
   */
  private unclaimedReasoning: ReasoningItem | null = null;

  /** 当前仍在流式接收 `thread/reasoningDelta` 的思考块 id；无进行中思考时为 `null`。 */
  get activeReasoningId(): string | null {
    return this.openReasoning?.id ?? null;
  }

  /**
   * 服务端 item 流里最新的、带服务端 id 的 item id（本地生成的用户气泡/通知
   * 不计入）。它同时是"续读游标"：远程客户端从冷会话返回时，用 `thread/readItems`
   * 带 `afterItemId` 只补齐这之后的内容。`null` 表示还没有任何服务端 item。
   */
  lastServerItemId: string | null = null;

  /**
   * Bumped only when the **structure** of `items` changes: a slot is replaced,
   * an item is inserted or removed, a reasoning block is taken over. A pure
   * text append (`item.text += delta`) does NOT bump it.
   *
   * `ChatView` uses this as the reset key for its frozen history prefix. It is
   * deliberately a counter and not a snapshot: the prefix only needs to know
   * "did anything above me move?", which is exactly what this answers.
   */
  structuralVersion = 0;

  /**
   * Bumped whenever **visible text** grows in place: a streamed `item/delta`
   * appended to an agent message, or reasoning text appended to the open CoT
   * block. A structural change does NOT move it (that is `structuralVersion`'s
   * job) and this counter deliberately does not rebuild the frozen prefix.
   *
   * Why it exists at all: `ChatView` has to know "something the user can see got
   * longer" in order to follow the bottom. It used to derive that from *the tail
   * item's text*, which silently stops working the moment the still-streaming
   * reply is no longer the tail — the server inserts a CoT block or a tool card
   * after it (`translate.rs`, the `ThinkingBlock` / `ToolCall` arms), and the
   * derived signal freezes at `""`. The viewport then stopped following, so the
   * answer kept growing *below* the visible area while the transcript itself was
   * fine: leaving and re-entering the thread appeared to "fix" it because a
   * remount scrolls to the bottom unconditionally.
   *
   * Keep it separate from `structuralVersion`: that one is the frozen prefix's
   * reset key, and bumping it on every delta would rebuild the prefix of a long
   * transcript on every chunk (see the perf design in
   * `docs/project-management/desktop.md`).
   */
  textVersion = 0;

  /**
   * The server's content generation for this thread, as last learned from
   * `syncPlan` / `ThreadSummary`. `null` means we have not learned one yet
   * (first sighting this session) — which must NOT be treated as "matches"
   * (spec §4.3): a missing version degrades to the conservative full resume.
   */
  contentEpoch: number | null = null;

  /**
   * True once a full replay was triggered by a generation change. Guards
   * `prefillFromCache`: an async cache read that resolves *after*
   * `adoptEpoch` wiped the transcript would otherwise see `items.length === 0`
   * and inject the very stale content we just judged invalid (spec §6.4).
   */
  epochInvalidated = false;

  /**
   * Server item ids seen while a full replay is in flight, or `null` when no
   * replay is being collected. `dropStale` uses the completed set to tell a
   * cached item the server still has from one it no longer has.
   */
  private replayIds: Set<string> | null = null;

  /**
   * Server ids in the order the replay delivered them, or `null` outside a
   * replay. A desktop snapshot may hold only the tail (`[C, D]`) while a full
   * replay resends everything (`[A, B, C, D]`). Upserting would append the new
   * head behind the cached tail (`[C, D, A, B]`), so during a replay the
   * server-authored slots are re-ordered to match this list; unreplayed cached
   * rows stay behind it so the transcript never blanks mid-replay.
   */
  private replayOrder: string[] | null = null;

  /** Membership mirror of `replayOrder`, so dedupe is O(1) on long histories. */
  private replaySeen: Set<string> | null = null;

  /** Start collecting server item ids (called before `thread/resume`). */
  beginReplay(): void {
    this.replayIds = new Set();
    this.replayOrder = [];
    this.replaySeen = new Set();
  }

  /**
   * Stop collecting and hand back the ids seen. Returns `null` when no replay
   * was in flight, so a caller cannot accidentally reconcile with an empty set.
   *
   * Ordering is already final here: it is applied incrementally as frames land,
   * so callers that skip `dropStale` (the readItems catch-up path deliberately
   * does, to keep in-flight live items) still get a correctly ordered
   * transcript.
   */
  endReplay(): Set<string> | null {
    const ids = this.replayIds;
    this.replayIds = null;
    this.replayOrder = null;
    this.replaySeen = null;
    return ids;
  }

  /** Record ids the replay delivered, then keep server slots in order once. */
  private noteReplayed(ids: readonly string[]): void {
    const order = this.replayOrder;
    const seen = this.replaySeen;
    if (order === null || seen === null || ids.length === 0) return;
    for (const id of ids) {
      if (seen.has(id)) continue;
      seen.add(id);
      order.push(id);
    }
    this.reorderReplayedServers();
  }

  /**
   * Put replayed server items in arrival order ahead of rows not yet replayed,
   * leaving local items (echoes, notices, reasoning blocks) in their slots.
   *
   * Incremental and O(items + replayed): every replay batch is already mostly
   * ordered, so this only ever moves the not-yet-replayed cached tail behind the
   * newly arrived head.
   */
  private reorderReplayedServers(): void {
    const order = this.replayOrder;
    if (order === null || order.length === 0) return;
    type AnyItem = (typeof this.items)[number];
    const byId = new Map<string, AnyItem>();
    for (const item of this.items) {
      if (!Session.isLocalId(item.id)) byId.set(item.id, item);
    }
    if (byId.size < 2) return;
    const ordered: AnyItem[] = [];
    const placed = new Set<string>();
    for (const id of order) {
      const item = byId.get(id);
      if (item !== undefined && !placed.has(id)) {
        ordered.push(item);
        placed.add(id);
      }
    }
    for (const item of this.items) {
      if (!Session.isLocalId(item.id) && !placed.has(item.id)) ordered.push(item);
    }
    // Defensive: a duplicate id would make `ordered` shorter than the server
    // slots. Leaving the transcript untouched is always safe; writing
    // `undefined` into it is not.
    if (ordered.length !== byId.size) return;
    let changed = false;
    let next = 0;
    for (let i = 0; i < this.items.length; i += 1) {
      if (Session.isLocalId(this.items[i].id)) continue;
      if (this.items[i] !== ordered[next]) changed = true;
      this.items[i] = ordered[next];
      next += 1;
    }
    if (changed) this.structuralVersion += 1;
  }

  /**
   * Adopt the server's authoritative content generation for this thread.
   *
   * When the generation changed, everything we hold is structurally stale —
   * the server no longer has these items (it was `/clear`ed) — so the whole
   * transcript is dropped. Returns `true` to tell the caller a full
   * `thread/resume` is required.
   *
   * A same-generation call only advances the cursor: "anchor present but
   * behind" is the normal shape of two clients coexisting, not an error
   * (spec §7.2).
   */
  adoptEpoch(epoch: number, lastItemId: string | null): boolean {
    const changed = this.contentEpoch !== null && this.contentEpoch !== epoch;
    this.contentEpoch = epoch;
    if (changed) {
      this.items = [];
      this.lastServerItemId = null;
      this.openReasoning = null;
      this.unclaimedReasoning = null;
      this.epochInvalidated = true;
      return true;
    }
    if (lastItemId !== null) this.lastServerItemId = lastItemId;
    return false;
  }

  /**
   * Drop every item the server did not just replay.
   *
   * Called only after a *full* replay (a successful `thread/resume`), where the
   * server re-sent its entire history: any server item we hold that is absent
   * from `serverIds` no longer exists server-side (cleared, compacted, or
   * trimmed away) and must not linger as ghost content. Local echoes and notices
   * are ours, not the server's — they are always kept.
   */
  dropStale(serverIds: Set<string>): void {
    this.items = this.items.filter(
      (i) => Session.isLocalId(i.id) || serverIds.has(i.id),
    );
    // The cursor must point at a surviving server item (or nothing), never at a
    // dropped one: otherwise a later `readItems(afterItemId)` asks for a window
    // anchored past content the transcript no longer holds.
    for (let i = this.items.length - 1; i >= 0; i -= 1) {
      const id = this.items[i].id;
      if (!Session.isLocalId(id)) {
        this.lastServerItemId = id;
        return;
      }
    }
    this.lastServerItemId = null;
  }

  /**
   * Drop all accumulated state. Must be called *before* issuing
   * `thread/resume`, because replay notifications can arrive before the resume
   * response — resetting after would wipe the freshly replayed history.
   *
   * Replaces `items` with a new array (rather than truncating in place) so
   * React's identity-based memoization notices the change.
   */
  /**
   * 丢掉一个**已经过期**的 Stop 状态。
   *
   * `turnActive` 只由 `turn/started` / `turn/completed` 翻转，而后者在出站队列
   * 被逐字流灌满时可能丢失（桌面端不订阅、bash 每 4 KiB 一帧）。一旦丢失，界面
   * 会永远显示 Stop，点击也只是对着一个已结束的 turn 空转。两个权威信号可以让
   * 我们纠正它：`thread/status/updated: idle`，以及 `turn/interrupt` 回包里的
   * `alreadyIdle`。这里不动 `items`——历史内容是好的，错的只是「还在跑」这个判断。
   */
  clearTurn(): void {
    this.turnActive = false;
    this.activeTurnId = null;
    this.retrying = null;
    this.breakReasoningRun();
  }

  /**
   * Align `turnActive` with the authoritative thread status.
   *
   * A stale `turn/completed` can be dropped (outbound queue flooded) or the
   * snapshot after reconnect can say the thread is still running while the
   * local session never saw `turn/started`. `idle` drops the stale Stop;
   * `running` / `awaiting_approval` keep it available.
   *
   * 活跃态也意味着「重启中断」已不成立（服务端自动续跑成功）：清掉此前因
   * sidecar 退出或崩溃残留的横幅状态，否则不重放 `turn/started` 时横幅常驻。
   * `idle` 不动中断状态：没续跑的会话必须让用户明确看到中断。
   */
  syncTurnActiveFromStatus(status: ThreadStatus): void {
    if (status === "idle") {
      if (this.turnActive || this.activeTurnId !== null || this.retrying !== null) {
        this.clearTurn();
      }
      return;
    }
    if (!this.turnActive) {
      this.turnActive = true;
    }
    if (
      this.lastInterruptedReason === "sidecar_exited" ||
      this.lastInterruptedReason === "crashed"
    ) {
      this.lastInterruptedReason = null;
      // 横幅的 warning 色调由 lastStatus === "interrupted" 决定；原因码没了，
      // 这个标记也必须一起退役，否则残留的 interrupted 会把色调与状态带歪。
      if (this.lastStatus === "interrupted") {
        this.lastStatus = null;
      }
      // crashed 路径同时写了原始英文 error（`turn/completed` turn_id === "crashed"）。
      // 只清原因码的话 `MainLayout` 会退回 `lastError` 展示裸串且色调变回 error，
      // 与 `turn/started` 的处理保持一致，一并清掉。
      this.lastError = null;
    }
  }

  reset(): void {
    this.items = [];
    this.textVersion = 0;
    this.turnActive = false;
    this.activeTurnId = null;
    // 写时复制：已交给旧渲染帧的引用保持原样，新帧看到空表。
    this.turnTimings = new Map();
    this.lastStatus = null;
    this.lastError = null;
    this.lastInterruptedReason = null;
    this.usage = null;
    this.usageTotals = null;
    // `/clear` 后子 agent 也归零：历史都没了，留着旧数字会让人以为清空没生效。
    this.subagentTotals = NO_SUBAGENTS;
    // 清空之后允许重新从只读快照垫底：此前的 live 值已随历史一起作废。
    this.hasLiveSubagentTotals = false;
    this.returnedInterjections = [];
    this.lastServerItemId = null;
    this.openReasoning = null;
    this.epochInvalidated = false;
    this.replayIds = null;
    this.replayOrder = null;
    this.replaySeen = null;
  }

  /**
   * 仅清空内存中的转录正文与回放/分页锚点，保留会话级状态与用量元数据。
   *
   * 用于后台空闲会话的 LRU 内存回收：这些会话的权威历史在服务端与 IndexedDB
   * 缓存里，JS 堆上的副本只是渲染加速。与 {@link reset} 的区别是本方法**不动**
   * `turnActive` / `lastStatus` / `lastError` / `usage*` / `returnedInterjections`
   * ——侧栏红点、状态栏用量不因回收正文而闪烁。
   *
   * `structuralVersion` 必须递增：可能仍有组件持有旧 items 的引用，不换身份就
   * 会命中旧 memo，把回收掉的条目继续画出来。
   *
   * 返回 `true` 表示确实释放了正文，`false` 表示本来就是空的（此时不递增版本，
   * 免得白触发一次重绘）。
   */
  evictTranscript(): boolean {
    if (
      this.items.length === 0 &&
      this.openReasoning === null &&
      this.lastServerItemId === null &&
      this.replayIds === null &&
      this.turnTimings.size === 0 &&
      this.activeTurnId === null
    ) {
      return false;
    }
    this.items = [];
    this.textVersion = 0;
    this.structuralVersion += 1;
    this.openReasoning = null;
    this.lastServerItemId = null;
    // 耗时表与转录正文同生命周期（spec §3.3）：回收后切回按冷开重读
    // `thread/readItems.turnTimings` 重新垫底，留着旧表只会让内存回收打折扣。
    this.turnTimings = new Map();
    this.activeTurnId = null;
    // 置 null 而不是保留：下次切回由缓存预填时，`cached.contentEpoch` 会重新
    // 播种，保留旧值反而可能在那一刻被误判成「同代」而跳过应有的全量回放。
    this.contentEpoch = null;
    this.epochInvalidated = false;
    this.replayIds = null;
    this.replayOrder = null;
    this.replaySeen = null;
    return true;
  }

  /**
   * 本地乐观回声：用户刚发出的那条消息。
   *
   * `attachments` 是**发送时**的本地附件（名称/路径/大小），只用于立刻渲染出
   * 带附件的用户气泡。服务端项是权威——它一到，这条本地回声就被就地替换（见
   * `apply` / `upsertItems`），那时展示的才是服务端的元数据。没有附件或没有
   * 链接时对应字段不出现（`...(…)` 展开），以免凭空造出一个空数组字段与服务端
   * 形状不符。`links` 是 UTF-8 字节偏移的线形状（与协议 `Item.links` 一致）。
   */
  addUserMessage(
    text: string,
    attachments: Attachment[] = [],
    links: InlineLink[] = [],
    quotes: TextQuote[] = [],
  ): void {
    // 用户又发了一条：上一段的 CoT 到此为止，不会与这一轮的思考混成一块。
    this.breakReasoningRun();
    this.items.push({
      type: "userMessage",
      id: nextLocalId(),
      text,
      ...(attachments.length > 0 ? { attachments } : {}),
      ...(links.length > 0 ? { links } : {}),
      ...(quotes.length > 0 ? { quotes } : {}),
    });
  }

  /**
   * Normalise a `userInterjection` into the `userMessage` bubble the transcript
   * renders. The wire distinction only matters mid-turn; the display keeps the
   * authoritative `links` (and drops the field when empty so the shapes stay
   * identical to a plain user message).
   */
  private static normalizeInterjection(item: Item): Item {
    if (item.type !== "userInterjection") return item;
    return {
      type: "userMessage",
      id: item.id,
      text: item.text,
      ...(item.links && item.links.length > 0 ? { links: item.links } : {}),
      ...(item.quotes && item.quotes.length > 0 ? { quotes: item.quotes } : {}),
    };
  }

  /**
   * Whether an item id was minted locally (`local-*`) rather than by the server.
   * Locally-synthesised bubbles (the optimistic echo `send` pushes before the
   * server replies, and `/`-command notices) must never anchor server items:
   * the server transcript is the authority on order.
   */
  private static isLocalId(id: string | undefined): boolean {
    return typeof id === "string" && id.startsWith("local-");
  }

  /**
   * Fold a server `thinking` item over the text we already hold.
   *
   * 块级 `thinking` 条目不携带明文（摘要走 `thread/reasoningDelta` 旁路），
   * 所以它的 `text` 通常是空串。无条件用它整体替换本地块，会把已经流式收到
   * 的摘要清空——这就是「思考」块点开空白的成因。规则：
   *
   * - 非 thinking 项：原样返回。
   * - `redacted`：原样返回，**不保留任何旧文本**。否则后到帧把块标成加密时，
   *   旧明文会留在本应无明文的占位上。
   * - 服务端带明文：用服务端的（它是权威）。
   * - 服务端空明文：沿用 `existing` 的文本。**`existing` 可能是本地
   *   `ReasoningItem`（接管那一刻就是它，与 `this.openReasoning` 同一对象），
   *   也可能是已接管的 `thinking` 条目，两者都要取 `text`；其它类型不取。
   *
   * `existing` 取 `items` 的声明类型（`Item | NoticeItem | ReasoningItem`）：
   * 接管那一刻它就是本地 `ReasoningItem`，只写 `Item` 会编译失败。
   */
  private static mergeThinkingText(
    existing: Item | NoticeItem | ReasoningItem | undefined,
    incoming: Item,
  ): Item {
    if (incoming.type !== "thinking" || incoming.redacted) return incoming;
    if (incoming.text !== "") return incoming;
    // 接管时 existing 是本地 `reasoning` 块（流式摘要就在它的 text 里）；
    // 配对 completed / upsert 时 existing 是已接管的 `thinking` 条目。
    // 两者都要读，否则接管那一步等于没修。
    const held =
      existing && (existing.type === "thinking" || existing.type === "reasoning")
        ? existing.text
        : "";
    return { ...incoming, text: held };
  }

  /**
   * Resolve the index of `id`, biased to the tail.
   *
   * During a turn the mutating target is always near the end — the trailing
   * agent message, or that message displaced by one when a reasoning block
   * resumes after it (`this.items.push(block)` in the reasoning arm). Scanning
   * **backwards** therefore hits in a bounded number of steps.
   *
   * Do NOT "optimise" this to a tail check plus `Array.prototype.findIndex`:
   * the fallback scans forward from the head, so whenever the target sits at
   * `length - 2` it walks the entire history on every delta. Measured (see
   * `desktop/scripts/perf/index-lookup.mjs`): 400420 comparisons vs 420.
   */
  private indexOfItem(id: string): number {
    for (let i = this.items.length - 1; i >= 0; i -= 1) {
      if (this.items[i].id === id) return i;
    }
    return -1;
  }

  /**
   * Insert a server item right after the last item that already holds a position.
   *
   * Appending to the array end was wrong whenever a locally-minted bubble sat
   * there: the first server item of a turn (the opening user message) would land
   * *after* the local echo that preceded it, or — for a thread opened while a
   * turn was already running — after agent text that arrived first, which is
   * exactly how the opening prompt ended up at the bottom of the transcript.
   * Anchoring to the last positioned item keeps reload-on-open order.
   *
   * The anchor is a server item **or an already-placed reasoning block**: the CoT
   * block is a local item, but it is positioned by this very logic and must stay
   * ahead of the answer it precedes. If it did not anchor, the turn's
   * `agentMessage` would be spliced in before it and the 「思考」block would end
   * up trailing its own answer (design §6.1: 位于正文之前). Local echoes and
   * notices are still not anchors — the server transcript is the authority.
   */
  private insertAfterLastServerItem(item: Item): void {
    // 任何服务端项一旦插到推理块之后，就该由**它**来承载这一轮的正文：推理块
    // 到此为止（下一段 CoT 另起一块）。不打断的话，`reasoning[上一轮]` 会一直
    // 留在末尾，把下一轮 delta 吸进上一轮的块里。
    //
    // 例外是 `agentMessage`：它是本 step 的助手输出，会先于服务端 `thinking` 项
    // 到达；此时不能丢掉尚未被认领的本地推理块（见 `stashReasoningRun`），否则
    // 晚到的服务端块只能在回复之后另起一块。归位由 `thinking` 项自己完成。
    if (item.type === "agentMessage") {
      this.stashReasoningRun();
    } else {
      this.breakReasoningRun();
    }
    let last = -1;
    for (let i = this.items.length - 1; i >= 0; i -= 1) {
      const held = this.items[i];
      if (!Session.isLocalId(held.id) || held.type === "reasoning") {
        last = i;
        break;
      }
    }
    if (last < 0) {
      this.items.push(item);
      this.structuralVersion += 1;
    } else {
      this.items.splice(last + 1, 0, item);
      this.structuralVersion += 1;
    }
  }

  /**
   * 关闭当前打开的推理块：下一段 `thread/reasoningDelta` 会新起一块。
   *
   * 站在「合并成一块」的反面——它只让**连续**的 delta 合并，别的任何条目（服务端
   * 正文/工具/用户气泡，或本地 notice）落进来就断开。
   *
   * 同时丢弃尚未被认领的暂存块：走到这里说明已越过当前 step（新的用户气泡、
   * 已完成的工具卡、notice、换轮……），那一块不该再被后到的服务端项认领。
   */
  private breakReasoningRun(): void {
    this.openReasoning = null;
    this.unclaimedReasoning = null;
  }

  /**
   * 当前 step 的助手输出（agentMessage / running toolCall）到来时断开实时推理流，
   * 但把未接管的本地块暂存到 `unclaimedReasoning`，以便同一 step 晚到的服务端
   * `thinking` 项能就地认领，避免回复前后各出现一块。
   */
  private stashReasoningRun(): void {
    if (this.openReasoning !== null) {
      this.unclaimedReasoning = this.openReasoning;
      this.openReasoning = null;
    }
  }

  /**
   * 实时流式期间把一个没有本地块可认领的服务端 `thinking` 项归位到当前 step 的
   * 助手输出之前。
   *
   * 只向前跳过末尾连续的 `agentMessage` 与仍在 `running` 的 `toolCall`：它们属于
   * 当前 step 且由本项之前到达。遇到任何其他项（上一 step 已完成的 `toolCall`、
   * `userMessage`、已有 `thinking`、`notice`）即停下，绝不跨 step。末尾没有本 step
   * 的输出项时退回常规的服务端项锚定（与回放同一路径）。
   */
  private insertLateThinkingBeforeCurrentStep(item: Item): void {
    let insertAt = this.items.length;
    while (insertAt > 0) {
      const prev = this.items[insertAt - 1];
      if (
        prev.type === "agentMessage" ||
        (prev.type === "toolCall" && prev.status === "running")
      ) {
        insertAt -= 1;
      } else {
        break;
      }
    }
    if (insertAt < this.items.length) {
      this.items.splice(insertAt, 0, item);
      this.structuralVersion += 1;
    } else {
      this.insertAfterLastServerItem(item);
    }
  }

  /**
   * 用服务端持久化的**上一轮**用量垫底。
   *
   * 只在本地还没有 live 快照时写入：`thread/tokenUsage/updated` 代表当前这一轮，
   * 比落盘的上一轮新，任何时候都不该被它覆盖。这条入口存在的唯一理由是
   * 「运行中的会话只走只读 `thread/readItems`、绝不 resume」——那条路径上不会
   * 有 live 通知，不垫底就永远显示「没有用量」。
   */
  adoptPersistedUsage(u: Usage | null): void {
    if (u === null || this.usage !== null) return;
    this.usage = u;
  }

  /**
   * 用服务端持久化的**累计值**垫底。
   *
   * 与 `adoptPersistedUsage` 同一规则：只在本地还没有 live 值时才写。live 通知
   * 代表此刻的真实累计，落盘值只是它落盘那一刻的副本，绝不能覆盖它。
   */
  adoptPersistedTotals(t: UsageTotals | null): void {
    if (t === null || this.usageTotals !== null) return;
    this.usageTotals = t;
  }

  /**
   * 用 `thread/readItems` 捎带的 subagent 汇总垫底。
   *
   * 只读路径（远端冷开、运行中会话的补齐读、重连补差）不会收到 live 用量通知，
   * 不垫底就永远显示 0。两条守住「不覆盖 live」的规则：
   * - 已经收到过 live subagent 数字时，一律不写；
   * - 本地已有非零值时也不写（服务端快照可能比它更旧）。
   */
  adoptPersistedSubagentTotals(s: SubagentTotals | null): void {
    if (s === null || this.hasLiveSubagentTotals) return;
    if (
      this.subagentTotals.input === 0 &&
      this.subagentTotals.output === 0 &&
      this.subagentTotals.cacheRead === 0
    ) {
      this.subagentTotals = s;
    }
  }

  /**
   * 用 `thread/readItems` 捎带的每回合耗时垫底（历史与进行中记录合并进
   * `turnTimings`）。规则（spec §3.3）：
   * - 已有 live **终态**记录（`durationMs` 已定）一律不改：它是实时通知算出的
   *   权威值，落盘/快照只是旧副本；
   * - 本地已有进行中记录（未收尾）而历史带着收尾信息时，用历史补全（等值覆盖
   *   或补字段）；两边都只带 `startedAt` 时以历史为准（服务端 `started_at`）。
   *
   * 不碰 `activeTurnId`：活跃回合由 `turn/started` 宣告，快照无法区分「正在跑」
   * 与「上次异常中断留下的未收尾记录」。
   */
  adoptTurnTimings(timings: readonly TurnTiming[]): void {
    if (timings.length === 0) return;
    let next: Map<string, TurnTiming> | null = null;
    for (const incoming of timings) {
      const existing = this.turnTimings.get(incoming.turnId);
      if (existing?.durationMs !== undefined) continue;
      const completedAt = incoming.completedAt ?? existing?.completedAt;
      const merged: TurnTiming = {
        turnId: incoming.turnId,
        startedAt: incoming.startedAt,
        ...(completedAt !== undefined ? { completedAt } : {}),
        ...(incoming.durationMs !== undefined ? { durationMs: incoming.durationMs } : {}),
      };
      if (existing && Session.sameTiming(existing, merged)) continue;
      if (next === null) next = new Map(this.turnTimings);
      next.set(merged.turnId, merged);
    }
    if (next !== null) this.turnTimings = next;
  }

  /** 两个耗时记录是否逐字段相等（决定写时复制要不要换新 Map）。 */
  private static sameTiming(a: TurnTiming, b: TurnTiming): boolean {
    return (
      a.turnId === b.turnId &&
      a.startedAt === b.startedAt &&
      a.completedAt === b.completedAt &&
      a.durationMs === b.durationMs
    );
  }

  /** 写一条耗时记录：写时复制换新 `Map`，让 React 依赖比较能看见变化。 */
  private setTurnTiming(timing: TurnTiming): void {
    const next = new Map(this.turnTimings);
    next.set(timing.turnId, timing);
    this.turnTimings = next;
  }

  /**
   * `turn/started`：记下本轮开始时刻。老服务端不发 `started_at` 时退回客户端
   * 墙钟；同一 `turn_id` 若已有终态记录（收尾通知先到）则不回退。
   */
  private recordTurnStarted(turnId: string, startedAt: number | null | undefined): void {
    const existing = this.turnTimings.get(turnId);
    if (existing?.durationMs !== undefined) return;
    const resolved = startedAt ?? existing?.startedAt ?? Date.now();
    if (existing && existing.startedAt === resolved) return;
    this.setTurnTiming({
      turnId,
      startedAt: resolved,
      ...(existing?.completedAt !== undefined ? { completedAt: existing.completedAt } : {}),
    });
  }

  /**
   * `turn/completed`：补全 `completedAt` 与 `durationMs`。
   *
   * - `durationMs` 优先用服务端 `duration_ms`（单调时钟差，防墙钟回拨）；
   * - 老服务端不发时按 `Math.max(0, completedAt - startedAt)` 兜底（墙钟回拨
   *   只会得到 0，绝不为负）；
   * - `completedAt` 缺失时退回客户端墙钟；
   * - 没收到过本轮 `turn/started`（中途加入 / 重连）且服务端也没带 `started_at`
   *   时**不伪造**记录——宁缺勿造，UI 按「无耗时可展示」降级；
   * - 已有终态记录不覆盖（重复 `turn/completed` 保持首个值）。
   */
  private settleTurnTiming(
    turnId: string,
    startedAt: number | null | undefined,
    completedAt: number | null | undefined,
    durationMs: number | null | undefined,
  ): void {
    const existing = this.turnTimings.get(turnId);
    if (existing?.durationMs !== undefined) return;
    const resolvedStart =
      existing?.startedAt ?? (typeof startedAt === "number" ? startedAt : undefined);
    if (resolvedStart === undefined) return;
    const resolvedCompletedAt = completedAt ?? existing?.completedAt ?? Date.now();
    const resolvedDuration =
      typeof durationMs === "number"
        ? Math.max(0, durationMs)
        : Math.max(0, resolvedCompletedAt - resolvedStart);
    const merged: TurnTiming = {
      turnId,
      startedAt: resolvedStart,
      completedAt: resolvedCompletedAt,
      durationMs: resolvedDuration,
    };
    if (existing && Session.sameTiming(existing, merged)) return;
    this.setTurnTiming(merged);
  }

  /** Append a command-output line (never sent to the agent). */
  notice(text: string): void {
    this.breakReasoningRun();
    this.items.push({ type: "notice", id: nextLocalId(), text });
  }

  /**
   * Append a command-output notice that carries structured data for `ChatView`
   * to render as a card (`/config`, `/help`). `text` stays empty: the card is
   * the presentation, and no other consumer reads it.
   *
   * Returns the new notice's id so a caller that owns a **live lifecycle** card
   * (`/compact`) can later evolve it in place via {@link updateNoticeBody}
   * instead of appending a second card when the operation finishes.
   */
  noticeBody(body: NoticeBody): string {
    this.breakReasoningRun();
    const id = nextLocalId();
    this.items.push({ type: "notice", id, text: "", body });
    return id;
  }

  /**
   * 就地替换指定 notice 的结构化载荷（例如 `/compact` 卡片从 `running` 演进到
   * `compacted` / `not_reduced` / `failed`）。替换对象引用并推进
   * `structuralVersion`，确保 `ChatView` 的 memo 项重绘；若期间被 `/clear` 清空，
   * 静默返回 `false`。
   *
   * 换新对象而不是就地改 `body`：`ChatItem` 的 memo 比较的是条目引用，改字段
   * 不换引用就不会重绘，卡片会永远停在「正在压缩上下文」。
   */
  updateNoticeBody(id: string, body: NoticeBody): boolean {
    const index = this.items.findIndex((i) => i.type === "notice" && i.id === id);
    if (index < 0) return false;
    const prev = this.items[index] as NoticeItem;
    this.items[index] = { ...prev, body };
    this.structuralVersion += 1;
    return true;
  }

  /**
   * Remove the local optimistic echo for `text` (a rejected `send`).
   *
   * Matched by id-prefix + text rather than "the last item": once the server's
   * opening item for a turn exists, the local echo is no longer necessarily the
   * array tail, and popping blindly could delete the wrong bubble.
   */
  dropLocalUserMessage(text: string): void {
    const index = this.items.findIndex(
      (i) => Session.isLocalId(i.id) && i.type === "userMessage" && i.text === text,
    );
    if (index >= 0) {
      this.items.splice(index, 1);
      this.structuralVersion += 1;
    }
  }

  /**
   * Merge a batch of server items fetched via `thread/readItems` (cold-return
   * catch-up). De-duplicates by protocol `id` — an item already rendered
   * (because it arrived live or was fetched before) is replaced in place, an
   * unseen one is appended — so replaying an overlap is harmless. Advances
   * {@link lastServerItemId} to the last incoming id, keeping the cursor
   * monotonic with what the transcript now holds.
   */
  upsertItems(items: Item[]): void {
    // 回放/补齐的服务端项同样打断推理块：否则下一轮 delta 会续进上一轮那块。
    this.breakReasoningRun();
    let reconciledLocalEcho = false;
    for (const item of items) {
      // Same normalisation as `apply`: a mid-turn interjection renders as a user
      // bubble, so a cold replay must not introduce a second shape.
      const normalized: Item = Session.normalizeInterjection(item);
      const index = this.items.findIndex((i) => i.id === normalized.id);
      if (index >= 0) {
        this.items[index] = Session.mergeThinkingText(this.items[index], normalized);
        this.structuralVersion += 1;
      } else if (normalized.type === "userMessage") {
        // 回放里还没有这条用户气泡:先把本地乐观回声就地换成服务端项,再去重。
        // 否则「本地用户气泡 + 服务端同一条」会被渲染两次。
        const local = this.items.findIndex(
          (i) => Session.isLocalId(i.id) && i.type === "userMessage" && i.text === normalized.text,
        );
        if (local >= 0) {
          this.items[local] = normalized;
          this.structuralVersion += 1;
          reconciledLocalEcho = true;
        } else {
          this.insertAfterLastServerItem(normalized);
        }
      } else {
        this.insertAfterLastServerItem(normalized);
      }
      this.lastServerItemId = normalized.id;
    }
    // 之后仍有多余的本地回声(同一 prompt 的其它乐观气泡)是无主副本,丢弃。
    if (reconciledLocalEcho) {
      this.dropDanglingLocalEchoes();
    }
  }

  /**
   * 按 `id` 原地替换一条**已存在**的服务端条目（例如 `thread/readItem` 把被
   * `compactToolCalls` 截断的 `toolCall` 换成全文）。
   *
   * 刻意不复用 {@link upsertItems}：
   * 1. 不推进/倒退 {@link lastServerItemId}——用户展开的是历史中某条旧工具卡，
   *    倒退锚点会让下次差量补齐多拉整段历史甚至触发 `anchorMissing`。
   * 2. 不调用 `breakReasoningRun()`——正在流式输出推理块时展开历史卡片不该把
   *    推理块拦腰截断。
   *
   * 未找到对应 `id` 时返回 `false`、不做任何改动。
   */
  replaceItemInPlace(item: Item): boolean {
    const normalized: Item = Session.normalizeInterjection(item);
    const index = this.items.findIndex((i) => i.id === normalized.id);
    if (index < 0) return false;
    this.items[index] = Session.mergeThinkingText(this.items[index], normalized);
    this.structuralVersion += 1;
    return true;
  }

  /**
   * The first item id that is genuinely the server's — the paging cursor for
   * `thread/readItems({ beforeItemId })` when the head of the transcript is
   * already loaded.
   *
   * Local pseudo items must never become that cursor: a `notice` and a
   * `reasoning` block are minted by this client, and the optimistic echo
   * (`local-*`) is not on the server at all. Sending one would come back as
   * `anchorMissing` and reset the window for no reason.
   */
  firstServerItemId(): string | null {
    for (const item of this.items) {
      if (item.type !== "notice" && item.type !== "reasoning" && !Session.isLocalId(item.id)) {
        return item.id;
      }
    }
    return null;
  }

  /**
   * Prepend a batch of **older** items fetched via
   * `thread/readItems({ beforeItemId })`, keeping chronological order.
   *
   * The mirror image of {@link upsertItems}: that one extends the tail and owns
   * {@link lastServerItemId}; this one extends the head and must **not** touch
   * it — a backward page says nothing about how far the tail cursor has come,
   * and moving it would make the next catch-up skip everything in between.
   *
   * De-duplicates by protocol `id` because a page can overlap what is already
   * rendered (the server slice is inclusive of nothing, but a concurrent live
   * push or a previous page may already have added some of these). Returns the
   * number actually inserted.
   */
  prependItems(items: Item[]): number {
    if (items.length === 0) return 0;
    const existing = new Set(this.items.map((i) => i.id));
    const toInsert: Item[] = [];
    for (const item of items) {
      // Same normalisation as `upsertItems`: a mid-turn interjection renders as
      // a user bubble, so a backward page must not introduce a second shape.
      const normalized: Item = Session.normalizeInterjection(item);
      if (existing.has(normalized.id)) continue;
      existing.add(normalized.id);
      toInsert.push(normalized);
    }
    if (toInsert.length === 0) return 0;
    // Pages arrive oldest→newest within the page, so a plain unshift of the
    // batch keeps the transcript chronological. Reasoning runs are left alone:
    // they concern the tail, and a head insert cannot break the open block.
    this.items.unshift(...toInsert);
    this.structuralVersion += 1;
    return toInsert.length;
  }

  /**
   * Drop local user bubbles that duplicate a server user message in the replay.
   *
   * `send` pushes a local echo before the server replies; once the server's own
   * opening item for that turn arrives (live or on replay), the local copy is a
   * stray duplicate. Matching on text is safe here because a *reconciled* local
   * copy was already replaced in place by the server item, so what remains are
   * only the extras.
   */
  private dropDanglingLocalEchoes(): void {
    const serverTexts = new Set(
      this.items
        .filter((i) => i.type === "userMessage" && !Session.isLocalId(i.id))
        .map((i) => (i as { text: string }).text),
    );
    for (let i = this.items.length - 1; i >= 0; i -= 1) {
      const item = this.items[i];
      if (Session.isLocalId(item.id) && item.type === "userMessage" && serverTexts.has(item.text)) {
        this.items.splice(i, 1);
      }
    }
  }

  /**
   * Fold one notification into this session.
   *
   * Returns whether it changed anything the UI can show. `ThreadStore.applyNotification`
   * uses that return value to decide whether to notify subscribers, so frames with
   * no visible effect must not re-render the world: bash emits an `item/delta` per
   * 4 KiB of output, and the baseline UI discards tool-output deltas. Those frames
   * used to force a whole-tree re-render each — on a long build they are the
   * difference between a responsive composer and an app that will not take a
   * Stop click.
   */
  apply(notification: Notification): boolean {
    let visible = false;
    switch (notification.method) {
      case "item/started":
      case "item/completed": {
        visible = true;
        const incoming = notification.params.item;
        // A mid-turn interjection is normalised to a user bubble: the transcript
        // should read as a conversation, and the distinct protocol type exists
        // so the distinction is visible on the wire, not to require a second
        // renderer here.
        const item: Item = Session.normalizeInterjection(incoming);
        if (this.replayIds !== null) this.replayIds.add(item.id);
        // 服务端 thinking item 是权威：实时期间前端先用本地 `reasoning` 块保留流式
        // 手感，本 item 一到就**就地接管**——在原块的位置换成服务端项（位置不变），
        // 并记下服务端 id，使随后的 `item/completed` 按 id 就地替换而不重复。接管后
        // 运行断开，其后到达的 delta 另起一块本地块（design §6.1 单一渲染路径）。
        //
        // 仅在**本服务端 id 尚未入转录**时才接管：否则配对的 `item/completed`
        // （此刻 openReasoning 可能已是 started/completed 之间新起的本地块）会
        // 误吞那个新块并产生重复的服务端项。已存在则走下面的按 id 就地替换。
        if (
          item.type === "thinking" &&
          this.openReasoning &&
          this.items.findIndex((i) => i.id === item.id) < 0
        ) {
          const held = this.items.findIndex((i) => i.id === this.openReasoning!.id);
          if (held >= 0) {
            this.items[held] = Session.mergeThinkingText(this.items[held], item);
            this.structuralVersion += 1;
            // The takeover replaces a local block, but the resulting item is the
            // server's: its replay arrival order still applies.
            this.noteReplayed([item.id]);
            this.lastServerItemId = item.id;
            this.breakReasoningRun();
            break;
          }
        }
        // 本 step 的助手输出（agentMessage / running toolCall）已把本地推理块打断，
        // 但块还在原槽位上：服务端 `thinking` 项晚到时就地认领它（位置不变、换成
        // 服务端项），而不是在回复之后另起一块（否则回复前后各一块）。
        //
        // 只在非回放期认领：回放期的服务端落盘顺序是权威，不做猜测。
        if (
          item.type === "thinking" &&
          this.replayIds === null &&
          this.unclaimedReasoning &&
          this.items.findIndex((i) => i.id === item.id) < 0
        ) {
          const held = this.items.findIndex((i) => i.id === this.unclaimedReasoning!.id);
          this.unclaimedReasoning = null;
          if (held >= 0) {
            this.items[held] = Session.mergeThinkingText(this.items[held], item);
            this.structuralVersion += 1;
            this.lastServerItemId = item.id;
            break;
          }
        }
        // 任何服务端项都断开推理块的合并运行：正文/工具/用户气泡一到，当前块结束。
        // 当前 step 的助手输出只把本地块「暂存」起来供上面认领；其余项（用户气泡、
        // 已完成的工具卡、换轮……）意味着已越过本 step，暂存块一并丢弃。
        if (
          item.type === "agentMessage" ||
          (item.type === "toolCall" && item.status === "running")
        ) {
          this.stashReasoningRun();
        } else {
          this.breakReasoningRun();
        }
        const index = this.items.findIndex((i) => i.id === item.id);
        if (index >= 0) {
          this.items[index] = Session.mergeThinkingText(this.items[index], item);
          this.structuralVersion += 1;
        } else if (
          item.type === "userMessage" &&
          this.items.some((i) => Session.isLocalId(i.id))
        ) {
          // 服务端发来的本轮开启项:先认领对应的本地乐观回声(就地替换),再去重。
          const local = this.items.findIndex(
            (i) => Session.isLocalId(i.id) && i.type === "userMessage" && i.text === item.text,
          );
          if (local >= 0) this.items[local] = item;
          else this.insertAfterLastServerItem(item);
        } else if (item.type === "agentMessage") {
          // agent 文本是**续写**:锚定在最后一个服务端项之后,不落在本地回声之后
          // (否则同一轮的 agent 回复会排到用户气泡前面)。
          this.insertAfterLastServerItem(item);
        } else if (item.type === "thinking") {
          // 回放/未接管的服务端思考条目：实时流式期归位到当前 step 的助手输出
          // 之前（它必须停在自己那一轮的答案之前，design §6.1 位于正文之前）；
          // 历史回放期尊重服务端落盘顺序，与其他服务端项同样锚定在最后一个
          // 服务端项之后。
          if (this.replayIds === null) {
            this.insertLateThinkingBeforeCurrentStep(item);
          } else {
            this.insertAfterLastServerItem(item);
          }
        } else {
          this.items.push(item);
        }
        // 插入之后再按回放到达顺序重排：重排只动服务端槽位，本地项原地不动。
        this.noteReplayed([item.id]);
        this.lastServerItemId = item.id;
        break;
      }
      case "items/completed": {
        // 回放期的批量帧：交给 upsertItems（按 id 去重/就地替换/保持顺序/
        // 推进 lastServerItemId），与逐条 item/completed 等价且幂等。
        if (this.replayIds !== null) {
          for (const it of notification.params.items) this.replayIds.add(it.id);
        }
        this.upsertItems(notification.params.items);
        const replayed = notification.params.items;
        if (replayed.length > 0) {
          this.noteReplayed(replayed.map((it) => it.id));
          visible = true;
        }
        break;
      }
      case "item/delta": {
        // Text resumed: the retry succeeded, so the notice has served its purpose.
        this.retrying = null;
        const { item_id, delta } = notification.params;
        if (this.replayIds !== null) this.replayIds.add(item_id);
        this.lastServerItemId = item_id;
        // 正文增量同样打断推理块：一旦 agent 文本开始流，当前 CoT 块就结束了，
        // 块不会因此移位（正文会插到它之后）。暂存而非丢弃该块，以便同一 step
        // 晚到的服务端 `thinking` 项仍能就地认领它。
        this.stashReasoningRun();
        const index = this.indexOfItem(item_id);
        if (index < 0) {
          this.insertAfterLastServerItem({ type: "agentMessage", id: item_id, text: delta });
          // A new server id during a replay joins the replay region in arrival
          // order; later deltas for the same id only grow text in place.
          this.noteReplayed([item_id]);
          visible = true;
          this.textVersion += 1;
        } else if (this.items[index].type === "agentMessage") {
          const item = this.items[index] as { type: "agentMessage"; id: string; text: string };
          item.text += delta;
          visible = true;
          // Visible text grew in place: the host follows the bottom off this.
          // Structural bumps below are unrelated (they rebuild the prefix).
          this.textVersion += 1;
          // The append is in place, so the frozen prefix cannot see it through
          // `items`. `ChatView` lifts the *tail* item's text out as a prop on
          // every render, so only a non-tail target needs the prefix rebuilt:
          // that is exactly the case where a CoT block moved in behind the
          // still-streaming reply and pushed it off the tail.
          if (index !== this.items.length - 1) this.structuralVersion += 1;
        }
        // else: delta for a non-agent item (e.g. streamed tool output) — ignore
        // in the baseline UI.
        break;
      }
      case "thread/reasoningDelta": {
        // CoT 累积进同一个推理块：只在**当前这一轮**的连续 delta 之间合并，其他
        // 任何条目（助手正文、工具卡、notice、下一轮开启项）都已断开运行
        // （见 `breakReasoningRun`）→ 新起一块。与 TUI 的 Reasoning cell 同契约。
        //
        // 块用一个稳定锚点（openReasoning），而不是「数组末尾」：服务端项会被
        // 插到最后一个服务端项之后，若以末尾为准，本轮的 agentMessage 会把块甩到
        // 它自己的答案后面（design §6.1 要求块位于正文之前）。
        //
        // 不变量：`openReasoning` 只可能指向**尾部**（每次落入非推理条目的 push
        // 都先调 `breakReasoningRun()`），故这里的就地累积不会改到历史前缀，
        // 无需自增 `structuralVersion`。
        const { text } = notification.params;
        if (this.openReasoning) {
          this.openReasoning.text += text;
        } else {
          const block: ReasoningItem = { type: "reasoning", id: nextLocalId(), text };
          this.openReasoning = block;
          // 新块出现即代表又开始了新一轮推理：上一块（即便还暂存着未认领）
          // 不再是被晚到服务端项认领的对象。
          this.unclaimedReasoning = null;
          this.items.push(block);
        }
        visible = true;
        // 推理块常在尾部就地长高（不 bump `structuralVersion`，前缀无需重建），
        // 但它是用户看得见的文本增长，跟随贴底的宿主必须知道。
        this.textVersion += 1;
        break;
      }
      case "thread/notice":
        // 内容层告知（通道回退 / effort 降级）：复用本地 notice 形状，带上级别
        // 以便 Warn 变体可样式化。它**不是**服务端 item，不该进 lastServerItemId。
        // 它会插入转录、打断推理块的合并运行。
        this.breakReasoningRun();
        this.items.push({
          type: "notice",
          id: nextLocalId(),
          text: notification.params.text,
          level: notification.params.level,
        });
        visible = true;
        break;
      case "turn/started":
        // 新的一轮：上一轮的 CoT 到此为止，本轮 CoT 另起一块。这是「按轮分块」的
        // 兜底保证——即便上一轮以 turn/completed 收尾（而非某项）而运行尚未合上，
        // 新轮开始也一定断开。
        this.breakReasoningRun();
        this.turnActive = true;
        this.activeTurnId = notification.params.turn_id;
        this.recordTurnStarted(
          notification.params.turn_id,
          notification.params.started_at,
        );
        this.lastError = null;
        this.lastInterruptedReason = null;
        visible = true;
        break;
      case "turn/completed": {
        this.settleTurnTiming(
          notification.params.turn_id,
          notification.params.started_at,
          notification.params.completed_at,
          notification.params.duration_ms,
        );
        // 迟到的旧轮 `turn/completed` 不该解绑或关闭正在运行的新回合。
        const isStale =
          this.activeTurnId !== null &&
          this.activeTurnId !== notification.params.turn_id;
        if (!isStale) {
          this.turnActive = false;
          if (this.activeTurnId === notification.params.turn_id) {
            this.activeTurnId = null;
          }
          this.retrying = null;
          this.breakReasoningRun();
          this.lastStatus = notification.params.status;
        }
        // 中断语义分三种，必须区分「用户主动 Stop」和「意外中断」：
        // - `crashed`：服务端重启前未完成的回合，`error` 非空但不是给人看的文案，
        //   这里记原因码让 `MainLayout` 渲染本地化提示；即使新轮已开始也要记，
        //   否则崩溃横幅会丢；
        // - `interrupted` + 非空 `error`：客户端审批等待断连 / sidecar 退出等；
        // - `interrupted` + `error: null`：用户主动点击 Stop，不弹横幅。
        // 非崩溃分支只在 `!isStale` 时写：迟到的旧轮完成不该覆盖新轮的状态。
        if (notification.params.turn_id === "crashed") {
          this.lastInterruptedReason = "crashed";
          this.lastError =
            notification.params.error ?? "Turn interrupted: server restarted before completion";
        } else if (!isStale) {
          this.lastInterruptedReason = null;
          this.lastError = notification.params.error ?? null;
        }
        visible = true;
        break;
      }
      case "turn/interjectionsReturned":
        // Ordered ahead of `turn/completed` by the server, so the text is
        // restorable before the turn is marked finished.
        this.returnedInterjections = [...notification.params.items];
        visible = true;
        break;
      case "turn/interjectionQueued": {
        // 服务端主动投递的 mid-turn 插话（如项目组长补发）：立即追加一条本地乐观气泡，
        // 不推进 `lastServerItemId`；后续 `userInterjection` 或降级新轮的 `userMessage`
        // 到达时会按既有本地认领路径就地替换去重。
        this.addUserMessage(notification.params.text);
        visible = true;
        break;
      }
      case "turn/retry":
        this.retrying = {
          attempt: notification.params.attempt,
          max: notification.params.max,
          // 线形状是 `string`；这里收窄到 `RetryCause`（见 `toRetryCause` 的注释）。
          cause: toRetryCause(notification.params.cause),
        };
        visible = true;
        break;
      case "thread/tokenUsage/updated":
        this.usage = {
          model: notification.params.model,
          input: notification.params.input_tokens,
          output: notification.params.output_tokens,
          cacheWrite: notification.params.cache_creation_input_tokens ?? 0,
          cacheRead: notification.params.cache_read_input_tokens ?? 0,
          // 实时路径不走 `wireUsageToUsage`，必须在这里直接映射，
          // 否则活跃会话的 `promptTotal` 恒为 undefined。
          promptTotal: notification.params.prompt_total_tokens,
        };
        // 累计值缺省时保持 `null`（老服务端），界面回退到快照显示。
        const totals = notification.params.total_input_tokens;
        if (typeof totals === "number") {
          this.usageTotals = {
            input: totals,
            output: notification.params.total_output_tokens,
            cacheRead: notification.params.total_cache_read_input_tokens,
            cacheWrite: notification.params.total_cache_creation_input_tokens,
          };
        }
        // subagent 累计与服务端同步。老服务端不发这三个字段：此时保持当前值
        // （初始为全零），而不是把它写成 `undefined`——那会让后续拼接得到 NaN。
        const subagentInput = notification.params.subagent_input_tokens;
        if (typeof subagentInput === "number") {
          this.hasLiveSubagentTotals = true;
          this.subagentTotals = {
            input: subagentInput,
            output: notification.params.subagent_output_tokens ?? 0,
            cacheRead: notification.params.subagent_cache_read_tokens ?? 0,
          };
        }
        visible = true;
        break;
      case "error":
        this.lastError = notification.params.message;
        // 新的服务端错误同样意味着旧的意外中断提示已过期：`MainLayout` 先看
        // `lastInterruptedReason` 再看 `lastError`，不清掉会让新错误被旧的
        // crashed / sidecar_exited 文案遮住。
        this.lastInterruptedReason = null;
        visible = true;
        break;
      default:
        break;
    }
    return visible;
  }
}
