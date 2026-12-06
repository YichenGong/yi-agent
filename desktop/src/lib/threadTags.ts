/**
 * Thread 颜色标签的常量与纯函数。
 *
 * 纯模块：不碰 React、不碰 RPC。
 *
 * **这里是标签默认显示名的唯一权威定义处。** Rust 侧刻意不内置同一套默认名
 * （`settings_store::load_tag_names` 只回用户覆盖项），否则两份中文默认名必须
 * 手工保持同步，迟早漂移。
 */
import { t } from "./i18n";
import type { Locale } from "./i18n";

/** 6 个固定颜色 id，顺序即菜单顺序。**不含灰色**：深色主题下灰点与「无标签」难以区分。 */
export const TAG_IDS = ["red", "orange", "yellow", "green", "blue", "purple"] as const;

export type TagId = (typeof TAG_IDS)[number];

/**
 * 颜色 id → 默认显示名（按**当前 locale**）。用户可在设置里覆盖，未覆盖的键
 * 回退到这里。语言的切换在下一次调用时即生效。
 *
 * `locale` 显式传入时以它为准。`App.tsx` 必须传：它渲染在 `<I18nProvider>`
 * **之外**，模块级 locale 要等 Provider 那一层渲染才同步，只读模块级会落后一帧
 * （切语言的当帧侧栏标签仍是旧语言）。
 */
export function getDefaultTagNames(locale?: Locale): Record<TagId, string> {
  return {
    red: t("common.color.red", undefined, locale),
    orange: t("common.color.orange", undefined, locale),
    yellow: t("common.color.yellow", undefined, locale),
    green: t("common.color.green", undefined, locale),
    blue: t("common.color.blue", undefined, locale),
    purple: t("common.color.purple", undefined, locale),
  };
}

/**
 * 兼容导出：模块加载时的默认名。
 *
 * `App.tsx` 用它做 `useState` 的初值、`threadSearch.ts` 用它做默认参数——那种
 * 一次性取值的场景可以接受「语言切换后仍是旧的」。渲染路径上请改用
 * {@link getDefaultTagNames}（组件任务负责改）。
 */
export const DEFAULT_TAG_NAMES: Record<TagId, string> = getDefaultTagNames();

/** 颜色 id → 色点 class。与既有的未读点同尺寸（`size-2 rounded-full`）。 */
export const TAG_DOT_CLASS: Record<TagId, string> = {
  red: "bg-red-400",
  orange: "bg-orange-400",
  yellow: "bg-yellow-400",
  green: "bg-emerald-400",
  blue: "bg-blue-400",
  purple: "bg-violet-400",
};

/** 标签显示名的长度上限，与后端 `TAG_NAME_MAX_LEN` 一致。 */
export const TAG_NAME_MAX_LEN = 24;

/** 类型守卫：服务端字段或手改的 meta 可能是任意值，渲染前必须先过这一关。 */
export function isValidTagId(value: unknown): value is TagId {
  return typeof value === "string" && (TAG_IDS as readonly string[]).includes(value);
}

/**
 * 把服务端给的**部分覆盖**合成为完整的 6 键映射：未提及或空白的键回退默认名。
 * 未知键被丢弃（不透传脏数据到渲染层）。
 */
export function resolveTagNames(
  overrides?: Record<string, string> | null,
  locale?: Locale,
): Record<TagId, string> {
  const resolved: Record<TagId, string> = getDefaultTagNames(locale);
  if (!overrides) return resolved;
  for (const id of TAG_IDS) {
    const value = overrides[id];
    if (typeof value === "string" && value.trim() !== "") {
      resolved[id] = value.trim();
    }
  }
  return resolved;
}

/** 取某颜色的显示名；名字表缺键时回退默认名（不抛）。 */
export function tagLabel(id: TagId, names: Record<TagId, string>): string {
  const name = names[id];
  return typeof name === "string" && name.trim() !== "" ? name : getDefaultTagNames()[id];
}