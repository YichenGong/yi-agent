/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import islandHtml from "../../../island.html?raw";

import { parseTheme, resolveTheme, SYSTEM_LIGHT_QUERY, THEME_STORAGE_KEY } from "../theme";

/**
 * 浮窗首帧防闪。
 *
 * 浮窗是**独立的 HTML 入口**（`vite.config.ts` 的 `island` input，Rust 用
 * `WebviewUrl::App("island.html")` 加载），所以它有自己的 inline 首帧脚本，
 * 不是主窗口那份。`applyCachedAppearance()` 要等 JS bundle 执行完才生效，在那之前
 * 窗口已经可见，因此这段脚本决定了用户第一眼看到的深浅。
 *
 * 这条测试和 `antiFlash.test.ts` 同构：直接跑 `island.html` 里真实的脚本源码，
 * 不复制不重写，所以改坏那份 HTML 本用例即红。它此前不存在，正是「主窗口改成
 * 跟随系统、浮窗的脚本还停在只有 light」这种错位能溜过去的原因。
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

/**
 * 用给定环境执行真实脚本源码。
 *
 * 必须显式注入 `window`：jsdom 在追加 inline script 时用**自己的 vm realm**，
 * 那里看不到 `vi.stubGlobal` 打的补丁（`antiFlash.test.ts` 里有同样的记录）。
 */
function runScriptSource(source: string, windowStub: unknown): void {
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

const STORED_VALUES: Array<string | null> = [
  "light",
  " LIGHT ",
  "dark",
  " DARK ",
  "auto",
  " AUTO ",
  "sepia",
  "",
  null,
];

beforeEach(() => {
  localStorage.clear();
  delete document.documentElement.dataset.theme;
});

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
  delete document.documentElement.dataset.theme;
  for (const el of [...document.head.querySelectorAll("script")]) el.remove();
});

describe("island.html first-paint script", () => {
  it("is present as an inline <head> script", () => {
    expect(inlineHeadScripts(islandHtml).length).toBeGreaterThan(0);
  });

  describe.each([
    ["light", true],
    ["dark", false],
  ])("with a %s system appearance", (_label, systemLight) => {
    it.each(STORED_VALUES)(
      "matches resolveTheme(parseTheme(%j)) for stored value %j",
      (stored) => {
        // 两侧必须看见同一个「系统」，否则等价性断言等于没写。
        vi.stubGlobal("matchMedia", matchMediaFor(systemLight));
        const expected = resolveTheme(parseTheme(stored));

        if (stored === null) localStorage.removeItem(THEME_STORAGE_KEY);
        else localStorage.setItem(THEME_STORAGE_KEY, stored);
        delete document.documentElement.dataset.theme;

        for (const source of inlineHeadScripts(islandHtml)) {
          runScriptSource(source, { matchMedia: matchMediaFor(systemLight) });
        }

        expect(scriptDecision()).toBe(expected);
      },
    );
  });

  it("turns light for auto under a light system without any bundle running", () => {
    // 这条是本次「跟随系统」的直接回归点：auto + 浅色系统，首帧就该是浅色，
    // 而不是等到 React 挂载后由 applyCachedAppearance 补上（那一瞬是可见的闪）。
    localStorage.setItem(THEME_STORAGE_KEY, "auto");
    for (const source of inlineHeadScripts(islandHtml)) {
      runScriptSource(source, { matchMedia: matchMediaFor(true) });
    }
    expect(scriptDecision()).toBe("light");
  });
});
