/**
 * 看板顶部的系统提示区：局部错误、合并异常、暂停派发、队列排空、Skill 冲突。
 *
 * 这些提示都**独立于四列**：被卡住的那张卡可能已经归档或被删掉，四列里根本
 * 没有它，但合并队列仍然停着——把入口绑在卡片上等于让人无处可点。
 *
 * 按严重度自上而下排列（错误 → 合并异常 → 暂停派发 → 排空 → 冲突），让最该
 * 动手的那条永远在最上面。全部为空时返回 `null`，一个空壳都不留。
 */

import type {
  KanbanBoardMeta,
  KanbanCard,
  KanbanMergeBlock,
} from "../lib/kanbanColumns";

/** 一次在线解锁可能需要的两种结论：卡仍 `running` 时必须二选一。 */
export type RecoverTarget = "done" | "needs_you";

export interface KanbanSystemBannersProps {
  actionError: string | null;
  onDismissActionError: () => void;
  mergeBlock: KanbanMergeBlock | null;
  /** 看板里能找得到的那张卡；找不到就是 `undefined`（已归档 / 已删）。 */
  blockedCard: KanbanCard | undefined;
  recovering: boolean;
  onOpenThread?: (threadId: string) => void;
  onRecover: (
    block: Extract<KanbanMergeBlock, { kind: "uncertain" }>,
    targetState?: RecoverTarget,
  ) => void;
  meta: KanbanBoardMeta;
  /** 窄屏：按钮放大到可点区域（`min-h-9`），标题允许换行而不是截断。 */
  isMobile?: boolean;
}

/** 语义色点：只做状态指示，不承担文字对比度。 */
function ToneDot({ className, pulse = false }: { className: string; pulse?: boolean }) {
  return (
    <span
      aria-hidden="true"
      className={`mt-1 h-1.5 w-1.5 shrink-0 rounded-full ${className}${
        pulse ? " animate-pulse" : ""
      }`}
    />
  );
}

/**
 * 「合并待确认 / 合并状态异常」提示条。
 *
 * 安全门零松动：卡片仍 `running` 时必须由用户二选一（`needs_you` / `done`），
 * 界面绝不替模型编结论；`corrupt` 只解释原因，**不提供任何按钮**——删掉一份
 * 读不懂的安全门等于放行第二次合并。
 */
function MergeBlockBanner({
  block,
  card,
  recovering,
  onOpenThread,
  onRecover,
  isMobile = false,
}: {
  block: KanbanMergeBlock;
  card: KanbanCard | undefined;
  recovering: boolean;
  onOpenThread?: (threadId: string) => void;
  onRecover: (
    block: Extract<KanbanMergeBlock, { kind: "uncertain" }>,
    targetState?: RecoverTarget,
  ) => void;
  isMobile?: boolean;
}) {
  const buttonClass = isMobile
    ? "shrink-0 min-h-9 rounded border border-line px-3 py-1.5 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
    : "shrink-0 rounded border border-line px-2 py-0.5 text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60";
  const secondaryClass = isMobile
    ? "shrink-0 min-h-9 rounded px-2.5 py-1.5 text-xs text-fg-muted hover:bg-raised hover:text-fg"
    : "shrink-0 rounded px-1.5 py-0.5 text-[11px] text-fg-muted hover:bg-raised hover:text-fg";

  if (block.kind === "corrupt") {
    return (
      <div className="space-y-1 rounded-md border border-trace-danger/60 bg-raised/60 px-2.5 py-2">
        <p className="flex items-center gap-1.5 text-xs font-medium text-fg">
          <ToneDot className="bg-trace-danger" />
          合并状态异常
        </p>
        <p className="break-all text-[11px] text-fg-muted">{block.reason}</p>
        <p className="text-[11px] text-fg-muted">
          盘上的合并记录无法读取，无法在线清理。请先确认没有合并进程在运行，
          再检查项目的合并状态文件（需要人工处理，界面不会替你删除）。
        </p>
      </div>
    );
  }

  // 卡片仍在跑：解锁前必须替它定一个结局，否则等于让界面替模型编结论。
  const running = card?.state === "running";
  const threadId = block.threadId;
  return (
    <div
      role="status"
      className="space-y-1 rounded-md border border-trace-warning/60 bg-raised/60 px-2.5 py-2"
    >
      <div className="flex items-baseline justify-between gap-2">
        <p
          className={
            isMobile
              ? "flex min-w-0 items-center gap-1.5 break-words text-xs font-medium text-fg"
              : "flex min-w-0 items-center gap-1.5 truncate text-xs font-medium text-fg"
          }
        >
          <ToneDot className="bg-trace-warning" />
          <span className="min-w-0">
            合并待确认
            <span className="ml-1.5 font-normal text-fg-muted">
              {card?.title ?? block.cardId}
            </span>
          </span>
        </p>
        {threadId && onOpenThread && (
          <button
            type="button"
            onClick={() => onOpenThread(threadId)}
            className={secondaryClass}
          >
            打开会话
          </button>
        )}
      </div>
      <p className="break-all text-[11px] text-fg-muted">
        {block.reason ??
          "上次合并在重启或异常中断后未能自动确认，合并队列已暂停。"}
      </p>
      <div className="flex flex-wrap items-center justify-end gap-1.5">
        {running ? (
          <>
            <button
              type="button"
              disabled={recovering}
              onClick={() => onRecover(block, "needs_you")}
              className={buttonClass}
            >
              {recovering ? "解锁中…" : "转为待处理并解锁"}
            </button>
            <button
              type="button"
              disabled={recovering}
              onClick={() => onRecover(block, "done")}
              className={buttonClass}
            >
              {recovering ? "解锁中…" : "标为已完成并解锁"}
            </button>
          </>
        ) : (
          <button
            type="button"
            disabled={recovering}
            onClick={() => onRecover(block)}
            className={buttonClass}
          >
            {recovering ? "解锁中…" : "确认并解锁"}
          </button>
        )}
      </div>
    </div>
  );
}

export function KanbanSystemBanners({
  actionError,
  onDismissActionError,
  mergeBlock,
  blockedCard,
  recovering,
  onOpenThread,
  onRecover,
  meta,
  isMobile = false,
}: KanbanSystemBannersProps) {
  const drain =
    meta.drain?.state === "draining" || meta.drain?.state === "other_plugin"
      ? meta.drain
      : null;

  if (actionError === null && mergeBlock === null && meta.launchBlocked === undefined && drain === null && meta.conflicts.length === 0) {
    return null;
  }

  return (
    <div className="space-y-2">
      {actionError !== null && (
        <div
          role="alert"
          className="flex items-start justify-between gap-2 rounded-md border border-line border-l-2 border-l-trace-danger bg-raised/60 px-2 py-1.5 text-xs text-fg"
        >
          <span className="break-all">{actionError}</span>
          <button
            type="button"
            aria-label="关闭错误提示"
            onClick={onDismissActionError}
            className="shrink-0 rounded px-1 text-fg-muted hover:bg-raised hover:text-fg"
          >
            ×
          </button>
        </div>
      )}

      {mergeBlock !== null && (
        <MergeBlockBanner
          block={mergeBlock}
          card={blockedCard}
          recovering={recovering}
          onOpenThread={onOpenThread}
          onRecover={onRecover}
          isMobile={isMobile}
        />
      )}

      {meta.launchBlocked !== undefined && (
        <div
          role="status"
          className="flex items-start gap-2 rounded-md border border-line bg-raised/60 px-2.5 py-2"
        >
          <ToneDot className="bg-trace-warning" />
          <div className="min-w-0 space-y-1">
            <p className="text-xs font-medium text-fg">当前暂停派发新任务</p>
            <p className="break-all text-[11px] text-fg-muted">
              {meta.launchBlocked}
            </p>
          </div>
        </div>
      )}

      {drain !== null && (
        <div className="flex items-start gap-2 rounded-md border border-line bg-raised/40 px-2.5 py-2">
          <ToneDot className="bg-fg-faint" />
          <p className="text-[11px] text-fg-muted">
            {drain.state === "draining"
              ? drain.phase
                ? `队列排空中（${drain.phase}）`
                : "队列排空中"
              : "当前由其他插件占用，新任务暂缓派发"}
          </p>
        </div>
      )}

      {meta.conflicts.length > 0 && (
        <details className="rounded-md border border-line bg-raised/40 px-2.5 py-2 text-[11px] text-fg-muted">
          <summary className="cursor-pointer select-none text-xs text-fg">
            检测到 {meta.conflicts.length} 个 Skill 命名冲突
          </summary>
          <ul className="mt-1.5 space-y-1.5">
            {meta.conflicts.map((conflict) => (
              <li key={conflict.name}>
                <p className="font-medium text-fg">{conflict.name}</p>
                <ul className="mt-0.5 space-y-0.5">
                  {conflict.paths.map((path) => (
                    <li key={path} className="break-all font-mono text-fg-subtle">
                      {path}
                    </li>
                  ))}
                </ul>
              </li>
            ))}
          </ul>
        </details>
      )}
    </div>
  );
}
