/**
 * 卡片详情抽屉：不打断看板浏览的前提下，把一张卡的全部事实摊开。
 *
 * 为什么是抽屉而不是跳会话：四列上的卡片只能容纳 1–2 行标题，而「为什么失败」
 * 「在哪个 worktree」「合并到哪个分支」这些恰恰是用户点开卡片时想问的。跳走会
 * 丢掉看板的上下文（尤其手机端回来还要重新展开分组），侧滑抽屉则能在轮询刷新
 * 时原地跟着卡片状态变化。
 *
 * 组件本身不持有看板数据：`card` 由宿主从当轮 `cards` 里按 id 取最新快照传入，
 * 卡片从板面消失时宿主传 `null`，抽屉随之关闭。这里只负责展示与把点击交回去。
 *
 * 布局：抽屉是**覆盖层**（`absolute inset-0` 遮罩 + 右侧面板），不挤压四列宽度；
 * 挤压会让列在每次开合时重排，看着像界面抖了一下。
 */

import { useCallback, useEffect, useRef, useState } from "react";

import { useI18n } from "../lib/i18n";
import {
  type KanbanCard,
  type KanbanStatusTone,
  cardStatusMeta,
  formatRelativeTime,
} from "../lib/kanbanColumns";
import { KanbanCardDependencySection } from "./KanbanCardDependencySection";

export interface KanbanCardDrawerProps {
  /** 当前选中的卡；`null` 表示抽屉关闭。 */
  card: KanbanCard | null;
  /** 这张卡正在进行的动作（合并 / 取消 / 恢复 / 取消任务），用于切换按钮文案并挡住重复点击。 */
  pendingAction?: "request" | "cancel" | "prioritize" | "resume" | "cancelCard";
  /** 整块板是否已有卡在合并 / 排队：决定按钮说「合并」还是「加入合并队列」。 */
  mergeBusy: boolean;
  isMobile?: boolean;
  /**
   * 整块板上的卡。
   *
   * 依赖区块需要它回答两件事：某张前置卡此刻是否还在板面上（在才可跳转），
   * 以及候选前置里哪些会成环。不传时依赖区块退化为只读清单——不猜、不报错。
   */
  allCards?: KanbanCard[];
  /** 点前置/下游行时把抽屉切到那张卡。目标不在 `allCards` 时不会触发。 */
  onSelectCard?: (cardId: string) => void;
  /**
   * 提交依赖整份列表。
   *
   * 传了才允许编辑（且只有 `queued` 的实现卡）；返回的 Promise 被拒时抽屉
   * 就地展示错误，不吞掉异常。
   */
  onSetDeps?: (cardId: string, dependsOn: string[]) => Promise<void>;
  onClose: () => void;
  onOpenThread?: (threadId: string) => void;
  onMergeRequest: (cardId: string) => void;
  onMergeCancel: (cardId: string) => void;
  /** 把排队中的卡置顶到合并队列最前；不传时不渲染「置顶」。 */
  onMergePrioritize?: (cardId: string) => void;
  /**
   * 手动恢复一张失联的实现卡（续跑原会话）。
   *
   * 不传时抽屉不渲染该按钮：恢复是显式人工动作，调用方必须自己接上才出现。
   */
  onResumeStale?: (cardId: string) => void;
  /**
   * 取消整张卡（非终态卡片的主操作）。
   *
   * 不可逆，所以抽屉内走内联二次确认，确认后才回调；不传时不渲染「取消任务」，
   * 既有调用方（只看合并 / 恢复的宿主）行为不变。
   */
  onCancelCard?: (cardId: string) => void;
}

/** 终态：卡片已经结束，取消不再有意义（也不能取消）。 */
function isTerminalState(state: string): boolean {
  return state === "done" || state === "failed" || state === "cancelled";
}

/** 「已复制」停留时长：够看清，又不会一直挂着让人以为还能再点。 */
const COPIED_RESET_MS = 1500;

/** 语义色只用于状态点与轻描边；色值全部走 `--trace-*` 派生的工具类。 */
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
 * 本地绝对时间：相对时间给「多久以前」，绝对时间给「到底是哪一刻」。
 *
 * 按当前显示语言格式化，切到英文后日期也应是英文习惯；中文结果与旧实现一致
 * （旧实现不传 locale，jsdom / 浏览器默认给中文）。
 */
function formatLocalTime(iso: string, locale: string): string {
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return iso;
  return new Date(ms).toLocaleString(locale);
}

/** 时间线的一行（仅在有值时渲染）。 */
function TimelineRow({ label, iso }: { label: string; iso: string }) {
  const { locale } = useI18n();
  return (
    <div className="flex items-baseline justify-between gap-3 text-[11px]">
      <span className="shrink-0 text-fg-muted">{label}</span>
      <span className="min-w-0 text-right text-fg-subtle">
        <span className="tabular-nums">{formatRelativeTime(iso) ?? iso}</span>
        <span className="ml-1.5 text-fg-faint">{formatLocalTime(iso, locale)}</span>
      </span>
    </div>
  );
}

export function KanbanCardDrawer({
  card,
  pendingAction,
  mergeBusy,
  isMobile = false,
  allCards,
  onSelectCard,
  onSetDeps,
  onClose,
  onOpenThread,
  onMergeRequest,
  onMergeCancel,
  onMergePrioritize,
  onResumeStale,
  onCancelCard,
}: KanbanCardDrawerProps) {
  const { t, locale } = useI18n();
  /** 正在显示「已复制」的那一行；同一时刻只会有一行。 */
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [confirmingCancel, setConfirmingCancel] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  /**
   * 复制请求的序号。`writeText` 可能很慢，而抽屉可以在它 resolve 之前被关掉
   * 或换成另一张卡；序号一变就说明这次复制已经过期，绝不再写 state、也不再
   * 起定时器（那时清理 effect 早就跑过，定时器会没人收）。
   */
  const copySerialRef = useRef(0);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // 换卡就清掉复制反馈：上一张卡的「已复制」挂在新卡上会让人误会。
  // 同时让在途的复制请求作废。
  useEffect(() => {
    copySerialRef.current += 1;
    setCopiedKey(null);
    if (copyTimerRef.current !== null) {
      clearTimeout(copyTimerRef.current);
      copyTimerRef.current = null;
    }
  }, [card?.id]);

  // 切卡或卡片变为终态时自动收起二次确认面板：确认是针对「这张卡的这一刻」的，
  // 状态一变（尤其用户/后台把它取消了）就不该继续挂着。
  useEffect(() => {
    setConfirmingCancel(false);
  }, [card?.id, card?.state]);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
    };
  }, []);

  // `onClose` 由宿主以行内箭头传入，每次轮询都会换一个新函数；直接写进依赖
  // 会让监听器每 5 秒重挂一次。挂在 ref 上即可保持行为不变而只按开/关重绑。
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const isOpen = card !== null;

  // Esc 关闭：挂在 document 上而不是面板上，焦点落在抽屉内任意元素时都能响应。
  useEffect(() => {
    if (!isOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onCloseRef.current();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [isOpen]);

  const copyPath = useCallback(
    async (key: string, value: string) => {
      const serial = copySerialRef.current;
      try {
        const write = navigator.clipboard?.writeText;
        if (!write) return;
        await write.call(navigator.clipboard, value);
      } catch {
        // 无剪贴板权限时安静降级：路径仍可手动选中，且绝不误报「已复制」。
        return;
      }
      if (!mountedRef.current || serial !== copySerialRef.current) return;
      setCopiedKey(key);
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current);
      copyTimerRef.current = setTimeout(() => {
        copyTimerRef.current = null;
        setCopiedKey(null);
      }, COPIED_RESET_MS);
    },
    [],
  );

  if (card === null) return null;

  const meta = cardStatusMeta(card);
  const pendingRequest = pendingAction === "request";
  const pendingCancel = pendingAction === "cancel";
  const pendingPrioritize = pendingAction === "prioritize";
  const pendingCancelCard = pendingAction === "cancelCard";
  const anyPendingAction = pendingAction !== undefined;
  const canCancelCard = Boolean(onCancelCard && !isTerminalState(card.state));
  const activeDependentCount = (card.dependents ?? []).filter(
    (dep) => !isTerminalState(dep.state),
  ).length;
  // 恢复只对「实现卡 + 仍 running + 未合并 + 已失联 + 有原会话」开放——与看板
  // 侧 `resume_stale` 的准入判据同构，先在这里挡住必然被拒的按钮。
  const canResumeStale = Boolean(
    onResumeStale &&
      card.kind === "implementation" &&
      card.state === "running" &&
      !card.merging &&
      card.stale &&
      card.threadId,
  );
  const pendingResume =
    pendingAction === "resume" || card.resumePending === true;
  const canOpenThread = Boolean(card.threadId && onOpenThread);
  // 合并中的卡不给任何合并动作——判据与 `KanbanCardItem` / `MobileKanbanView`
  // 一致：先判 `merging`。否则 payload 万一同时给出 `merging` 与
  // `awaiting_merge`，抽屉里会冒出一个卡片上没有的「合并」按钮。
  const canMergeRequest = !card.merging && card.state === "awaiting_merge";
  const canMergeCancel = !card.merging && card.state === "merge_queued";
  const canMergePrioritize =
    canMergeCancel && card.mergeQueuePosition !== 1 && Boolean(onMergePrioritize);
  const canOpenOrigin = Boolean(
    card.originThreadId &&
      card.originThreadId !== card.threadId &&
      onOpenThread,
  );
  const sessionDiagnostic =
    card.stale || card.sessionObservation === "not_loaded"
      ? t("kanban.drawer.session.notLoaded")
      : card.sessionObservation === "unknown"
        ? t("kanban.drawer.session.unobserved")
        : null;

  const hasExceptions =
    card.detail !== undefined || sessionDiagnostic !== null;
  const hasBranches =
    card.source !== undefined ||
    card.base !== undefined ||
    card.originCard !== undefined;
  const timeline: Array<{ label: string; iso: string }> = [];
  if (card.enqueuedAt) timeline.push({ label: t("kanban.drawer.timeline.enqueued"), iso: card.enqueuedAt });
  if (card.mergeQueuedAt) {
    timeline.push({ label: t("kanban.drawer.timeline.mergeQueued"), iso: card.mergeQueuedAt });
  }
  if (card.terminalAt) timeline.push({ label: t("kanban.drawer.timeline.terminal"), iso: card.terminalAt });
  if (card.lastAliveAt) timeline.push({ label: t("kanban.drawer.timeline.lastAlive"), iso: card.lastAliveAt });
  if (card.observedAt) timeline.push({ label: t("kanban.drawer.timeline.observed"), iso: card.observedAt });

  const paths: Array<{ key: string; label: string; copyLabel: string; value: string }> =
    [];
  if (card.specPath) {
    paths.push({ key: "spec", label: "Spec", copyLabel: t("kanban.drawer.path.specCopy"), value: card.specPath });
  }
  if (card.planPath) {
    paths.push({ key: "plan", label: "Plan", copyLabel: t("kanban.drawer.path.planCopy"), value: card.planPath });
  }
  if (card.workdir) {
    paths.push({ key: "workdir", label: t("kanban.drawer.path.workdir"), copyLabel: t("kanban.drawer.path.workdirCopy"), value: card.workdir });
  }

  const primaryButton =
    "min-h-9 rounded-md border border-line-strong bg-raised px-3 py-1.5 text-xs font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-60";
  const secondaryButton =
    "min-h-9 rounded-md px-3 py-1.5 text-xs text-fg-muted hover:bg-raised hover:text-fg";
  const dangerButton =
    "min-h-9 rounded-md border border-trace-danger/40 px-3 py-1.5 text-xs font-medium text-trace-danger hover:bg-trace-danger/10 disabled:cursor-default disabled:opacity-60";
  const dangerConfirmButton =
    "min-h-8 rounded-md border border-trace-danger/60 bg-trace-danger/15 px-2.5 py-1 text-xs font-medium text-trace-danger hover:bg-trace-danger/25 disabled:cursor-default disabled:opacity-60";

  return (
    <div
      // 遮罩兼点击区：只有点在遮罩本身（面板之外）才关闭。面板上的点击在
      // 内层 stopPropagation，避免抽屉里任何一次点击都冒泡成「关掉自己」。
      className="absolute inset-0 z-20 bg-black/30"
      onClick={onClose}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="kanban-drawer-title"
        onClick={(event) => event.stopPropagation()}
        className={`absolute inset-y-0 right-0 flex flex-col border-l border-line-strong bg-panel shadow-xl ${
          isMobile ? "w-full max-w-[92%]" : "w-[380px] max-w-[90%]"
        }`}
      >
        <header className="shrink-0 space-y-2 border-b border-line px-4 py-3">
          <div className="flex items-center justify-between gap-2">
            <div className="flex min-w-0 items-center gap-1.5">
              <span className="inline-flex items-center gap-1.5 rounded-full bg-raised/80 px-2 py-0.5 text-[11px] text-fg-muted">
                <span
                  aria-hidden="true"
                  className={`size-1.5 shrink-0 rounded-full ${toneDotClass(meta.tone)}`}
                />
                {meta.label}
              </span>
              <span className="rounded-full bg-raised/80 px-2 py-0.5 text-[11px] text-fg-subtle">
                {card.kind === "merge" ? t("kanban.drawer.kind.merge") : t("kanban.drawer.kind.implementation")}
              </span>
            </div>
            <button
              type="button"
              aria-label={t("kanban.drawer.close")}
              onClick={onClose}
              className={`-mr-1 flex shrink-0 items-center justify-center rounded text-fg-muted hover:bg-raised hover:text-fg ${
                isMobile ? "min-h-10 w-10" : "size-8"
              }`}
            >
              ×
            </button>
          </div>
          <h2
            id="kanban-drawer-title"
            className="break-words text-sm font-semibold text-fg"
          >
            {card.title}
          </h2>
          <div className="flex items-center gap-1.5">
            <span className="min-w-0 break-all font-mono text-[11px] text-fg-faint">
              {card.id}
            </span>
            <button
              type="button"
              aria-label={t("kanban.drawer.copyId")}
              onClick={() => void copyPath("id", card.id)}
              className="shrink-0 rounded px-1 text-[11px] text-fg-muted hover:bg-raised hover:text-fg"
            >
              {copiedKey === "id" ? t("common.copied") : t("common.copy")}
            </button>
          </div>
        </header>

        {(canOpenThread ||
          canOpenOrigin ||
          canMergeRequest ||
          canMergeCancel ||
          canMergePrioritize ||
          canResumeStale ||
          canCancelCard) && (
          // 主操作条吸顶在正文之上：滚到时间线底部时，「合并」「打开会话」仍
          // 在拇指够得着的地方，不必先滚回顶部。
          <div className="shrink-0 border-b border-line px-4 py-2">
            <div className="flex flex-wrap items-center gap-2">
              {canOpenThread && (
                <button
                  type="button"
                  onClick={() => card.threadId && onOpenThread?.(card.threadId)}
                  className={primaryButton}
                >
                  {t("kanban.drawer.openExec")}
                </button>
              )}
              {canResumeStale && (
                <button
                  type="button"
                  disabled={pendingResume}
                  onClick={() => onResumeStale?.(card.id)}
                  className={primaryButton}
                >
                  {pendingResume
                    ? t("kanban.drawer.resumingStale")
                    : t("kanban.drawer.resumeStale")}
                </button>
              )}
              {canOpenOrigin && (
                <button
                  type="button"
                  onClick={() =>
                    card.originThreadId && onOpenThread?.(card.originThreadId)
                  }
                  className={secondaryButton}
                >
                  {t("kanban.drawer.openOrigin")}
                </button>
              )}
              {canMergeRequest && (
                <button
                  type="button"
                  disabled={pendingRequest}
                  onClick={() => onMergeRequest(card.id)}
                  className={primaryButton}
                >
                  {pendingRequest
                    ? t("kanban.merge.submitting")
                    : mergeBusy
                      ? t("kanban.merge.enqueue")
                      : t("kanban.merge.submit")}
                </button>
              )}
              {canMergePrioritize && (
                <button
                  type="button"
                  disabled={anyPendingAction}
                  onClick={() => onMergePrioritize?.(card.id)}
                  className={primaryButton}
                >
                  {pendingPrioritize
                    ? t("kanban.merge.prioritizing")
                    : t("kanban.merge.prioritize")}
                </button>
              )}
              {canMergeCancel && (
                <button
                  type="button"
                  disabled={pendingCancel || pendingPrioritize}
                  onClick={() => onMergeCancel(card.id)}
                  className={secondaryButton}
                >
                  {pendingCancel ? t("kanban.merge.cancelling") : t("kanban.merge.cancel")}
                </button>
              )}
              {canCancelCard && (
                <button
                  type="button"
                  disabled={anyPendingAction}
                  onClick={() => setConfirmingCancel((prev) => !prev)}
                  className={dangerButton}
                >
                  {pendingCancelCard
                    ? t("kanban.card.cancelling")
                    : t("kanban.card.cancel")}
                </button>
              )}
            </div>
            {confirmingCancel && canCancelCard && (
              <div
                role="region"
                aria-label={t("kanban.drawer.cancelConfirm.title")}
                className="mt-2 space-y-2 rounded-md border border-trace-danger/40 bg-trace-danger/5 p-3 text-xs"
              >
                <p className="font-medium text-fg">
                  {t("kanban.drawer.cancelConfirm.title")}
                </p>
                <p className="text-fg-muted">
                  {t("kanban.drawer.cancelConfirm.irreversible")}
                </p>
                {(card.merging ||
                  card.state === "running" ||
                  activeDependentCount > 0) && (
                  <ul className="list-disc space-y-1 pl-4 text-[11px] text-trace-danger">
                    {card.merging ? (
                      <li>{t("kanban.drawer.cancelConfirm.warnMerging")}</li>
                    ) : card.state === "running" ? (
                      <li>{t("kanban.drawer.cancelConfirm.warnRunning")}</li>
                    ) : null}
                    {activeDependentCount > 0 && (
                      <li>
                        {t("kanban.drawer.cancelConfirm.warnDependents", {
                          count: activeDependentCount,
                        })}
                      </li>
                    )}
                  </ul>
                )}
                <div className="flex items-center justify-end gap-2 pt-1">
                  <button
                    type="button"
                    disabled={pendingCancelCard}
                    onClick={() => setConfirmingCancel(false)}
                    className={secondaryButton}
                  >
                    {t("kanban.drawer.cancelConfirm.keep")}
                  </button>
                  <button
                    type="button"
                    disabled={anyPendingAction}
                    onClick={() => onCancelCard?.(card.id)}
                    className={dangerConfirmButton}
                  >
                    {pendingCancelCard
                      ? t("kanban.card.cancelling")
                      : t("kanban.drawer.cancelConfirm.confirm")}
                  </button>
                </div>
              </div>
            )}
          </div>
        )}

        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-4 py-3">
          {hasExceptions && (
            <section className="space-y-2">
              {card.detail !== undefined && (
                <div
                  className={`whitespace-pre-wrap break-words rounded-md border px-3 py-2 text-xs text-fg ${
                    card.state === "failed"
                      ? "border-trace-danger/50"
                      : "border-line"
                  }`}
                >
                  {card.detail}
                </div>
              )}
              {sessionDiagnostic !== null && (
                <div className="space-y-1 rounded-md border border-line px-3 py-2">
                  <p className="text-xs text-fg">{sessionDiagnostic}</p>
                  {(card.lastAliveAt !== undefined ||
                    card.observedAt !== undefined) && (
                    <p className="text-[11px] text-fg-muted">
                      {card.lastAliveAt !== undefined && (
                        <>
                          {t("kanban.drawer.timeline.lastAlive")}{" "}
                          {formatRelativeTime(card.lastAliveAt)}（
                          {formatLocalTime(card.lastAliveAt, locale)}）
                        </>
                      )}
                      {card.lastAliveAt !== undefined &&
                        card.observedAt !== undefined &&
                        " · "}
                      {card.observedAt !== undefined && (
                        <>
                          {t("kanban.drawer.timeline.observed")}{" "}
                          {formatRelativeTime(card.observedAt)}（
                          {formatLocalTime(card.observedAt, locale)}）
                        </>
                      )}
                    </p>
                  )}
                </div>
              )}
            </section>
          )}

          {hasBranches && (
            <section className="space-y-1">
              <h3 className="text-[11px] font-medium text-fg-muted">{t("kanban.drawer.section.branches")}</h3>
              {card.source !== undefined && (
                <p className="break-all font-mono text-[11px] text-fg-subtle">
                  {card.source}
                  {card.base !== undefined ? ` → ${card.base}` : ""}
                </p>
              )}
              {card.source === undefined && card.base !== undefined && (
                <p className="break-all font-mono text-[11px] text-fg-subtle">
                  → {card.base}
                </p>
              )}
              {card.originCard !== undefined && (
                <p className="break-all text-[11px] text-fg-muted">
                  {t("kanban.drawer.originCard")}{" "}
                  <span className="font-mono text-fg-subtle">{card.originCard}</span>
                </p>
              )}
            </section>
          )}

          {timeline.length > 0 && (
            <section className="space-y-1">
              <h3 className="text-[11px] font-medium text-fg-muted">{t("kanban.drawer.section.timeline")}</h3>
              {timeline.map((item) => (
                <TimelineRow key={item.label} label={item.label} iso={item.iso} />
              ))}
            </section>
          )}

          <KanbanCardDependencySection
            card={card}
            allCards={allCards}
            onSelectCard={onSelectCard}
            onSetDeps={onSetDeps}
          />

          {paths.length > 0 && (
            <section className="space-y-1.5">
              <h3 className="text-[11px] font-medium text-fg-muted">{t("kanban.drawer.section.paths")}</h3>
              {paths.map((item) => (
                <div key={item.key} className="flex items-start gap-2">
                  <div className="min-w-0 flex-1">
                    <p className="text-[11px] text-fg-muted">{item.label}</p>
                    <p className="break-all font-mono text-[11px] text-fg-subtle">
                      {item.value}
                    </p>
                  </div>
                  <button
                    type="button"
                    aria-label={item.copyLabel}
                    onClick={() => void copyPath(item.key, item.value)}
                    className="shrink-0 rounded px-1.5 py-0.5 text-[11px] text-fg-muted hover:bg-raised hover:text-fg"
                  >
                    {copiedKey === item.key ? t("common.copied") : t("common.copy")}
                  </button>
                </div>
              ))}
            </section>
          )}
        </div>
      </div>
    </div>
  );
}
