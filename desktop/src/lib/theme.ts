/**
 * 桌面端主题偏好。`preferences.json` 是权威，localStorage 只做首屏缓存。
 *
 * **偏好是三态，渲染是二态**，这两件事刻意分开：
 * - 偏好（`Theme`）多一个 `auto`，它表达「跟随操作系统」，要落盘、要过 RPC、
 *   要给 `set_theme` 工具用；
 * - 渲染（`ResolvedTheme`）只有 `dark` / `light`，`data-theme` 上永远不写 `auto`。
 *   CSS token（`index.css`、`highlight-light.css`）因此仍只有两套，不必为自动档
 *   复制一遍规则——`auto` 只是一个「现在该渲哪套」的问题，不是第三套配色。
 */
export type Theme = "auto" | "dark" | "light";

/** 最终落到 DOM (`data-theme`) 的二态色板。 */
export type ResolvedTheme = "dark" | "light";

export const THEME_STORAGE_KEY = "app.theme";

/**
 * 用「浅色」而不是「深色」作为查询条件：深色是兜底值，故只需问「是不是浅色」。
 * 这样 `matchMedia` 缺失时天然落到深色，不必再写一次反转。
 */
export const SYSTEM_LIGHT_QUERY = "(prefers-color-scheme: light)";

/** 仅认 "light" / "dark" / "auto"；未知或损坏值一律回退 "auto"。 */
export function parseTheme(value: unknown): Theme {
  if (typeof value !== "string") return "auto";
  const normalized = value.trim().toLowerCase();
  if (normalized === "light") return "light";
  if (normalized === "dark") return "dark";
  return "auto";
}

/** 把三态偏好解析为最终色板；`auto` 跟随系统外观，无 `matchMedia` 时兜底深色。 */
export function resolveTheme(theme: Theme): ResolvedTheme {
  if (theme === "light" || theme === "dark") return theme;
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    return window.matchMedia(SYSTEM_LIGHT_QUERY).matches ? "light" : "dark";
  }
  return "dark";
}

/** 首屏缓存读取；localStorage 在受限环境会抛，吞掉视为未缓存。 */
export function readCachedTheme(): Theme | null {
  try {
    const raw = localStorage.getItem(THEME_STORAGE_KEY);
    return raw === null ? null : parseTheme(raw);
  } catch {
    return null;
  }
}

/**
 * 应用主题：把解析后的色板写到 <html> 的 data-theme，并把**原始偏好**回写首屏缓存。
 *
 * 缓存里存偏好而不是解析结果：存 `"light"` 的话，用户选的是「跟随系统」，
 * 系统夜里换深色后下次启动仍会先画一帧浅色，然后才被 `resolveTheme` 纠正。
 */
export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = resolveTheme(theme);
  try {
    localStorage.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    /* 缓存写失败不影响渲染 */
  }
}

/** 监听操作系统深浅色变化，返回取消订阅函数。 */
export function watchSystemTheme(
  onChange: (resolved: ResolvedTheme) => void,
): () => void {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }
  const mql = window.matchMedia(SYSTEM_LIGHT_QUERY);
  const handler = (event?: MediaQueryListEvent) => {
    const isLight = event?.matches ?? mql.matches;
    onChange(isLight ? "light" : "dark");
  };
  // 老 WebKit 只有 `addListener`：两条路都留着，返回的清理函数与订阅方式配对。
  if (typeof mql.addEventListener === "function") {
    mql.addEventListener("change", handler);
    return () => mql.removeEventListener("change", handler);
  }
  mql.addListener(handler);
  return () => mql.removeListener(handler);
}
