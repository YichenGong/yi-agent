/**
 * 跨环境会话互通的桌面端中继（spec §6）。
 *
 * 桌面端在多个 `app-server` 之间充当 JSON-RPC 中继枢纽：本地/远端的 app-server 会
 * 向桌面端发**反向请求**，要桌面端替它做两件事——
 *
 * - `peer/listRemoteSessions`：列出**其它环境**的可对话会话（用户只说了「找一下
 *   GPU 机器上的训练会话」，发起方 app-server 并不知道桌面端连了哪些槽位）；
 * - `peer/forwardMessage`：把一条消息投递到另一个环境的某个会话。
 *
 * 本模块是这两件事的**纯逻辑**（不碰 React / Tauri），依赖全部由
 * {@link PeerRelayHostDeps} 注入，因此可以脱离运行时单测。真正的挂载（建
 * `PeerRelayHub`、把每个槽位的 `RpcClient` 交给 {@link PeerRelayHub.attachSlot}、
 * 在用户发消息/删会话时调 {@link PeerRelayHub.resetThread}）由 `connectionLifecycle`
 * / `App` 负责。
 *
 * 三条不可退让的不变量：
 *
 * 1. **任何反向请求都必须回帧。** 不回帧的话发起方 app-server 侧的 oneshot 会一直
 *    悬挂到它的 5 秒 / 15 秒超时——用户看到的是「卡住了」。所以本模块的处理器把
 *    异常也收成降级结果（`{ sessions: [] }` / `{ ok: false, error }`）再回帧。
 * 2. **来源环境由桌面端权威注入。** 发起方 app-server 传来的 `from_environment`
 *    一律忽略，用 `sourceSlot` 覆盖：它是这条反向请求到底从哪条连接上来的唯一
 *    可信事实。信发起方的自述等于允许任意环境冒充「本机」。
 * 3. **跨端互聊必须有熔断。** 两个各自带 agent 的会话互相发消息，一句「你好」就能
 *    无限对轰。`A -> B` 与 `B -> A` 共用**一个无序对**计数（有序的话两个方向各自
 *    6 次 = 12 次，依旧是对轰），只有投递成功才计数（投递失败还计数会把「目标
 *    离线重试几次」误判成循环），到顶就停并请用户介入。
 */
import type { ReverseRequestFrame } from "./rpc";
import type { Slot } from "./slots";

/** 同一对跨端会话允许的连续自动交互上限（双向共享，spec §6.3）。 */
export const PEER_MAX_AUTO_EXCHANGES = 6;

/**
 * 单个槽位 `peer/listSessions` 的内控超时（spec §6.2）。
 *
 * 必须**小于**发起方 app-server 的 5 秒总超时：桌面端先砍掉慢槽位，才能把其余
 * 在线环境的结果按时送回；否则慢的那台会拖垮整次查询，用户什么都拿不到。
 */
export const PEER_SLOT_LIST_TIMEOUT_MS = 3000;

/** 反向请求方法名（发起方 app-server → 桌面端）。 */
export const PEER_LIST_REMOTE_SESSIONS_METHOD = "peer/listRemoteSessions";
export const PEER_FORWARD_MESSAGE_METHOD = "peer/forwardMessage";

/** 普通 RPC 方法名（桌面端 → 目标槽位 app-server）。 */
const PEER_LIST_SESSIONS_METHOD = "peer/listSessions";
const PEER_DELIVER_MESSAGE_METHOD = "peer/deliverMessage";

/** `peer/listSessions` 的 limit 默认值（spec §4.1）。 */
const DEFAULT_SLOT_LIST_LIMIT = 30;
/** `peer/listSessions` 的 limit 上限（spec §4.1 规定 1..=100）。 */
const MAX_SLOT_LIST_LIMIT = 100;

/** 反向请求 `peer/listRemoteSessions` 的参数（spec §4.2.3）。 */
export interface ListRemoteSessionsParams {
  /** 只返回该项目的会话（透传给各槽位）。 */
  project?: string;
  /** 环境过滤子串：匹配槽位 id 或槽位标签，大小写不敏感。 */
  environment?: string;
  /** 合并后返回的行数上限。 */
  limit?: number;
}

/** 反向请求 `peer/forwardMessage` 的参数（spec §4.2.4）。 */
export interface ForwardMessageParams {
  from_thread_id: string;
  from_title?: string;
  from_project?: string;
  to_environment: string;
  to_thread_id: string;
  message: string;
}

/** 合并后的一行会话；`environment` / `environment_label` 由桌面端附加。 */
export interface RemoteSessionRow {
  environment: string;
  environment_label: string;
  thread_id: string;
  title: string;
  cwd: string;
  project: string;
  status: string;
  updated_at: number;
}

/** 单个槽位 `peer/listSessions` 返回的一行（不含环境字段）。 */
type SlotSessionRow = Omit<RemoteSessionRow, "environment" | "environment_label">;

/** `peer/forwardMessage` 的响应体：始终以 `result` 回帧，成功/失败靠 `ok` 区分。 */
export type ForwardMessageResult =
  | { ok: true; receipt: string }
  | { ok: false; error: string };

/**
 * 中继需要的 `RpcClient` 最小面。
 *
 * `RpcClient` 满足它（Task 4 的反向请求分发面），但本模块不依赖具体类，单测用假
 * 实现即可驱动。`onApproval` **不在**这个面上：审批队列只允许看到
 * `item/toolCall/requestApproval`，中继帧绝不能被路由过去（那会在 UI 上弹出一个
 * 没有工具名的审批框）。
 */
export interface PeerRelayRpc {
  request<T = unknown>(method: string, params: unknown): Promise<T>;
  onReverseRequest(method: string, handler: (request: ReverseRequestFrame) => void): () => void;
  respondRaw(id: string, result: unknown): Promise<void>;
}

/** 挂载环境注入的依赖（`ClientRegistry` + 槽位标签的唯一来源）。 */
export interface PeerRelayHostDeps {
  getClient(slot: Slot): PeerRelayRpc | undefined;
  /** 当前处于 connected 状态的槽位；未连接/连接中的槽位不在其中。 */
  listConnectedSlots(): Slot[];
  /** 槽位的展示名（`local` → "本机"，远端 → profile 名或 host）。 */
  labelOf(slot: Slot): string;
}

/**
 * 无序对键：同一对会话不分方向共用一把键。
 *
 * 端点本身是 `${slot}:${threadId}`（槽位与线程 id 组合才唯一）。两个端点用 NUL
 * 排序后拼接：`resetThread` 需要把键拆回端点做**精确**比较——用子串包含判定的话
 * 重置 `local:thread-1` 会顺手把 `local:thread-10` 的对也清掉。
 */
export function pairKey(a: string, b: string): string {
  return a <= b ? `${a}\u0000${b}` : `${b}\u0000${a}`;
}

/** `resetThread` 用：把对键拆回两个端点。 */
function pairEndpoints(key: string): string[] {
  return key.split("\u0000");
}

/** 桌面对中继的熔断计数与反向请求处理。 */
export class PeerRelayHub {
  /**
   * 无序对键 → 已占用（含在途）的自动交互次数。
   *
   * 数字里含**在途**的投递：投递前占位、失败归还，见 {@link handleForwardMessage}。
   * 对外语义仍是「连续成功交互次数」，上限判定的原子性则靠占位保证。
   */
  private readonly exchangeCounts = new Map<string, number>();

  /** 每个客户端当前这次注册的取消订阅；重复 attach 同一个 client 时先摘旧注册。 */
  private readonly attached = new WeakMap<PeerRelayRpc, () => void>();

  constructor(private readonly deps: PeerRelayHostDeps) {}

  /**
   * 把某个槽位客户端接入中继：注册两个反向请求处理器，返回合并的取消订阅。
   *
   * 每次（重新）连接都要调一次；槽位 client 被销毁时必须调用返回的函数，否则
   * 旧 client 上的处理器会与新的一起回帧（同一请求被回答两遍）。
   *
   * 对同一个 client 重复调用是**幂等**的：先摘掉上一次的注册再重挂，只保留一份
   * 注册。重复注册会让一条反向请求被回帧两次，发起方 app-server 侧会把它当成协议
   * 错误。两次拿到的取消订阅都可以安全调用（重复调用无害）。
   */
  attachSlot(slot: Slot, client: PeerRelayRpc): () => void {
    // 重复 attach 同一个 client：先摘掉上一次的注册，再重挂（幂等）。
    this.attached.get(client)?.();
    return this.registerHandlers(slot, client);
  }

  /** 真正建立注册并记下取消订阅（{@link attachSlot} 的幂等壳在它外面）。 */
  private registerHandlers(slot: Slot, client: PeerRelayRpc): () => void {
    const offList = client.onReverseRequest(PEER_LIST_REMOTE_SESSIONS_METHOD, (request) => {
      void this.answerRemoteList(slot, client, request);
    });
    const offForward = client.onReverseRequest(PEER_FORWARD_MESSAGE_METHOD, (request) => {
      void this.answerForward(slot, client, request);
    });
    const detach = () => {
      offList();
      offForward();
      if (this.attached.get(client) === detach) this.attached.delete(client);
    };
    this.attached.set(client, detach);
    return detach;
  }

  /**
   * 列出**除 `sourceSlot` 之外**所有已连接环境的会话。
   *
   * 逐槽位并行查询 + 单槽位超时（{@link PEER_SLOT_LIST_TIMEOUT_MS}）；失败的槽位
   * （旧版本 `Method not found`、断线、超时）被跳过而不是让整次查询失败——「一家
   * 离线就全都看不到」比「少看到一个环境」糟糕得多（spec §7）。
   */
  async handleListRemoteSessions(
    sourceSlot: Slot,
    params: ListRemoteSessionsParams,
  ): Promise<{ sessions: RemoteSessionRow[] }> {
    const filter = (params.environment ?? "").trim().toLowerCase();
    const candidates = this.deps.listConnectedSlots().filter((slot) => {
      if (slot === sourceSlot) return false;
      if (filter === "") return true;
      // 过滤命中槽位 id 或展示标签：用户说的是「GPU 机器」，而他看到的是标签。
      return (
        slot.toLowerCase().includes(filter) || this.labelOf(slot).toLowerCase().includes(filter)
      );
    });

    const limit = normalizeLimit(params.limit);
    // 每槽位最多要 `limit` 行（服务端上限 100）；合并后再按同一 limit 截断。
    const slotParams: Record<string, unknown> = { limit: clampSlotLimit(limit) };
    if (params.project !== undefined && params.project !== "") slotParams.project = params.project;

    // 并行而非串行：串行的话一台卡住的远端会把 3 秒超时逐个累加，直接撞穿发起方
    // 的 5 秒总超时。
    const settled = await Promise.allSettled(
      candidates.map((slot) => this.listSlot(slot, slotParams)),
    );

    const sessions: RemoteSessionRow[] = [];
    for (const outcome of settled) {
      // rejected = 该槽位超时或报错：跳过它，其余环境照常返回。
      if (outcome.status === "fulfilled") sessions.push(...outcome.value);
    }
    sessions.sort((a, b) => b.updated_at - a.updated_at);
    return { sessions: sessions.slice(0, limit) };
  }

  /**
   * 把一条消息从 `sourceSlot` 的会话转发到目标槽位的会话。
   *
   * 顺序是硬要求：先判目标是否连接（未连接要**立刻**报错，不能等 15 秒超时），
   * 再查熔断计数（到顶就不该发出任何投递请求），最后才投递。
   */
  async handleForwardMessage(
    sourceSlot: Slot,
    params: ForwardMessageParams,
  ): Promise<ForwardMessageResult> {
    const targetSlot = params.to_environment;
    const target = this.connectedClient(targetSlot);
    if (target === undefined) {
      // 目标未连接：不排队、不重试、不等待——用户要的是「现在能不能发」。
      return { ok: false, error: offlineError(targetSlot) };
    }

    const key = pairKey(
      `${sourceSlot}:${params.from_thread_id}`,
      `${targetSlot}:${params.to_thread_id}`,
    );
    const count = this.exchangeCounts.get(key) ?? 0;
    if (count >= PEER_MAX_AUTO_EXCHANGES) {
      return { ok: false, error: capError() };
    }
    // 先**占位**再投递，失败再归还：检查与递增之间隔着一次 await，写成
    // 「投递成功后才 +1」的话，同一对会话并发发出的 N 条消息会全部读到同一个旧计数
    // （各自在 count=0 时通过检查），10 条并行就能一次穿过 6 次的上限——那正是熔断
    // 要防的事。占位是同步的（中间没有 await），因此不可能被插入。
    this.exchangeCounts.set(key, count + 1);

    try {
      const answer = await target.request<{ receipt?: unknown }>(PEER_DELIVER_MESSAGE_METHOD, {
        // 权威来源身份：发起方自述的 `from_*` 一律忽略（见模块头不变量 2）。
        from_environment: sourceSlot,
        from_environment_label: this.labelOf(sourceSlot),
        from_thread_id: params.from_thread_id,
        from_title: params.from_title ?? "",
        from_project: params.from_project ?? "",
        to_thread_id: params.to_thread_id,
        message: params.message,
      });
      return { ok: true, receipt: typeof answer?.receipt === "string" ? answer.receipt : "" };
    } catch (error) {
      // 投递失败必须归还额度：否则「目标离线重试几次」就被算成循环，用户还什么都没发
      // 就被锁住。
      this.releaseReservation(key);
      return { ok: false, error: messageOf(error) };
    }
  }

  /**
   * 清除包含 `(slot, threadId)` 的所有熔断计数（用户介入：发消息 / 删会话）。
   *
   * 端点精确比较而非子串匹配，避免 `local:thread-1` 连带清掉 `local:thread-10`。
   */
  resetThread(slot: Slot, threadId: string): void {
    const endpoint = `${slot}:${threadId}`;
    for (const key of [...this.exchangeCounts.keys()]) {
      if (pairEndpoints(key).includes(endpoint)) this.exchangeCounts.delete(key);
    }
  }

  /** 反向请求 `peer/listRemoteSessions`：算出结果并回帧（异常降级为空列表）。 */
  private async answerRemoteList(
    sourceSlot: Slot,
    client: PeerRelayRpc,
    request: ReverseRequestFrame,
  ): Promise<void> {
    let result: { sessions: RemoteSessionRow[] };
    try {
      result = await this.handleListRemoteSessions(sourceSlot, readListParams(request.params));
    } catch {
      // 兜底回帧：不回的话发起方要悬挂 5 秒才降级。
      result = { sessions: [] };
    }
    await respondSafely(client, request.id, result);
  }

  /** 反向请求 `peer/forwardMessage`：投递结果（含业务失败）**总是**回帧。 */
  private async answerForward(
    sourceSlot: Slot,
    client: PeerRelayRpc,
    request: ReverseRequestFrame,
  ): Promise<void> {
    let result: ForwardMessageResult;
    try {
      result = await this.handleForwardMessage(sourceSlot, readForwardParams(request.params));
    } catch (error) {
      result = { ok: false, error: messageOf(error) };
    }
    await respondSafely(client, request.id, result);
  }

  /** 单槽位的 `peer/listSessions`，带超时；行上补 `environment` 与标签。 */
  private async listSlot(
    slot: Slot,
    params: Record<string, unknown>,
  ): Promise<RemoteSessionRow[]> {
    const client = this.deps.getClient(slot);
    if (client === undefined) return [];
    const answer = await withTimeout(
      client.request<{ sessions?: unknown }>(PEER_LIST_SESSIONS_METHOD, params),
      PEER_SLOT_LIST_TIMEOUT_MS,
      slot,
    );
    const label = this.labelOf(slot);
    return readRows(slot, label, answer?.sessions);
  }

  /** 槽位「已连接」= 有客户端**且**在 connected 列表里（见 §6.2）。 */
  private connectedClient(slot: Slot): PeerRelayRpc | undefined {
    if (!this.deps.listConnectedSlots().includes(slot)) return undefined;
    return this.deps.getClient(slot);
  }

  /**
   * 归还一次在途占位（投递失败时）。
   *
   * 键在期间被 `resetThread` 删掉的话什么都不做——用户已经重置过，计数应当从零
   * 重新开始，不能因为一条迟到的失败凭空冒出 -1。
   */
  private releaseReservation(key: string): void {
    const current = this.exchangeCounts.get(key);
    if (current === undefined) return;
    if (current <= 1) this.exchangeCounts.delete(key);
    else this.exchangeCounts.set(key, current - 1);
  }

  /** 标签缺失时退化用槽位名，至少让用户看得见是哪个环境。 */
  private labelOf(slot: Slot): string {
    return this.deps.labelOf(slot) || slot;
  }
}

/** 目标未连接的文案（spec §4.2.4 逐字）。 */
function offlineError(environment: string): string {
  return `目标环境 "${environment}" 未连接，请先在桌面端连接后再重试。`;
}

/** 熔断文案（spec §6.3 逐字；数字与 {@link PEER_MAX_AUTO_EXCHANGES} 同源）。 */
function capError(): string {
  return `已达到与目标会话的连续自动交互上限（${PEER_MAX_AUTO_EXCHANGES} 次），为防止循环已暂停自动投递，请等待用户介入。`;
}

/** 回帧，吞掉发送失败：连接已死的回帧错误无处可去，不能变成未处理拒绝。 */
async function respondSafely(client: PeerRelayRpc, id: string, result: unknown): Promise<void> {
  try {
    await client.respondRaw(id, result);
  } catch {
    // 槽位在回帧前断开了：发起方的反向请求会各自超时降级，桌面端无事可做。
  }
}

/**
 * 给一次槽位查询套上超时。
 *
 * 超时后原 Promise 的结果已无人消费，必须挂上空处理器吞掉它——否则它稍后 reject
 * 时就是一条 unhandled rejection（Vitest 会直接把用例判失败）。
 */
function withTimeout<T>(promise: Promise<T>, ms: number, label: string): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => {
      promise.then(
        () => {},
        () => {},
      );
      reject(new Error(`peer/listSessions timeout after ${ms}ms (${label})`));
    }, ms);
    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error) => {
        clearTimeout(timer);
        reject(error);
      },
    );
  });
}

/** limit 归一化：非法/缺失回落到默认 30。 */
function normalizeLimit(limit: number | undefined): number {
  if (typeof limit !== "number" || !Number.isFinite(limit) || limit < 1) {
    return DEFAULT_SLOT_LIST_LIMIT;
  }
  return Math.floor(limit);
}

/** 请求单个槽位时的 limit：服务端范围 1..=100（spec §4.1）。 */
function clampSlotLimit(limit: number): number {
  return Math.min(limit, MAX_SLOT_LIST_LIMIT);
}

/**
 * 把槽位返回的 `sessions` 归一成行。
 *
 * 对端可能是旧版本或缺字段的实现：让它整体失败会使一个槽位的残缺拖掉全部结果，
 * 所以缺 `updated_at` 按 0 处理（排序时沉底），字符串字段缺省为空串。
 */
function readRows(slot: Slot, label: string, raw: unknown): RemoteSessionRow[] {
  if (!Array.isArray(raw)) return [];
  const rows: RemoteSessionRow[] = [];
  for (const item of raw) {
    if (item === null || typeof item !== "object") continue;
    const row = item as Record<string, unknown>;
    if (typeof row.thread_id !== "string" || row.thread_id === "") continue;
    const slotRow: SlotSessionRow = {
      thread_id: row.thread_id,
      title: asString(row.title),
      cwd: asString(row.cwd),
      project: asString(row.project),
      status: asString(row.status),
      updated_at: typeof row.updated_at === "number" ? row.updated_at : 0,
    };
    rows.push({ environment: slot, environment_label: label, ...slotRow });
  }
  return rows;
}

/** 反向请求载荷里的字段一律按值读，宽进严出（发起方可能是旧版本）。 */
function readListParams(raw: unknown): ListRemoteSessionsParams {
  const record = asRecord(raw);
  const params: ListRemoteSessionsParams = {};
  if (typeof record.project === "string" && record.project !== "") params.project = record.project;
  if (typeof record.environment === "string" && record.environment !== "") {
    params.environment = record.environment;
  }
  if (typeof record.limit === "number") params.limit = record.limit;
  return params;
}

/** 同 {@link readListParams}，用于 `peer/forwardMessage`。 */
function readForwardParams(raw: unknown): ForwardMessageParams {
  const record = asRecord(raw);
  return {
    from_thread_id: asString(record.from_thread_id),
    from_title: asString(record.from_title),
    from_project: asString(record.from_project),
    to_environment: asString(record.to_environment),
    to_thread_id: asString(record.to_thread_id),
    message: asString(record.message),
  };
}

function asRecord(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" ? (value as Record<string, unknown>) : {};
}

function asString(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/**
 * 从错误里取一句能展示给用户的话。
 *
 * 三种来源都要认：`Error`（JS 侧）、`{ code, message }`（JSON-RPC error 帧）、裸
 * 字符串。取不到就退一句通用文案，绝不返回 `undefined`——`{ ok: false, error }`
 * 的 `error` 是发给 app-server 再由工具结果展示给模型/用户的。
 */
function messageOf(error: unknown): string {
  if (typeof error === "string" && error !== "") return error;
  if (error !== null && typeof error === "object") {
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string" && message !== "") return message;
  }
  return "跨环境消息投递失败。";
}
