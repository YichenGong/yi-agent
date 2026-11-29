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
 * 列内排序：`queued` / `doing` / `needDecision` 保持看板给的顺序（那是 FIFO
 * 顺序）；只有 `done` 列按**最新完成在前**重排——排序键取 `terminalAt ??
 * enqueuedAt`，两者皆无（旧 daemon）时按传入顺序倒序兜底。`done` 列只留最新
 * {@link DONE_COLLAPSED_LIMIT} 张可见，详见 {@link visibleDoneCards}。
 */

export type KanbanColumn = "queued" | "doing" | "needDecision" | "done";

export const COLUMN_ORDER: KanbanColumn[] = [
  "queued",
  "doing",
  "needDecision",
  "done",
];

export const COLUMN_TITLES: Record<KanbanColumn, string> = {
  queued: "排队中",
  doing: "进行中",
  needDecision: "待处理",
  done: "已完成",
};

/**
 * 「已完成」列默认只展示这么多张。超过时由界面提供展开 / 收起。
 */
export const DONE_COLLAPSED_LIMIT = 10;

export interface KanbanCard {
  id: string;
  title: string;
  /** 看板原始状态串（`awaiting_merge` / `merge_queued` / …），交互按它分流。 */
  state: string;
  column: KanbanColumn;
  threadId?: string;
  /** 看板派生的展示角标：卡说 running 但会话没了。 */
  stale: boolean;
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
    const name = entry.spec_path.split("/").pop();
    if (name) return name;
  }
  return id;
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
      threadId: typeof record.thread_id === "string" ? record.thread_id : undefined,
      stale: record.stale === true,
      merging: record.merging === true,
      mergeQueuePosition,
      enqueuedAt: nonEmptyString(record.enqueued_at),
      terminalAt: nonEmptyString(record.terminal_at),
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

/**
 * 按列分组。`queued` / `doing` / `needDecision` 保持传入顺序（看板给的顺序
 * 就是 FIFO 顺序）；`done` 列按最新完成在前重排。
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
 * 手机端单列卡片的状态副标签：区分同列内的不同子状态。
 */
export function cardStatusLabel(card: KanbanCard): string {
  if (card.merging) return "合并中";
  if (card.state === "merge_queued") {
    return card.mergeQueuePosition != null
      ? `合并队列 #${card.mergeQueuePosition}`
      : "合并排队中";
  }
  switch (card.state) {
    case "pre_queued":
      return "待入队";
    case "queued":
      return "排队中";
    case "running":
      return card.stale ? "执行中 · 已失联" : "执行中";
    case "needs_you":
      return "需要处理";
    case "awaiting_merge":
      return "待合并";
    case "done":
      return "已完成";
    case "failed":
      return "失败";
    case "cancelled":
      return "已取消";
    default:
      return card.stale ? "进行中 · 已失联" : "进行中";
  }
}
