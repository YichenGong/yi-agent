/**
 * 看板年度提交活跃度热力图弹窗。
 *
 * 仿 GitHub Contribution Graph：53 周 × 7 天绿色网格 + 过去一年 3 项汇总指标 +
 * 悬浮/聚焦 Tooltip。色阶走 CSS 变量 `--heatmap-0`..`--heatmap-4`，自动适配深浅主题。
 */

import { useEffect, useId, useMemo, useRef, useState } from "react";

import { useI18n } from "../lib/i18n";
import {
  type ActivityDayCell,
  type ActivityLevel,
  buildActivityHeatmap,
} from "../lib/kanbanActivity";
import { pathBasename } from "../lib/pathUtil";

export interface KanbanActivityModalProps {
  open: boolean;
  project: string;
  days: Record<string, number>;
  onClose: () => void;
  /** 仅用于测试或固定截图的基准日期；缺省取当前本地日期。 */
  today?: Date;
}

const CELL_SIZE = 11;
const CELL_GAP = 3;
const COLUMN_PITCH = CELL_SIZE + CELL_GAP;

const LEVEL_VAR: Record<ActivityLevel, string> = {
  0: "var(--heatmap-0)",
  1: "var(--heatmap-1)",
  2: "var(--heatmap-2)",
  3: "var(--heatmap-3)",
  4: "var(--heatmap-4)",
};

type MonthKey =
  | "kanban.activity.month.0"
  | "kanban.activity.month.1"
  | "kanban.activity.month.2"
  | "kanban.activity.month.3"
  | "kanban.activity.month.4"
  | "kanban.activity.month.5"
  | "kanban.activity.month.6"
  | "kanban.activity.month.7"
  | "kanban.activity.month.8"
  | "kanban.activity.month.9"
  | "kanban.activity.month.10"
  | "kanban.activity.month.11";

const MONTH_KEYS: MonthKey[] = [
  "kanban.activity.month.0",
  "kanban.activity.month.1",
  "kanban.activity.month.2",
  "kanban.activity.month.3",
  "kanban.activity.month.4",
  "kanban.activity.month.5",
  "kanban.activity.month.6",
  "kanban.activity.month.7",
  "kanban.activity.month.8",
  "kanban.activity.month.9",
  "kanban.activity.month.10",
  "kanban.activity.month.11",
];

export function KanbanActivityModal({
  open,
  project,
  days,
  onClose,
  today,
}: KanbanActivityModalProps) {
  const { t } = useI18n();
  const titleId = useId();
  const panelRef = useRef<HTMLDivElement | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [hoveredCell, setHoveredCell] = useState<ActivityDayCell | null>(null);

  const heatmap = useMemo(
    () => (open ? buildActivityHeatmap(days, today) : null),
    [open, days, today],
  );

  // 打开时聚焦弹窗、重置悬浮态，并在窄屏下默认滚到最右侧（最近月份）。
  useEffect(() => {
    if (!open) {
      setHoveredCell(null);
      return;
    }
    panelRef.current?.focus();
    const scroller = scrollRef.current;
    if (scroller) {
      scroller.scrollLeft = scroller.scrollWidth;
    }
  }, [open]);

  // Esc 关闭弹窗。
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open || !heatmap) return null;

  const projectName = pathBasename(project) || project;
  const gridWidth = heatmap.weeks.length * COLUMN_PITCH - CELL_GAP;

  const tooltipText =
    hoveredCell && hoveredCell.date
      ? hoveredCell.count > 0
        ? t("kanban.activity.tooltip.some", {
            date: hoveredCell.date,
            count: hoveredCell.count,
          })
        : t("kanban.activity.tooltip.none", { date: hoveredCell.date })
      : null;

  // Tooltip 水平对齐：靠近左右边界时防裁切。
  const tooltipLeftPx = hoveredCell
    ? hoveredCell.weekIndex * COLUMN_PITCH + CELL_SIZE / 2
    : 0;
  const tooltipTopPx = hoveredCell
    ? hoveredCell.weekday * COLUMN_PITCH - 8
    : 0;
  const tooltipAlignClass =
    hoveredCell && hoveredCell.weekIndex <= 6
      ? "translate-x-0"
      : hoveredCell && hoveredCell.weekIndex >= heatmap.weeks.length - 7
        ? "-translate-x-full"
        : "-translate-x-1/2";

  return (
    <div
      data-testid="kanban-activity-backdrop"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className="w-full max-w-[860px] rounded-xl border border-line bg-panel p-5 text-fg shadow-xl outline-none"
      >
        {/* 标题栏 */}
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <h2 id={titleId} className="truncate text-sm font-semibold text-fg">
                {t("kanban.activity.title")}
              </h2>
              <span className="shrink-0 rounded-full bg-raised px-2 py-0.5 text-[11px] text-fg-muted">
                {t("kanban.activity.subtitle")}
              </span>
            </div>
            <p className="mt-0.5 truncate text-xs text-fg-muted" title={project}>
              {projectName}
            </p>
          </div>
          <button
            type="button"
            aria-label={t("kanban.activity.close")}
            onClick={onClose}
            className="shrink-0 rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg"
          >
            ×
          </button>
        </div>

        {/* 3 项汇总指标 */}
        <div className="mt-4 grid grid-cols-3 gap-2.5">
          <div className="rounded-lg border border-line bg-surface/60 px-3 py-2">
            <div className="text-[11px] text-fg-muted">
              {t("kanban.activity.metric.total")}
            </div>
            <div className="mt-0.5 text-base font-semibold tabular-nums text-fg">
              {t("kanban.activity.metric.totalUnit", {
                count: heatmap.summary.totalSubmissions,
              })}
            </div>
          </div>
          <div className="rounded-lg border border-line bg-surface/60 px-3 py-2">
            <div className="text-[11px] text-fg-muted">
              {t("kanban.activity.metric.activeDays")}
            </div>
            <div className="mt-0.5 text-base font-semibold tabular-nums text-fg">
              {t("kanban.activity.metric.activeDaysUnit", {
                count: heatmap.summary.activeDays,
              })}
            </div>
          </div>
          <div className="rounded-lg border border-line bg-surface/60 px-3 py-2">
            <div className="text-[11px] text-fg-muted">
              {t("kanban.activity.metric.longestStreak")}
            </div>
            <div className="mt-0.5 text-base font-semibold tabular-nums text-fg">
              {t("kanban.activity.metric.longestStreakUnit", {
                count: heatmap.summary.longestStreak,
              })}
            </div>
          </div>
        </div>

        {/* 热力图网格 */}
        <div className="mt-4 rounded-lg border border-line bg-surface/60 p-3.5">
          {/* 滚动容器顶部预留 pt-5：overflow-x-auto 会让 overflow-y 也变成 auto，
              row 0（周日）的 tooltip 向上弹出时必须留出足够空间，否则会被裁切。 */}
          <div
            ref={scrollRef}
            className="overflow-x-auto pt-5 pb-1"
            onMouseLeave={() => setHoveredCell(null)}
          >
            <div className="inline-flex items-start gap-2">
              {/* 左侧星期标注：周一 / 周三 / 周五 */}
              <div
                aria-hidden="true"
                className="relative shrink-0 pt-[20px] text-[10px] leading-none text-fg-faint select-none"
                style={{ width: 22, height: 20 + 7 * COLUMN_PITCH - CELL_GAP }}
              >
                <span
                  className="absolute left-0"
                  style={{ top: 20 + 1 * COLUMN_PITCH + 1 }}
                >
                  {t("kanban.activity.weekday.mon")}
                </span>
                <span
                  className="absolute left-0"
                  style={{ top: 20 + 3 * COLUMN_PITCH + 1 }}
                >
                  {t("kanban.activity.weekday.wed")}
                </span>
                <span
                  className="absolute left-0"
                  style={{ top: 20 + 5 * COLUMN_PITCH + 1 }}
                >
                  {t("kanban.activity.weekday.fri")}
                </span>
              </div>

              {/* 右侧月份头 + 53×7 格子 */}
              <div className="relative" style={{ width: gridWidth }}>
                {/* 月份标注 */}
                <div
                  aria-hidden="true"
                  className="relative h-[16px] mb-[4px] text-[10px] text-fg-faint select-none"
                >
                  {heatmap.monthLabels.map((label) => (
                    <span
                      key={`${label.weekIndex}-${label.monthIndex}`}
                      className="absolute top-0 whitespace-nowrap"
                      style={{ left: label.weekIndex * COLUMN_PITCH }}
                    >
                      {t(MONTH_KEYS[label.monthIndex])}
                    </span>
                  ))}
                </div>

                {/* 53 周网格 */}
                <div className="relative flex" style={{ gap: CELL_GAP }}>
                  {heatmap.weeks.map((week, weekIdx) => (
                    <div
                      key={weekIdx}
                      className="flex flex-col"
                      style={{ gap: CELL_GAP }}
                    >
                      {week.map((cell) => {
                        if (cell.date === null) {
                          return (
                            <span
                              key={`${weekIdx}-${cell.weekday}`}
                              aria-hidden="true"
                              style={{ width: CELL_SIZE, height: CELL_SIZE }}
                            />
                          );
                        }
                        const label =
                          cell.count > 0
                            ? t("kanban.activity.tooltip.some", {
                                date: cell.date,
                                count: cell.count,
                              })
                            : t("kanban.activity.tooltip.none", {
                                date: cell.date,
                              });
                        return (
                          <button
                            key={cell.date}
                            type="button"
                            data-testid={`heatmap-cell-${cell.date}`}
                            data-level={cell.level}
                            aria-label={label}
                            onMouseEnter={() => setHoveredCell(cell)}
                            onFocus={() => setHoveredCell(cell)}
                            onBlur={() =>
                              setHoveredCell((prev) =>
                                prev?.date === cell.date ? null : prev,
                              )
                            }
                            style={{
                              width: CELL_SIZE,
                              height: CELL_SIZE,
                              backgroundColor: LEVEL_VAR[cell.level],
                              boxShadow:
                                "inset 0 0 0 1px var(--heatmap-cell-border)",
                            }}
                            className="block rounded-[2px] p-0 outline-none hover:ring-1 hover:ring-fg-muted focus-visible:ring-1 focus-visible:ring-fg"
                          />
                        );
                      })}
                    </div>
                  ))}

                  {/* 悬浮 Tooltip */}
                  {hoveredCell && tooltipText && (
                    <div
                      role="tooltip"
                      style={{
                        left: tooltipLeftPx,
                        top: tooltipTopPx,
                      }}
                      className={`pointer-events-none absolute z-10 -translate-y-full whitespace-nowrap rounded border border-line-strong bg-raised px-2 py-1 text-[11px] leading-none text-fg shadow-md ${tooltipAlignClass}`}
                    >
                      {tooltipText}
                    </div>
                  )}
                </div>
              </div>
            </div>
          </div>

          {/* 底部说明与图例 */}
          <div className="mt-3 flex flex-wrap items-center justify-between gap-2 text-[11px] text-fg-muted">
            <span>{t("kanban.activity.footnote")}</span>
            <div className="flex items-center gap-1 select-none">
              <span>{t("kanban.activity.legend.less")}</span>
              {([0, 1, 2, 3, 4] as ActivityLevel[]).map((level) => (
                <span
                  key={level}
                  aria-hidden="true"
                  style={{
                    width: CELL_SIZE,
                    height: CELL_SIZE,
                    backgroundColor: LEVEL_VAR[level],
                    boxShadow: "inset 0 0 0 1px var(--heatmap-cell-border)",
                  }}
                  className="inline-block rounded-[2px]"
                />
              ))}
              <span>{t("kanban.activity.legend.more")}</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
