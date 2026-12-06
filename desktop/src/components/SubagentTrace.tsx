/**
 * 子 agent 详情：单行面包屑 + 精简头部 + 下级子任务条 + 竖轨时间线 + 常驻消息区。
 *
 * 这个组件只负责**组合与布局**，不推断任务状态：
 *
 * * **单行面包屑**是唯一的返回路径（`‹ 全部` / 父任务）。外层 `ThreadDetailPanel`
 *   不再画第二条返回按钮——两个入口指向同一个回调，多一个只会让人不知道点哪个。
 * * **精简头部**：状态图标 + 标题（最多两行）+ 一行元信息（状态 · 短 ID · token）。
 *   完整目标 / 完整 ID / 当前步骤 / 三项用量都在主滚动区的「完整任务信息」里，
 *   header 不放 `title` 悬停提示，因为触屏和键盘都拿不到它。
 * * **下级子任务条**在 header 正下方、时间线之前：下钻是这一层的事实，比历史轨迹
 *   更该先看到。`<= 3` 个默认展开、`> 3` 个默认折叠，切任务按新数量重置。
 * * 时间线是唯一主纵向滚动区。
 * * 「等待新的执行进展」只在**已知活动状态**下出现（由 `TraceTimeline` 的尾部画）。
 *   paused 说已暂停、终态说终态、row 缺失说状态未知——否则会给用户一个永远不动的假象。
 * * loading / empty / error / disconnected 文案只在这里生成一次（作为
 *   `TraceTimeline` 的 `status`），Timeline 自己不再造第二套空态。
 */
import { useCallback, useId, useLayoutEffect, useMemo, useRef, useState } from "react";

import { SubagentStatusIcon } from "./SubagentStatusIcon";
import { TraceComposer } from "./TraceComposer";
import { TraceTimeline, type TraceTimelineHandle } from "./TraceTimeline";
import { formatCompact } from "../lib/compactNumber";
import { useI18n } from "../lib/i18n";
import type { TraceActionSnapshot } from "../lib/subagentTraceActions";
import { foldTraceRows } from "../lib/subagentTraceModel";
import type { TraceSubscriptionSnapshot } from "../lib/subagentTraceSubscription";
import {
  formatSubagentRoleLabel,
  shortTaskId,
  subagentState,
  totalTokens,
  type SubagentRow,
} from "../lib/subagents";

export interface SubagentTraceProps {
  /** The target key; a new key is a new view (window, disclosure state). */
  identityKey: string;
  taskId: string;
  row: SubagentRow | null;
  parent: SubagentRow | null;
  children: SubagentRow[];
  subscription: TraceSubscriptionSnapshot;
  actions: TraceActionSnapshot;
  onDrill(taskId: string): void;
  onBack(): void;
  onRetry(): void;
  onDraftChange(text: string): void;
  onSend(): Promise<void>;
  onPreview(): Promise<void>;
  onConfirm(): Promise<void>;
  onDismiss(): void;
}

/** 子任务条默认展开的上限：再多就折叠，别让它抢占轨迹空间（spec §5.2）。 */
const CHILDREN_EXPAND_LIMIT = 3;

const TONE: Record<string, string> = {
  neutral: "text-fg-muted",
  success: "text-trace-success",
  warning: "text-trace-warning",
  danger: "text-trace-danger",
};

/** 标题缺省时退回短 ID：不编目标，也不说一句「服务端未提供」占着标题位。 */
function titleOf(row: SubagentRow | null, taskId: string): string {
  const objective = row?.objective?.trim();
  return objective !== undefined && objective.length > 0 ? objective : shortTaskId(taskId);
}

export function SubagentTrace({
  identityKey,
  taskId,
  row,
  parent,
  children,
  subscription,
  actions,
  onDrill,
  onBack,
  onRetry,
  onDraftChange,
  onSend,
  onPreview,
  onConfirm,
  onDismiss,
}: SubagentTraceProps) {
  const { t } = useI18n();
  const timelineRef = useRef<TraceTimelineHandle | null>(null);
  const headingRef = useRef<HTMLHeadingElement | null>(null);
  const childrenId = useId();

  const parentIsOther = parent !== null && parent.taskId !== taskId;
  const visibleChildren = useMemo(
    () => children.filter((child) => child.taskId !== taskId),
    [children, taskId],
  );

  /*
   * 展开状态 = 用户显式选择，否则按当前数量的默认值（`<= 3` 展开、`> 3` 折叠）。
   *
   * 不把默认值存进 state：子任务列表是异步到的（面板先挂载、children 后到），
   * 存下来的那次初值会永远停在「当时是 0 个」，六个子任务到了还摊开着。派生
   * 出来就自然跟着数量走，同时用户一点开关就接管，不再被数量变化改掉。
   */
  const defaultChildrenOpen = visibleChildren.length <= CHILDREN_EXPAND_LIMIT;
  const [seenIdentity, setSeenIdentity] = useState(identityKey);
  const [disclosure, setDisclosure] = useState<{ manual: boolean; open: boolean }>({
    manual: false,
    open: defaultChildrenOpen,
  });
  // 折叠状态属于上一条轨迹：切任务回到按**新任务**数量算的默认值。
  if (seenIdentity !== identityKey) {
    setSeenIdentity(identityKey);
    setDisclosure({ manual: false, open: defaultChildrenOpen });
  }
  const childrenOpen = disclosure.manual ? disclosure.open : defaultChildrenOpen;

  // 进入即把焦点交给标题：键盘用户需要落在面板里，而不是留在列表按钮上。
  useLayoutEffect(() => {
    headingRef.current?.focus({ preventScroll: true });
  }, [identityKey]);

  const blocks = useMemo(() => foldTraceRows(subscription.rows), [subscription.rows]);

  const presentation = row === null ? null : subagentState(row.state);
  const roleLabel = row === null ? null : formatSubagentRoleLabel(row.subagentRole);
  const finished = row?.finished === true;
  // 只按共享状态表判断「还在等进展」：paused 与未知状态都不算。
  const waiting = presentation?.active === true;
  const tokens = row === null ? 0 : totalTokens(row.usage);

  const status = (() => {
    if (subscription.phase === "loading" && blocks.length === 0) {
      return <p className="text-xs text-fg-subtle">{t("subagent.trace.loading")}</p>;
    }
    if (subscription.disconnected) {
      return (
        <div className="flex items-center gap-2 text-xs text-trace-warning">
          <span>{t("subagent.trace.disconnected")}</span>
          <button type="button" onClick={onRetry} className="underline hover:text-fg">
            {t("subagent.trace.resubscribe")}
          </button>
        </div>
      );
    }
    if (subscription.phase === "error") {
      return (
        <div className="flex items-center gap-2 text-xs text-trace-danger">
          <span>{subscription.error ?? t("subagent.trace.disconnected")}</span>
          <button type="button" onClick={onRetry} className="underline hover:text-fg">
            {t("subagent.trace.resubscribe")}
          </button>
        </div>
      );
    }
    if (subscription.phase === "ready" && blocks.length === 0) {
      return <p className="text-xs text-fg-subtle">{t("subagent.trace.noTrace")}</p>;
    }
    return null;
  })();

  const focusHeading = useCallback(() => {
    headingRef.current?.focus({ preventScroll: true });
  }, []);

  const activeChildren = visibleChildren.filter(
    (child) => subagentState(child.state).active,
  ).length;

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="shrink-0 border-b border-line px-3 py-2">
        {/* 单行面包屑：左侧唯一的返回路径，右侧是刷新与完整信息入口。 */}
        <div className="flex min-w-0 items-center justify-between gap-2">
          <nav
            aria-label={t("subagent.trace.navAria")}
            className="flex min-w-0 items-center gap-1 text-xs"
          >
            <button
              type="button"
              onClick={onBack}
              className="shrink-0 rounded px-1 py-0.5 text-fg-muted hover:bg-panel hover:text-fg"
            >
              <span aria-hidden="true">‹ </span>
              {t("subagent.trace.backAll")}
            </button>
            {parentIsOther ? (
              <>
                <span aria-hidden="true" className="shrink-0 text-fg-faint">
                  /
                </span>
                <button
                  type="button"
                  onClick={() => onDrill(parent.taskId)}
                  aria-label={t("subagent.trace.backToParent", {
                    name: parent.objective ?? shortTaskId(parent.taskId),
                  })}
                  className="min-w-0 truncate rounded px-1 py-0.5 text-fg-muted hover:bg-panel hover:text-fg"
                >
                  {parent.objective ?? shortTaskId(parent.taskId)}
                </button>
              </>
            ) : null}
          </nav>

          <div className="flex shrink-0 items-center gap-2">
            {subscription.phase === "ready" ? (
              <button
                type="button"
                onClick={onRetry}
                className="text-xs text-fg-subtle hover:text-fg"
              >
                {t("common.refresh")}
              </button>
            ) : null}
            <button
              type="button"
              onClick={(event) => timelineRef.current?.showTaskInfo(event.currentTarget)}
              aria-label={t("subagent.trace.showInfo")}
              className="rounded px-1 text-xs text-fg-subtle hover:bg-panel hover:text-fg"
            >
              <span aria-hidden="true">ⓘ</span>
            </button>
          </div>
        </div>

        {/* 精简任务摘要：图标 + 标题 + 一行元信息。 */}
        <div className="mt-1 flex min-w-0 items-start gap-2">
          <span className="mt-0.5 flex shrink-0">
            <SubagentStatusIcon state={row?.state ?? "unknown"} size="md" />
          </span>
          <div className="flex min-w-0 flex-col">
            <h2
              ref={headingRef}
              tabIndex={-1}
              // 焦点是给屏幕阅读器的落点，不是视觉提示：h2 不可交互，浏览器默认
              // 焦点环会在这块标题上画一个亮蓝圆角框，看着像选中状态出错。
              className="line-clamp-2 min-w-0 break-words text-sm font-medium text-fg outline-none"
            >
              {titleOf(row, taskId)}
            </h2>
            <div className="flex min-w-0 items-center gap-1.5 text-xs text-fg-subtle">
              {roleLabel !== null ? (
                <>
                  <span
                    data-subagent-role=""
                    className="shrink-0 rounded border border-line px-1 text-[10px] text-fg-muted"
                  >
                    {roleLabel}
                  </span>
                  <span aria-hidden="true">·</span>
                </>
              ) : null}
              <span
                data-subagent-state-label=""
                className={presentation ? TONE[presentation.tone] : TONE.neutral}
              >
                {presentation?.label ?? t("common.subagent.state.unknown")}
              </span>
              <span aria-hidden="true">·</span>
              <span className="font-mono">{shortTaskId(taskId)}</span>
              {tokens > 0 ? (
                <>
                  <span aria-hidden="true">·</span>
                  <span className="tabular-nums">
                    {t("subagent.trace.tokens", { value: formatCompact(tokens) })}
                  </span>
                </>
              ) : null}
            </div>
          </div>
        </div>
      </header>

      {/*
        下级子任务条：header 正下方、时间线之前。属于紧凑固定摘要区，可一键折叠，
        避免抢占轨迹空间。
      */}
      {visibleChildren.length > 0 ? (
        <section className="shrink-0 border-b border-line px-3 py-1.5">
          <button
            type="button"
            aria-expanded={childrenOpen}
            aria-controls={childrenId}
            onClick={() => setDisclosure({ manual: true, open: !childrenOpen })}
            className="flex w-full min-w-0 items-center gap-2 rounded text-xs text-fg-muted hover:text-fg"
          >
            <span aria-hidden="true" className="shrink-0 text-fg-faint">
              {childrenOpen ? "▾" : "▸"}
            </span>
            <span className="shrink-0">
              {t("subagent.trace.children", { count: visibleChildren.length })}
            </span>
            {activeChildren > 0 ? (
              <span className="shrink-0 text-trace-warning">
                {t("subagent.trace.childrenActive", { count: activeChildren })}
              </span>
            ) : null}
          </button>
          <ul
            id={childrenId}
            hidden={!childrenOpen}
            className="mt-1 flex max-h-40 flex-col gap-0.5 overflow-y-auto"
          >
            {visibleChildren.map((child) => (
              <li key={child.taskId}>
                <button
                  type="button"
                  aria-label={t("subagent.trace.enterChild", {
                    name: child.objective ?? shortTaskId(child.taskId),
                  })}
                  onClick={() => onDrill(child.taskId)}
                  className="flex w-full min-w-0 items-center gap-2 rounded px-1 py-1 text-left text-xs hover:bg-panel"
                >
                  <SubagentStatusIcon state={child.state} size="sm" />
                  <span className="min-w-0 flex-1 truncate text-fg">
                    {child.objective ?? shortTaskId(child.taskId)}
                  </span>
                  {totalTokens(child.usage) > 0 ? (
                    <span className="shrink-0 tabular-nums text-fg-subtle">
                      {formatCompact(totalTokens(child.usage))}
                    </span>
                  ) : null}
                  <span aria-hidden="true" className="shrink-0 text-fg-faint">
                    ›
                  </span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      <TraceTimeline
        ref={timelineRef}
        identityKey={identityKey}
        phase={subscription.phase}
        blocks={blocks}
        taskInfo={{
          taskId,
          objective: row?.objective ?? null,
          lastStep: row?.lastStep ?? null,
          usage: row?.usage ?? null,
          subagentRole: row?.subagentRole ?? null,
          model: row?.model ?? null,
        }}
        status={status}
        waiting={waiting}
        tailState={row?.state ?? "running"}
        onFallbackFocus={focusHeading}
      />

      <TraceComposer
        value={actions}
        finished={finished}
        onDraftChange={onDraftChange}
        onSend={onSend}
        onPreview={onPreview}
        onConfirm={onConfirm}
        onDismiss={onDismiss}
        onFallbackFocus={focusHeading}
      />
    </div>
  );
}
