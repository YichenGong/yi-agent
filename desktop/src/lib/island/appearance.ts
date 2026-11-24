/**
 * 浮窗与主窗口共用的外观同步。
 *
 * 两个窗口是两个独立 WebView，各自一份 JS 与世界。主题和字号档位都落在
 * `<html>` 的两个属性上（`data-theme` / `data-font-scale`），主窗口改的时候
 * 浮窗不会跟着变——用户会看到「主窗口亮、浮窗暗」。
 *
 * 同步靠两条路，缺一不可：
 * 1. **启动时读一次缓存**：浮窗可能在主窗口之后才创建，此时 localStorage 里
 *    已经是当前值。
 * 2. **`storage` 事件**：主窗口改值时写 localStorage，同源的其他窗口会收到
 *    通知。这是唯一能在「浮窗已经打开」时把它叫醒的通道——两个 WebView 之间
 *    没有别的共享状态。
 *
 * 为什么不走 Rust 转发：外观是纯前端关注点，让壳去搬运 `theme` / `font-scale`
 * 会把「浮窗是哑终端」这条边界弄脏。`localStorage` 天然同源共享，不需要新协议。
 */
import { FONT_SCALE_STORAGE_KEY, parseFontScale } from "../fontScale";
import { THEME_STORAGE_KEY, parseTheme } from "../theme";

/** 把缓存里的外观应用到当前文档。缓存缺失/损坏时保持 HTML 里已有的默认值。 */
export function applyCachedAppearance(): void {
  try {
    const theme = localStorage.getItem(THEME_STORAGE_KEY);
    // `parseTheme` 是「坏值也认一个」，直接读原始串更贴近主窗口首屏脚本：
    // 只有明确写 "light" 才切亮色，其余一律保持深色。
    if (typeof theme === "string" && theme.trim().toLowerCase() === "light") {
      document.documentElement.dataset.theme = "light";
    } else {
      document.documentElement.dataset.theme = "dark";
    }
  } catch {
    /* 受限环境读不到 localStorage：保持默认深色 */
  }

  try {
    const raw = localStorage.getItem(FONT_SCALE_STORAGE_KEY);
    const scale = parseFontScale(raw);
    if (scale !== null) {
      document.documentElement.dataset.fontScale = scale;
    }
  } catch {
    /* 同上：读不到就用 index.css 里的标准档 */
  }
}

/**
 * 监听主窗口写入的外观变更，就地应用。
 *
 * `storage` 事件只在**其他**窗口改动时触发，本窗口自己写不会回环，正好是
 * 我们要的语义。返回取消订阅函数。
 */
export function watchAppearance(): () => void {
  const onStorage = (event: StorageEvent) => {
    if (event.key === null) {
      // key 为 null = 整个 localStorage 被清空，此时按「全部回到默认」重读。
      applyCachedAppearance();
      return;
    }
    if (event.key === THEME_STORAGE_KEY) {
      applyThemeValue(event.newValue);
      return;
    }
    if (event.key === FONT_SCALE_STORAGE_KEY) {
      applyFontScaleValue(event.newValue);
    }
  };
  window.addEventListener("storage", onStorage);
  return () => window.removeEventListener("storage", onStorage);
}

/**
 * 从缓存重对齐一次，**只在真的不同时才写**。
 *
 * 为什么除了 `storage` 事件还要这个：WebKit 里两个独立 `WKWebView` 是否互相
 * 派发 `storage` 事件并不可靠（同一 `WKWebsiteDataStore` 共享存储，但事件
 * 传播在跨 webview 时有已知缺失）。赌它成立的结果是「改了主题，浮窗一直不跟」，
 * 而这正是验收第 10 条。所以浮窗用自己已有的 1 秒定时器顺带对一次账：
 * 确定性、不引入新 IPC、也不需要给壳加一条命令。
 *
 * 先比较再写：每秒无条件写 dataset 会让属性赋值反复走一遍样式失效判定。
 */
export function reconcileAppearance(): void {
  let wantedTheme = "dark";
  try {
    const raw = localStorage.getItem(THEME_STORAGE_KEY);
    if (typeof raw === "string" && raw.trim().toLowerCase() === "light") {
      wantedTheme = "light";
    }
  } catch {
    /* 读不到就按默认深色对齐 */
  }
  if (document.documentElement.dataset.theme !== wantedTheme) {
    document.documentElement.dataset.theme = wantedTheme;
  }

  let wantedScale: string | null = null;
  try {
    const scale = parseFontScale(localStorage.getItem(FONT_SCALE_STORAGE_KEY));
    wantedScale = scale;
  } catch {
    wantedScale = null;
  }
  if (wantedScale === null) return;
  if (document.documentElement.dataset.fontScale !== wantedScale) {
    document.documentElement.dataset.fontScale = wantedScale;
  }
}

/** 单值版本的写入口，拆出来是为了让 `watchAppearance` 的分支可测。 */
export function applyThemeValue(raw: unknown): void {
  const light = typeof raw === "string" && raw.trim().toLowerCase() === "light";
  document.documentElement.dataset.theme = light ? "light" : "dark";
}

/** `null` / 未知值不覆盖：宁可停在当前档位，也不要跳回一个用户没选过的档。 */
export function applyFontScaleValue(raw: unknown): void {
  const scale = parseFontScale(raw);
  if (scale !== null) document.documentElement.dataset.fontScale = scale;
}

/** 仅供测试/调用方复用的 re-export，避免它们各自 import 两个模块。 */
export { FONT_SCALE_STORAGE_KEY, THEME_STORAGE_KEY, parseFontScale, parseTheme };
