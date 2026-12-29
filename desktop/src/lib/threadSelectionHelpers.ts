/**
 * `selectThread` 的纯决策与小守卫（从 `useThreadSelection.ts` 抽出）。
 *
 * 这里只放无副作用的分支计算：把原先散在 `selectThread` 里的
 * 「缓存对账 / 运行中保护 / 远端只读尾部 / 全量 resume」判定收成可单测的
 * 纯函数，真实写入（`store.mutateThread`、看门狗、RPC）仍留在 hook 里。
 *
 * 之所以值得抽：`selectThread` 原先把 7 处早退与 6 处竞态早退模板混在
 * 一条 700 行的函数里，改一处判据很难确认其余分支没被带偏。
 */
import type { SelectPath } from "./handshakePerf";
import type { ThreadSummary } from "./protocol";
import type { Session } from "./session";
import { resolveSyncPlan, type SyncAction } from "./syncPlan";
import type { ThreadStore, ThreadView } from "./threadStore";

/**
 * `resolveRemoteSyncPlan` 的五条分支决策。
 *
 * 对应 spec §3.1 要求的 `drop` / `none` / `full` / `warm` / `readonly_tail`。
 */
export type RemoteSyncDecision =
  | "drop"
  | "none"
  | "full"
  | "warm"
  | "readonly_tail";

/** 缓存对账动作：远端且存在视图时才做；其余一律 `skip`。 */
export type CacheReconcile = "drop" | "none" | "full" | "skip";

/** `resolveRemoteSyncPlan` 的输入快照（全部由调用方在切会话当下取出）。 */
export interface RemoteSyncPlanInput {
  remote: boolean;
  threadId: string;
  plan: Map<string, { action: SyncAction; epoch: number }>;
  summary: ThreadSummary | null;
  cached: { contentEpoch: number | null; lastServerItemId: string | null; trimmed: boolean } | null;
  /** 视图当前已记录的世代（`null` 表示尚未知）。 */
  sessionContentEpoch: number | null;
  /** 会话正文刚被 LRU 回收过且内存为空。 */
  wasEvicted: boolean;
  /** `store.peek(threadId)` 是否存在。 */
  hasView: boolean;
  /** 会话正在跑 / 待审批。 */
  running: boolean;
  /** 远端订阅窗口当前是否含该会话。 */
  inWindow: boolean;
  /** 本轮连接已对该会话完成对账（`warm` 集合）。 */
  warm: boolean;
  /** 该会话有一次在途 resume。 */
  inFlightResume: boolean;
  /** `selectThread(id, { forceResume: true })`（stale_context 重同步）。 */
  forceResume: boolean;
  /** 当前是否有 client（`clientRef.current !== null`）。 */
  hasClient: boolean;
  /** 本连接已为该会话做过静默尾部补齐（`toppedUp` 集合）。 */
  toppedUp: boolean;
}

/** `resolveRemoteSyncPlan` 的输出：决策 + 对账所需的全部数据。 */
export interface RemoteSyncPlan {
  decision: RemoteSyncDecision;
  reconcile: CacheReconcile;
  /** 早退要返回的 `SelectPath`（`drop` 时为 `null`，由调用方递归/回落）。 */
  selectPath: SelectPath | null;
  /** 写入 `adoptEpoch` / `resetPagination` 的世代值（未知时为 0）。 */
  epoch: number;
  /** 需要先播种到 `session.contentEpoch` 的值（`null` = 不播种）。 */
  seedEpoch: number | null;
  /** `reconcile === "none"` 时采纳的缓存游标（`cached.lastServerItemId`）。 */
  cachedLastServerItemId: string | null;
  /** 缓存条目被裁过：把头部缺口投影成 `hasOlder` 分页态。 */
  trimmed: boolean;
  /** 判 `none` 的缓存仍需一次静默尾部补齐。 */
  noneNeedsCatchUp: boolean;
  /** 远端冷+在跑追赶读（`!inWindow && running && !forceResume`）。 */
  catchingUp: boolean;
  /** 远端静默尾部补齐读（每连接每会话一次）。 */
  silentTopUp: boolean;
  /** 桌面运行中会话的只读快照读（有 client 且无在途 resume）。 */
  snapshotRead: boolean;
  /** 视图切换早退前要把握手预取的尾部读收进当前视图。 */
  adoptPrefetch: boolean;
}

/**
 * 从服务端裁决 / 缓存 / 会话运行态推出 `selectThread` 该走哪条分支。
 *
 * 与重构前的 `selectThread` 逐分支等价：
 * - `remote && hasView`：先按 plan → summary 兜底裁决，再决定 `drop` /
 *   `none`（仅当 `cached && !wasEvicted`）/ `full`。
 * - 之后按原顺序判定终端分支：远端窗口/运行中早退 → 远端只读尾部 → 桌面
 *   运行中只读快照 → 热/在途 resume 早退 → 无 client（`unknown`）→ 全量 resume。
 * - `decision` 的优先级：`drop` > `none`（缓存有效）> 终端分支（`readonly_tail`
 *   / `warm` / `full`）。
 */
export function resolveRemoteSyncPlan(input: RemoteSyncPlanInput): RemoteSyncPlan {
  const {
    remote,
    threadId,
    plan,
    summary,
    cached,
    sessionContentEpoch,
    wasEvicted,
    hasView,
    running,
    inWindow,
    warm,
    inFlightResume,
    forceResume,
    hasClient,
    toppedUp,
  } = input;

  let reconcile: CacheReconcile = "skip";
  let epoch = 0;
  let seedEpoch: number | null = null;
  let cachedLastServerItemId: string | null = null;
  let trimmed = false;
  let noneNeedsCatchUp = false;

  if (remote && hasView) {
    const planEntry = plan.get(threadId);
    const verdict: SyncAction = planEntry?.action ?? resolveSyncPlan({ plan, summary, cached });
    epoch = planEntry?.epoch ?? summary?.content_epoch ?? 0;
    // 先把缓存已知世代记为本地已知世代：否则首见时 `contentEpoch` 为 null，
    // `full` 会被 adoptEpoch 当「首见」只记录不作废，幽灵内容留在屏上。
    if (cached?.contentEpoch != null && sessionContentEpoch === null) {
      seedEpoch = cached.contentEpoch;
    }
    if (verdict === "drop") {
      reconcile = "drop";
    } else if (verdict === "none" && cached && !wasEvicted) {
      reconcile = "none";
      cachedLastServerItemId = cached.lastServerItemId;
      trimmed = cached.trimmed;
      noneNeedsCatchUp = true;
    } else {
      reconcile = "full";
    }
  }

  // 追赶/静默补齐只在有 client 时才会真的发请求（原实现把它们包在 `if (c0)` 里）。
  const catchingUp = remote && hasClient && !inWindow && running && !forceResume;
  const silentTopUp =
    remote && hasClient && noneNeedsCatchUp && !catchingUp && !toppedUp && !forceResume;

  // `readonly_tail`：远端冷开或 `forceResume`，有界只读尾部读，不建运行环境。
  // 注意这里的 `warm` 是**对账前**的集合：对账判 `none` 时 hook 会随即
  // `warm.current.add(id)`，那条路径的判定见下方 `reconcile === "none"` 分支。
  const readonlyTail =
    remote && hasClient && !((inWindow || running) && !forceResume) && (!warm || forceResume);
  // 远端窗口/运行中早退（只切视图，必要时收下预取）。
  const remoteEarlyReturn = remote && (inWindow || running) && !forceResume;
  // 桌面运行中：看会话绝不 resume，改只读快照。
  const desktopRunning = !remote && running;
  // 热会话/在途 resume 的视图切换早退。
  const warmEarlyReturn = (warm || inFlightResume) && !forceResume;

  let decision: RemoteSyncDecision;
  let selectPath: SelectPath | null;
  if (reconcile === "drop") {
    decision = "drop";
    selectPath = null;
  } else if (reconcile === "none") {
    // 对账 `none` 在 `selectThread` 里会 `view.session.adoptEpoch(...)` 并
    // `warm.current.add(id)`（并置 `noneNeedsCatchUp`）。所以之后：
    // - 远端只读尾部守卫 `tailClient && (!warm.has(id) || forceResume)` 只可能
    //   被 `forceResume` 打开（stale_context 重读尾部）；
    // - 没有 client 时也走不到 `unknown`：`warm` 已在集合里，热会话早退先返回
    //   `cache_none`；
    // - 其余一律落到热会话早退 → `cache_none`（`noneNeedsCatchUp` 为真）。
    decision = "none";
    if (forceResume) selectPath = hasClient ? "readonly_tail" : "unknown";
    else if (remoteEarlyReturn) selectPath = running ? "running_read" : "cache_none";
    else selectPath = "cache_none";
  } else if (remoteEarlyReturn) {
    decision = "warm";
    selectPath = running ? "running_read" : "warm";
  } else if (readonlyTail) {
    decision = "readonly_tail";
    selectPath = "readonly_tail";
  } else if (desktopRunning) {
    decision = "warm";
    selectPath = "running_read";
  } else if (warmEarlyReturn) {
    decision = "warm";
    selectPath = "warm";
  } else if (!hasClient) {
    decision = "full";
    selectPath = "unknown";
  } else {
    decision = "full";
    selectPath = "full_resume";
  }

  const snapshotRead = desktopRunning && hasClient && !inFlightResume;
  const adoptPrefetch = remoteEarlyReturn;

  return {
    decision,
    reconcile,
    selectPath,
    epoch,
    seedEpoch,
    cachedLastServerItemId,
    trimmed,
    noneNeedsCatchUp,
    catchingUp,
    silentTopUp,
    snapshotRead,
    adoptPrefetch,
  };
}

/**
 * 冷会话在 `thread/resume` 之前不该刷新子 agent：服务端此刻还不认识这条
 * 线程（`threads` 表只在 resume/start 时插入），请求必被 `-32011` 拒。
 *
 * 返回 `true` 表示**跳过**这次预刷新（等 resume 成功后统一再拉一次）。
 */
export function shouldSkipPreResumeSubagentRefresh(input: {
  remote: boolean;
  warm: boolean;
  inFlightResume: boolean;
  status?: string;
}): boolean {
  return (
    !input.remote &&
    !input.warm &&
    !input.inFlightResume &&
    !(input.status === "running" || input.status === "awaiting_approval")
  );
}

/**
 * 被裁过的缓存：头部本来就不在盘上，把它投影成 `hasOlder` 分页态，
 * 冷开即可显示「加载更早消息」并按需补头。
 *
 * 游标必须是**服务端** id（`session.firstServerItemId()`），且在
 * `adoptEpoch` 之后取。未裁剪时返回 `null`（不动分页）。
 */
export function resolveCachedPagination(input: {
  trimmed: boolean;
  firstServerItemId: string | null;
}): { hasOlder: boolean; oldestItemId: string | null } | null {
  if (!input.trimmed) return null;
  return { hasOlder: true, oldestItemId: input.firstServerItemId };
}

/**
 * 握手首屏预取的尾部读只对**同一条**会话有效：`threadId` 不符时一律忽略，
 * 按常规路径重读，免得等一条不相干的读把本该显示的会话拖成空白。
 */
export function shouldReusePrefetchedTail(
  prefetched: { threadId: string } | null | undefined,
  threadId: string,
): boolean {
  return prefetched != null && prefetched.threadId === threadId;
}

/** `createSelectionAttemptGuard` 的绑定项：任一被绑定的快照不再匹配即过期。 */
export interface SelectionAttemptGuardBindings {
  threadId: string;
  /** 连接身份：`clientRef.current` 必须仍是发起时那条 client。 */
  client?: { ref: { current: unknown }; expected: unknown };
  /** 视图对象：`store.peek(threadId)` 必须仍是同一个 `ThreadView`。 */
  view?: { store: Pick<ThreadStore, "peek">; expected: ThreadView };
  /** 会话实例：视图存在且 `view.session` 仍是同一实例（`undefined` 恒视为过期）。 */
  session?: { store: Pick<ThreadStore, "peek">; expected: Session | undefined };
  /** 槽位：`activeSlotRef.current` 必须未换。 */
  slot?: { ref: { current: unknown }; expected: unknown };
  /** 在途 resume 的 correlation token（`pendingResumes.get(threadId)?.token`）。 */
  token?: { read: () => string | undefined; expected: string };
  /** 额外判据（例如 `!inFlightResume.has(id)`）。 */
  extra?: () => boolean;
  /** 一次性的完成标志（例如只读尾部的 `settled`）。 */
  isSettled?: () => boolean;
}

/**
 * 竞态早退守卫的工厂：把原本重复 6 处的
 * 「client / store / session / slot / token 是否仍然匹配」模板收成一处。
 *
 * 返回的守卫既是谓词 `guard()`（`true` = 本次 attempt 仍然有效）也可
 * `guard.expire()` 显式作废。任何一个被绑定的维度过期即返回 `false`。
 */
export type SelectionAttemptGuard = (() => boolean) & { expire: () => void };

export function createSelectionAttemptGuard(
  bindings: SelectionAttemptGuardBindings,
): SelectionAttemptGuard {
  let expired = false;
  const isCurrent = (): boolean => {
    if (expired) return false;
    if (bindings.isSettled?.() === true) return false;
    if (bindings.client && bindings.client.ref.current !== bindings.client.expected) {
      return false;
    }
    if (bindings.view && bindings.view.store.peek(bindings.threadId) !== bindings.view.expected) {
      return false;
    }
    if (bindings.session) {
      const view = bindings.session.store.peek(bindings.threadId);
      if (!view || bindings.session.expected === undefined) return false;
      if (view.session !== bindings.session.expected) return false;
    }
    if (bindings.slot && bindings.slot.ref.current !== bindings.slot.expected) return false;
    if (bindings.token && bindings.token.read() !== bindings.token.expected) {
      return false;
    }
    if (bindings.extra && !bindings.extra()) return false;
    return true;
  };
  const guard = (() => isCurrent()) as SelectionAttemptGuard;
  guard.expire = () => {
    expired = true;
  };
  return guard;
}
