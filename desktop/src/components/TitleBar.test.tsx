/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import { render, cleanup } from "@testing-library/react";
import { TitleBar } from "./TitleBar";

afterEach(cleanup);

describe("TitleBar", () => {
  it("exposes a Tauri drag region so the window can be moved", () => {
    const { container } = render(<TitleBar />);
    expect(container.querySelector("[data-tauri-drag-region]")).not.toBeNull();
  });

  it("uses the sidebar surface color so the top strip blends in", () => {
    const { container } = render(<TitleBar />);
    const bar = container.querySelector<HTMLElement>("[data-tauri-drag-region]")!;
    expect(bar).not.toBeNull();
    expect(bar.className).toContain("bg-panel");
    expect(bar.className).toContain("border-b");
  });

  it("carries the hook the phone layout uses to hide it", () => {
    // iOS 上没有红绿灯按钮；`[data-mobile="true"] .app-titlebar { display:none }`
    // 靠这个类名把这条 32px 的空条去掉。类名丢了，手机端就白占一条高度。
    const { container } = render(<TitleBar />);
    const bar = container.querySelector<HTMLElement>("[data-tauri-drag-region]")!;
    expect(bar.className).toContain("app-titlebar");
  });

  it("shows the Yi-Agent wordmark", () => {
    // `hiddenTitle: true` 把原生标题栏藏了，整条顶栏是应用里唯一的品牌标识。
    const { container } = render(<TitleBar />);
    const bar = container.querySelector<HTMLElement>("[data-tauri-drag-region]")!;
    expect(bar.textContent?.trim()).toBe("Yi-Agent");
  });

  it("centres the wordmark on the strip's horizontal axis", () => {
    // 绝对定位 + 自身反平移，不依赖父容器宽度，侧栏宽度变化时不会左右漂。
    const { getByText } = render(<TitleBar />);
    const wordmark = getByText("Yi-Agent");
    expect(wordmark.className).toContain("absolute");
    expect(wordmark.className).toContain("left-1/2");
    expect(wordmark.className).toContain("-translate-x-1/2");
  });

  it("lets the pointer through so the whole strip stays draggable", () => {
    // 字标是拖拽区的子节点。若它接收指针事件，鼠标落在文字上的那几十像素就
    // 拖不动窗口；`pointer-events-none` 把这段热区还回去。
    const { getByText } = render(<TitleBar />);
    expect(getByText("Yi-Agent").className).toContain("pointer-events-none");
  });

  it("anchors the absolutely positioned wordmark to the strip", () => {
    // `absolute` 子节点的包含块必须是这条顶栏，否则 `left-1/2` 会相对更外层
    // 的定位祖先解析，居中轴线随之错位。
    const { container } = render(<TitleBar />);
    const bar = container.querySelector<HTMLElement>("[data-tauri-drag-region]")!;
    expect(bar.className).toContain("relative");
  });
});
