import { SYSTEM_LIGHT_QUERY } from "../lib/theme";

/**
 * 首帧防闪测试的共享工具。
 *
 * 主窗口（`index.html`）与灵动岛（`island.html`）各有一份 inline `<head>` 脚本，
 * 都需要用同一套方式直接跑真实源码并比对 `resolveTheme(parseTheme(x))`。
 *
 * 必须显式注入 `window`：jsdom 把追加进文档的 inline script 放在它自己的 vm realm
 * 里执行，那里的 `window` 看不到 `vi.stubGlobal` 打的补丁，不显式传进去会导致浅色
 * 系统分支静默退化成无 `matchMedia`。
 */
export function inlineHeadScripts(htmlText: string): string[] {
  return [...htmlText.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/gi)].map((m) => m[1]);
}

/** 只认浅色查询的 matchMedia 实现；`light` 决定 `matches`。 */
export function matchMediaFor(light: boolean) {
  return (query: string) => ({
    matches: query === SYSTEM_LIGHT_QUERY ? light : false,
    media: query,
  });
}

/** 用给定环境执行真实的 inline 脚本源码。 */
export function runScriptSource(source: string, windowStub: unknown): void {
  const run = new Function(
    "window",
    "localStorage",
    "document",
    `"use strict";\n${source}`,
  );
  run(windowStub, localStorage, document);
}

/** 脚本只把 <html> 标成 light，其余一律保持 CSS 默认的深色。 */
export function scriptDecision(): "light" | "dark" {
  return document.documentElement.dataset.theme === "light" ? "light" : "dark";
}
