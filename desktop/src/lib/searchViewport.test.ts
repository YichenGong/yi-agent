/** @vitest-environment jsdom */
import { describe, it, expect } from "vitest";
import { computeMarkRestoreOffset, resolveActiveSearchMark } from "./searchViewport";

describe("resolveActiveSearchMark", () => {
  it("返回行内第 offset 个 mark", () => {
    const row = document.createElement("div");
    row.innerHTML =
      '<mark class="search-hit">a</mark><span>mid</span><mark class="search-hit">b</mark>';
    const first = resolveActiveSearchMark(row, 0);
    const second = resolveActiveSearchMark(row, 1);
    expect(first?.textContent).toBe("a");
    expect(second?.textContent).toBe("b");
  });

  it("offset 越界时安全回退到最后一个 mark", () => {
    const row = document.createElement("div");
    row.innerHTML =
      '<mark class="search-hit">a</mark><mark class="search-hit">b</mark>';
    expect(resolveActiveSearchMark(row, 5)?.textContent).toBe("b");
    expect(resolveActiveSearchMark(row, -2)?.textContent).toBe("a");
  });

  it("行内没有任何 mark 时返回 null", () => {
    const row = document.createElement("div");
    row.textContent = "plain text";
    expect(resolveActiveSearchMark(row, 0)).toBeNull();
  });
});

describe("computeMarkRestoreOffset", () => {
  it("视口高度为 0（如 jsdom 默认几何）时返回 null", () => {
    expect(
      computeMarkRestoreOffset({
        markTop: 0,
        markBottom: 0,
        rowTop: 0,
        viewportTop: 0,
        viewportHeight: 0,
      }),
    ).toBeNull();
  });

  it("mark 已完整落在视口安全区内时返回 null（不触发无谓滚屏）", () => {
    expect(
      computeMarkRestoreOffset({
        markTop: 200,
        markBottom: 220,
        rowTop: 100,
        viewportTop: 100,
        viewportHeight: 600,
      }),
    ).toBeNull();
  });

  it("长消息中后段 mark 落在视口下方时返回负 offset，把 mark 送入视口约 35% 处", () => {
    // 视口 [100, 700]（高 600），目标 mark 顶边在视口内期望落到 round(600 * 0.35) = 210。
    // mark 距行顶 markRelTop = 1500 - 112 = 1388。
    // 期望 offset = 210 - 1388 = -1178。
    const offset = computeMarkRestoreOffset({
      markTop: 1500,
      markBottom: 1520,
      rowTop: 112,
      viewportTop: 100,
      viewportHeight: 600,
    });
    expect(offset).toBe(210 - (1500 - 112));
  });

  it("mark 落在视口上方时返回合适的 offset 将其滚回视口内", () => {
    // 视口 [100, 700]（高 600），mark 在视口上方 y = 40，row 在 y = -200。
    // markRelTop = 40 - (-200) = 240，targetMarkViewportTop = 210 => offset = -30。
    const offset = computeMarkRestoreOffset({
      markTop: 40,
      markBottom: 60,
      rowTop: -200,
      viewportTop: 100,
      viewportHeight: 600,
    });
    expect(offset).toBe(210 - 240);
  });

  it("超高 mark 的顶边已在视口安全区内时返回 null", () => {
    expect(
      computeMarkRestoreOffset({
        markTop: 140,
        markBottom: 900,
        rowTop: 100,
        viewportTop: 100,
        viewportHeight: 400,
      }),
    ).toBeNull();
  });
});
