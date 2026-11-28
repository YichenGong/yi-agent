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
 * 列内**不排序**：看板的应答里没有 `enqueued_at` / `order` / `terminal_at`，
 * 想排序就得改看板的输出契约（那是另一件事）。首版按看板给的顺序原样排。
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

/** 按列分组，列内保持传入顺序（看板给的顺序就是 FIFO 顺序）。 */
export function boardColumns(
  cards: KanbanCard[],
): Record<KanbanColumn, KanbanCard[]> {
  const columns: Record<KanbanColumn, KanbanCard[]> = {
    queued: [],
    doing: [],
    needDecision: [],
    done: [],
  };
  for (const card of cards) columns[card.column].push(card);
  return columns;
}
