/**
 * 看板单层顶栏：项目标识、卡片计数、同步提示，以及检索 / 筛选 / 刷新 / 关闭入口。
 *
 * 这一条顶栏**吸收**了原先 `App.tsx` 里那行「项目名 + 关闭看板」，看板上方因此
 * 只剩一层：以前那两行一个说项目、一个说看板，视觉上完全平权，用户在窄屏上还
 * 要先把两行都读完才知道自己在哪里。
 *
 * 组件是**纯受控**的：筛选词、是否只看需关注都由 `ProjectKanban` 持有，这里只
 * 负责画和回调。唯一的例外是搜索框的 ref——全局 `/` 快捷键需要把焦点挪进去。
 *
 * 非就绪态（还在启动 / 读不出来）时搜索框与「需关注」都不渲染：板子上没有卡片，
 * 摆一个筛不出任何东西的输入框只会让人以为界面坏了。
 */

import { useEffect, useRef } from "react";

import { useI18n } from "../lib/i18n";
import { pathBasename } from "../lib/pathUtil";
import type { KanbanSyncNotice } from "../hooks/useKanbanBoard";

export interface KanbanHeaderProps {
  /** 项目根绝对路径；顶栏只展示最后一段名字，完整路径放 `title`。 */
  project: string;
  /** 远端服务器显示名；非空时在项目名旁渲染服务器徽章，本机看板不传。 */
  serverLabel?: string | null;
  totalCount: number;
  filteredCount: number;
  /** 需要用户关注的卡数（失败 / 待合并 / 需要处理 / 失联）。 */
  attentionCount: number;
  /** 板面已经画得出来；为 `false` 时隐藏无效的筛选控件。 */
  isReadyBoard: boolean;
  isMobile: boolean;
  syncNotice: KanbanSyncNotice;
  searchQuery: string;
  onSearchQueryChange: (query: string) => void;
  onlyAttention: boolean;
  onToggleOnlyAttention: () => void;
  onRefresh: () => void;
  /** 打开「看板」设置页（看板并发上限）。缺省时不渲染入口。 */
  onOpenSettings?: () => void;
  onOpenGuide?: () => void;
  onClose?: () => void;
  /** 打开「年度提交活跃度」热力图弹窗。缺省时不渲染入口。 */
  onOpenActivity?: () => void;
}

/** 2×2 看板图标：四列的形状本身，不借用任何图标库。 */
function BoardIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      className="size-4 shrink-0 text-fg-muted"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      aria-hidden="true"
    >
      <rect x="2" y="2" width="5" height="5" rx="1" />
      <rect x="9" y="2" width="5" height="5" rx="1" />
      <rect x="2" y="9" width="5" height="5" rx="1" />
      <rect x="9" y="9" width="5" height="5" rx="1" />
    </svg>
  );
}

/** 刷新图标：一个开口环加箭头，简单两笔。 */
function RefreshIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      className="size-4"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M13.4 8a5.4 5.4 0 1 1-1.7-3.96" />
      <path d="M13.4 2.6V6H10" />
    </svg>
  );
}

/** 3×3 活跃度网格图标：热力图的缩略形状，不依赖图标库。 */
function ActivityIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      className="size-4"
      fill="currentColor"
      aria-hidden="true"
    >
      <rect x="2" y="2" width="3" height="3" rx="0.6" opacity="0.35" />
      <rect x="6.5" y="2" width="3" height="3" rx="0.6" opacity="0.65" />
      <rect x="11" y="2" width="3" height="3" rx="0.6" opacity="1" />
      <rect x="2" y="6.5" width="3" height="3" rx="0.6" opacity="0.65" />
      <rect x="6.5" y="6.5" width="3" height="3" rx="0.6" opacity="1" />
      <rect x="11" y="6.5" width="3" height="3" rx="0.6" opacity="0.35" />
      <rect x="2" y="11" width="3" height="3" rx="0.6" opacity="0.35" />
      <rect x="6.5" y="11" width="3" height="3" rx="0.6" opacity="0.65" />
      <rect x="11" y="11" width="3" height="3" rx="0.6" opacity="1" />
    </svg>
  );
}

/** 放大镜：搜索框左侧的静态提示。 */
function SearchIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      className="size-3.5 shrink-0 text-fg-faint"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      aria-hidden="true"
    >
      <circle cx="7" cy="7" r="4.2" />
      <path d="m10.2 10.2 3.2 3.2" />
    </svg>
  );
}

export function KanbanHeader({
  project,
  serverLabel,
  totalCount,
  filteredCount,
  attentionCount,
  isReadyBoard,
  isMobile,
  syncNotice,
  searchQuery,
  onSearchQueryChange,
  onlyAttention,
  onToggleOnlyAttention,
  onRefresh,
  onOpenSettings,
  onOpenGuide,
  onClose,
  onOpenActivity,
}: KanbanHeaderProps) {
  const searchRef = useRef<HTMLInputElement>(null);
  const { t } = useI18n();

  // 看板就绪时按 `/` 聚焦搜索框（GitHub 的那套习惯）。正在输入框里打字时不能
  // 抢——否则用户想打一个斜杠就被吞掉。
  useEffect(() => {
    if (!isReadyBoard) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "/" || event.metaKey || event.ctrlKey || event.altKey) {
        return;
      }
      const target = event.target as HTMLElement | null;
      const tag = target?.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || target?.isContentEditable) {
        return;
      }
      event.preventDefault();
      searchRef.current?.focus();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [isReadyBoard]);

  const displayName = pathBasename(project) || project;
  const filterActive = searchQuery.trim() !== "" || onlyAttention;
  const countLabel = t("kanban.count.total", { count: totalCount });
  const filteredCountLabel = t("kanban.count.filtered", {
    filtered: filteredCount,
    total: totalCount,
  });
  // 保底态下的轻量提示：卡片还在，只是后台在忙。与 `ProjectKanban` 同一套文案。
  const syncNoticeText =
    syncNotice === "starting"
      ? t("kanban.header.sync.starting")
      : t("kanban.header.sync.busy");

  const textButtonClass = isMobile
    ? "shrink-0 min-h-9 rounded px-2.5 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg"
    : "shrink-0 rounded px-2 py-0.5 text-xs text-fg-muted hover:bg-raised hover:text-fg";

  const identity = (
    <div className="flex min-w-0 items-center gap-2">
      <BoardIcon />
      <h2 className="truncate text-sm font-medium text-fg" title={project}>
        {displayName}
      </h2>
      {serverLabel ? (
        <span
          data-kanban-server-badge=""
          className="max-w-[110px] shrink-0 truncate rounded bg-raised px-1.5 py-0.5 text-[10px] font-normal text-fg-subtle"
        >
          {serverLabel}
        </span>
      ) : null}
      <span className="shrink-0 rounded-full bg-raised px-2 py-0.5 text-[11px] tabular-nums text-fg-muted">
        {isReadyBoard && filterActive ? filteredCountLabel : countLabel}
      </span>
      {syncNotice !== null && (
        <span className="flex shrink-0 items-center gap-1.5 text-[11px] text-fg-muted">
          <span
            aria-hidden="true"
            className="h-1.5 w-1.5 rounded-full bg-trace-info motion-safe:animate-pulse"
          />
          {syncNoticeText}
        </span>
      )}
    </div>
  );

  const filters = isReadyBoard ? (
    <>
      <div
        className={
          isMobile
            ? "flex min-h-9 flex-1 items-center gap-1.5 rounded border border-line bg-raised/40 px-2"
            : "flex w-44 items-center gap-1.5 rounded border border-line bg-raised/40 px-2 py-1 transition-all focus-within:w-56 focus-within:border-line-strong"
        }
      >
        <SearchIcon />
        <input
          ref={searchRef}
          type="search"
          aria-label={t("kanban.filter.card")}
          placeholder={t("kanban.filter.cardPlaceholder")}
          value={searchQuery}
          onChange={(event) => onSearchQueryChange(event.target.value)}
          className="min-w-0 flex-1 bg-transparent text-xs text-fg outline-none placeholder:text-fg-faint"
        />
        {searchQuery !== "" && (
          <button
            type="button"
            aria-label={t("kanban.filter.clear")}
            onClick={() => onSearchQueryChange("")}
            className="shrink-0 rounded px-0.5 text-fg-muted hover:bg-raised hover:text-fg"
          >
            ×
          </button>
        )}
      </div>
      <button
        type="button"
        aria-pressed={onlyAttention}
        onClick={onToggleOnlyAttention}
        className={`flex shrink-0 items-center gap-1.5 rounded border px-2 text-xs ${
          isMobile ? "min-h-9" : "py-1"
        } ${
          onlyAttention
            ? "border-line-strong bg-raised text-fg"
            : "border-line text-fg-muted hover:bg-raised hover:text-fg"
        }`}
      >
        {attentionCount > 0 && (
          <span
            aria-hidden="true"
            className="h-1.5 w-1.5 rounded-full bg-trace-warning"
          />
        )}
        <span>{t("kanban.filter.attention")}</span>
        {attentionCount > 0 && (
          <span className="tabular-nums text-fg-muted">{attentionCount}</span>
        )}
      </button>
    </>
  ) : null;

  const actions = (
    <>
      <button
        type="button"
        aria-label={t("kanban.header.refresh")}
        title={t("kanban.header.refresh")}
        onClick={onRefresh}
        className={
          isMobile
            ? "flex min-h-9 min-w-9 shrink-0 items-center justify-center rounded text-fg-muted hover:bg-raised hover:text-fg"
            : "shrink-0 rounded p-1 text-fg-muted hover:bg-raised hover:text-fg"
        }
      >
        <RefreshIcon />
      </button>
      {isReadyBoard && onOpenActivity && (
        <button
          type="button"
          aria-label={t("kanban.header.activity")}
          title={t("kanban.header.activity")}
          onClick={onOpenActivity}
          className={
            isMobile
              ? "flex min-h-9 min-w-9 shrink-0 items-center justify-center rounded text-fg-muted hover:bg-raised hover:text-fg"
              : "shrink-0 rounded p-1 text-fg-muted hover:bg-raised hover:text-fg"
          }
        >
          <ActivityIcon />
        </button>
      )}
      {onOpenSettings && (
        <button type="button" onClick={onOpenSettings} className={textButtonClass}>
          {t("kanban.header.concurrency")}
        </button>
      )}
      {onOpenGuide && (
        <button type="button" onClick={onOpenGuide} className={textButtonClass}>
          {t("kanban.header.guide")}
        </button>
      )}
      {onClose && (
        <button type="button" onClick={onClose} className={textButtonClass}>
          {t("kanban.header.close")}
        </button>
      )}
    </>
  );

  if (isMobile) {
    return (
      <header className="flex shrink-0 flex-col gap-2 border-b border-line bg-surface px-3 py-2">
        <div className="flex min-w-0 items-center justify-between gap-2">
          {identity}
          <div className="flex shrink-0 items-center gap-1">{actions}</div>
        </div>
        {filters !== null && (
          <div className="flex items-stretch gap-1.5">{filters}</div>
        )}
      </header>
    );
  }

  return (
    <header className="flex shrink-0 items-center justify-between gap-3 border-b border-line bg-surface px-4 py-2.5">
      {identity}
      <div className="flex shrink-0 items-center gap-1.5">
        {filters}
        {actions}
      </div>
    </header>
  );
}
