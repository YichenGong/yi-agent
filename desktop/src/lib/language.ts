/**
 * 桌面端界面语言偏好。`preferences.json` 是权威，localStorage 只做首屏缓存。
 *
 * 与 `theme.ts` 同构，同样是**三态偏好、二态渲染**：
 * - 偏好（`Language`）多一个 `auto`，表达「跟随操作系统」，要落盘、要过 RPC；
 * - 显示语言（`Locale`）只有 `zh-CN` / `en`，落到 `<html lang>` 上的永远只有这两个。
 *
 * `auto` 的解析规则（设计 §2.1）：取系统首选语言，以 `zh` 开头（`zh`、`zh-CN`、
 * `zh-Hans`、`zh-TW`）一律落到 `zh-CN`，其余落到 `en`。前端只有两套字典，
 * 繁体用户也先落到简体而不是英文——这是当前唯一可用的中文母语体验。
 */
import type { Locale } from "./i18n/types";

/** 界面语言偏好：跟随系统、简体中文、英文。 */
export type Language = "auto" | "zh-CN" | "en";

export { type Locale };

export const LANGUAGE_STORAGE_KEY = "app.language";

/** 仅认 "auto" / "zh-cn" / "en"（大小写与首尾空白不敏感），其余一律回退 "auto"。 */
export function parseLanguage(value: unknown): Language {
  if (typeof value !== "string") return "auto";
  switch (value.trim().toLowerCase()) {
    case "zh-cn":
      return "zh-CN";
    case "en":
      return "en";
    default:
      return "auto";
  }
}

/**
 * 取系统首选语言列表。
 *
 * 测试环境下返回 `null`：jsdom 报 `en-US`，若照此解析，仓库里大量既有的中文
 * 断言会集体翻成英文。设计规定测试环境默认 `zh-CN`，`auto` 的解析规则由单测
 * 显式传入 `navigatorLanguages` 覆盖。
 */
function systemLanguages(): readonly string[] | null {
  if (typeof import.meta !== "undefined" && import.meta.env?.MODE === "test") {
    return null;
  }
  if (typeof navigator === "undefined") return null;
  const languages = navigator.languages;
  if (Array.isArray(languages) && languages.length > 0) return languages;
  return typeof navigator.language === "string" ? [navigator.language] : [];
}

/**
 * 把三态偏好解析为二态显示语言。
 *
 * `navigatorLanguages` 显式传入时永远优先（单测据此验证 `auto` 规则）；
 * 省略时才看系统语言，测试环境或无 `navigator` 时兜底 `zh-CN`。
 */
export function resolveLanguage(
  language: Language,
  navigatorLanguages?: readonly string[],
): Locale {
  if (language !== "auto") return language;

  const candidates = navigatorLanguages ?? systemLanguages();
  if (candidates === null) return "zh-CN";

  const preferred = candidates.find((tag) => tag.trim().length > 0);
  if (preferred === undefined) return "zh-CN";
  return preferred.trim().toLowerCase().startsWith("zh") ? "zh-CN" : "en";
}

/** 首屏缓存读取；localStorage 在受限环境会抛，吞掉视为未缓存。 */
export function readCachedLanguage(): Language | null {
  try {
    const raw = localStorage.getItem(LANGUAGE_STORAGE_KEY);
    return raw === null ? null : parseLanguage(raw);
  } catch {
    return null;
  }
}

/**
 * 应用语言：把解析后的显示语言写到 `<html lang>`，并把**原始偏好**回写首屏缓存。
 *
 * 缓存里存偏好而不是解析结果：存 `"zh-CN"` 的话，用户选的是「跟随系统」，
 * 系统语言改变后下次启动仍会先画一帧中文，然后才被 `resolveLanguage` 纠正。
 */
export function applyLanguage(language: Language): Locale {
  const locale = resolveLanguage(language);
  document.documentElement.lang = locale;
  try {
    localStorage.setItem(LANGUAGE_STORAGE_KEY, language);
  } catch {
    /* 缓存写失败不影响渲染 */
  }
  return locale;
}
