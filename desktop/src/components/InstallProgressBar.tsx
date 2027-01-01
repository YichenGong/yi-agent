import { useI18n } from "../lib/i18n";
import {
  formatBytes,
  formatSpeed,
  progressPercent,
  type RemoteInstallProgress,
} from "../lib/formatTransfer";

export interface InstallProgressBarProps {
  /** 当前阶段的可读文案（如「正在下载远端组件…」）。 */
  label: string;
  progress?: RemoteInstallProgress | null;
  /** 侧边栏用的紧凑模式：2px 细条 + 单行文案（标签截断，百分比/速度钉住）。 */
  compact?: boolean;
}

/**
 * 远端 SSH 安装进度条。
 *
 * 有 `totalBytes`（正数）画确定进度：`role="progressbar"` 带 `aria-valuenow`；
 * 没有（`probing` / `unpacking` 或探测阶段拿不到总量）画不确定态：脉冲动画、
 * **不带** `aria-valuenow`——读屏不该听到一个编出来的百分比。颜色只用语义
 * token，亮/暗主题自动跟随。
 */
export function InstallProgressBar({
  label,
  progress,
  compact = false,
}: InstallProgressBarProps) {
  const { t } = useI18n();
  const percent = progressPercent(progress);
  const determinate = percent !== null;
  const trackHeight = compact ? "h-0.5" : "h-1.5";
  const resumed = progress?.resumed === true;
  const delta =
    typeof progress?.mode === "string" && progress.mode.includes("delta");
  const speed =
    typeof progress?.bytesPerSec === "number"
      ? formatSpeed(progress.bytesPerSec)
      : null;
  // 不确定态 + 宿主给了实时文案（本地编译开发版）时展示它，而不是写死一段
  // 不会变的话；确定态仍按字节数画百分比，`detail` 不参与。
  const customDetail =
    !determinate &&
    typeof progress?.detail === "string" &&
    progress.detail.trim().length > 0
      ? progress.detail.trim()
      : null;

  const track = determinate ? (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      className={`w-full overflow-hidden rounded-full bg-line-strong ${trackHeight}`}
    >
      <div
        className="h-full rounded-full bg-accent-solid transition-[width] duration-150"
        style={{ width: `${percent}%` }}
      />
    </div>
  ) : (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      className={`w-full overflow-hidden rounded-full bg-line-strong ${trackHeight}`}
    >
      <div className="h-full w-2/5 rounded-full bg-accent-solid motion-safe:animate-pulse" />
    </div>
  );

  if (compact) {
    if (!determinate) {
      return (
        <div className="flex min-w-0 flex-col gap-1">
          {track}
          {customDetail !== null ? (
            <div className="flex min-w-0 items-center gap-1 text-[11px] leading-tight text-fg-subtle tabular-nums">
              <span className="shrink-0">{label}</span>
              <span className="min-w-0 flex-1 truncate">{customDetail}</span>
            </div>
          ) : (
            <div className="min-w-0 truncate text-[11px] leading-tight text-fg-subtle tabular-nums">
              {label}
            </div>
          )}
        </div>
      );
    }
    // 确定进度：标签可截断，百分比（含速度）钉在右侧，窄侧栏也看得到。
    const detail = speed ? `${percent}% · ${speed}` : `${percent}%`;
    return (
      <div className="flex min-w-0 flex-col gap-1">
        {track}
        <div className="flex min-w-0 items-center gap-1 text-[11px] leading-tight text-fg-subtle tabular-nums">
          <span className="min-w-0 flex-1 truncate">{label}</span>
          <span className="shrink-0">{detail}</span>
        </div>
      </div>
    );
  }

  const total = progress?.totalBytes;
  const detail = determinate
    ? [
        `${percent}%`,
        `${formatBytes(progress?.transferredBytes ?? 0)} / ${formatBytes(total ?? 0)}`,
        ...(speed ? [speed] : []),
      ].join(" · ")
    : customDetail;

  return (
    <div className="flex min-w-0 flex-col gap-1">
      {track}
      <div className="flex min-w-0 items-center gap-2 text-xs">
        <span className="shrink-0 text-fg">{label}</span>
        {detail !== null && (
          <span className="min-w-0 truncate text-fg-subtle tabular-nums">
            {detail}
          </span>
        )}
        {resumed && (
          <span className="shrink-0 rounded-full border border-accent-soft-border bg-accent-soft px-1.5 py-px text-[10px] leading-none text-accent-fg">
            {t("settings.remoteServer.badge.resumed")}
          </span>
        )}
        {delta && (
          <span className="shrink-0 rounded-full border border-accent-soft-border bg-accent-soft px-1.5 py-px text-[10px] leading-none text-accent-fg">
            {t("settings.remoteServer.badge.delta")}
          </span>
        )}
      </div>
    </div>
  );
}
