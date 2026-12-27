/** @vitest-environment node */
import { describe, expect, it } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";

/**
 * Windows 前端收口的静态门禁。
 *
 * 与 `fontScaleCss.test.ts` / `mobileLayout.test.ts` 同源：直接读**真实**的
 * `index.css`，断言真正会打包进去的产物。三件事都只在真机上显形、单测看不见：
 *
 * 1. WebView2 缺 `"Segoe UI"` / `"Microsoft YaHei UI"` / `"Cascadia Mono"` 时，
 *    英文与中文落到不同的系统回退字体上，同一行里字重/基线对不齐；且 Tailwind
 *    默认栈把 `-apple-system` 排在最前，Windows 上白白多一轮回退。
 * 2. `prefers-reduced-motion` 必须覆盖全部循环/位移动画：漏一个，开了系统「减少
 *    动画」的用户仍会看到涟漪、进度条扫动与翻滚数字。
 * 3. `1lh` 在较老的 WebView2 上不认：不写 `@supports` + `1.25em` 回退，整条
 *    `height` 声明会被丢弃，裁切窗口塌成 0，数字整块消失。
 */
const dir = String((import.meta as unknown as { dirname: string }).dirname);
const css = () => readFileSync(`${dir}/index.css`, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");

function block(selectorRegex: string): string {
  return new RegExp(`${selectorRegex}\\s*\\{([^}]*)\\}`).exec(css())?.[1] ?? "";
}

describe("Windows font stacks", () => {
  it("defines native Windows sans and mono stacks", () => {
    const root = block(":root");
    expect(root).toMatch(
      /--font-windows-sans:\s*"Segoe UI Variable Text",\s*"Segoe UI",\s*"Microsoft YaHei UI",\s*system-ui/,
    );
    expect(root).toMatch(
      /--font-windows-mono:\s*"Cascadia Mono",\s*Consolas,\s*"Microsoft YaHei UI",\s*monospace/,
    );
  });

  it("swaps Tailwind's font variables only on the Windows platform", () => {
    const win = block('html\\[data-platform="windows"\\]');
    expect(win).toMatch(/--font-sans:\s*var\(--font-windows-sans\)/);
    expect(win).toMatch(/--font-mono:\s*var\(--font-windows-mono\)/);
    // 其它平台不得被改写：macOS 继续用系统默认栈。
    const other = /:root\s*\{[^}]*--font-sans[^}]*\}/.exec(css());
    expect(other).toBeNull();
  });
});

describe("reduced motion coverage", () => {
  it("turns off ripple, progress sweep, and rolling digits", () => {
    const media = /@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{([\s\S]*?)\n\}/.exec(
      css(),
    )?.[1];
    expect(media).toBeTruthy();
    for (const selector of [
      ".thread-ripple",
      ".compact-progress-bar",
      ".rolling-digit",
      ".rolling-strip",
    ]) {
      expect(media, `prefers-reduced-motion is missing ${selector}`).toContain(selector);
    }
  });
});

describe("1lh fallback", () => {
  it("guards the 1lh heights behind @supports and provides a 1.25em fallback", () => {
    const source = css();
    const supports = /@supports\s*\(height:\s*1lh\)\s*\{([\s\S]*?)\n\}/.exec(source)?.[1];
    expect(supports).toBeTruthy();
    expect(supports).toMatch(/\.rolling-digit\s*\{[^}]*height:\s*1lh/);
    expect(supports).toMatch(/\.rolling-strip\s*>\s*span\s*\{[^}]*height:\s*1lh/);

    // 回退声明必须在 @supports 之外、且写明 1.25em（1em 比字形矮，正是要修的问题）。
    const beforeSupports = source.slice(0, source.indexOf("@supports"));
    expect(beforeSupports).toMatch(/\.rolling-digit\s*\{[^}]*height:\s*1\.25em/);
    expect(beforeSupports).toMatch(/\.rolling-strip\s*>\s*span\s*\{[^}]*height:\s*1\.25em/);
    // 裸写 `height: 1lh` 会害了回退：不认 `lh` 的引擎直接丢弃该声明，同块里的
    // 1.25em 也随之失效。`@supports` 之外一律不得出现 `1lh`。
    expect(beforeSupports).not.toMatch(/height:\s*1lh/);
  });
});
