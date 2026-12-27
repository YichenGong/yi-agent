/** @vitest-environment node */
import { describe, expect, it } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";

const dir = String((import.meta as unknown as { dirname: string }).dirname);
const rawCss = () =>
  readFileSync(`${dir}/index.css`, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");

function reducedMotionBlocks(css: string): string {
  const blocks: string[] = [];
  const regex = /@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)\s*\{/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(css)) !== null) {
    let depth = 1;
    let i = match.index + match[0].length;
    const start = i;
    while (i < css.length && depth > 0) {
      if (css[i] === "{") depth += 1;
      else if (css[i] === "}") depth -= 1;
      i += 1;
    }
    blocks.push(css.slice(start, i - 1));
  }
  return blocks.join("\n");
}

describe("settings checkbox animation CSS", () => {
  it("defines spring pop keyframes and box/check transition rules", () => {
    const css = rawCss();
    expect(css).toMatch(/@keyframes\s+ui-checkbox-pop\s*\{/);
    expect(css).toMatch(/\.ui-checkbox-box\s*\{/);
    expect(css).toMatch(/\.ui-checkbox-pop\s*\{[^}]*animation:\s*ui-checkbox-pop\b/);
    expect(css).toMatch(/\.ui-checkbox-check\s*\{[^}]*stroke-dasharray:\s*1\b/);
    expect(css).toMatch(/\.ui-checkbox-check\s*\{[^}]*stroke-dashoffset:\s*1\b/);
    expect(css).toMatch(
      /\.ui-checkbox-check\[data-checked="true"\]\s*\{[^}]*stroke-dashoffset:\s*0\b/,
    );
  });

  it("disables checkbox animations and transitions under prefers-reduced-motion", () => {
    const reduced = reducedMotionBlocks(rawCss());
    expect(reduced).toContain(".ui-checkbox-box");
    expect(reduced).toContain(".ui-checkbox-pop");
    expect(reduced).toContain(".ui-checkbox-check");
    expect(reduced).toMatch(/animation:\s*none\s*;/);
    expect(reduced).toMatch(/transition:\s*none\s*;/);
  });
});
