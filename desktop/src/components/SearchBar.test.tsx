/** @vitest-environment jsdom */
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync } from "node:fs";
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import type { ComponentProps } from "react";
import { SearchBar } from "./SearchBar";

afterEach(cleanup);

function setup(over: Partial<ComponentProps<typeof SearchBar>> = {}) {
  const props = {
    value: "",
    total: 0,
    active: 0,
    onChange: vi.fn(),
    onNext: vi.fn(),
    onPrev: vi.fn(),
    onClose: vi.fn(),
    ...over,
  };
  render(<SearchBar {...props} />);
  return props;
}

describe("SearchBar", () => {
  it("autofocuses the input", () => {
    setup();
    expect(document.activeElement).toBe(screen.getByRole("searchbox"));
  });

  it("reports typing", () => {
    const props = setup();
    fireEvent.change(screen.getByRole("searchbox"), { target: { value: "abc" } });
    expect(props.onChange).toHaveBeenCalledWith("abc");
  });

  it("shows a 1-based position over the total", () => {
    setup({ value: "x", total: 17, active: 2 });
    expect(screen.getByText("3/17")).toBeTruthy();
  });

  it("says there are no results", () => {
    setup({ value: "zzz", total: 0 });
    expect(screen.getByText("无结果")).toBeTruthy();
  });

  it("calls onNext on Enter and onPrev on Shift+Enter", () => {
    const props = setup({ value: "x", total: 3 });
    const box = screen.getByRole("searchbox");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(props.onNext).toHaveBeenCalled();
    fireEvent.keyDown(box, { key: "Enter", shiftKey: true });
    expect(props.onPrev).toHaveBeenCalled();
  });

  it("does not treat an IME-confirmed Enter as navigation", () => {
    // 中文输入法用回车确认候选词时不该跳下一个命中。
    const props = setup({ value: "搜索", total: 3 });
    fireEvent.keyDown(screen.getByRole("searchbox"), { key: "Enter", keyCode: 229 });
    expect(props.onNext).not.toHaveBeenCalled();
  });

  it("wires the next / previous / close buttons", () => {
    const props = setup({ value: "x", total: 3 });
    fireEvent.click(screen.getByRole("button", { name: "下一个" }));
    expect(props.onNext).toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "上一个" }));
    expect(props.onPrev).toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "关闭查找" }));
    expect(props.onClose).toHaveBeenCalled();
  });

  it("disables navigation when there is nothing to move through", () => {
    setup({ value: "zzz", total: 0 });
    expect((screen.getByRole("button", { name: "下一个" }) as HTMLButtonElement).disabled).toBe(
      true,
    );
  });

  it("renders in document flow without absolute positioning and lets the input shrink", () => {
    setup();
    const container = screen.getByRole("search");
    const containerClasses = container.className.split(/\s+/).filter(Boolean);
    expect(containerClasses).not.toContain("absolute");
    expect(containerClasses).toEqual(
      expect.arrayContaining(["flex", "w-full", "shrink-0", "justify-end"]),
    );

    const input = screen.getByRole("searchbox");
    const inputClasses = input.className.split(/\s+/).filter(Boolean);
    expect(inputClasses).toContain("min-w-0");
    expect(inputClasses).toContain("flex-1");
    expect(inputClasses).not.toContain("w-40");

    const controls = input.parentElement as HTMLElement;
    expect(controls.className.split(/\s+/).filter(Boolean)).toEqual(
      expect.arrayContaining(["flex", "w-full", "max-w-sm", "min-w-0", "items-center", "gap-2"]),
    );
  });

  it("places the search bar above the empty-home scroller and above the transcript scroller in chat mode", () => {
    // App 级布局测试在部分 worktree（node_modules 软链）下无法加载，这里以
    // 源码层面的位置门禁锁住 MainLayout 的两处挂载点：空首页的搜索栏必须在
    // overflow-y-auto 滚动容器之外（之前），输入区仍留在同一容器内；对话态
    // 的搜索栏必须在转录 scroller（ChatView / 里程碑轨道）之前。
    const layout = readFileSync(
      String((import.meta as unknown as { dirname: string }).dirname) + "/MainLayout.tsx",
      "utf8",
    ).replace(/\/\*[\s\S]*?\*\//g, "");

    const homeSearchIdx = layout.indexOf("{isHomeEmpty ? searchBar : null}");
    const homeScrollerIdx = layout.indexOf(
      "relative flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 pt-6 pb-12",
    );
    const composerIdx = layout.indexOf('key="composer"');
    expect(homeSearchIdx).toBeGreaterThanOrEqual(0);
    expect(homeScrollerIdx).toBeGreaterThanOrEqual(0);
    expect(composerIdx).toBeGreaterThanOrEqual(0);
    expect(homeSearchIdx).toBeLessThan(homeScrollerIdx);
    expect(homeScrollerIdx).toBeLessThan(composerIdx);

    const chatSearchIdx = layout.indexOf("{searchBar}");
    const chatViewIdx = layout.indexOf("<ChatView");
    const railIdx = layout.indexOf("<TurnMilestoneRail");
    expect(chatSearchIdx).toBeGreaterThanOrEqual(0);
    expect(chatViewIdx).toBeGreaterThanOrEqual(0);
    expect(railIdx).toBeGreaterThanOrEqual(0);
    expect(chatSearchIdx).toBeLessThan(chatViewIdx);
    expect(chatSearchIdx).toBeLessThan(railIdx);
  });
});
