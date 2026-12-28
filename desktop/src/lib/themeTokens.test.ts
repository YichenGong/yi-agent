/** @vitest-environment node */
import { describe, it, expect } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";

/**
 * 语义色 token 的静态门禁：`index.css` 必须定义组件引用的全部语义名
 * （`text-fg`、`bg-raised`…），并且浅色主题重指同一批 token。
 */

describe("theme tokens", () => {
  const dir = String((import.meta as unknown as { dirname: string }).dirname);

  it("defines every semantic token it exposes to components", () => {
    const css = readFileSync(`${dir}/../index.css`, "utf8");
    for (const token of ["surface", "panel", "panel-top", "raised", "accent-soft", "accent-soft-hover", "accent-soft-border", "line", "line-strong", "fg", "fg-muted", "fg-subtle", "fg-faint"]) {
      expect(css).toContain(`--color-${token}:`);
    }
    // 亮色主题必须重指同一批 token，否则「切主题」只是半个换肤。
    expect(css).toMatch(/\[data-theme="light"\]\s*\{/);

    // 轨迹强调色：四个语义名都要有深/浅两套取值，且在 @theme 里暴露成工具类。
    for (const tone of ["success", "warning", "danger", "info"]) {
      expect(css).toContain(`--trace-${tone}:`);
      expect(css).toContain(`--color-trace-${tone}:`);
    }
    const lightBlock = css.slice(css.indexOf('[data-theme="light"]'));
    const lightValues = lightBlock.slice(0, lightBlock.indexOf("}"));
    for (const tone of ["success", "warning", "danger", "info"]) {
      expect(lightValues, `浅色主题缺少 --trace-${tone}`).toContain(`--trace-${tone}:`);
    }
  });
});