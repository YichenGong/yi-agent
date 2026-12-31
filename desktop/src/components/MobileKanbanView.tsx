import { type ReactNode, useEffect, useRef, useState } from "react";

import { useI18n } from "../lib/i18n";
import {
  COLUMN_ORDER,
  DONE_COLLAPSED_LIMIT,
  type KanbanCard,
  type KanbanCardRelation,
  type KanbanColumn,
  cardDependencySummary,
  cardPrimaryTimestamp,
  cardStatusMeta,
  formatRelativeTime,
  getColumnTitles,
  isWaitingOnDependencies,
  visibleDoneCards,
} from "../lib/kanbanColumns";

export interface MobileKanbanViewProps {
  project: string;
  columns: Record<KanbanColumn, KanbanCard[]>;
  pendingCards: Record<string, "request" | "cancel" | "prioritize">;
  mergeBusy: boolean;
  doneExpanded: boolean;
  onToggleDoneExpanded: () => void;
  onOpenThread?: (threadId: string) => void;
  onMergeRequest: (cardId: string) => void;
  onMergeCancel: (cardId: string) => void;
  /** 把排队中的卡置顶到合并队列最前；不传时不渲染「置顶」。 */
  onMergePrioritize?: (cardId: string) => void;
  /** 顶部区域（系统横幅），由 ProjectKanban 传入并放在滚动区最上方。 */
  topNotices?: ReactNode;
  /** 当前在详情抽屉里打开的卡 id；`null` 表示抽屉关闭。 */
  selectedCardId?: string | null;
  /**
   * 点卡片主体打开详情抽屉。
   *
   * 可选：不传时退回旧行为（点标题直接进会话），保证独立使用本组件时仍能
   * 一键到会话；传入后标题按钮不再要求卡带会话——它是打开抽屉，不是跳转。
   */
  onSelectCard?: (cardId: string) => void;
  /** 筛选前的真实分组，仅用于在列头展示 `可见 / 总数`。 */
  totalColumns?: Record<KanbanColumn, KanbanCard[]>;
  /** 当前是否处于筛选态（检索词或「需关注」）：决定列头与空态措辞。 */
  isFiltered?: boolean;
  /** 清除全部筛选条件。 */
  onClearFilters?: () => void;
  /**
   * 卡片 id → 与选中卡的直接依赖关系。
   *
   * 用一张表而不是逐卡闭包：卡片列表很长时每个元素都去问一次「我是不是上游」
   * 既啰嗦又容易两处判据漂移；由调用方一次算好，这里只查表。
   */
  relatedCardIds?: Record<string, KanbanCardRelation>;
}

/** 列头语义色点：只做状态指示，不承担文字对比度。 */
const COLUMN_DOT: Record<KanbanColumn, string> = {
  queued: "bg-fg-faint",
  doing: "bg-trace-info",
  needDecision: "bg-trace-warning",
  done: "bg-trace-success",
};

/** 子状态色调 → 色点类名。只有圆点吃 `--trace-*`，文字仍走 `fg` 系。 */
function toneDotClass(tone: ReturnType<typeof cardStatusMeta>["tone"]): string {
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
 * 卡片外框样式：关联高亮与普通外框**互斥**。
 *
 * Tailwind 里两条边框颜色工具类谁生效取决于样式表顺序，不是 class 字符串顺序，
 * 所以不能让 `border-line` 和高亮色同时挂在同一个元素上。桌面卡片同此实现。
 */
function cardBorderClass(selected: boolean, related: KanbanCardRelation): string {
  if (selected) return "border-line-strong bg-raised/50";
  switch (related) {
    case "upstream":
      return "border-trace-info/60 bg-surface";
    case "downstream":
      return "border-trace-success/60 bg-surface";
    default:
      return "border-line bg-surface";
  }
}

/**
 * 分组默认展开态：只有「已完成」折叠。
 *
 * 前三列是**活队列**，用户打开看板就是要看有没有活干，藏起来反而误事；而
 * 「已完成」只增不减，不折叠的话越用越长，把前面真正要处理的卡挤出屏幕。
 * 每次重新挂载（含切换项目）都从这里取值，避免继承上一个项目的展开状态。
 */
function defaultOpenSections(): Record<KanbanColumn, boolean> {
  return {
    queued: true,
    doing: true,
    needDecision: true,
    done: false,
  };
}

/**
 * 手机端看板视图：顶部状态概览条 + 纵向单列全宽分组 + 紧凑折叠。
 *
 * 与桌面端四列布局完全隔离，保持 `COLUMN_ORDER`（排队中 → 进行中 → 待处理 → 已完成）
 * 顺序一致，同时让每张卡片拿满屏幕宽度、标题自动换行并带明确状态副标签。
 * 窄屏上四列并排只会让每列挤成一两个字宽，所以这里改成单列纵向滚动。
 *
 * 点击卡片主体打开详情抽屉（与桌面端一致），右上角另留一个「打开会话」快捷
 * 按钮维持一键直达的老习惯。
 */
export function MobileKanbanView({
  project,
  columns,
  pendingCards,
  mergeBusy,
  doneExpanded,
  onToggleDoneExpanded,
  onOpenThread,
  onMergeRequest,
  onMergeCancel,
  onMergePrioritize,
  topNotices,
  selectedCardId = null,
  onSelectCard,
  totalColumns,
  isFiltered = false,
  onClearFilters,
  relatedCardIds,
}: MobileKanbanViewProps) {
  const { t } = useI18n();
  const columnTitles = getColumnTitles();
  const [openSections, setOpenSections] =
    useState<Record<KanbanColumn, boolean>>(defaultOpenSections);
  const [pendingScroll, setPendingScroll] = useState<{
    column: KanbanColumn;
    nonce: number;
  } | null>(null);
  const sectionRefs = useRef<Partial<Record<KanbanColumn, HTMLElement | null>>>(
    {},
  );

  // 切换项目时重置分组折叠态，避免继承上一个项目的展开状态。
  useEffect(() => {
    setOpenSections(defaultOpenSections());
    setPendingScroll(null);
  }, [project]);

  // 在目标分组展开 commit 到 DOM 之后再滚动：否则折叠态下同步调用
  // scrollIntoView 会按展开前的 scrollHeight 计算最大偏移，导致滚不到位。
  useEffect(() => {
    if (!pendingScroll) return;
    const el = sectionRefs.current[pendingScroll.column];
    if (el && typeof el.scrollIntoView === "function") {
      el.scrollIntoView({ behavior: "smooth", block: "start" });
    }
    setPendingScroll(null);
  }, [pendingScroll]);

  const jumpToColumn = (column: KanbanColumn) => {
    // 概览条点的是「我要看这一列」，所以目标列必须先展开再滚动，否则滚到
    // 一个收起的壳子上等于没跳。
    setOpenSections((prev) => (prev[column] ? prev : { ...prev, [column]: true }));
    setPendingScroll((prev) => ({ column, nonce: (prev?.nonce ?? 0) + 1 }));
  };

  const toggleSection = (column: KanbanColumn) => {
    setOpenSections((prev) => ({ ...prev, [column]: !prev[column] }));
  };

  const renderMobileCardActions = (card: KanbanCard) => {
    const pending = pendingCards[card.id];

    // 正在合并：只报状态，不给任何操作——与桌面卡片同一条判据（`KanbanCardItem`
    // 也是先判 `merging`）。payload 若把 `merging` 与 `merge_queued` 同时给出，
    // 取消排队在这里同样没有语义。
    if (card.merging) return null;

    if (card.state === "merge_queued") {
      // 队首（#1）已经在最前，置顶是空操作，不渲染按钮。
      const canPrioritize = card.mergeQueuePosition !== 1 && Boolean(onMergePrioritize);
      const busy = pending === "cancel" || pending === "prioritize";
      return (
        <div className="mt-2 flex items-center justify-end gap-2 border-t border-line/60 pt-2">
          {canPrioritize && (
            <button
              type="button"
              disabled={busy}
              onClick={() => onMergePrioritize?.(card.id)}
              className="min-h-9 rounded border border-line-strong bg-raised px-3 py-1.5 text-xs font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-60"
            >
              {pending === "prioritize"
                ? t("kanban.merge.prioritizing")
                : t("kanban.merge.prioritize")}
            </button>
          )}
          <button
            type="button"
            disabled={busy}
            onClick={() => onMergeCancel(card.id)}
            className="min-h-9 rounded border border-line px-3 py-1.5 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
          >
            {pending === "cancel" ? t("kanban.merge.cancelling") : t("kanban.merge.cancel")}
          </button>
        </div>
      );
    }

    if (card.state === "awaiting_merge") {
      const pendingRequest = pending === "request";
      return (
        <div className="mt-2 flex items-center justify-end border-t border-line/60 pt-2">
          <button
            type="button"
            disabled={pendingRequest}
            onClick={() => onMergeRequest(card.id)}
            className="min-h-9 rounded border border-line px-3 py-1.5 text-xs font-medium text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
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

  const totalVisible = COLUMN_ORDER.reduce(
    (sum, column) => sum + columns[column].length,
    0,
  );
  // 有筛选且整块板都被筛空：给一条明确的空态与出口，别让用户以为板子坏了。
  const showFilterEmpty = isFiltered && totalVisible === 0;

  return (
    <div data-mobile-kanban="" className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <nav
        aria-label={t("kanban.mobile.overview")}
        className="grid shrink-0 grid-cols-4 gap-1.5 border-b border-line bg-surface px-3 py-2"
      >
        {COLUMN_ORDER.map((column) => {
          const count = columns[column].length;
          // 只有「待处理」且非空才高亮：那是唯一一列需要用户动手的活，
          // 其余列计数只是信息。
          const highlight = column === "needDecision" && count > 0;
          return (
            <button
              key={column}
              type="button"
              data-highlight={highlight ? "true" : undefined}
              onClick={() => jumpToColumn(column)}
              className={`flex min-h-11 flex-col items-center justify-center rounded-md border px-1 py-1 text-center transition-colors ${
                highlight
                  ? "border-fg/40 bg-raised text-fg"
                  : "border-line bg-raised/40 text-fg-muted hover:bg-raised hover:text-fg"
              }`}
            >
              <span className="flex items-center gap-1 text-[11px] leading-tight">
                <span
                  aria-hidden="true"
                  className={`size-1.5 shrink-0 rounded-full ${COLUMN_DOT[column]}`}
                />
                {columnTitles[column]}
              </span>
              <span
                className={`mt-0.5 text-sm leading-tight ${
                  highlight ? "font-semibold text-fg" : "font-medium text-fg"
                }`}
              >
                {count}
              </span>
            </button>
          );
        })}
      </nav>

      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-3">
        {topNotices}

        {showFilterEmpty ? (
          <div className="flex flex-col items-center gap-2 rounded-md border border-line/70 bg-raised/20 px-3 py-8 text-center text-xs text-fg-muted">
            <p>{t("kanban.filter.empty")}</p>
            {onClearFilters && (
              <button
                type="button"
                onClick={onClearFilters}
                className="min-h-9 rounded border border-line px-3 py-1.5 text-xs text-fg hover:bg-raised"
              >
                {t("kanban.filter.clear")}
              </button>
            )}
          </div>
        ) : (
          COLUMN_ORDER.map((column) => {
            const allCards = columns[column];
            const totalCount = totalColumns?.[column].length ?? allCards.length;
            const filteredHidden =
              isFiltered && totalCount > allCards.length;
            const countLabel = filteredHidden
              ? `${columnTitles[column]} (${allCards.length} / ${totalCount})`
              : `${columnTitles[column]} (${allCards.length})`;
            const isDone = column === "done";
            const isOpen = openSections[column];
            const shownCards = isDone
              ? visibleDoneCards(allCards, doneExpanded)
              : allCards;
            const hiddenCount = isDone
              ? Math.max(0, allCards.length - DONE_COLLAPSED_LIMIT)
              : 0;

            if (allCards.length === 0) {
              // 空分组收成一行：窄屏上大片空白只会让人以为没加载出来。
              // 有卡但被筛掉时改说「无匹配卡片」，与桌面端措辞一致。
              return (
                <section
                  key={column}
                  ref={(el) => {
                    sectionRefs.current[column] = el;
                  }}
                  aria-label={columnTitles[column]}
                  className="flex items-center justify-between rounded-md border border-line/70 bg-raised/20 px-3 py-2 text-xs text-fg-muted"
                >
                  <span className="flex items-center gap-1.5 font-medium">
                    <span
                      aria-hidden="true"
                      className={`size-1.5 shrink-0 rounded-full ${COLUMN_DOT[column]}`}
                    />
                    {countLabel}
                  </span>
                  <span>{filteredHidden ? t("kanban.filter.noMatch") : t("kanban.empty")}</span>
                </section>
              );
            }

            return (
              <section
                key={column}
                ref={(el) => {
                  sectionRefs.current[column] = el;
                }}
                aria-label={columnTitles[column]}
                className="rounded-md border border-line bg-raised/30"
              >
                <button
                  type="button"
                  aria-expanded={isOpen}
                  onClick={() => toggleSection(column)}
                  className="flex min-h-10 w-full items-center justify-between px-3 py-2 text-left text-xs font-medium text-fg-muted hover:text-fg"
                >
                  <span className="flex items-center gap-1.5">
                    <span
                      aria-hidden="true"
                      className={`size-1.5 shrink-0 rounded-full ${COLUMN_DOT[column]}`}
                    />
                    {countLabel}
                  </span>
                  <span aria-hidden="true" className="text-[11px]">
                    {isOpen ? t("kanban.section.collapse") : t("kanban.section.expand")}
                  </span>
                </button>

                {isOpen && (
                  <div className="border-t border-line/60 px-2.5 py-2">
                    <ul className="space-y-2">
                      {shownCards.map((card) => {
                        const meta = cardStatusMeta(card);
                        const relativeTime = formatRelativeTime(
                          cardPrimaryTimestamp(card),
                        );
                        const dependencySummary = cardDependencySummary(card);
                        // 旧 daemon 不带新字段时按「没有下游」处理。
                        const dependents = card.dependents ?? [];
                        const blockingCount =
                          card.state !== "done" ? dependents.length : 0;
                        const related: KanbanCardRelation =
                          relatedCardIds?.[card.id] ?? null;
                        // 传了 onSelectCard 就打开抽屉，不再要求卡带会话；
                        // 否则退回旧行为：有会话就点标题直达。
                        const canOpenThread = Boolean(
                          card.threadId && onOpenThread,
                        );
                        const canOpen = onSelectCard
                          ? true
                          : canOpenThread;
                        const showQuickOpen =
                          onSelectCard !== undefined &&
                          canOpenThread;
                        return (
                          <li
                            key={card.id}
                            data-card-id={card.id}
                            data-related={related ?? undefined}
                            className={`rounded-md border p-2.5 ${cardBorderClass(
                              card.id === selectedCardId,
                              related,
                            )}`}
                          >
                            {/*
                              标题单独一个按钮，和下面的合并/取消按钮、右上角
                              快捷进会话按钮都做兄弟节点：把整张卡包成按钮会让
                              操作按钮嵌在里面（非法嵌套）。标题用 break-words
                              自动折行，不用 truncate——移动端一屏本来就窄，
                              截断后用户就分不清是哪个任务了。
                            */}
                            <div className="flex items-start justify-between gap-2">
                              <button
                                type="button"
                                disabled={!canOpen}
                                onClick={() => {
                                  if (onSelectCard) {
                                    onSelectCard(card.id);
                                  } else if (card.threadId) {
                                    onOpenThread?.(card.threadId);
                                  }
                                }}
                                className="flex min-h-10 min-w-0 flex-1 items-start justify-between gap-2 break-words whitespace-normal text-left text-sm leading-snug text-fg hover:underline disabled:cursor-default disabled:no-underline"
                                title={card.title}
                              >
                                <span className="min-w-0 flex-1 break-words">
                                  {card.title}
                                </span>
                                {canOpen && (
                                  <span
                                    aria-hidden="true"
                                    className="shrink-0 text-base leading-snug text-fg-muted"
                                  >
                                    ›
                                  </span>
                                )}
                              </button>
                              {showQuickOpen && (
                                <button
                                  type="button"
                                  aria-label={t("kanban.openThread")}
                                  title={t("kanban.openThreadTitle")}
                                  onClick={() =>
                                    card.threadId &&
                                    onOpenThread?.(card.threadId)
                                  }
                                  className="flex min-h-9 min-w-9 shrink-0 items-center justify-center rounded text-fg-muted hover:bg-raised hover:text-fg"
                                >
                                  <svg
                                    viewBox="0 0 16 16"
                                    className="size-4"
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

                            <div className="mt-1.5 flex items-center justify-between gap-2">
                              <span className="inline-flex min-w-0 items-center gap-1.5 rounded-full bg-raised px-2 py-0.5 text-[11px] text-fg-muted">
                                <span
                                  aria-hidden="true"
                                  className={`size-1.5 shrink-0 rounded-full ${toneDotClass(meta.tone)}`}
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
                                data-abnormal={
                                  dependencySummary.abnormal ? "true" : undefined
                                }
                                title={dependencySummary.tooltip}
                                className={`mt-1 truncate text-[11px] ${
                                  dependencySummary.abnormal
                                    ? "text-trace-danger"
                                    : "text-fg-subtle"
                                }`}
                              >
                                {dependencySummary.text}
                              </p>
                            )}

                            {blockingCount > 0 && (
                              <p
                                data-blocking-count=""
                                title={dependents
                                  .map((dependent) => dependent.title)
                                  .join("\n")}
                                className="mt-1 truncate text-[11px] text-fg-subtle"
                              >
                                {t("kanban.deps.blocking", { count: blockingCount })}
                              </p>
                            )}

                            {card.detail && (
                              <p className="mt-1 truncate text-[11px] text-fg-subtle">
                                {card.detail}
                              </p>
                            )}

                            {renderMobileCardActions(card)}
                          </li>
                        );
                      })}
                    </ul>

                    {hiddenCount > 0 && (
                      <button
                        type="button"
                        onClick={onToggleDoneExpanded}
                        className="mt-2 min-h-9 w-full rounded border border-line px-2 py-1.5 text-center text-xs text-fg-muted hover:bg-raised hover:text-fg"
                      >
                        {doneExpanded ? t("kanban.done.collapse") : t("kanban.done.expand", { count: hiddenCount })}
                      </button>
                    )}
                  </div>
                )}
              </section>
            );
          })
        )}
      </div>
    </div>
  );
}
