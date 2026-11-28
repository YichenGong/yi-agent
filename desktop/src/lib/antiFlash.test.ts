/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import html from "../../index.html?raw";
import { parseTheme, resolveTheme, SYSTEM_LIGHT_QUERY, THEME_STORAGE_KEY } from "./theme";

/**
 * 首帧防闪。设计验收项「给定 localStorage 值，<head> 脚本据此设置 data-theme」
 * 此前没有任何测试。这里【跑 index.html 里真实的 inline 脚本源码】（不复制、不重写），
 * 因此断言的正是随应用发布的那段代码——删掉/改坏 index.html 里的脚本，本测试即红。
 *
 * 脚本的承诺是「与 `resolveTheme(parseTheme(x))` 等价」，故每个用例都拿两边对比。
 *
 * 为什么要自己注入环境而不能只靠 `vi.stubGlobal`：jsdom 把追加进文档的 inline
 * script 放在**它自己的 vm realm** 里执行，那里的 `window` 不是 vitest 补丁过的
 * `globalThis`。实测后果是脚本里 `typeof window.matchMedia` 恒为 `undefined`，
 * 于是在一个「模拟浅色系统」的用例里，stub 根本到不了脚本，断言会静默退化成
 * 「永远深色」。所以矩阵用例用 `new Function` 执行同一段源码，显式把
 * `window` / `localStorage` / `document` 递进去；另有单独一条用例把脚本真的塞进
 * 文档跑一遍，确认它在真实 realm 里的行为也对。
 *
 * 注意 jsdom 本身没有 `matchMedia`：不 stubbing 时 `auto` 落到兜底深色，
 * 这既是「受限环境」的真实情形，也是浅色那一半必须显式 stub 的原因。
 */
function inlineHeadScripts(htmlText: string): string[] {
  return [...htmlText.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/gi)].map((m) => m[1]);
}

/** 只认浅色查询的 matchMedia 实现；`light` 决定 `matches`。 */
function matchMediaFor(light: boolean) {
  return (query: string) => ({
    matches: query === SYSTEM_LIGHT_QUERY ? light : false,
    media: query,
  });
}

/** 造一个假 `window`，供脚本在隔离环境里读到系统外观。 */
function fakeWindow(light: boolean) {
  return { matchMedia: matchMediaFor(light) };
}

/** 用给定环境执行真实的 inline 脚本源码。 */
function runScriptSource(source: string, windowStub: unknown): void {
  // 参数名与脚本里自由引用的全局同名，故源码里读到的是这里递进去的对象。
  const run = new Function(
    "window",
    "localStorage",
    "document",
    `"use strict";\n${source}`,
  );
  run(windowStub, localStorage, document);
}

/** 脚本只把 <html> 标成 light，其余一律保持 CSS 默认的深色。 */
function scriptDecision(): "light" | "dark" {
  return document.documentElement.dataset.theme === "light" ? "light" : "dark";
}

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
          runScriptSource(source, fakeWindow(systemLight));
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
