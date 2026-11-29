/**
 * `/compact` 的四态进度卡（spec §5）。
 *
 * 一张卡从 `running` 就地演进到终态（`compacted` / `not_reduced` / `failed`），
 * 所以四种形态共用同一个外壳，只有状态行以下的内容不同。`running` 是本组件里
 * 唯一自带计时器的形态：耗时由 `startedAt` 推导（不累加 tick 数），这样即使
 * 组件被卸载重挂，显示的时间也仍然正确。
 */
import { useEffect, useState } from "react";
import type { CompactNoticeBody } from "../lib/session";

/** 千分位。与 `UsageCard` / `ContextCard` 同一实现：卡片里数字要能一眼扫读。 */
function thousands(n: number): string {
  return Number.isFinite(n) ? n.toLocaleString("en-US") : "0";
}

/** 总耗时：不足 0.1s 时显示 `<0.1s`，否则保留一位小数（spec §5.2）。 */
function formatDuration(startedAt: number, finishedAt: number): string {
  const ms = Math.max(0, finishedAt - startedAt);
  if (ms < 100) return "<0.1s";
  return `${(ms / 1000).toFixed(1)}s`;
}

/**
 * 降幅徽标。分母为 0、数值非有限、或压缩后反而变大时一律不显示——
 * 这些情况下百分比没有意义，硬算只会得到 `NaN%` 或一个负数谎言。
 */
function reductionBadge(beforeTokens: number, afterTokens: number): string | null {
  if (!(beforeTokens > 0) || !Number.isFinite(afterTokens) || afterTokens > beforeTokens) {
    return null;
  }
  const pct = Math.round(((beforeTokens - afterTokens) / beforeTokens) * 100);
  return `-${pct}%`;
}

export function CompactCard({
  body,
  onRetry,
  retryDisabled = false,
}: {
  body: CompactNoticeBody;
  onRetry?: () => void;
  retryDisabled?: boolean;
}) {
  const [elapsedSec, setElapsedSec] = useState(() =>
    body.phase === "running" ? Math.max(0, Math.floor((Date.now() - body.startedAt) / 1000)) : 0,
  );

  useEffect(() => {
    if (body.phase !== "running") return;
    const sync = () => {
      setElapsedSec(Math.max(0, Math.floor((Date.now() - body.startedAt) / 1000)));
    };
    // 先立刻同步一次再起计时器：重挂时首帧就显示真实耗时，而不是从 0s 数起。
    sync();
    const timer = window.setInterval(sync, 1000);
    return () => window.clearInterval(timer);
  }, [body.phase, body.startedAt]);

  if (body.phase === "running") {
    return (
      <div
        data-testid="compact-card"
        data-compact-phase="running"
        role="status"
        className="my-2 w-full max-w-md self-center rounded-lg border border-line bg-panel/80 px-3.5 py-2.5 text-xs"
      >
        <div className="flex items-center justify-between gap-2">
          <span className="flex items-center gap-2 font-medium text-fg">
            <span aria-hidden="true" className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-sky-500" />
            正在压缩上下文
          </span>
          <span className="tabular-nums text-fg-subtle">{elapsedSec}s</span>
        </div>
        <p className="mt-1.5 text-fg-muted">
          正在整理历史对话并生成摘要，期间可继续输入下一条消息
        </p>
        <div className="mt-2 h-0.5 w-full overflow-hidden rounded-full bg-raised">
          <div className="compact-progress-bar h-full w-1/3 rounded-full bg-sky-500/80" />
        </div>
      </div>
    );
  }

  if (body.phase === "compacted") {
    const stats = body.stats;
    const badge = stats ? reductionBadge(stats.beforeTokens, stats.afterTokens) : null;
    // 比例条：满宽代表压缩前，填充宽度代表压缩后。压缩后反而更大时夹到 100%，
    // 否则条会溢出轨道（那属于服务端异常数据，也不该画出「负的占用」）。
    const ratioPct =
      stats && stats.beforeTokens > 0 && Number.isFinite(stats.afterTokens)
        ? Math.min(100, Math.max(0, (stats.afterTokens / stats.beforeTokens) * 100))
        : null;

    return (
      <div
        data-testid="compact-card"
        data-compact-phase="compacted"
        className="my-2 w-full max-w-md self-center rounded-lg border border-line bg-panel/80 px-3.5 py-2.5 text-xs"
      >
        <div className="flex items-center justify-between gap-2">
          <span className="flex items-center gap-2 font-medium text-fg">
            <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-emerald-500" />
            上下文已压缩
          </span>
          <span className="tabular-nums text-fg-subtle">
            {formatDuration(body.startedAt, body.finishedAt)}
          </span>
        </div>
        {stats ? (
          <div className="mt-2 flex flex-col gap-1.5">
            <div className="flex items-baseline justify-between gap-2">
              <span className="text-fg-muted">估算 Token</span>
              <span className="flex items-baseline gap-1.5 tabular-nums text-fg">
                <span>
                  {thousands(stats.beforeTokens)} → {thousands(stats.afterTokens)}
                </span>
                {badge !== null && (
                  <span className="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[11px] font-medium text-[var(--trace-success)]">
                    {badge}
                  </span>
                )}
              </span>
            </div>
            {ratioPct !== null && (
              <div
                data-testid="compact-ratio-bar"
                className="h-1.5 w-full overflow-hidden rounded-full bg-raised"
              >
                <div
                  className="h-full rounded-full bg-emerald-500/80"
                  style={{ width: `${ratioPct}%` }}
                />
              </div>
            )}
            <div className="flex items-baseline justify-between gap-2">
              <span className="text-fg-muted">消息条数</span>
              <span className="tabular-nums text-fg">
                {thousands(stats.beforeMessages)} 条 → {thousands(stats.afterMessages)} 条
              </span>
            </div>
          </div>
        ) : (
          <p className="mt-1.5 text-fg-muted">已完成历史摘要整理</p>
        )}
        <p className="mt-2 text-fg-subtle">后续对话将基于压缩后的摘要继续</p>
      </div>
    );
  }

  if (body.phase === "not_reduced") {
    return (
      <div
        data-testid="compact-card"
        data-compact-phase="not_reduced"
        className="my-2 w-full max-w-md self-center rounded-lg border border-line bg-panel/80 px-3.5 py-2.5 text-xs"
      >
        <div className="flex items-center gap-2 font-medium text-fg">
          <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-fg-subtle" />
          无需压缩
        </div>
        <p className="mt-1.5 text-fg-muted">当前对话历史较短，压缩不会减少上下文体积</p>
      </div>
    );
  }

  return (
    <div
      data-testid="compact-card"
      data-compact-phase="failed"
      role="alert"
      className="my-2 w-full max-w-md self-center rounded-lg border border-red-500/35 bg-panel/80 px-3.5 py-2.5 text-xs"
    >
      <div className="flex items-center gap-2 font-medium text-fg">
        <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-red-500" />
        压缩失败
      </div>
      <p className="mt-1.5 whitespace-pre-wrap break-words text-[var(--trace-danger)]">
        {body.error}
      </p>
      {onRetry && (
        <div className="mt-2 flex justify-end">
          <button
            type="button"
            disabled={retryDisabled}
            onClick={onRetry}
            className="rounded-md border border-line-strong px-2.5 py-1 text-xs text-fg hover:bg-raised disabled:opacity-50"
          >
            重试
          </button>
        </div>
      )}
    </div>
  );
}
