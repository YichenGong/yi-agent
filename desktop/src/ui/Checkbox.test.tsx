/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, fireEvent, cleanup, screen } from "@testing-library/react";
import { Checkbox } from "./Checkbox";

afterEach(cleanup);

describe("Checkbox", () => {
  it("renders a native checkbox with accessible attributes and reflects checked state", () => {
    render(
      <Checkbox
        id="demo-cb"
        aria-label="演示开关"
        checked={true}
        onChange={() => {}}
      />,
    );
    const input = screen.getByRole("checkbox", { name: "演示开关" }) as HTMLInputElement;
    expect(input.id).toBe("demo-cb");
    expect(input.checked).toBe(true);
    expect(input.disabled).toBe(false);
  });

  it("calls onChange with the next boolean state on click and ignores clicks when disabled", () => {
    const onChange = vi.fn();
    const { rerender } = render(
      <Checkbox aria-label="测试项" checked={false} onChange={onChange} />,
    );
    const input = screen.getByRole("checkbox", { name: "测试项" });
    fireEvent.click(input);
    expect(onChange).toHaveBeenCalledWith(true);

    onChange.mockClear();
    rerender(
      <Checkbox aria-label="测试项" checked={false} disabled onChange={onChange} />,
    );
    fireEvent.click(input);
    expect(onChange).not.toHaveBeenCalled();
  });

  it("does not play spring pop on initial checked mount, but plays when toggled from false to true", () => {
    const { container, rerender } = render(
      <Checkbox aria-label="首屏已选" checked={true} onChange={() => {}} />,
    );
    const visualBox = () => container.querySelector(".ui-checkbox-box") as HTMLElement;
    const checkPath = () => container.querySelector(".ui-checkbox-check") as SVGPathElement;

    expect(visualBox().classList.contains("ui-checkbox-pop")).toBe(false);
    expect(checkPath().getAttribute("data-checked")).toBe("true");

    rerender(<Checkbox aria-label="首屏已选" checked={false} onChange={() => {}} />);
    expect(visualBox().classList.contains("ui-checkbox-pop")).toBe(false);
    expect(checkPath().getAttribute("data-checked")).toBe("false");

    rerender(<Checkbox aria-label="首屏已选" checked={true} onChange={() => {}} />);
    expect(visualBox().classList.contains("ui-checkbox-pop")).toBe(true);
    expect(checkPath().getAttribute("data-checked")).toBe("true");
  });

  it("covers the full wrapper hit target with the native input instead of sr-only", () => {
    const { container, rerender } = render(
      <Checkbox aria-label="独立热区" checked={false} onChange={() => {}} />,
    );
    const input = screen.getByRole("checkbox", { name: "独立热区" }) as HTMLInputElement;
    const visualBox = container.querySelector(".ui-checkbox-box") as HTMLElement;
    const wrapper = input.parentElement as HTMLElement;

    // input 不应再被 sr-only 裁成 1x1，而是铺满整个容器热区
    expect(input.classList.contains("sr-only")).toBe(false);
    expect(input.classList.contains("peer")).toBe(true);
    expect(input.classList.contains("absolute")).toBe(true);
    expect(input.classList.contains("inset-0")).toBe(true);
    expect(input.classList.contains("size-full")).toBe(true);
    expect(input.classList.contains("z-10")).toBe(true);
    expect(input.classList.contains("opacity-0")).toBe(true);
    expect(input.classList.contains("cursor-pointer")).toBe(true);

    // 视觉方框必须忽略指针事件，且在 DOM 中位于 input 之后（保障 peer-focus-visible）
    expect(visualBox.classList.contains("pointer-events-none")).toBe(true);
    expect(
      input.compareDocumentPosition(visualBox) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // touchTarget 开启时根容器扩充至 size-11，input 依靠 size-full 同步铺满 44x44
    rerender(
      <Checkbox
        aria-label="独立热区"
        checked={false}
        disabled
        touchTarget
        onChange={() => {}}
      />,
    );
    expect(wrapper.classList.contains("size-11")).toBe(true);
    expect(input.classList.contains("size-full")).toBe(true);
    expect(input.classList.contains("cursor-not-allowed")).toBe(true);
  });

  it("triggers onChange exactly once when wrapped in an outer label", () => {
    const onChange = vi.fn();
    render(
      <label className="flex items-center gap-2">
        <Checkbox aria-label="外层标签项" checked={false} onChange={onChange} />
        <span>启用选项</span>
      </label>,
    );

    const input = screen.getByRole("checkbox", { name: "外层标签项" });
    fireEvent.click(input);
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith(true);

    onChange.mockClear();
    fireEvent.click(screen.getByText("启用选项"));
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith(true);
  });
});
