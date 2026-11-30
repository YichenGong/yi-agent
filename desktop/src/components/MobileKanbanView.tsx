import { type ReactNode, useEffect, useRef, useState } from "react";

import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  DONE_COLLAPSED_LIMIT,
  type KanbanCard,
  type KanbanColumn,
  cardStatusLabel,
  visibleDoneCards,
} from "../lib/kanbanColumns";

export interface MobileKanbanViewProps {
  project: string;
  columns: Record<KanbanColumn, KanbanCard[]>;
  pendingCards: Record<string, "request" | "cancel">;
  mergeBusy: boolean;
  doneExpanded: boolean;
  onToggleDoneExpanded: () => void;
  onOpenThread?: (threadId: string) => void;
  onMergeRequest: (cardId: string) => void;
  onMergeCancel: (cardId: string) => void;
  /** 顶部区域（错误提示条、合并异常条），由 ProjectKanban 传入并放在滚动区最上方。 */
  topNotices?: ReactNode;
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
  topNotices,
}: MobileKanbanViewProps) {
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

    if (card.state === "merge_queued") {
      return (
        <div className="mt-2 flex items-center justify-end border-t border-line/60 pt-2">
          <button
            type="button"
            disabled={pending === "cancel"}
            onClick={() => onMergeCancel(card.id)}
            className="min-h-9 rounded border border-line px-3 py-1.5 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
          >
            {pending === "cancel" ? "取消中…" : "取消排队"}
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
              ? "提交中…"
              : mergeBusy
                ? "加入合并队列"
                : "合并"}
          </button>
        </div>
      );
    }

    return null;
  };

  return (
    <div data-mobile-kanban="" className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <nav
        aria-label="看板状态概览"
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
              <span className="text-[11px] leading-tight">
                {COLUMN_TITLES[column]}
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

        {COLUMN_ORDER.map((column) => {
          const allCards = columns[column];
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
            return (
              <section
                key={column}
                ref={(el) => {
                  sectionRefs.current[column] = el;
                }}
                aria-label={COLUMN_TITLES[column]}
                className="flex items-center justify-between rounded-md border border-line/70 bg-raised/20 px-3 py-2 text-xs text-fg-muted"
              >
                <span className="font-medium">
                  {COLUMN_TITLES[column]} (0)
                </span>
                <span>暂无任务</span>
              </section>
            );
          }

          return (
            <section
              key={column}
              ref={(el) => {
                sectionRefs.current[column] = el;
              }}
              aria-label={COLUMN_TITLES[column]}
              className="rounded-md border border-line bg-raised/30"
            >
              <button
                type="button"
                aria-expanded={isOpen}
                onClick={() => toggleSection(column)}
                className="flex min-h-10 w-full items-center justify-between px-3 py-2 text-left text-xs font-medium text-fg-muted hover:text-fg"
              >
                <span>
                  {COLUMN_TITLES[column]} ({allCards.length})
                </span>
                <span aria-hidden="true" className="text-[11px]">
                  {isOpen ? "收起 ▾" : "展开 ▸"}
                </span>
              </button>

              {isOpen && (
                <div className="border-t border-line/60 px-2.5 py-2">
                  <ul className="space-y-2">
                    {shownCards.map((card) => {
                      const canOpen = Boolean(card.threadId && onOpenThread);
                      return (
                        <li
                          key={card.id}
                          className="rounded-md border border-line bg-surface p-2.5"
                        >
                          {/*
                            标题单独一个按钮，和下面的合并/取消按钮做兄弟节点：
                            把整张卡包成按钮会让操作按钮嵌在里面（非法嵌套）。
                            标题用 break-words 自动折行，不用 truncate——移动端
                            一屏本来就窄，截断后用户就分不清是哪个任务了。
                          */}
                          <button
                            type="button"
                            disabled={!canOpen}
                            onClick={() =>
                              card.threadId && onOpenThread?.(card.threadId)
                            }
                            className="flex min-h-10 w-full items-start justify-between gap-2 break-words whitespace-normal text-left text-sm leading-snug text-fg hover:underline disabled:cursor-default disabled:no-underline"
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

                          <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                            <span className="inline-block rounded bg-raised px-2 py-0.5 text-[11px] text-fg-muted">
                              {cardStatusLabel(card)}
                            </span>
                          </div>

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
                      {doneExpanded ? "收起" : `展开其余 ${hiddenCount} 张`}
                    </button>
                  )}
                </div>
              )}
            </section>
          );
        })}
      </div>
    </div>
  );
}
