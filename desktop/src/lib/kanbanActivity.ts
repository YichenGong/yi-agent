/**
 * 看板年度提交活跃度热力图纯逻辑层。
 *
 * 职责：
 * 1. 从 `kanban/board` 应答的 `activity.days` 提取每日计数；旧版 daemon 缺字段时
 *    自动回退为基于当前可见 `cards[]` 中实现卡的 `enqueuedAt` 聚合。
 * 2. 构造仿 GitHub Contribution Graph 的 53 周 × 7 天网格（周日到周六），最后
 *    一列截止到今天，未来日期留空（`date: null`）。
 * 3. 计算 5 档色阶（0..4）、月份标签（防首列重叠）与过去 365 天 3 项汇总指标。
 */

import type { KanbanCard } from "./kanbanColumns";

export type ActivityLevel = 0 | 1 | 2 | 3 | 4;

export interface ActivityDayCell {
  /** 本地日期键 `YYYY-MM-DD`；`today` 之后的未来补位格为 `null`。 */
  date: string | null;
  count: number;
  level: ActivityLevel;
  /** 0 = 周日 .. 6 = 周六 */
  weekday: number;
  /** 0..52 */
  weekIndex: number;
}

export interface ActivityMonthLabel {
  weekIndex: number;
  /** 0 = Jan .. 11 = Dec */
  monthIndex: number;
}

export interface ActivitySummary {
  totalSubmissions: number;
  activeDays: number;
  longestStreak: number;
}

export interface ActivityHeatmapData {
  weeks: ActivityDayCell[][];
  monthLabels: ActivityMonthLabel[];
  summary: ActivitySummary;
  maxCount: number;
}

const DATE_KEY_RE = /^\d{4}-\d{2}-\d{2}$/;
const TOTAL_WEEKS = 53;
const SUMMARY_WINDOW_DAYS = 365;
const MIN_MONTH_LABEL_GAP = 3;

export function formatLocalDateKey(date: Date): string {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

function startOfLocalDay(date: Date): Date {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate());
}

function addLocalDays(date: Date, delta: number): Date {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + delta);
}

/**
 * 从 `board` 载荷解析每日提交数；缺失 `activity.days` 时回退到可见实现卡。
 */
export function parseKanbanActivity(
  board: unknown,
  fallbackCards: KanbanCard[],
): Record<string, number> {
  if (board !== null && typeof board === "object") {
    const rawActivity = (board as Record<string, unknown>).activity;
    if (rawActivity !== null && typeof rawActivity === "object") {
      const rawDays = (rawActivity as Record<string, unknown>).days;
      if (rawDays !== null && typeof rawDays === "object" && !Array.isArray(rawDays)) {
        const result: Record<string, number> = {};
        for (const [key, value] of Object.entries(rawDays as Record<string, unknown>)) {
          if (
            DATE_KEY_RE.test(key) &&
            typeof value === "number" &&
            Number.isInteger(value) &&
            value > 0
          ) {
            result[key] = value;
          }
        }
        return result;
      }
    }
  }

  // 旧版 daemon 降级路径：基于可见实现卡的 `enqueuedAt` 按本地日期聚合。
  const fallback: Record<string, number> = {};
  for (const card of fallbackCards) {
    if (card.kind !== "implementation" || !card.enqueuedAt) continue;
    const parsed = new Date(card.enqueuedAt);
    if (Number.isNaN(parsed.getTime())) continue;
    const key = formatLocalDateKey(parsed);
    fallback[key] = (fallback[key] ?? 0) + 1;
  }
  return fallback;
}

/**
 * 5 档色阶算法（0..4）：低峰值（<=4）直接按数值映射，高峰值按比例四等分。
 */
export function activityLevel(count: number, maxCount: number): ActivityLevel {
  if (count <= 0) return 0;
  if (maxCount <= 4) {
    return Math.min(4, count) as ActivityLevel;
  }
  return Math.min(4, Math.max(1, Math.ceil((count / maxCount) * 4))) as ActivityLevel;
}

interface RawActivityCell {
  date: string | null;
  count: number;
  localDate: Date | null;
}

/**
 * 构造 53×7 热力图网格、月份标注与过去 365 天汇总指标。
 */
export function buildActivityHeatmap(
  days: Record<string, number>,
  todayInput: Date = new Date(),
): ActivityHeatmapData {
  const today = startOfLocalDay(todayInput);
  const todayTime = today.getTime();
  // 最后一列（第 52 列）的周日
  const lastWeekSunday = addLocalDays(today, -today.getDay());
  // 第 0 列的周日（往前 52 周）
  const gridStart = addLocalDays(lastWeekSunday, -(TOTAL_WEEKS - 1) * 7);

  // 第一遍：收集 53 周内所有有效日期与计数，计算网格内 maxCount。
  let maxCount = 0;
  const rawWeeks: RawActivityCell[][] = [];
  for (let weekIndex = 0; weekIndex < TOTAL_WEEKS; weekIndex += 1) {
    const column: RawActivityCell[] = [];
    for (let weekday = 0; weekday < 7; weekday += 1) {
      const cellDate = addLocalDays(gridStart, weekIndex * 7 + weekday);
      if (cellDate.getTime() > todayTime) {
        column.push({ date: null, count: 0, localDate: null });
      } else {
        const key = formatLocalDateKey(cellDate);
        const count = days[key] ?? 0;
        if (count > maxCount) maxCount = count;
        column.push({ date: key, count, localDate: cellDate });
      }
    }
    rawWeeks.push(column);
  }

  // 第二遍：映射色阶并计算月份标签。
  const weeks: ActivityDayCell[][] = [];
  const monthLabels: ActivityMonthLabel[] = [];

  for (let weekIndex = 0; weekIndex < TOTAL_WEEKS; weekIndex += 1) {
    const column = rawWeeks[weekIndex];
    const cells: ActivityDayCell[] = column.map((entry, weekday) => ({
      date: entry.date,
      count: entry.count,
      level: entry.date === null ? 0 : activityLevel(entry.count, maxCount),
      weekday,
      weekIndex,
    }));
    weeks.push(cells);

    // 该列中若出现某月 1 日，取该月；否则第 0 列回退为网格首格所在月份。
    const firstOfMonth = column.find(
      (entry) => entry.localDate !== null && entry.localDate.getDate() === 1,
    );
    if (firstOfMonth?.localDate) {
      monthLabels.push({
        weekIndex,
        monthIndex: firstOfMonth.localDate.getMonth(),
      });
    } else if (weekIndex === 0) {
      const firstDate = column[0].localDate;
      if (firstDate) {
        monthLabels.push({ weekIndex: 0, monthIndex: firstDate.getMonth() });
      }
    }
  }

  // 首列月份标签若与次月过近（< 3 列），隐藏首列标签避免文字重叠。
  if (
    monthLabels.length >= 2 &&
    monthLabels[1].weekIndex - monthLabels[0].weekIndex < MIN_MONTH_LABEL_GAP
  ) {
    monthLabels.shift();
  }

  // 过去 365 天（含今天：[today - 364, today]）汇总统计。
  let totalSubmissions = 0;
  let activeDays = 0;
  let longestStreak = 0;
  let currentStreak = 0;

  for (let offset = SUMMARY_WINDOW_DAYS - 1; offset >= 0; offset -= 1) {
    const d = addLocalDays(today, -offset);
    const count = days[formatLocalDateKey(d)] ?? 0;
    if (count > 0) {
      totalSubmissions += count;
      activeDays += 1;
      currentStreak += 1;
      if (currentStreak > longestStreak) longestStreak = currentStreak;
    } else {
      currentStreak = 0;
    }
  }

  return {
    weeks,
    monthLabels,
    summary: {
      totalSubmissions,
      activeDays,
      longestStreak,
    },
    maxCount,
  };
}
