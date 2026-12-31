/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/react";
import { ScrollToBottomButton, shouldShowScrollToBottom } from "./ScrollToBottomButton";

afterEach(cleanup);

describe("shouldShowScrollToBottom", () => {
  it("returns false when transcript is empty or viewport has zero height", () => {
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 0, itemCount: 0 }),
    ).toBe(false);
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 0, scrollTop: 0, itemCount: 5 }),
    ).toBe(false);
  });

  it("returns false when scrolled up less than one viewport height from the bottom", () => {
    // maxTop = 2000 - 600 = 1400; distance = 1400 - 801 = 599 < 600
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 801, itemCount: 10 }),
    ).toBe(false);
  });

  it("returns true when scrolled up by at least one viewport height from the bottom", () => {
    // maxTop = 2000 - 600 = 1400; distance = 1400 - 800 = 600 >= 600
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 800, itemCount: 10 }),
    ).toBe(true);
    expect(
      shouldShowScrollToBottom({ scrollHeight: 2000, clientHeight: 600, scrollTop: 100, itemCount: 10 }),
    ).toBe(true);
  });
});

describe("ScrollToBottomButton", () => {
  it("renders nothing when visible is false", () => {
    const { container } = render(<ScrollToBottomButton visible={false} onClick={() => {}} />);
    expect(container.firstElementChild).toBeNull();
  });

  it("renders a circular button with accessible label, double-chevron svg, and fires onClick", () => {
    const onClick = vi.fn();
    const { getByTestId } = render(<ScrollToBottomButton visible={true} onClick={onClick} />);
    const btn = getByTestId("scroll-to-bottom-button") as HTMLButtonElement;
    expect(btn.type).toBe("button");
    expect(btn.getAttribute("aria-label")).toBeTruthy();
    expect(btn.getAttribute("title")).toBe(btn.getAttribute("aria-label"));
    expect(btn.className).toContain("rounded-full");
    expect(btn.querySelectorAll("svg path").length).toBe(2);

    fireEvent.click(btn);
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it("compacts on narrow main containers via the /main container query", () => {
    const { getByTestId } = render(<ScrollToBottomButton visible={true} onClick={() => {}} />);
    const btn = getByTestId("scroll-to-bottom-button") as HTMLButtonElement;
    const classes = btn.className.split(/\s+/).filter(Boolean);
    expect(classes).toContain("@max-[480px]/main:right-3");
    expect(classes).toContain("@max-[480px]/main:bottom-3");
    expect(classes).toContain("@max-[480px]/main:h-8");
    expect(classes).toContain("@max-[480px]/main:w-8");
  });
});
