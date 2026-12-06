import { describe, expect, it } from "vitest";
import {
  DEFAULT_TAG_NAMES,
  TAG_DOT_CLASS,
  TAG_IDS,
  TAG_NAME_MAX_LEN,
  isValidTagId,
  getDefaultTagNames,
  resolveTagNames,
  tagLabel,
  type TagId,
} from "./threadTags";
import { setActiveLocale } from "./i18n";

describe("threadTags", () => {
  it("has exactly six ids in the fixed menu order", () => {
    expect(TAG_IDS).toEqual(["red", "orange", "yellow", "green", "blue", "purple"]);
  });

  it("defines a name and a dot class for every id", () => {
    expect(Object.keys(DEFAULT_TAG_NAMES).sort()).toEqual([...TAG_IDS].sort());
    expect(Object.keys(TAG_DOT_CLASS).sort()).toEqual([...TAG_IDS].sort());
    for (const id of TAG_IDS) {
      expect(DEFAULT_TAG_NAMES[id].length).toBeGreaterThan(0);
      expect(DEFAULT_TAG_NAMES[id].length).toBeLessThanOrEqual(TAG_NAME_MAX_LEN);
      expect(TAG_DOT_CLASS[id]).toMatch(/^bg-/);
    }
  });

  it("accepts the six ids and rejects everything else", () => {
    for (const id of TAG_IDS) expect(isValidTagId(id)).toBe(true);
    for (const bad of ["gray", "RED", "", null, undefined, 1, {}, [], true]) {
      expect(isValidTagId(bad)).toBe(false);
    }
  });

  it("resolves missing overrides back to the defaults", () => {
    expect(resolveTagNames({})).toEqual(DEFAULT_TAG_NAMES);
    expect(resolveTagNames(null)).toEqual(DEFAULT_TAG_NAMES);
    expect(resolveTagNames(undefined)).toEqual(DEFAULT_TAG_NAMES);

    const partial = resolveTagNames({ red: "紧急" });
    expect(partial.red).toBe("紧急");
    // 部分覆盖不得丢掉其它 5 个键。
    expect(partial.orange).toBe(DEFAULT_TAG_NAMES.orange);
    expect(Object.keys(partial).sort()).toEqual([...TAG_IDS].sort());
  });

  it("ignores blank and unknown-key overrides", () => {
    const names = resolveTagNames({ red: "   ", gray: "灰" } as Record<string, string>);
    expect(names.red).toBe(DEFAULT_TAG_NAMES.red);
    expect("gray" in names).toBe(false);
  });

  it("trims overrides", () => {
    expect(resolveTagNames({ blue: "  参考  " }).blue).toBe("参考");
  });

  it("labels a tag, falling back to the default name", () => {
    expect(tagLabel("red", resolveTagNames({ red: "紧急" }))).toBe("紧急");
    expect(tagLabel("red", resolveTagNames({}))).toBe(DEFAULT_TAG_NAMES.red);
    // 名字表缺键也不抛。
    expect(tagLabel("blue", {} as unknown as Record<TagId, string>)).toBe(
      DEFAULT_TAG_NAMES.blue,
    );
  });

  it("honours an explicit locale even while the module locale disagrees", () => {
    // `App.tsx` 渲染在 `<I18nProvider>` 之外，模块级 locale 比 `prefs.language`
    // 晚一帧同步。显式 locale 参数必须能盖过模块级状态，否则切语言当帧会把旧
    // 语言的标签名画出去。
    try {
      setActiveLocale("zh-CN");
      expect(getDefaultTagNames("en").red).toBe("Red");
      expect(resolveTagNames({ blue: "My Blue" }, "en")).toEqual({
        red: "Red",
        orange: "Orange",
        yellow: "Yellow",
        green: "Green",
        blue: "My Blue",
        purple: "Purple",
      });
      // 省略参数时仍跟模块级 locale。
      expect(getDefaultTagNames().red).toBe("红");
    } finally {
      setActiveLocale("zh-CN");
    }
  });

  it("localizes default names and keeps user overrides verbatim", () => {
    setActiveLocale("en");
    try {
      expect(getDefaultTagNames()).toEqual({
        red: "Red",
        orange: "Orange",
        yellow: "Yellow",
        green: "Green",
        blue: "Blue",
        purple: "Purple",
      });
      // 用户覆盖原样保留，未被覆盖的 id 用当前 locale 的默认名。
      const names = resolveTagNames({ red: "Urgent" });
      expect(names.red).toBe("Urgent");
      expect(names.blue).toBe("Blue");
      expect(tagLabel("green", resolveTagNames({}))).toBe("Green");
    } finally {
      setActiveLocale("zh-CN");
    }
    // 复原后默认名回到中文。
    expect(getDefaultTagNames().red).toBe("红");
  });
});
