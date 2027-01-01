/**
 * 远端安装/传输进度的格式化与换算（纯函数，零副作用）。
 *
 * 后端 `InstallProgress`（`desktop/src-tauri/src/bridge.rs`）以 camelCase 序列化，
 * 可选字段缺失即不出现——前端用「有没有这个键」判断能不能画确定进度条。
 */

/** `app-server://status/<slot>` 与 `remote_status` 里的 `progress` 字段。 */
export interface RemoteInstallProgress {
  transferredBytes: number;
  totalBytes?: number;
  bytesPerSec?: number;
  resumed?: boolean;
  mode?: string;
  /**
   * 一行实时说明。本地编译开发版时宿主把 cargo 的进度（当前 crate、已编译数量、
   * 已耗时）塞在这里；此时没有 `totalBytes`，进度条走不确定态。
   */
  detail?: string;
}

const UNIT = 1024;
const UNITS = ["B", "KB", "MB", "GB"] as const;

/**
 * 1024 进制字节格式化：B 原样整数、KB 取整、MB/GB 一位小数（去掉 `.0`）。
 *
 * 负数与非有限值按 0 处理——进度条不该因为后端算出个 NaN 就显示 `NaN B`。
 */
export function formatBytes(bytes: number): string {
  return formatAmount(bytes, false);
}

/**
 * 速率格式化（1024 进制，单位后缀 `/s`）：`327680 -> "320 KB/s"`。
 */
export function formatSpeed(bytesPerSec: number): string {
  return formatAmount(bytesPerSec, true);
}

function formatAmount(value: number, perSecond: boolean): string {
  const suffix = perSecond ? "/s" : "";
  const safe = Number.isFinite(value) && value > 0 ? value : 0;
  let unitIndex = 0;
  let scaled = safe;
  while (scaled >= UNIT && unitIndex < UNITS.length - 1) {
    scaled /= UNIT;
    unitIndex += 1;
  }
  const unit = UNITS[unitIndex];
  if (unitIndex === 0) {
    return `${Math.round(scaled)} ${unit}${suffix}`;
  }
  if (unit === "KB") {
    return `${Math.round(scaled)} ${unit}${suffix}`;
  }
  // MB / GB：一位小数，整数值去掉多余的 `.0`（6.0 MB -> 6 MB）。
  const oneDecimal = (Math.round(scaled * 10) / 10).toFixed(1);
  const trimmed = oneDecimal.endsWith(".0")
    ? oneDecimal.slice(0, -2)
    : oneDecimal;
  return `${trimmed} ${unit}${suffix}`;
}

/**
 * 进度百分比（整数 0..100）；没有进度或 `totalBytes` 缺失/非正时返回 `null`
 * （画不确定态进度条）。
 */
export function progressPercent(
  progress: RemoteInstallProgress | null | undefined,
): number | null {
  if (!progress) return null;
  const total = progress.totalBytes;
  if (typeof total !== "number" || !Number.isFinite(total) || total <= 0) {
    return null;
  }
  const transferred = Number.isFinite(progress.transferredBytes)
    ? progress.transferredBytes
    : 0;
  const raw = Math.round((transferred / total) * 100);
  return Math.min(100, Math.max(0, raw));
}
