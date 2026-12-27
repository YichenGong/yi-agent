import { isWindows } from "./platform";

const DEFAULT_MAX_LENGTH = 36;

/**
 * 将长文件路径缩写为适合状态栏与单行工具卡片展示的紧凑形式：
 * 1. 将 `/Users/<user>`、`/home/<user>`、`C:\Users\<user>` 归一化为 `~`；
 * 2. 短路径或段数 <= 3 的路径原样保留（如 `/w`、`src/App.tsx`）；
 * 3. 超过 `maxLength` 且段数 >= 4 的路径做中段省略，保留首段与末级名称
 *    （如 `~/Documents/…/scratch-proj`）。
 *
 * Windows 平台（或显式 `keepNativeSeparators`）下，**原本就带反斜杠**的路径
 * （盘符、UNC、含 `\`）展示时换回 `\`：用户从资源管理器/命令行复制的路径长那样，
 * 改写成 `/` 反而让人对不上号。POSIX 路径（例如 Windows 前端连接的远端 SSH 槽位）
 * 保持 `/`。
 *
 * 盘符根目录（`C:\` / `C:/`）原样保留：剥掉尾部分隔符会变成 drive-relative 的
 * `C:`，和根目录语义不同。UNC（`\\server\share`）与 verbatim 前缀（`\\?\`、
 * `\\?\UNC\`）按 Windows 规则归一化后再缩写。
 */
export function shortenPath(
  rawPath: string,
  options?: { maxLength?: number; keepNativeSeparators?: boolean },
): string {
  const maxLength = options?.maxLength ?? DEFAULT_MAX_LENGTH;
  const trimmed = rawPath.trim();
  if (trimmed.length === 0) return rawPath;

  const keepNative = options?.keepNativeSeparators ?? isWindows();
  // verbatim 前缀先脱掉：`\\?\C:\...` -> `C:\...`，`\\?\UNC\srv\share` -> `\\srv\share`。
  const unverbatim = stripVerbatimPrefix(trimmed);
  // 只有分隔符的路径（`\`、`\\`、`//`）没有可剥的内容，原样返回，避免被剥成空串。
  if (/^[\\/]+$/.test(unverbatim)) return trimmed;

  // 盘符根目录（`C:\` / `C:/`）原样返回：剥掉尾部分隔符会变成 drive-relative 的 `C:`，
  // 且保留调用方写下的那一种分隔符（`C:\` 不因 keepNative=false 被改写成 `C:/`）。
  if (/^[A-Za-z]:[\\/]$/.test(unverbatim)) return unverbatim;

  // Windows 路径的识别范围：盘符路径与 UNC 一律认；只含反斜杠的相对路径仅在
  // Windows 渲染（`keepNative`）时认，避免把 macOS 上含 `\` 的字面文件名当成 Windows 路径。
  const hasBackslash = unverbatim.includes("\\");
  const isWinPath =
    /^[A-Za-z]:[\\/]/.test(unverbatim) ||
    unverbatim.startsWith("\\\\") ||
    unverbatim.startsWith("//") ||
    (hasBackslash && keepNative);
  const slashNormalized = isWinPath ? unverbatim.replace(/\\/g, "/") : unverbatim;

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

  const abbreviated = abbreviate(normalized, maxLength);
  if (keepNative && isWinPath && hasBackslash) return abbreviated.replace(/\//g, "\\");
  return abbreviated;
}

/**
 * 去掉 Windows verbatim 前缀：`\\?\UNC\srv\share` -> `\\srv\share`，
 * `\\?\C:\...` -> `C:\...`（`\\.\` 设备路径同理）。非 verbatim 路径原样返回。
 */
function stripVerbatimPrefix(path: string): string {
  const unc = /^\\\\\?\\UNC\\(.*)$/i.exec(path);
  if (unc) return `\\\\${unc[1]}`;
  const drive = /^\\\\[?.]\\[A-Za-z]:\\(.*)$/.exec(path);
  if (drive) return `${path.slice(4, 6)}\\${drive[1]}`;
  return path;
}

/** 第二、三段缩写规则：只处理已归一到 `/` 分隔的路径。 */
function abbreviate(normalized: string, maxLength: number): string {
  if (normalized.length <= maxLength) return normalized;

  if (normalized.startsWith("~/")) {
    const parts = normalized.slice(2).split("/").filter(Boolean);
    if (parts.length <= 2) return normalized;
    return `~/${parts[0]}/…/${parts[parts.length - 1]}`;
  }

  // UNC：`//server/share/...` 的 `//server/share` 是根，不可被压成 `/server`。
  if (normalized.startsWith("//")) {
    const parts = normalized.slice(2).split("/").filter(Boolean);
    if (parts.length <= 4) return normalized;
    const root = parts.slice(0, 2).join("/");
    return `//${root}/…/${parts[parts.length - 1]}`;
  }

  if (normalized.startsWith("/")) {
    const parts = normalized.slice(1).split("/").filter(Boolean);
    if (parts.length <= 2) return normalized;
    return `/${parts[0]}/…/${parts[parts.length - 1]}`;
  }

  // 盘符路径：`C:/work/...` 保留盘符作为首段。
  const drive = /^[A-Za-z]:\//.exec(normalized);
  if (drive) {
    const parts = normalized.slice(drive[0].length).split("/").filter(Boolean);
    if (parts.length <= 2) return normalized;
    return `${drive[0]}…/${parts[parts.length - 1]}`;
  }

  const parts = normalized.split("/").filter(Boolean);
  if (parts.length <= 2) return normalized;
  return `${parts[0]}/…/${parts[parts.length - 1]}`;
}
