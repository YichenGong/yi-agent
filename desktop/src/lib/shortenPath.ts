const DEFAULT_MAX_LENGTH = 36;

/**
 * 将长文件路径缩写为适合状态栏与单行工具卡片展示的紧凑形式：
 * 1. 将 `/Users/<user>`、`/home/<user>`、`C:\Users\<user>` 归一化为 `~`；
 * 2. 短路径或段数 <= 3 的路径原样保留（如 `/w`、`src/App.tsx`）；
 * 3. 超过 `maxLength` 且段数 >= 4 的路径做中段省略，保留首段与末级名称
 *    （如 `~/Documents/…/scratch-proj`）。
 */
export function shortenPath(rawPath: string, options?: { maxLength?: number }): string {
  const maxLength = options?.maxLength ?? DEFAULT_MAX_LENGTH;
  const trimmed = rawPath.trim();
  if (trimmed.length === 0) return rawPath;

  const isWinBackslash = /^[A-Za-z]:\\/.test(trimmed);
  const slashNormalized = isWinBackslash ? trimmed.replace(/\\/g, "/") : trimmed;
  const withoutTrailing =
    slashNormalized.length > 1 ? slashNormalized.replace(/\/+$/, "") : slashNormalized;

  let normalized = withoutTrailing;
  const unixHome = /^\/(?:Users|home)\/[^/]+(\/.*)?$/.exec(withoutTrailing);
  const winHome = /^[A-Za-z]:\/Users\/[^/]+(\/.*)?$/i.exec(withoutTrailing);
  if (unixHome) {
    normalized = unixHome[1] ? `~${unixHome[1]}` : "~";
  } else if (winHome) {
    normalized = winHome[1] ? `~${winHome[1]}` : "~";
  }

  if (normalized.length <= maxLength) return normalized;

  if (normalized.startsWith("~/")) {
    const parts = normalized.slice(2).split("/").filter(Boolean);
    if (parts.length <= 2) return normalized;
    return `~/${parts[0]}/…/${parts[parts.length - 1]}`;
  }

  if (normalized.startsWith("/")) {
    const parts = normalized.slice(1).split("/").filter(Boolean);
    if (parts.length <= 2) return normalized;
    return `/${parts[0]}/…/${parts[parts.length - 1]}`;
  }

  const parts = normalized.split("/").filter(Boolean);
  if (parts.length <= 2) return normalized;
  return `${parts[0]}/…/${parts[parts.length - 1]}`;
}
