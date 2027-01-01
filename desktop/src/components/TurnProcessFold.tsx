import { useEffect, useState, type ReactNode } from "react";
import { formatWorkDuration } from "../lib/formatDuration";
import { useI18n } from "../lib/i18n";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import type { TurnTiming } from "../lib/turnProcessGroup";

/**
 * 一整个回合的「可折叠执行过程」容器。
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
export type TurnProcessToggleSource = "top" | "bottom";

export interface TurnProcessFoldProps {
  groupKey: string;
  isActive: boolean;
  expanded: boolean;
  onToggle: (source?: TurnProcessToggleSource) => void;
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
function useLiveElapsed(startedAt: number | null): number | null {
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (startedAt === null) return;
    // 立即对齐一次：`startedAt` 变化后到下一个 tick 之前也不该显示旧读数。
    // 文本读数不跟随 `prefers-reduced-motion`：减少动态只关动画，不冻结耗时。
    setNow(Date.now());
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [startedAt]);

  if (startedAt === null) return null;
  return Math.max(0, now - startedAt);
}

function FoldChevron({
  direction,
  rotated = false,
  reduced = false,
  slot,
}: {
  direction: "right" | "up";
  rotated?: boolean;
  reduced?: boolean;
  slot: "top" | "bottom";
}) {
  const path =
    direction === "right" ? "M6 3.5L10.5 8L6 12.5" : "M3.5 10L8 5.5L12.5 10";
  const classes = [
    "size-4 shrink-0",
    !reduced && direction === "right" ? "motion-safe:transition-transform" : "",
    rotated ? "rotate-90" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <svg
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      data-turn-process-chevron={slot}
      className={classes}
    >
      <path d={path} />
    </svg>
  );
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
  const liveElapsed = useLiveElapsed(startedAt);

  // 实时读数只在 `isActive` 且有 `startedAt` 时存在（非活跃态 `startedAt` 恒为 null）；
  // 静态耗时另取自 `timing.durationMs` / `completedAt - startedAt`，两者互不覆盖。
  const liveText =
    liveElapsed !== null ? formatWorkDuration(liveElapsed, locale) : null;

  const settledDurationMs =
    timing?.durationMs ??
    (timing?.startedAt != null && timing?.completedAt != null
      ? Math.max(0, timing.completedAt - timing.startedAt)
      : null);

  let title: string;
  let titleIsStepsOnly = false;
  if (isActive) {
    title =
      liveText !== null
        ? t("chat.turnProcess.working", { duration: liveText })
        : t("chat.turnProcess.workingNoTimer");
  } else if (settledDurationMs !== null) {
    title = t("chat.turnProcess.completedWithDuration", {
      duration: formatWorkDuration(settledDurationMs, locale),
    });
  } else {
    title = t("chat.turnProcess.completedStepsOnly", { count: stepCount });
    titleIsStepsOnly = true;
  }

  // 步数副标签：标题已是步数兜底时不再重复；进行中时可能还在增长，
  // 只在有工具调用时显示，避免零信息噪声。
  const showStepsMeta = !titleIsStepsOnly && toolCallCount > 0;
  const stepsMeta = t("chat.turnProcess.stepsMeta", { count: toolCallCount });

  return (
    <div
      data-turn-process-fold={groupKey}
      data-collapsed={expanded ? "false" : "true"}
      className="mt-6 mb-1 w-full min-w-0 max-w-full"
    >
      <button
        type="button"
        data-turn-process-top-toggle=""
        aria-expanded={expanded}
        onClick={() => onToggle("top")}
        className="group inline-flex max-w-full cursor-pointer items-center gap-1.5 border-0 bg-transparent px-0 py-0.5 text-left text-base leading-normal text-fg-muted transition-colors hover:text-fg focus-visible:rounded-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-fg-muted/40"
      >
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
        <span className="min-w-0 truncate">{title}</span>
        {showStepsMeta && (
          <>
            <span
              aria-hidden="true"
              data-turn-process-meta-sep=""
              className="shrink-0 text-fg-faint"
            >
              ·
            </span>
            <span
              data-turn-process-steps=""
              className="shrink-0 text-base text-fg-faint transition-colors group-hover:text-fg"
            >
              {stepsMeta}
            </span>
          </>
        )}
        <FoldChevron
          direction="right"
          rotated={expanded}
          reduced={reduced}
          slot="top"
        />
      </button>
      {expanded && (
        <div
          data-turn-process-body=""
          className="mt-1 ml-2 min-w-0 max-w-full border-l border-line pl-2.5"
        >
          {children}
          <div className="mt-1.5 flex items-center">
            <button
              type="button"
              data-turn-process-bottom-toggle=""
              aria-expanded={true}
              onClick={() => onToggle("bottom")}
              className="inline-flex cursor-pointer items-center gap-1.5 border-0 bg-transparent px-0 py-0.5 text-left text-base leading-normal text-fg-muted transition-colors hover:text-fg focus-visible:rounded-sm focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-fg-muted/40"
            >
              <span>{t("chat.turnProcess.collapseBottom")}</span>
              <FoldChevron direction="up" reduced={reduced} slot="bottom" />
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
