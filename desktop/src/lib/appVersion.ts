/**
 * 规范化版本号展示串：统一带一个小写 `v` 前缀，空串或仅含前缀时返回 `null`。
 */
export function formatAppVersion(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const stripped = trimmed.replace(/^[vV]/, "").trim();
  if (!stripped) return null;
  return `v${stripped}`;
}

/**
 * 合并应用壳版本（Tauri `getVersion()`）与后端 `build/info` 版本。
 *
 * Tauri 桌面/iOS 端优先展示壳版本；纯浏览器端或壳读取失败时回退到后端版本。
 */
export function resolveAppVersion(
  shellVersion: string | null | undefined,
  serverVersion: string | null | undefined,
): string | null {
  return formatAppVersion(shellVersion) ?? formatAppVersion(serverVersion);
}
