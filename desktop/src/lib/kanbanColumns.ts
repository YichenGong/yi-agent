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
