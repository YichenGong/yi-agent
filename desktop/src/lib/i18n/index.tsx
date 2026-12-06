/**
 * 全前端 i18n 运行时 —— 零依赖、编译期强类型。
 *
 * 分三层：
 * 1. **模块级 `activeLocale`**：非 React 代码（`lib/` 里的纯函数、启动期兜底页、
 *    测试）通过 `t()` 读取它，默认 `"zh-CN"`。
 * 2. **`I18nProvider`**：把三态偏好解析成二态显示语言，同步模块级 locale 与
 *    `<html lang>`，再经 Context 向下分发 `{ language, locale, t }`。
 * 3. **`useI18n()`**：组件用；未包 Provider 时（既有单测就是这样）安全回退到
 *    模块级 locale，绝不抛错。
 *
 * 为什么 `.tsx` 而不是 `index.ts`：`I18nProvider` 要返回 JSX，而 esbuild 不把
 * `.ts` 当 JSX（实测 `Expected ">" but found "data"`），`tsc` 同样直接报
 * `TS1161`。导出面与 `import ... from "./i18n"` 不受影响。
 */
import {
  createContext,
  useContext,
  useMemo,
  type ReactElement,
  type ReactNode,
} from "react";
import { resolveLanguage, type Language } from "../language";
import { en } from "./en";
import { zhCN, type MessageKey } from "./zh-CN";
import type { Locale } from "./types";

export type { MessageKey } from "./zh-CN";
export type { Locale } from "./types";

/** 占位符参数：`t("common.itemCount", { count: 3 })` 里的 `{ count: 3 }`。 */
export type TranslateParams = Record<string, string | number>;

/** 已绑定语言的翻译函数，组件拿到后不必再传 locale。 */
export type TranslateFn = (key: MessageKey, params?: TranslateParams) => string;

const DICTIONARIES: Record<Locale, Record<MessageKey, string>> = {
  "zh-CN": zhCN,
  en,
};

let activeLocale: Locale = "zh-CN";

/** 当前模块级显示语言。非 React 代码据此拼文案时用。 */
export function getActiveLocale(): Locale {
  return activeLocale;
}

/**
 * 切换模块级显示语言。
 *
 * 主要给测试与启动期初始化用；`I18nProvider` 在渲染期也会对齐它，见
 * `syncModuleLocale`。
 */
export function setActiveLocale(locale: Locale): void {
  activeLocale = locale;
}

/**
 * 把模块级 locale 与 `<html lang>` 对齐到 `locale`，**只在真的不同时写**。
 *
 * 为什么在渲染期同步而不是 effect 里：后续任务会把用户可见文案搬进 `lib/` 的
 * 纯函数（`getSlashCommands()`、`formatRelativeTime()` …），组件在 render 里
 * 直接调模块级 `t()`。若等 effect 提交后才更新，语言切换后的第一帧会读到旧
 * locale，而那个子组件的输入并没有变化、不会再重渲染——错语言会一直挂着。
 *
 * 为什么可以承受「渲染期写外部可变状态」：写进去的是**由 props 推导出的幂等值**，
 * 不是事件产生的状态；写前比对、只在不同时写，StrictMode 的双次渲染与并发渲染
 * 的重复执行都收敛到同一个结果，不存在可观察的顺序差异。
 */
function syncModuleLocale(locale: Locale): void {
  if (activeLocale !== locale) activeLocale = locale;
  if (document.documentElement.lang !== locale) {
    document.documentElement.lang = locale;
  }
}

/**
 * 翻译并替换 `{name}` 占位符。
 *
 * `locale` 省略时用模块级 locale。字典里查不到时原样返回 key——两套字典由
 * `tsc` 保证 key 对齐，运行时缺 key 只可能是参数写错，此时让 key 露出来比
 * 静默返回空串更容易定位。缺失的参数保留原占位符，便于发现漏传。
 */
export function t(key: MessageKey, params?: TranslateParams, locale?: Locale): string {
  const template = DICTIONARIES[locale ?? activeLocale][key] ?? key;
  if (params === undefined) return template;
  return template.replace(/\{(\w+)\}/g, (raw, name: string) => {
    const value = params[name];
    return value === undefined ? raw : String(value);
  });
}

interface I18nContextValue {
  language: Language;
  locale: Locale;
  t: TranslateFn;
}

const I18nContext = createContext<I18nContextValue | null>(null);

/**
 * 语言 Provider：解析偏好并把显示语言广播给整棵 React 树。
 *
 * 模块级 locale 与 `<html lang>` 在**渲染路径上**同步（`syncModuleLocale`），
 * 早于任何子组件 render——理由见该函数的注释：render 期的非 React 调用依赖它。
 * 首屏的 `<html lang>` 仍由启动流程（`main.tsx` / `App` 的 `applyLanguage`）
 * 负责，本组件只是保持一致。
 */
export function I18nProvider({
  language,
  children,
}: {
  language: Language;
  children: ReactNode;
}): ReactElement {
  const locale = resolveLanguage(language);
  syncModuleLocale(locale);

  const value = useMemo<I18nContextValue>(
    () => ({
      language,
      locale,
      t: (key, params) => t(key, params, locale),
    }),
    [language, locale],
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

/**
 * 取当前语言上下文。
 *
 * 未包 Provider 时回退到模块级 locale 与对应字典——既有单测大量裸渲染组件，
 * 抛错会让它们集体失败。回退是**安全**的默认，不是权宜之计：模块级 locale
 * 的默认值就是产品默认语言 `zh-CN`。
 */
export function useI18n(): { language: Language; locale: Locale; t: TranslateFn } {
  const ctx = useContext(I18nContext);
  if (ctx !== null) return ctx;

  const locale = getActiveLocale();
  return {
    language: locale,
    locale,
    t: (key, params) => t(key, params, locale),
  };
}
