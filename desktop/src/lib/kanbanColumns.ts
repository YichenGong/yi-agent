/**
 * 看板应答 → 四列卡片。
 *
 * 只做**形状收敛**与状态归类，不做业务判断：谁是「待处理」由看板的 `state`
 * 说。认不出的形状返回空数组——面板显示「暂无任务」比让会话页崩掉好。
 *
 * 状态映射沿用旧桌面端（`84dbd39f`）的规矩：未知状态进 `doing` 而不是
 * `done`。放进 `done` 会让人误以为完成了而漏掉，放进 `doing` 最坏只是「看着
 * 还在跑」。
 *
 * 列内排序：`queued` / `needDecision` 保持看板给的顺序（那是 FIFO 顺序）。
 * `doing` 分三档稳定排序：普通执行中 → `merging` 合并中 → `merge_queued`
 * 按队列号升序（无号排在有号之后，保持原相对顺序）。只有 `done` 列按**最新
 * 完成在前**重排——排序键取 `terminalAt ?? enqueuedAt`，两者皆无（旧 daemon）
 * 时按传入顺序倒序兜底。`done` 列只留最新 {@link DONE_COLLAPSED_LIMIT} 张可见，
 * 详见 {@link visibleDoneCards}。
 */

import { t } from "./i18n";
import { pathBasename } from "./pathUtil";

export type KanbanColumn = "queued" | "doing" | "needDecision" | "done";

export const COLUMN_ORDER: KanbanColumn[] = [
  "queued",
  "doing",
  "needDecision",
  "done",
];

/** 列标题（按当前 locale）。渲染路径调用它即可随语言切换即时更新。 */
export function getColumnTitles(): Record<KanbanColumn, string> {
  return {
    queued: t("common.kanban.column.queued"),
    doing: t("common.kanban.column.doing"),
    needDecision: t("common.kanban.column.needDecision"),
    done: t("common.kanban.column.done"),
  };
}

/** 兼容导出：模块加载时的标题。渲染路径请改用 {@link getColumnTitles}。 */
export const COLUMN_TITLES: Record<KanbanColumn, string> = getColumnTitles();

/**
 * 「已完成」列默认只展示这么多张。超过时由界面提供展开 / 收起。
 */
export const DONE_COLLAPSED_LIMIT = 10;

/** 卡片的来源：直接实现的任务，还是为某张实现卡准备的合并任务。 */
export type KanbanCardKind = "implementation" | "merge";

/** 宿主对卡片会话的观测结果。缺省即「没给」，交给界面按未知处理。 */
export type KanbanSessionObservation = "loaded" | "not_loaded" | "unknown";

/**
 * 单条前置依赖的语义状态，与看板 `dependency_items[].status` 一字不差。
 *
 * 它是**派生值**：看板从「前置卡当前在哪」实时算出，不落盘。前端只负责展示，
 * 绝不自己从 `cards[]` 重算——已归档的 `Done` 前置卡根本不在板面上。
 */
export type KanbanDependencyStatus =
  | "satisfied"
  | "waiting"
  | "failed"
  | "cancelled"
  | "missing";

/** `depends_on` 每一项的完整解析结果（含已归档前置卡，板面上找不到它却能给出标题）。 */
export interface KanbanDependencyItem {
  id: string;
  title: string;
  /** 前置卡的当前状态；已被 `purge`（`missing`）时为 `null`。 */
  state: string | null;
  /** 已归档的 `Done` 前置卡仍是 `satisfied`，但板面上不再展示。 */
  archived: boolean;
  status: KanbanDependencyStatus;
}

/** 未满足的前置条目；`reason` 是 `status` 去掉 `satisfied` 后的子集。 */
export interface KanbanBlockedByEntry {
  id: string;
  title: string;
  state: string | null;
  reason: Exclude<KanbanDependencyStatus, "satisfied">;
}

/**
 * 一张卡与「当前选中卡」的直接依赖关系。
 *
 * 放在数据层而不是组件里：桌面卡与移动卡要共用同一套取值，`ProjectKanban`
 * 也在数据层算它。
 */
export type KanbanCardRelation = "upstream" | "downstream" | null;

/** 依赖本卡的下游卡片（未归档）简要信息。 */
export interface KanbanDependentEntry {
  id: string;
  title: string;
  state: string;
}

export interface KanbanCard {
  id: string;
  title: string;
  /** 看板原始状态串（`awaiting_merge` / `merge_queued` / …），交互按它分流。 */
  state: string;
  column: KanbanColumn;
  kind: KanbanCardKind;
  threadId?: string;
  /** 发起讨论的来源会话：合并卡想「回到讨论」时用它，不一定等于执行会话。 */
  originThreadId?: string;
  specPath?: string;
  planPath?: string;
  workdir?: string;
  /** 合并卡的源分支 / 目标分支；实现卡没有。 */
  source?: string;
  base?: string;
  /** 合并卡对应的实现卡 id。 */
  originCard?: string;
  /** 失败或需要处理的原因，列内摘要与详情抽屉都读它。 */
  detail?: string;
  /** 进入合并队列的时刻；早于它无法判断等待了多久。 */
  mergeQueuedAt?: string;
  sessionObservation?: KanbanSessionObservation;
  /** 最近一次观测会话的时刻。 */
  observedAt?: string;
  /** 会话最近一次仍然活着的时刻：失联诊断用它区分「刚断」与「断很久」。 */
  lastAliveAt?: string;
  /** 看板派生的展示角标：卡说 running 但会话没了。 */
  stale: boolean;
  /** 看板派生的角标：这张失联卡的手动恢复已在待派发队列或正在执行。 */
  resumePending?: boolean;
  /** 看板说这张卡**正在**合并（`state == running` 且合并已启动）。 */
  merging: boolean;
  /**
   * 合并队列里的位置，1 起算。
   *
   * 只有真正在等的 `merge_queued` 卡才有号；正在合并的那张不占号。缺失或非法
   * （0 / 负数 / 小数 / 字符串）一律当没有，由界面回落成「合并排队中」。
   */
  mergeQueuePosition?: number;
  /**
   * 入队时刻（RFC3339）。旧版 daemon 不返回，故为可选——`done` 排序的兜底键。
   */
  enqueuedAt?: string;
  /** 终态时刻（RFC3339）。非终态卡与旧版 daemon 下缺省，为 `done` 的首选排序键。 */
  terminalAt?: string;
  /**
   * 本卡启动前必须先进入 `Done` 的前置卡 id（持久化，顺序稳定无重复）。
   *
   * 旧 daemon 不返回该字段时一律为空数组：界面行为与改版前完全一致。
   */
  dependsOn: string[];
  /** {@link dependsOn} 每一项的完整解析结果，抽屉直接渲染。 */
  dependencyItems: KanbanDependencyItem[];
  /** 未满足的前置条目；非 `queued` 或已全部满足时为空数组。 */
  blockedBy: KanbanBlockedByEntry[];
  /** 未归档且依赖本卡的下游卡片；用于「本卡阻塞了谁」的提示。 */
  dependents: KanbanDependentEntry[];
}

/** 看板的 9 个状态 → 4 列。`pre_queued` 与 `queued` 同列：都还没进会话。 */
export function columnForState(state: string): KanbanColumn {
  switch (state) {
    case "pre_queued":
    case "queued":
      return "queued";
    case "needs_you":
    case "awaiting_merge":
      return "needDecision";
    case "done":
    case "failed":
    case "cancelled":
      return "done";
    case "running":
    case "merge_queued":
      return "doing";
    default:
      return "doing";
  }
}

/** 标题回落：看板给的 `title` → `spec_path` 的文件名 → 卡片 id。 */
function titleOf(entry: Record<string, unknown>, id: string): string {
  if (typeof entry.title === "string" && entry.title.trim() !== "") {
    return entry.title;
  }
  if (typeof entry.spec_path === "string") {
    const name = pathBasename(entry.spec_path);
    if (name) return name;
  }
  return id;
}

/** `depends_on`：只收非空字符串，其余形状（数字、空串、嵌套）一律丢掉。 */
function stringIdsOf(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value
    .map(nonEmptyString)
    .filter((id): id is string => id !== undefined);
}

const DEPENDENCY_STATUSES: readonly KanbanDependencyStatus[] = [
  "satisfied",
  "waiting",
  "failed",
  "cancelled",
  "missing",
];

function dependencyStatusOf(value: unknown): KanbanDependencyStatus | undefined {
  return DEPENDENCY_STATUSES.find((status) => status === value);
}

function blockedReasonOf(
  value: unknown,
): KanbanBlockedByEntry["reason"] | undefined {
  return value === "waiting" ||
    value === "failed" ||
    value === "cancelled" ||
    value === "missing"
    ? value
    : undefined;
}

/** `state` 既可能是状态串，也可能是 `null`（被 `purge` 的前置卡）。 */
function nullableStateOf(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value.trim() : null;
}

/**
 * `dependency_items` / `blocked_by` / `dependents` 的逐条收敛。
 *
 * 认不出形状的条目**丢掉**而不是补默认值：补一个 `status: "waiting"` 出去，
 * 界面会把一张状态未知的卡说成「在等它」，比少显示一条更误导。
 */
function dependencyItemsOf(value: unknown): KanbanDependencyItem[] {
  if (!Array.isArray(value)) return [];
  const items: KanbanDependencyItem[] = [];
  for (const entry of value) {
    if (typeof entry !== "object" || entry === null) continue;
    const record = entry as Record<string, unknown>;
    const id = nonEmptyString(record.id);
    const status = dependencyStatusOf(record.status);
    if (id === undefined || status === undefined) continue;
    items.push({
      id,
      title: typeof record.title === "string" ? record.title : id,
      state: nullableStateOf(record.state),
      archived: record.archived === true,
      status,
    });
  }
  return items;
}

function blockedByOf(value: unknown): KanbanBlockedByEntry[] {
  if (!Array.isArray(value)) return [];
  const entries: KanbanBlockedByEntry[] = [];
  for (const entry of value) {
    if (typeof entry !== "object" || entry === null) continue;
    const record = entry as Record<string, unknown>;
    const id = nonEmptyString(record.id);
    const reason = blockedReasonOf(record.reason);
    if (id === undefined || reason === undefined) continue;
    entries.push({
      id,
      title: typeof record.title === "string" ? record.title : id,
      state: nullableStateOf(record.state),
      reason,
    });
  }
  return entries;
}

function dependentsOf(value: unknown): KanbanDependentEntry[] {
  if (!Array.isArray(value)) return [];
  const entries: KanbanDependentEntry[] = [];
  for (const entry of value) {
    if (typeof entry !== "object" || entry === null) continue;
    const record = entry as Record<string, unknown>;
    const id = nonEmptyString(record.id);
    if (id === undefined) continue;
    entries.push({
      id,
      title: typeof record.title === "string" ? record.title : id,
      state: typeof record.state === "string" ? record.state : "",
    });
  }
  return entries;
}

export function toCards(board: unknown): KanbanCard[] {
  if (typeof board !== "object" || board === null) return [];
  const raw = (board as { cards?: unknown }).cards;
  if (!Array.isArray(raw)) return [];

  const cards: KanbanCard[] = [];
  for (const entry of raw) {
    if (typeof entry !== "object" || entry === null) continue;
    const record = entry as Record<string, unknown>;
    const id = record.id;
    if (typeof id !== "string") continue;
    const state = typeof record.state === "string" ? record.state : "";
    // 队列号只认正整数：后端给 null 表示「不在队列」，而 0 / 负数 / 小数 /
    // 字符串都只可能是契约漂移。与其把 `#0` 摆到用户面前，不如当成没有号。
    const rawPosition = record.merge_queue_position;
    const mergeQueuePosition =
      typeof rawPosition === "number" &&
      Number.isInteger(rawPosition) &&
      rawPosition >= 1
        ? rawPosition
        : undefined;
    cards.push({
      id,
      title: titleOf(record, id),
      state,
      column: columnForState(state),
      // 只认契约里的两个字面量：其它值（含旧 daemon 的缺失）都当实现卡。
      kind: record.kind === "merge" ? "merge" : "implementation",
      threadId: nonEmptyString(record.thread_id),
      originThreadId: nonEmptyString(record.origin_thread_id),
      specPath: nonEmptyString(record.spec_path),
      planPath: nonEmptyString(record.plan_path),
      workdir: nonEmptyString(record.workdir),
      source: nonEmptyString(record.source),
      base: nonEmptyString(record.base),
      originCard: nonEmptyString(record.origin_card),
      detail: nonEmptyString(record.detail),
      mergeQueuedAt: nonEmptyString(record.merge_queued_at),
      sessionObservation: sessionObservationOf(record.session_observation),
      observedAt: nonEmptyString(record.observed_at),
      lastAliveAt: nonEmptyString(record.last_alive_at),
      stale: record.stale === true,
      resumePending: record.resume_pending === true,
      merging: record.merging === true,
      mergeQueuePosition,
      enqueuedAt: nonEmptyString(record.enqueued_at),
      terminalAt: nonEmptyString(record.terminal_at),
      dependsOn: stringIdsOf(record.depends_on),
      dependencyItems: dependencyItemsOf(record.dependency_items),
      blockedBy: blockedByOf(record.blocked_by),
      dependents: dependentsOf(record.dependents),
    });
  }
  return cards;
}

/**
 * 看板顶层的「合并被卡住」视图。
 *
 * 两种卡法，用户该做的事完全不同，所以做成可区分联合而不是一个布尔：
 *
 * - `uncertain`：有一条真实存在、内容可读的合并记录停在 `uncertain`。它**可以
 *   在线解锁**（`kanban/mergeRecover`），需要 `cardId` + `actionId` 两个坐标。
 * - `corrupt`：盘上的记录/持有者读不出来（坏 JSON、孤儿 holder）。界面能做的
 *   只有解释原因，绝不提供一键删除——删掉一份读不懂的安全门等于放行第二次合并。
 *
 * `phase` 为 `pending` / `accepted` 时**不是**阻塞：那是一次正常进行中的合并，
 * 卡片上照常显示「合并中」即可。
 */
export type KanbanMergeBlock =
  | {
      kind: "uncertain";
      cardId: string;
      actionId: string;
      threadId?: string;
      reason?: string;
    }
  | { kind: "corrupt"; reason: string };

/** 非空字符串才有意义；空白与错类型一律当成「没给」。 */
function nonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() !== ""
    ? value.trim()
    : undefined;
}

/**
 * 从整份看板应答里取出「合并被卡住」的视图。
 *
 * 优先级：可解锁的 `uncertain` 高于不可自动处理的 `corrupt`——同一份应答里两者
 * 都在只可能是后端拼装出错，此时**能做事的那条**更该被摆出来。
 *
 * `uncertain` 缺 `card_id` / `action_id` 时退化成 `null` 而不是半个 block：解锁
 * 调用两个坐标缺一不可，交半个出去只会让按钮点下去必然报错。
 */
export function parseMergeBlock(board: unknown): KanbanMergeBlock | null {
  if (typeof board !== "object" || board === null) return null;
  const record = board as {
    merge_attempt?: unknown;
    merge_blocked_reason?: unknown;
  };

  const attempt = record.merge_attempt;
  if (typeof attempt === "object" && attempt !== null) {
    const entry = attempt as Record<string, unknown>;
    if (entry.phase === "uncertain") {
      const cardId = nonEmptyString(entry.card_id);
      const actionId = nonEmptyString(entry.action_id);
      if (cardId !== undefined && actionId !== undefined) {
        return {
          kind: "uncertain",
          cardId,
          actionId,
          threadId: nonEmptyString(entry.thread_id),
          reason: nonEmptyString(entry.reason),
        };
      }
    }
  }

  const blocked = nonEmptyString(record.merge_blocked_reason);
  if (blocked !== undefined) return { kind: "corrupt", reason: blocked };

  return null;
}

/** 时间串 → 毫秒；缺失或无法解析（`NaN` / 非有限）时为 `null`。 */
function parseTimestampMs(raw: string | undefined): number | null {
  if (raw === undefined) return null;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

/** 「已完成」列的排序键：终态时刻优先，缺省回退到入队时刻。 */
function doneTimestampMs(card: KanbanCard): number | null {
  return parseTimestampMs(card.terminalAt) ?? parseTimestampMs(card.enqueuedAt);
}

/** `doing` 列的三档：0 普通执行中、1 合并中、2 合并队列等待。 */
function doingSortBucket(card: KanbanCard): 0 | 1 | 2 {
  if (card.merging) return 1;
  if (card.state === "merge_queued") return 2;
  return 0;
}

/**
 * 按列分组。`queued` / `needDecision` 保持传入顺序（看板给的顺序就是 FIFO
 * 顺序）；`doing` 按 {@link doingSortBucket} 分档稳定排序，队列档内按
 * `mergeQueuePosition` 升序；`done` 列按最新完成在前重排。
 *
 * `doing` 的档内规则：
 * - 普通执行中 / 合并中：保持传入相对顺序；
 * - 合并队列：有号按号升序，都有号相等或无号时保持传入相对顺序；
 *   有号的排在没号的之前（没号的通常来自旧 daemon，位置未知）。
 *
 * `done` 的降序规则：
 * - 两边都有时间戳且不等：毫秒数大的在前；
 * - 一边有时间戳一边没有：有时间的在前；
 * - 都没有或相等：按传入下标倒序（旧 daemon 无时间字段时，后入队的仍在前）。
 */
export function boardColumns(
  cards: KanbanCard[],
): Record<KanbanColumn, KanbanCard[]> {
  const columns: Record<KanbanColumn, KanbanCard[]> = {
    queued: [],
    doing: [],
    needDecision: [],
    done: [],
  };
  const doneIndexed: Array<{
    card: KanbanCard;
    index: number;
    ms: number | null;
  }> = [];
  for (let index = 0; index < cards.length; index += 1) {
    const card = cards[index];
    if (card.column === "done") {
      doneIndexed.push({ card, index, ms: doneTimestampMs(card) });
    } else {
      columns[card.column].push(card);
    }
  }
  doneIndexed.sort((left, right) => {
    if (left.ms !== null && right.ms !== null && left.ms !== right.ms) {
      return right.ms - left.ms;
    }
    if (left.ms !== null && right.ms === null) return -1;
    if (left.ms === null && right.ms !== null) return 1;
    return right.index - left.index;
  });
  columns.done = doneIndexed.map((item) => item.card);

  const doingIndexed = columns.doing.map((card, index) => ({
    card,
    index,
    bucket: doingSortBucket(card),
  }));
  doingIndexed.sort((left, right) => {
    if (left.bucket !== right.bucket) return left.bucket - right.bucket;
    if (left.bucket === 2) {
      const lp = left.card.mergeQueuePosition ?? null;
      const rp = right.card.mergeQueuePosition ?? null;
      if (lp !== null && rp !== null && lp !== rp) return lp - rp;
      if (lp !== null && rp === null) return -1;
      if (lp === null && rp !== null) return 1;
    }
    return left.index - right.index;
  });
  columns.doing = doingIndexed.map((item) => item.card);
  return columns;
}

/**
 * 「已完成」列的可见切片：折叠时只留最新 {@link DONE_COLLAPSED_LIMIT} 张，
 * 展开时全部返回。纯函数，展开态由调用方持有。
 */
export function visibleDoneCards(
  done: KanbanCard[],
  expanded: boolean,
): KanbanCard[] {
  return expanded ? done : done.slice(0, DONE_COLLAPSED_LIMIT);
}

/**
 * 子状态的视觉语义：文案 + 色调 + 是否要用户关注。
 *
 * 桌面端与移动端必须共用同一套定义，否则同一种状态在两个视口里会说法不一。
 * `tone` 只决定色点 / 轻描边用哪个 `--trace-*` token；正文文字仍走
 * `fg` / `fg-muted`，保证深浅两个主题都够对比度。
 */
export type KanbanStatusTone =
  | "neutral"
  | "info"
  | "warning"
  | "danger"
  | "success";

export interface KanbanStatusMeta {
  label: string;
  tone: KanbanStatusTone;
  /** 是否需要用户关注（驱动「需关注」筛选与角标）。 */
  needsAttention: boolean;
}

/**
 * 卡片子状态 → 文案 / 色调 / 是否需要关注。
 *
 * `merging` 压过 `state`：后端在合并时状态仍是 `running`，但界面上「合并中」
 * 比「执行中」信息量大得多。随后按状态分流，未知状态沿用旧的兜底文案，避免
 * 后端加状态时界面出现空白徽章。
 */
/**
 * `queued` 的三种子态。阻塞不新增状态值：它由 `blocked_by` 实时派生。
 *
 * - 无未满足前置：维持「排队中」+ 中性色。
 * - 全为 `waiting`：改说「等待前置」。仍是 neutral——那是正常排队，不是要人
 *   介入的 `warning`，否则「需关注」会被正常的队列噪声淹没。
 * - 含 `failed` / `cancelled` / `missing`：单一原因精确提示，红色且计入
 *   「需关注」；混合异常统一说「前置异常」。
 */
function queuedStatusMeta(card: KanbanCard): KanbanStatusMeta {
  // 旧 daemon 可能不带新字段；缺字段等价于「没有阻塞」。
  const blockedBy = card.blockedBy ?? [];
  if (blockedBy.length === 0) {
    return {
      label: t("common.kanban.status.queued"),
      tone: "neutral",
      needsAttention: false,
    };
  }
  const abnormalReasons = new Set(
    blockedBy
      .map((entry) => entry.reason)
      .filter((reason) => reason !== "waiting"),
  );
  if (abnormalReasons.size === 0) {
    return {
      label: t("common.kanban.status.waitingDeps"),
      tone: "neutral",
      needsAttention: false,
    };
  }
  // 精确提示只在「未满足前置只说了这一件事」时成立：混着两种异常原因，或旁边
  // 还有正常等待的项（那项不异常），任何单一措辞都会漏掉一半事实，统一说
  // 「前置异常」。反之，两条都 `failed` 仍只有一种异常原因，精确提示不必退化。
  if (abnormalReasons.size > 1 || blockedBy.some((entry) => entry.reason === "waiting")) {
    return {
      label: t("common.kanban.status.depAbnormal"),
      tone: "danger",
      needsAttention: true,
    };
  }
  const [reason] = abnormalReasons;
  const label =
    reason === "failed"
      ? t("common.kanban.status.depFailed")
      : reason === "cancelled"
        ? t("common.kanban.status.depCancelled")
        : t("common.kanban.status.depMissing");
  return { label, tone: "danger", needsAttention: true };
}

/**
 * `queued` 卡是否处于「等待前置」子态：有未满足前置，且每一条都只是正常等待。
 *
 * 列表徽章旁边的链条图标靠它决定是否渲染——不从文案反推（文案会随语言变），
 * 也不从 `blockedBy.length > 0` 推断（异常阻塞是另一档，图标与红色描述冲突）。
 */
export function isWaitingOnDependencies(card: KanbanCard): boolean {
  // 只认 `queued`：状态行说「执行中 / 合并中」时挂一个等前置的链条图标
  // 自相矛盾。生产快照里非 `queued` 卡的 `blocked_by` 本就是空的，这道
  // 守卫是给陈旧 / 脏数据用的。
  if (card.state !== "queued" || card.merging) return false;
  const blockedBy = card.blockedBy ?? [];
  return blockedBy.length > 0 && blockedBy.every((entry) => entry.reason === "waiting");
}

export function cardStatusMeta(card: KanbanCard): KanbanStatusMeta {
  if (card.merging) {
    return { label: t("common.kanban.status.merging"), tone: "info", needsAttention: false };
  }
  if (card.state === "merge_queued") {
    return {
      label:
        card.mergeQueuePosition != null
          ? t("common.kanban.status.mergeQueuedPosition", {
              position: card.mergeQueuePosition,
            })
          : t("common.kanban.status.mergeQueued"),
      tone: "info",
      needsAttention: false,
    };
  }
  switch (card.state) {
    case "pre_queued":
      return {
        label: t("common.kanban.status.preQueued"),
        tone: "neutral",
        needsAttention: false,
      };
    case "queued":
      return queuedStatusMeta(card);
    case "running":
      return card.stale
        ? {
            label: t("common.kanban.status.runningStale"),
            tone: "warning",
            needsAttention: true,
          }
        : { label: t("common.kanban.status.running"), tone: "info", needsAttention: false };
    case "needs_you":
      return { label: t("common.kanban.status.needsYou"), tone: "warning", needsAttention: true };
    case "awaiting_merge":
      return {
        label: t("common.kanban.status.awaitingMerge"),
        tone: "warning",
        needsAttention: true,
      };
    case "done":
      return { label: t("common.kanban.status.done"), tone: "success", needsAttention: false };
    case "failed":
      return { label: t("common.kanban.status.failed"), tone: "danger", needsAttention: true };
    case "cancelled":
      return {
        label: t("common.kanban.status.cancelled"),
        tone: "neutral",
        needsAttention: false,
      };
    default:
      return card.stale
        ? { label: t("common.kanban.status.doingStale"), tone: "warning", needsAttention: true }
        : { label: t("common.kanban.status.doing"), tone: "info", needsAttention: false };
  }
}

/**
 * 单条前置状态的展示文案：抽屉、tooltip 与 TUI 共用同一套说法。
 *
 * 归并到「等待」三档而不是逐状态罗列：用户要回答的是「它卡在哪一步」，而不是
 * 复述看板状态机。
 */
export function dependencyStateLabel(entry: {
  state: string | null;
  status: KanbanDependencyStatus;
}): string {
  switch (entry.status) {
    case "satisfied":
      return t("common.kanban.status.done");
    case "failed":
      return t("common.kanban.status.failed");
    case "cancelled":
      return t("common.kanban.status.cancelled");
    case "missing":
      return t("kanban.deps.reasonMissing");
    case "waiting":
      switch (entry.state) {
        case "pre_queued":
          return t("common.kanban.status.preQueued");
        case "queued":
          return t("common.kanban.status.queued");
        case "running":
          return t("common.kanban.status.running");
        case "needs_you":
          return t("common.kanban.status.needsYou");
        case "awaiting_merge":
          return t("common.kanban.status.awaitingMerge");
        case "merge_queued":
          return t("common.kanban.status.mergeQueued");
        // 终态也要逐个说出真实名字：下游清单给每行传 `status: "waiting"` 只是
        // 因为「它能不能开跑」对下游没有意义，并不代表这张卡真在等谁。少了这三
        // 行，一张已完成的卡会被说成「等待前置」，看起来像还卡着别人。
        case "done":
          return t("common.kanban.status.done");
        case "failed":
          return t("common.kanban.status.failed");
        case "cancelled":
          return t("common.kanban.status.cancelled");
        default:
          return t("common.kanban.status.waitingDeps");
      }
  }
}

/** 异常原因的人话（嵌进摘要）：`已失败` / `已取消` / `已删除`。 */
function abnormalReasonLabel(
  reason: Exclude<KanbanDependencyStatus, "satisfied" | "waiting">,
): string {
  switch (reason) {
    case "failed":
      return t("kanban.deps.reasonFailed");
    case "cancelled":
      return t("kanban.deps.reasonCancelled");
    case "missing":
      return t("kanban.deps.reasonMissing");
  }
}

/**
 * 卡片列表里的紧凑依赖摘要行。
 *
 * 无未满足前置时返回 `null`——没有依赖的普通卡一行都不多出来，零视觉噪音。
 * 异常项排在首位：用户第一眼要看到的是「这张卡不会自己开跑了」，而不是
 * 「还有三项在正常排队」。
 */
export function cardDependencySummary(card: KanbanCard): {
  text: string;
  tooltip: string;
  abnormal: boolean;
} | null {
  const blockedBy = card.blockedBy ?? [];
  if (blockedBy.length === 0) return null;
  const abnormal = blockedBy.filter((entry) => entry.reason !== "waiting");
  const waiting = blockedBy.filter((entry) => entry.reason === "waiting");
  const ordered = [...abnormal, ...waiting];
  const tooltip = ordered
    .map((entry) =>
      t("kanban.deps.tooltipLine", {
        title: entry.title,
        state: dependencyStateLabel({
          state: entry.state,
          status: entry.reason,
        }),
      }),
    )
    .join("\n");

  if (abnormal.length === 0) {
    const [first] = ordered;
    return {
      text:
        ordered.length === 1
          ? t("kanban.deps.waitingOne", { title: first.title })
          : t("kanban.deps.waitingMany", {
              title: first.title,
              // 规格 §4.1.2 的 N 是**未满足前置总数**（「等「A」等 3 项合并」），
              // 不是「除首项外还有几项」。异常摘要里的「另等 M 项」才是剩余数。
              count: ordered.length,
            }),
      tooltip,
      abnormal: false,
    };
  }

  // 摘要只用一种原因措辞：混合异常时挑第一项说明，剩余项交给计数与 tooltip。
  const [first] = abnormal;
  const reason = abnormalReasonLabel(first.reason as Exclude<KanbanDependencyStatus, "satisfied" | "waiting">);
  const others = ordered.length - 1;
  return {
    text:
      others === 0
        ? t("kanban.deps.abnormalOne", { title: first.title, reason })
        : t("kanban.deps.abnormalMany", { title: first.title, reason, count: others }),
    tooltip,
    abnormal: true,
  };
}

/**
 * 可作为 `card` 前置的候选卡。
 *
 * 这里做一次与服务端同构的图可达性过滤，保证「可选即可提交」；服务端仍会兜底
 * 校验，前端这层只是为了不让用户点出一个必然失败的选项。
 *
 * 过滤：自身、`pre_queued`、已在 `depends_on` 里的、以及沿 `depends_on` 能走回
 * `card.id` 的（会成环）。只走 `allCards`，看不到的 id 当成无出边。
 */
export function eligibleDependencyCandidates(
  card: KanbanCard,
  allCards: KanbanCard[],
): KanbanCard[] {
  const existing = new Set(card.dependsOn ?? []);
  const byId = new Map(allCards.map((entry) => [entry.id, entry]));

  /** `from` 沿 `depends_on` 是否可达 `target`。 */
  const reaches = (from: string, target: string): boolean => {
    const seen = new Set<string>();
    const stack = [from];
    while (stack.length > 0) {
      const current = stack.pop()!;
      if (current === target) return true;
      if (seen.has(current)) continue;
      seen.add(current);
      const node = byId.get(current);
      if (node === undefined) continue;
      for (const next of node.dependsOn) {
        if (!seen.has(next)) stack.push(next);
      }
    }
    return false;
  };

  return allCards.filter((candidate) => {
    if (candidate.id === card.id) return false;
    if (candidate.state === "pre_queued") return false;
    if (existing.has(candidate.id)) return false;
    // 把 candidate 加成 card 的前置后，若 candidate 已能走回 card，就成环。
    return !reaches(candidate.id, card.id);
  });
}

/** 状态副标签。保留为独立导出，旧调用点不必改成解构 `cardStatusMeta`。 */
export function cardStatusLabel(card: KanbanCard): string {
  return cardStatusMeta(card).label;
}

/** 这张卡是否需要用户关注：等价于 {@link cardStatusMeta} 的判定。 */
export function isCardAttention(card: KanbanCard): boolean {
  return cardStatusMeta(card).needsAttention;
}

/**
 * 卡片主时间戳：决定列内右对齐显示哪一刻。
 *
 * `done` 列看完成时刻（排序也用这个键），排队的合并卡看进队时刻——用户关心
 * 的都是「什么时候发生的那件事」，而不是最初入队的时间。
 */
export function cardPrimaryTimestamp(card: KanbanCard): string | undefined {
  if (card.column === "done") return card.terminalAt ?? card.enqueuedAt;
  if (card.state === "merge_queued") {
    return card.mergeQueuedAt ?? card.enqueuedAt;
  }
  return card.enqueuedAt;
}

/**
 * 相对时间：列里显示「3 分钟前」比一长串 RFC3339 好扫。
 *
 * 超过 30 天退回 `YYYY-MM-DD`：那时「N 天前」已经失去精度感，具体日期更有用。
 * 缺失或解析不了返回 `null`，由调用方决定不渲染——不要编一个「刚刚」出来。
 */
export function formatRelativeTime(
  iso: string | undefined,
  nowMs = Date.now(),
): string | null {
  const ms = parseTimestampMs(iso);
  if (ms === null) return null;
  const deltaMs = nowMs - ms;
  if (deltaMs < 60_000) return t("common.time.justNow");
  if (deltaMs < 3_600_000) return t("common.time.minutesAgo", { count: Math.floor(deltaMs / 60_000) });
  if (deltaMs < 86_400_000) return t("common.time.hoursAgo", { count: Math.floor(deltaMs / 3_600_000) });
  if (deltaMs < 30 * 86_400_000) {
    return t("common.time.daysAgo", { count: Math.floor(deltaMs / 86_400_000) });
  }
  const date = new Date(ms);
  const month = String(date.getUTCMonth() + 1).padStart(2, "0");
  const day = String(date.getUTCDate()).padStart(2, "0");
  return `${date.getUTCFullYear()}-${month}-${day}`;
}

/**
 * 顶栏搜索 + 「需关注」筛选。
 *
 * 查询串去掉首尾空白再转小写，对标题、原因、id、分支与状态文案做子串匹配：
 * 用户记得的往往是「那个 OOM 的」或「待合并那几张」，而不是卡片 id。
 */
export function filterCards(
  cards: KanbanCard[],
  query: string,
  onlyAttention: boolean,
): KanbanCard[] {
  const needle = query.trim().toLowerCase();
  return cards.filter((card) => {
    if (onlyAttention && !isCardAttention(card)) return false;
    if (needle === "") return true;
    const haystacks = [
      card.title,
      card.detail,
      card.id,
      card.source,
      card.base,
      cardStatusMeta(card).label,
    ];
    return haystacks.some(
      (field) => field !== undefined && field.toLowerCase().includes(needle),
    );
  });
}

/** 看板排空状态：队列暂时不派发新任务时，用户需要知道为什么。 */
export type KanbanDrainState =
  | { state: "idle" }
  | { state: "other_plugin" }
  | { state: "draining"; phase?: string }
  | { state: "unknown"; detail?: string };

/** 同名 Skill 出现在多个目录：看起来能用，实际全是旧版本。 */
export interface KanbanConflict {
  name: string;
  paths: string[];
}

/** 看板顶层健康字段。旧 daemon 缺这些字段时全部按「没有」处理。 */
export interface KanbanBoardMeta {
  launchBlocked?: string;
  drain?: KanbanDrainState;
  conflicts: KanbanConflict[];
}

/** `session_observation` 只认三个字面量，其余（含缺失）当没给。 */
function sessionObservationOf(value: unknown): KanbanSessionObservation | undefined {
  return value === "loaded" || value === "not_loaded" || value === "unknown"
    ? value
    : undefined;
}

function drainStateOf(value: unknown): KanbanDrainState | undefined {
  if (typeof value !== "object" || value === null) return undefined;
  const record = value as Record<string, unknown>;
  switch (record.state) {
    case "idle":
      return { state: "idle" };
    case "other_plugin":
      return { state: "other_plugin" };
    case "draining":
      return { state: "draining", phase: nonEmptyString(record.phase) };
    case "unknown":
      return { state: "unknown", detail: nonEmptyString(record.detail) };
    default:
      return undefined;
  }
}

/**
 * 看板顶层的健康字段收敛。
 *
 * 缺字段（旧 daemon）与形状漂移一律折成「没有」：这里任何一条读错都只会让
 * 界面多一块看不懂的提示，不如少显示一块。
 */
export function parseBoardMeta(board: unknown): KanbanBoardMeta {
  if (typeof board !== "object" || board === null) return { conflicts: [] };
  const record = board as Record<string, unknown>;

  const conflicts: KanbanConflict[] = [];
  if (Array.isArray(record.conflicts)) {
    for (const entry of record.conflicts) {
      if (typeof entry !== "object" || entry === null) continue;
      const conflict = entry as Record<string, unknown>;
      const name = nonEmptyString(conflict.name);
      // 没有名字的冲突没法解释给用户听，路径也拼不出「哪两个版本打架」。
      if (name === undefined) continue;
      const paths = Array.isArray(conflict.paths)
        ? conflict.paths
            .map(nonEmptyString)
            .filter((path): path is string => path !== undefined)
        : [];
      conflicts.push({ name, paths });
    }
  }

  return {
    launchBlocked: nonEmptyString(record.launch_blocked),
    drain: drainStateOf(record.drain),
    conflicts,
  };
}
