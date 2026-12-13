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
  type KanbanDependencyStatus,
  type KanbanStatusTone,
  cardStatusMeta,
  dependencyStateLabel,
  eligibleDependencyCandidates,
  formatRelativeTime,
} from "../lib/kanbanColumns";

export interface KanbanCardDrawerProps {
  /** 当前选中的卡；`null` 表示抽屉关闭。 */
  card: KanbanCard | null;
  /** 这张卡正在进行的合并动作，用于切换按钮文案并挡住重复点击。 */
  pendingAction?: "request" | "cancel";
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

/** 依赖状态的色点：满足是成功色，异常是红色，等待/未知走中性色。 */
function dependencyTone(status: KanbanDependencyStatus): KanbanStatusTone {
  switch (status) {
    case "satisfied":
      return "success";
    case "failed":
    case "cancelled":
    case "missing":
      return "danger";
    default:
      return "neutral";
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
}: KanbanCardDrawerProps) {
  const { t, locale } = useI18n();
  /** 正在显示「已复制」的那一行；同一时刻只会有一行。 */
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  /** 依赖提交在途：挡住重复点击，按钮显示「提交中…」。 */
  const [depsBusy, setDepsBusy] = useState(false);
  /** 依赖提交失败的原话：就地展示，不抬成整页错误。 */
  const [depsError, setDepsError] = useState<string | null>(null);
  /** 候选选择器的检索词。 */
  const [depQuery, setDepQuery] = useState("");
  /**
   * 上一次提交成功后的依赖列表。
   *
   * `card` 是宿主的轮询快照：提交成功后要等下一次刷新才会变。连点两次
   * 「移除 A」「添加 B」时，第二次若还拿 `card.dependsOn` 拼，就会把刚移除
   * 的 A 又发回去。先在本地记下提交结果，等宿主送来新的 `dependsOn` 再让位
   * 给服务端真值。
   */
  const [depsDraft, setDepsDraft] = useState<string[] | null>(null);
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

  // 换卡同样要清掉依赖提交的忙碌/错误/检索态：上一张卡「不再排队」的错误
  // 挂到下一张卡上，看起来就像下一张也坏了。
  useEffect(() => {
    setDepsBusy(false);
    setDepsError(null);
    setDepQuery("");
    setDepsDraft(null);
  }, [card?.id]);

  // 宿主的快照追上来（刷新完成）时丢掉本地草稿，之后一律以服务端为准。
  const serverDepsKey = (card?.dependsOn ?? []).join("\u0000");
  useEffect(() => {
    setDepsDraft(null);
  }, [serverDepsKey]);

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

  const meta = cardStatusMeta(card);  const pendingRequest = pendingAction === "request";
  const pendingCancel = pendingAction === "cancel";
  const canOpenThread = Boolean(card.threadId && onOpenThread);
  // 合并中的卡不给任何合并动作——判据与 `KanbanCardItem` / `MobileKanbanView`
  // 一致：先判 `merging`。否则 payload 万一同时给出 `merging` 与
  // `awaiting_merge`，抽屉里会冒出一个卡片上没有的「合并」按钮。
  const canMergeRequest = !card.merging && card.state === "awaiting_merge";
  const canMergeCancel = !card.merging && card.state === "merge_queued";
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
    card.detail !== undefined || sessionDiagnostic !== null;  const hasBranches =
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

  // —— 依赖区块 ——
  /** 当前生效的依赖列表：本地草稿优先，其次宿主快照。 */
  const currentDeps = depsDraft ?? card.dependsOn ?? [];
  const dependencyItems = card.dependencyItems ?? [];
  const dependents = card.dependents ?? [];
  // 只有 `queued` 的实现卡可改：离开队列后服务端会拒绝，界面就不该给控件。
  const canEditDeps =
    onSetDeps !== undefined &&
    card.state === "queued" &&
    card.kind === "implementation" &&
    !card.merging;
  const hasDependencyBlock = dependencyItems.length > 0 || dependents.length > 0;
  // 只读且一条依赖都没有时整块隐藏：空的「依赖关系」只是在抽屉里多占一屏。
  const showDependencyBlock = hasDependencyBlock || canEditDeps;
  // 跳转只在目标仍存在于板面时才给：归档 / 已删除的卡没有可切换的对象。
  const boardIds = new Set((allCards ?? []).map((entry) => entry.id));
  const candidateQuery = depQuery.trim().toLowerCase();
  const dependencyCandidates = canEditDeps
    ? eligibleDependencyCandidates(card, allCards ?? []).filter((candidate) => {
        if (candidateQuery === "") return true;
        return (
          candidate.title.toLowerCase().includes(candidateQuery) ||
          candidate.id.toLowerCase().includes(candidateQuery)
        );
      })
    : [];

  /** 提交整份依赖列表；失败时就地展示原话，绝不让异常静默消失。 */
  const submitDeps = async (next: string[]) => {
    if (!onSetDeps || depsBusy) return;
    setDepsBusy(true);
    setDepsError(null);
    try {
      await onSetDeps(card.id, next);
      if (!mountedRef.current) return;
      setDepsDraft(next);
    } catch (error) {
      if (!mountedRef.current) return;
      // 被拒时板面多半已经比界面新：草稿作废，等宿主的刷新结果说话。
      setDepsDraft(null);
      setDepsError(error instanceof Error ? error.message : String(error));
    } finally {
      if (mountedRef.current) setDepsBusy(false);
    }
  };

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

        {(canOpenThread || canOpenOrigin || canMergeRequest || canMergeCancel) && (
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
              {canMergeCancel && (
                <button
                  type="button"
                  disabled={pendingCancel}
                  onClick={() => onMergeCancel(card.id)}
                  className={secondaryButton}
                >
                  {pendingCancel ? t("kanban.merge.cancelling") : t("kanban.merge.cancel")}
                </button>
              )}
            </div>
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

          {showDependencyBlock && (
            <section
              role="region"
              aria-label={t("kanban.drawer.section.deps")}
              className="space-y-2"
            >
              <h3 className="text-[11px] font-medium text-fg-muted">
                {t("kanban.drawer.section.deps")}
              </h3>

              {hasDependencyBlock ? (
                <>
                  {dependencyItems.length > 0 && (
                    <div className="space-y-1">
                      <h4 className="text-[11px] text-fg-faint">
                        {t("kanban.drawer.deps.upstream")}
                      </h4>
                      {dependencyItems.map((item) => {
                        const onBoard = boardIds.has(item.id);
                        const label = dependencyStateLabel(item);
                        const tone = dependencyTone(item.status);
                        const content = (
                          <>
                            <span className="min-w-0 flex-1 truncate text-fg">
                              {item.title || item.id}
                            </span>
                            {item.archived && (
                              <span className="shrink-0 rounded bg-raised px-1.5 py-0.5 text-[10px] text-fg-subtle">
                                {t("kanban.drawer.deps.archived")}
                              </span>
                            )}
                            <span className="inline-flex shrink-0 items-center gap-1 text-[10px] text-fg-muted">
                              <span
                                aria-hidden="true"
                                className={`size-1.5 rounded-full ${toneDotClass(tone)}`}
                              />
                              {label}
                            </span>
                            <span className="shrink-0 font-mono text-[10px] text-fg-faint">
                              {item.id}
                            </span>
                          </>
                        );
                        return (
                          <div
                            key={item.id}
                            data-dependency-id={item.id}
                            data-dependency-status={item.status}
                            className="flex items-center gap-2 rounded border border-line px-2 py-1 text-[11px]"
                          >
                            {onBoard && onSelectCard ? (
                              <button
                                type="button"
                                onClick={() => onSelectCard(item.id)}
                                aria-label={t("kanban.drawer.deps.jump", {
                                  title: item.title || item.id,
                                })}
                                className="-mx-1 flex min-w-0 flex-1 items-center gap-2 rounded px-1 py-0.5 text-left hover:bg-raised"
                              >
                                {content}
                              </button>
                            ) : (
                              <div className="flex min-w-0 flex-1 items-center gap-2">
                                {content}
                              </div>
                            )}
                            {canEditDeps && (
                              <button
                                type="button"
                                disabled={depsBusy}
                                aria-label={t("kanban.drawer.deps.remove", {
                                  title: item.title || item.id,
                                })}
                                onClick={() =>
                                  void submitDeps(
                                    currentDeps.filter((id) => id !== item.id),
                                  )
                                }
                                className="shrink-0 rounded px-1.5 py-0.5 text-[11px] text-fg-muted hover:bg-raised hover:text-trace-danger disabled:cursor-default disabled:opacity-60"
                              >
                                ×
                              </button>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}

                  {dependents.length > 0 && (
                    <div className="space-y-1">
                      <h4 className="text-[11px] text-fg-faint">
                        {t("kanban.drawer.deps.downstream")}
                      </h4>
                      {dependents.map((dependent) => {
                        const onBoard = boardIds.has(dependent.id);
                        const content = (
                          <>
                            <span className="min-w-0 flex-1 truncate text-fg">
                              {dependent.title || dependent.id}
                            </span>
                            <span className="shrink-0 rounded bg-raised px-1.5 py-0.5 text-[10px] text-fg-muted">
                              {dependencyStateLabel({
                                state: dependent.state,
                                status: "waiting",
                              })}
                            </span>
                            <span className="shrink-0 font-mono text-[10px] text-fg-faint">
                              {dependent.id}
                            </span>
                          </>
                        );
                        return (
                          <div
                            key={dependent.id}
                            data-dependent-id={dependent.id}
                            className="flex items-center gap-2 rounded border border-line px-2 py-1 text-[11px]"
                          >
                            {onBoard && onSelectCard ? (
                              <button
                                type="button"
                                onClick={() => onSelectCard(dependent.id)}
                                aria-label={t("kanban.drawer.deps.jump", {
                                  title: dependent.title || dependent.id,
                                })}
                                className="-mx-1 flex min-w-0 flex-1 items-center gap-2 rounded px-1 py-0.5 text-left hover:bg-raised"
                              >
                                {content}
                              </button>
                            ) : (
                              <div className="flex min-w-0 flex-1 items-center gap-2">
                                {content}
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </>
              ) : (
                <p className="text-[11px] text-fg-faint">
                  {t("kanban.drawer.deps.none")}
                </p>
              )}

              {canEditDeps && (
                <div className="space-y-1.5 rounded border border-line bg-raised/40 px-2 py-2">
                  {dependencyCandidates.length === 0 && candidateQuery === "" ? (
                    <p className="text-[11px] text-fg-faint">
                      {t("kanban.drawer.deps.noCandidate")}
                    </p>
                  ) : (
                    <>
                      <label className="block">
                        <span className="sr-only">
                          {t("kanban.drawer.deps.search")}
                        </span>
                        <input
                          type="search"
                          role="searchbox"
                          aria-label={t("kanban.drawer.deps.search")}
                          placeholder={t("kanban.drawer.deps.searchPlaceholder")}
                          value={depQuery}
                          onChange={(event) => setDepQuery(event.target.value)}
                          className="w-full rounded border border-line bg-surface px-2 py-1 text-[11px] text-fg placeholder:text-fg-faint focus:border-line-strong focus:outline-none"
                        />
                      </label>
                      <div className="max-h-32 space-y-0.5 overflow-y-auto">
                        {dependencyCandidates.length === 0 ? (
                          <p className="text-[11px] text-fg-faint">
                            {t("kanban.drawer.deps.noCandidate")}
                          </p>
                        ) : (
                          dependencyCandidates.map((candidate) => (
                            <button
                              key={candidate.id}
                              type="button"
                              disabled={depsBusy}
                              onClick={() =>
                                void submitDeps([...currentDeps, candidate.id])
                              }
                              className="flex w-full items-center gap-2 rounded px-1.5 py-1 text-left text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
                            >
                              <span className="min-w-0 flex-1 truncate">
                                {candidate.title || candidate.id}
                              </span>
                              <span className="shrink-0 rounded bg-raised px-1.5 py-0.5 text-[10px] text-fg-muted">
                                {cardStatusMeta(candidate).label}
                              </span>
                              <span className="shrink-0 font-mono text-[10px] text-fg-faint">
                                {candidate.id}
                              </span>
                            </button>
                          ))
                        )}
                      </div>
                    </>
                  )}
                  {depsBusy && (
                    <p className="text-[11px] text-fg-muted">
                      {t("kanban.drawer.deps.saving")}
                    </p>
                  )}
                  {depsError !== null && (
                    <p role="alert" className="text-[11px] text-trace-danger">
                      {t("kanban.drawer.deps.errorPrefix")}
                      {depsError}
                    </p>
                  )}
                </div>
              )}

              {/* 只读态下的失败没有控件可改，但仍要让人知道刚才被抓到了。 */}
              {!canEditDeps && depsError !== null && (
                <p role="alert" className="text-[11px] text-trace-danger">
                  {t("kanban.drawer.deps.errorPrefix")}
                  {depsError}
                </p>
              )}
            </section>
          )}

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
