/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, cleanup, act } from "@testing-library/react";
import { SideBackBar } from "./SideBackBar";
import {
  MAX_SIDEBAR_WIDTH,
  publishSidebarWidth,
  resetSidebarWidthForTest,
} from "../lib/sidebarWidth";

afterEach(() => {
  cleanup();
  resetSidebarWidthForTest();
});

describe("SideBackBar", () => {
  it("is a real, clickable control with an accessible name and SVG icon", () => {
    const onBack = vi.fn();
    render(<SideBackBar parentTitle={null} onBack={onBack} />);

    const button = screen.getByRole("button", { name: "返回主会话" });
    expect(button.querySelector("svg")).not.toBeNull();
    expect(button.textContent).not.toContain("←");
    expect(button.getAttribute("title")).toBe("退出旁问并回到主会话");

    button.click();
    expect(onBack).toHaveBeenCalledTimes(1);
  });

  it("renders a full-width context bar aligned to max-w-3xl with a /side badge", () => {
    const { container } = render(<SideBackBar parentTitle={null} onBack={() => {}} />);

    const header = container.querySelector("[data-side-back-bar]");
    expect(header?.tagName).toBe("HEADER");
    expect(header?.className).toContain("border-b");
    expect(header?.querySelector(".max-w-3xl")).not.toBeNull();

    const badge = container.querySelector("[data-side-badge]");
    expect(badge?.textContent).toBe("/side");
  });

  it("shows the parent title as a breadcrumb item when known, and omits it when null", () => {
    const { container, rerender } = render(
      <SideBackBar parentTitle={null} onBack={() => {}} />,
    );
    expect(container.querySelector("[data-side-parent-title]")).toBeNull();

    rerender(<SideBackBar parentTitle="修复登录超时" onBack={() => {}} />);
    const button = screen.getByRole("button", { name: "返回主会话" });
    expect(button.getAttribute("title")).toBe(
      "退出旁问并回到主会话：修复登录超时",
    );

    const parentTitle = container.querySelector("[data-side-parent-title]");
    expect(parentTitle?.textContent).toBe("修复登录超时");
    expect(parentTitle?.getAttribute("title")).toBe("修复登录超时");
    expect(parentTitle?.className).toContain("truncate");
  });

  it("keeps a stable accessible name even when the parent title is long", () => {
    const long = "一条非常非常长的父会话标题".repeat(6);
    render(<SideBackBar parentTitle={long} onBack={() => {}} />);

    expect(screen.getByRole("button", { name: "返回主会话" })).toBeTruthy();
    expect(screen.getByText(long)).toBeTruthy();
  });

  it("decouples button width from sidebar resizing", () => {
    render(<SideBackBar parentTitle={null} onBack={() => {}} />);

    act(() => publishSidebarWidth(MAX_SIDEBAR_WIDTH));

    const button = screen.getByRole("button", { name: "返回主会话" });
    expect(button.style.width).toBe("");
  });
});
