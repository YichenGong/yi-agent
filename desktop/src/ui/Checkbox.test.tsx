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
});
