import { useEffect, useState, type ReactNode } from "react";
import { formatWorkDuration } from "../lib/formatDuration";
import { useI18n } from "../lib/i18n";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import type { TurnTiming } from "../lib/turnProcessGroup";

/**
 * 一整个回合的「可折叠执行过程」容器（experimental `collapsible_turn_process`）。
 *
 * 设计见 spec §3.5：
 * - 进行中：标题栏是一个脉动指示点 + 实时递增计时（`setInterval` 每 1s 刷新，
 *   且只在 `isActive === true` 且有 `startedAt` 时运行，零空闲开销）。
 * - 已完成：标题栏展示本回合开发耗时；无耗时的旧历史优雅降级为步数文案。
 * - `expanded === false` 时**不挂载** `children`（折叠态 DOM 只剩一个按钮）。
 * - 外壳只挂 `data-turn-process-fold` / `data-collapsed`，**绝不**输出
 *   `data-item-id` / `data-item-index` / `data-transcript-region`——三件行属性
 *   的唯一来源仍然是 `ChatItem`（spec §3.5.3）。
 */
export interface TurnProcessFoldProps {
  groupKey: string;
  isActive: boolean;
  expanded: boolean;
  onToggle: () => void;
  timing: TurnTiming | null;
  stepCount: number;
  toolCallCount: number;
  children: ReactNode;
}

/**
 * 当前实时耗时读数（ms）；`null` 表示没有可用的实时计时源。
 *
 * 初始值在挂载/`startedAt` 变化时按 `Date.now()` 现算；计时器只读它并整秒刷新，
 * 所以第一次渲染就与真实开始时刻对齐（重连后从服务端 `started_at` 续接不归零）。
 */
function useLiveElapsed(startedAt: number | null, enabled: boolean): number | null {
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (startedAt === null) return;
    // 立即对齐一次：`startedAt` 变化后到下一个 tick 之前也不该显示旧读数。
    // 文本读数不跟随 `prefers-reduced-motion`：减少动态只关动画，不冻结耗时。
    setNow(Date.now());
    if (!enabled) return;
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [startedAt, enabled]);

  if (startedAt === null) return null;
  return Math.max(0, now - startedAt);
}

export function TurnProcessFold({
  groupKey,
  isActive,
  expanded,
  onToggle,
  timing,
  stepCount,
  toolCallCount,
  children,
}: TurnProcessFoldProps) {
  const { t, locale } = useI18n();
  const reduced = prefersReducedMotion();

  const startedAt = isActive && timing?.startedAt != null ? timing.startedAt : null;
  const liveElapsed = useLiveElapsed(startedAt, startedAt !== null);

  // 实时耗时优先用本地读数（仅在 `isActive` 且 `startedAt` 可用时存在）；
  // 静态和活跃共用同一个来源，避免 `isActive` 在 `turn/completed` 翻转的那一帧
  // 出现「实时值 -> 旧静态值」的回跳。
  const liveText =
    liveElapsed !== null ? formatWorkDuration(liveElapsed, locale) : null;

  const settledDurationMs =
    timing?.durationMs ??
    (timing?.startedAt != null && timing?.completedAt != null
      ? Math.max(0, timing.completedAt - timing.startedAt)
      : null);

  let title: string;
  if (isActive) {
    title =
      liveText !== null
        ? t("chat.turnProcess.working", { duration: liveText })
        : t("chat.turnProcess.workingNoTimer");
  } else if (liveText !== null) {
    title = t("chat.turnProcess.completedWithDuration", { duration: liveText });
  } else if (settledDurationMs !== null) {
    title = t("chat.turnProcess.completedWithDuration", {
      duration: formatWorkDuration(settledDurationMs, locale),
    });
  } else {
    title = t("chat.turnProcess.completedStepsOnly", { count: stepCount });
  }

  // 步数副标签：进行中时可能还在增长，只在有工具调用时显示，避免零信息噪声。
  const showStepsMeta = toolCallCount > 0;
  const stepsMeta = t("chat.turnProcess.stepsMeta", { count: toolCallCount });

  return (
    <div
      data-turn-process-fold={groupKey}
      data-collapsed={expanded ? "false" : "true"}
      className="my-1 self-start"
    >
      <button
        type="button"
        aria-expanded={expanded}
        aria-label={t("chat.turnProcess.toggleAria")}
        onClick={onToggle}
        className="flex w-full max-w-full items-center gap-1.5 rounded-md border border-line bg-raised/40 px-2.5 py-1 text-left text-xs text-fg-muted transition-colors hover:bg-raised/70"
      >
        <span aria-hidden="true" className="shrink-0">
          {expanded ? "▾" : "▸"}
        </span>
        {isActive && (
          <span
            aria-hidden="true"
            data-turn-process-spinner=""
            className={[
              "size-2 shrink-0 rounded-full bg-trace-warning",
              !reduced ? "motion-safe:animate-pulse" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          />
        )}
        <span className="min-w-0 flex-1 truncate">{title}</span>
        {showStepsMeta && (
          <span
            data-turn-process-steps=""
            className="shrink-0 text-[11px] text-fg-faint"
          >
            {stepsMeta}
          </span>
        )}
      </button>
      {expanded && (
        <div
          data-turn-process-body=""
          className="mt-1 ml-2 border-l border-line pl-2.5"
        >
          {children}
        </div>
      )}
    </div>
  );
}
