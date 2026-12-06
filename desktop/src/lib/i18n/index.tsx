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
  useEffect,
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

const DICTIONARIES: Record<Locale, Record<string, string>> = {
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
 * 主要给测试与启动期初始化用；`I18nProvider` 在渲染 effect 里也会调用它，
 * 让同一帧里的非 React 调用看到一致的值。
 */
export function setActiveLocale(locale: Locale): void {
  activeLocale = locale;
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
 * 同步 `<html lang>` 与模块级 locale 放在 effect 里——渲染期不写外部可变状态，
 * 否则 StrictMode 的双次渲染会把它写成两遍，且并发渲染下的写入顺序不可控。
 * 首屏的 `<html lang>` 由启动流程（`main.tsx` / `App` 的 `applyLanguage`）负责，
 * 不依赖本组件。
 */
export function I18nProvider({
  language,
  children,
}: {
  language: Language;
  children: ReactNode;
}): ReactElement {
  const locale = resolveLanguage(language);

  useEffect(() => {
    setActiveLocale(locale);
    document.documentElement.lang = locale;
  }, [locale]);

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
