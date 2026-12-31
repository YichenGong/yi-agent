import { useI18n } from "../lib/i18n";
import {
  type KanbanCard,
  type KanbanCardRelation,
  type KanbanStatusTone,
  cardDependencySummary,
  cardPrimaryTimestamp,
  cardStatusMeta,
  formatRelativeTime,
  isWaitingOnDependencies,
} from "../lib/kanbanColumns";

/**
 * 选中的那张卡与当前卡的关系：直接前置（upstream）或直接下游（downstream）。
 *
 * 只画柔和描边，不画连线：连线要算布局，而「谁是上下游」这件事一个描边就够
 * 回答。`null` / 不传即普通卡，视觉上完全不变。
 */
export type { KanbanCardRelation };

export interface KanbanCardItemProps {
  card: KanbanCard;
  selected: boolean;
  /** 与当前选中卡的直接依赖关系；只影响描边，不影响任何行为。 */
  related?: KanbanCardRelation;
  pendingAction?: "request" | "cancel" | "prioritize";
  mergeBusy: boolean;
  onSelect: (cardId: string) => void;
  onOpenThread?: (threadId: string) => void;
  onMergeRequest: (cardId: string) => void;
  onMergeCancel: (cardId: string) => void;
  /** 把排队中的卡置顶到合并队列最前；不传时不渲染「置顶」。 */
  onMergePrioritize?: (cardId: string) => void;
}

/** 子状态色调 → 色点类名。只有圆点吃 `--trace-*`，文字仍走 `fg` 系。 */
function toneDotClass(tone: KanbanStatusTone): string {
  switch (tone) {
    case "success":
      return "bg-trace-success";
    case "warning":
      return "bg-trace-warning";
    case "danger":
      return "bg-trace-danger";
    case "info":
      return "bg-trace-info";
    default:
      return "bg-fg-faint";
  }
}

/**
 * 卡片外框样式。关联高亮与普通外框**必须互斥**：Tailwind 里两条边框颜色工具类
 * 的胜负由样式表顺序决定，不看 class 字符串顺序，所以「基础外框 + 高亮色」拼在
 * 一起时 `border-line` 可能盖掉高亮。
 */
function cardBorderClass(selected: boolean, related: KanbanCardRelation): string {
  if (selected) return "border-line-strong bg-raised/50 ring-1 ring-line-strong/60";
  switch (related) {
    case "upstream":
      return "border-trace-info/60 bg-surface hover:border-trace-info hover:bg-raised/25";
    case "downstream":
      return "border-trace-success/60 bg-surface hover:border-trace-success hover:bg-raised/25";
    default:
      return "border-line bg-surface hover:border-line-strong hover:bg-raised/25";
  }
}

/**
 * 桌面端单张看板卡。
 *
 * 结构是固定的三段：标题主区（点开详情抽屉）/ 元信息行（状态、分支、时间、
 * 失败摘要）/ 合并动作区。整张卡是 `<li>` 而不是按钮——标题与快捷进会话是
 * **兄弟**按钮，合并 / 取消再放在动作区，任何一层都不能把按钮嵌进按钮里
 * （非法的 `<button>` 嵌套会让内层点击失灵）。
 *
 * 状态文案统一来自 {@link cardStatusMeta}，与手机端共用同一套说法：同一种
 * 子状态在两个视口里绝不会出现两种叫法。
 */
export function KanbanCardItem({
  card,
  selected,
  related = null,
  pendingAction,
  mergeBusy,
  onSelect,
  onOpenThread,
  onMergeRequest,
  onMergeCancel,
  onMergePrioritize,
}: KanbanCardItemProps) {
  const { t } = useI18n();
  const meta = cardStatusMeta(card);
  const relativeTime = formatRelativeTime(cardPrimaryTimestamp(card));
  const dependencySummary = cardDependencySummary(card);
  // 完成卡不再阻塞任何人：那时下游早已被解锁（或由人工另行处理），角标只会
  // 在历史卡上留一句过时的话。
  // 旧 daemon 不带新字段 / 历史调用点只给了部分字面量：缺字段等价于「没有下游」。
  const dependents = card.dependents ?? [];
  const blockingCount = card.state !== "done" ? dependents.length : 0;
  const canOpenThread = Boolean(card.threadId && onOpenThread);

  const renderActions = () => {
    // 正在合并：只报状态（徽章里已经有「合并中」），不给任何操作——
    // 这时取消没有语义（不是排队）。
    if (card.merging) return null;

    if (card.state === "merge_queued") {
      // 队列号已经在状态徽章里，动作区只留「置顶」「取消」，避免同一句话出现两次。
      // 队首（#1）已经在最前，置顶是空操作，不渲染按钮。
      const canPrioritize = card.mergeQueuePosition !== 1 && Boolean(onMergePrioritize);
      const busy = pendingAction === "cancel" || pendingAction === "prioritize";
      return (
        <div className="mt-1.5 flex items-center justify-end gap-1.5">
          {canPrioritize && (
            <button
              type="button"
              disabled={busy}
              onClick={() => onMergePrioritize?.(card.id)}
              className="shrink-0 rounded border border-line-strong bg-raised px-1.5 py-0.5 text-[11px] font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-60"
            >
              {pendingAction === "prioritize"
                ? t("kanban.merge.prioritizing")
                : t("kanban.merge.prioritize")}
            </button>
          )}
          <button
            type="button"
            disabled={busy}
            onClick={() => onMergeCancel(card.id)}
            className="shrink-0 rounded border border-line px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
          >
            {pendingAction === "cancel" ? t("kanban.merge.cancelling") : t("kanban.merge.cancel")}
          </button>
        </div>
      );
    }

    if (card.state === "awaiting_merge") {
      const pendingRequest = pendingAction === "request";
      return (
        <div className="mt-1.5 flex items-center justify-end">
          <button
            type="button"
            disabled={pendingRequest}
            onClick={() => onMergeRequest(card.id)}
            className="shrink-0 rounded border border-line-strong bg-raised px-2 py-0.5 text-[11px] font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-60"
          >
            {pendingRequest
              ? t("kanban.merge.submitting")
              : mergeBusy
                ? t("kanban.merge.enqueue")
                : t("kanban.merge.submit")}
          </button>
        </div>
      );
    }

    return null;
  };

  return (
    <li
      data-card-id={card.id}
      data-related={related ?? undefined}
      className={`group rounded border px-2 py-1.5 text-xs transition-colors ${cardBorderClass(
        selected,
        related,
      )}`}
    >
      <div className="flex items-start justify-between gap-1.5">
        {/*
          标题与快捷进会话是兄弟节点：点标题看详情，点图标直接跳会话，
          想「一键直达」的老习惯仍然一步到位。
        */}
        <button
          type="button"
          onClick={() => onSelect(card.id)}
          className="line-clamp-2 min-w-0 flex-1 text-left text-[13px] leading-snug font-medium text-fg hover:underline"
          title={card.title}
        >
          {card.title}
        </button>
        {canOpenThread && (
          <button
            type="button"
            aria-label={t("kanban.openThread")}
            title={t("kanban.openThreadTitle")}
            onClick={() => card.threadId && onOpenThread?.(card.threadId)}
            className="shrink-0 rounded p-0.5 text-fg-faint transition-colors group-hover:text-fg-muted hover:bg-raised hover:text-fg"
          >
            <svg
              viewBox="0 0 16 16"
              className="size-3.5"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              aria-hidden="true"
            >
              <path d="M6 3h7v7M13 3 6.5 9.5M3 7v6h6" />
            </svg>
          </button>
        )}
      </div>

      <div className="mt-1 flex items-center justify-between gap-2">
        <span className="inline-flex min-w-0 items-center gap-1.5 rounded-full bg-raised/80 px-2 py-0.5 text-[11px] text-fg-muted">
          <span
            aria-hidden="true"
            className={`size-1.5 shrink-0 rounded-full ${toneDotClass(meta.tone)}${
              card.merging ? " motion-safe:animate-pulse" : ""
            }`}
          />
          <span className="truncate">{meta.label}</span>
          {isWaitingOnDependencies(card) && (
            <svg
              data-waiting-deps=""
              viewBox="0 0 16 16"
              className="size-3 shrink-0 text-fg-faint"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.5"
              aria-hidden="true"
            >
              {/* 链节：两环相扣，「在等另一张卡」比锁更贴合排队语义。 */}
              <path d="M6.5 9.5 9.5 6.5" />
              <path d="M7.4 4.6 8.8 3.2a2.6 2.6 0 0 1 3.7 3.7l-1.4 1.4" />
              <path d="M8.6 11.4l-1.4 1.4a2.6 2.6 0 0 1-3.7-3.7l1.4-1.4" />
            </svg>
          )}
        </span>
        {relativeTime !== null && (
          <span className="shrink-0 text-[11px] text-fg-faint tabular-nums">
            {relativeTime}
          </span>
        )}
      </div>

      {dependencySummary !== null && (
        <p
          data-dependency-summary=""
          data-abnormal={dependencySummary.abnormal ? "true" : undefined}
          title={dependencySummary.tooltip}
          className={`mt-1 truncate text-[11px] ${
            dependencySummary.abnormal ? "text-trace-danger" : "text-fg-subtle"
          }`}
        >
          {dependencySummary.text}
        </p>
      )}

      {blockingCount > 0 && (
        <p
          data-blocking-count=""
          title={dependents.map((dependent) => dependent.title).join("\n")}
          className="mt-1 truncate text-[11px] text-fg-subtle"
        >
          {t("kanban.deps.blocking", { count: blockingCount })}
        </p>
      )}

      {card.kind === "merge" && card.source && (
        <p className="mt-1 truncate font-mono text-[11px] text-fg-subtle">
          {`${card.source}${card.base ? ` → ${card.base}` : ""}`}
        </p>
      )}

      {card.detail && (
        <p className="mt-1 truncate text-[11px] text-fg-subtle">{card.detail}</p>
      )}

      {renderActions()}
    </li>
  );
}
