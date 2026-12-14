/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import html from "../../index.html?raw";
import { parseTheme, resolveTheme, THEME_STORAGE_KEY } from "./theme";
import {
  inlineHeadScripts,
  matchMediaFor,
  runScriptSource,
  scriptDecision,
} from "../test/antiFlashTestHarness";

/**
 * 首帧防闪。设计验收项「给定 localStorage 值，<head> 脚本据此设置 data-theme」
 * 此前没有任何测试。这里【跑 index.html 里真实的 inline 脚本源码】（不复制、不重写），
 * 因此断言的正是随应用发布的那段代码——删掉/改坏 index.html 里的脚本，本测试即红。
 *
 * 脚本的承诺是「与 `resolveTheme(parseTheme(x))` 等价」，故每个用例都拿两边对比；
 * 另有单独一条用例把脚本真的塞进文档跑一遍，确认它在真实 realm 里的行为也对。
 */

/** 缓存里可能出现的值（含大小写与损坏值）。 */
const STORED_VALUES: Array<string | null> = [
  "light",
  " LIGHT ",
  "Light",
  "dark",
  " DARK ",
  "auto",
  " AUTO ",
  "sepia",
  "",
  null,
  "light2",
];

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
  delete document.documentElement.dataset.theme;
  for (const el of [...document.head.querySelectorAll("script")]) el.remove();
});

describe("first-paint anti-flash script", () => {
  it("is present as an inline <head> script in index.html", () => {
    expect(inlineHeadScripts(html).length).toBeGreaterThan(0);
  });

  describe.each([
    ["light", true],
    ["dark", false],
  ])("with a %s system appearance", (_label, systemLight) => {
    it.each(STORED_VALUES)(
      "matches resolveTheme(parseTheme(%j)) for stored value %j",
      (stored) => {
        // 期望值也必须看见同一个「系统」：`resolveTheme` 读的是全局 window，
        // 只注入脚本的假 window 会让两侧各测各的系统，等价性就成了一句空话。
        vi.stubGlobal("matchMedia", matchMediaFor(systemLight));
        const expected = resolveTheme(parseTheme(stored));

        if (stored === null) localStorage.removeItem(THEME_STORAGE_KEY);
        else localStorage.setItem(THEME_STORAGE_KEY, stored);
        delete document.documentElement.dataset.theme;

        for (const source of inlineHeadScripts(html)) {
          runScriptSource(source, { matchMedia: matchMediaFor(systemLight) });
        }

        expect(scriptDecision()).toBe(expected);
      },
    );
  });

  it("runs in jsdom's own realm and leaves the default dark without matchMedia", () => {
    // 真实 realm 里 jsdom 没有 matchMedia，正好覆盖「受限环境」：脚本必须不抛、
    // 不设属性，于是 CSS 默认的深色生效。
    localStorage.setItem(THEME_STORAGE_KEY, "auto");
    expect(typeof window.matchMedia).toBe("undefined");

    for (const source of inlineHeadScripts(html)) {
      const el = document.createElement("script");
      el.textContent = source;
      document.head.appendChild(el);
    }

    expect(scriptDecision()).toBe("dark");
    expect(scriptDecision()).toBe(resolveTheme(parseTheme("auto")));
  });

  it("still turns light for an explicit light preference without matchMedia", () => {
    localStorage.setItem(THEME_STORAGE_KEY, "light");

    for (const source of inlineHeadScripts(html)) {
      const el = document.createElement("script");
      el.textContent = source;
      document.head.appendChild(el);
    }

    expect(scriptDecision()).toBe("light");
  });
});
