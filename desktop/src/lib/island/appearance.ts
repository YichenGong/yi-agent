/**
 * 浮窗与主窗口共用的外观同步 —— 但**只同步字号，不再同步主题**。
 *
 * 两个窗口是两个独立 WebView，各自一份 JS 与世界。外观落在 `<html>` 的两个
 * 属性上（`data-theme` / `data-font-scale`），主窗口改的时候浮窗不会跟着变。
 *
 * 主题为什么不再跟：灵动岛现在包住物理摄像头刘海（设计文档 §3.1），岛体必须
 * 始终纯黑。主窗口切成浅色时岛也跟着变白，中间那块刘海占位就会露出一条白色
 * 断层，观感直接崩掉。所以 `data-theme` 在本模块里只有一种取值：`dark`。
 *
 * 字号为什么还跟：`data-font-scale` 只影响文字大小，与岛的黑底无关；用户把
 * 主窗口字号调大后，岛上的标题也该同样放大，否则两处观感割裂。
 *
 * 同步靠两条路，缺一不可：
 * 1. **启动时读一次缓存**：浮窗可能在主窗口之后才创建，此时 localStorage 里
 *    已经是当前值。
 * 2. **`storage` 事件**：主窗口改值时写 localStorage，同源的其他窗口会收到
 *    通知。这是唯一能在「浮窗已经打开」时把它叫醒的通道——两个 WebView 之间
 *    没有别的共享状态。
 *
 * 为什么不走 Rust 转发：外观是纯前端关注点，让壳去搬运 `font-scale` 会把
 * 「浮窗是哑终端」这条边界弄脏。`localStorage` 天然同源共享，不需要新协议。
 */
import { FONT_SCALE_STORAGE_KEY, parseFontScale } from "../fontScale";
import {
  LANGUAGE_STORAGE_KEY,
  parseLanguage,
  resolveLanguage,
  type Language,
  type Locale,
} from "../language";

/** 岛体的唯一主题。物理刘海是纯黑硬件，岛不能比它亮。 */
const ISLAND_THEME = "dark";

/**
 * 上一次对账时看到的语言偏好。
 *
 * `reconcileAppearance` 每秒跑一次：只有偏好**真的变化**时才回调，否则每秒都会
 * 让浮窗 React 树重渲染一帧。`applyCachedAppearance`（启动时的首读）也刷新它，
 * 让首帧值与之后的对账对齐。
 */
let lastSeenLanguage: Language | null = null;

/**
 * 把缓存里的字号应用到当前文档，并把主题钉成深色。
 *
 * 缓存缺失/损坏时保持 HTML 里已有的默认值（HTML 已经写了 `data-theme="dark"`）。
 */
export function applyCachedAppearance(): void {
  // 主题不读缓存：主窗口存的是它自己的深浅色，与岛无关。
  document.documentElement.dataset.theme = ISLAND_THEME;

  try {
    const raw = localStorage.getItem(FONT_SCALE_STORAGE_KEY);
    const scale = parseFontScale(raw);
    if (scale !== null) {
      document.documentElement.dataset.fontScale = scale;
    }
  } catch {
    /* 受限环境读不到 localStorage：用 index.css 里的标准档 */
  }

  lastSeenLanguage = readCachedIslandLanguage();
}

/**
 * 监听主窗口写入的外观变更，就地应用。
 *
 * `storage` 事件只在**其他**窗口改动时触发，本窗口自己写不会回环，正好是
 * 我们要的语义。主窗口写主题的那条事件被**刻意忽略**（岛恒为深色）。返回
 * 取消订阅函数。
 */
export function watchAppearance(onLanguageChange?: (language: Language) => void): () => void {
  const onStorage = (event: StorageEvent) => {
    if (event.key === null) {
      // key 为 null = 整个 localStorage 被清空，此时按「字号回到默认 + 语言回默认」重读。
      applyCachedAppearance();
      onLanguageChange?.(lastSeenLanguage ?? readCachedIslandLanguage());
      return;
    }
    if (event.key === FONT_SCALE_STORAGE_KEY) {
      applyFontScaleValue(event.newValue);
    }
    if (event.key === LANGUAGE_STORAGE_KEY) {
      // 主窗口写的是**偏好**（可能是 `auto`）：原样交给回调，由浮窗自己解析。
      const next = parseLanguage(event.newValue);
      lastSeenLanguage = next;
      onLanguageChange?.(next);
    }
  };
  window.addEventListener("storage", onStorage);
  return () => window.removeEventListener("storage", onStorage);
}

/**
 * 读主窗口缓存里的**界面语言偏好**（`"auto" | "zh-CN" | "en"`）。
 *
 * 与字号同一条路径：浮窗可能后于主窗口创建，此时 localStorage 里已是当前值。
 * 缓存缺失或受限环境读不到时回落 `"auto"`（由 `resolveLanguage` 再解析，测试环境
 * 下落到 `zh-CN`）。
 */
export function readCachedIslandLanguage(): Language {
  try {
    return parseLanguage(localStorage.getItem(LANGUAGE_STORAGE_KEY));
  } catch {
    return "auto";
  }
}

/**
 * 读缓存语言并解析成显示语言（`"zh-CN" | "en"`）。
 *
 * 浮窗首帧用它决定 `I18nProvider` 的 `language`，避免先画一帧中文再跳英文。
 */
export function readCachedIslandLocale(): Locale {
  return resolveLanguage(readCachedIslandLanguage());
}

/**
 * 从缓存重对齐一次，**只在真的不同时才写**。
 *
 * 为什么除了 `storage` 事件还要这个：WebKit 里两个独立 `WKWebView` 是否互相
 * 派发 `storage` 事件并不可靠（同一 `WKWebsiteDataStore` 共享存储，但事件
 * 传播在跨 webview 时有已知缺失）。浮窗本来就有 1 秒定时器，顺带对一次账：
 * 确定性、不引入新 IPC、也不需要给壳加一条命令。
 *
 * 先比较再写：每秒无条件写 dataset 会让属性赋值反复走一遍样式失效判定。
 */
export function reconcileAppearance(onLanguageChange?: (language: Language) => void): void {
  // 语言对账：`storage` 事件在跨 WebView 时可能不派发，浮窗每秒顺带读一次缓存。
  // 只在偏好真的变化时才回调，避免每秒触发一次 React 重渲染。
  const language = readCachedIslandLanguage();
  // 没有基线（`applyCachedAppearance` 还没跑过）时先只记下当前值，不回调：
  // 「没观测过」不等于「变了」，否则挂载首帧会白白给回调推一次同值，
  // 让浮窗 React 树多渲染一帧。浮窗自己已在模块加载时调过
  // `applyCachedAppearance()`，正常路径下这个分支根本不会走到。
  const hadBaseline = lastSeenLanguage !== null;
  if (language !== lastSeenLanguage) {
    lastSeenLanguage = language;
    if (hadBaseline) onLanguageChange?.(language);
  }

  // 主题兜底：万一有别的代码把它改成过 light，这里拉回深色。
  if (document.documentElement.dataset.theme !== ISLAND_THEME) {
    document.documentElement.dataset.theme = ISLAND_THEME;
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

/**
 * 单值版本的主题写入口，拆出来是为了让 `watchAppearance` 的分支可测。
 *
 * 参数被刻意忽略：签名保留是为了「主题值进来也不改变结论」这一点可断言。
 */
export function applyThemeValue(_raw: unknown): void {
  document.documentElement.dataset.theme = ISLAND_THEME;
}

/** `null` / 未知值不覆盖：宁可停在当前档位，也不要跳回一个用户没选过的档。 */
export function applyFontScaleValue(raw: unknown): void {
  const scale = parseFontScale(raw);
  if (scale !== null) document.documentElement.dataset.fontScale = scale;
}
