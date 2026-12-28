// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SessionErrorBanner } from "./SessionErrorBanner";

afterEach(cleanup);

describe("SessionErrorBanner", () => {
  it("renders nothing when message is null or empty", () => {
    const { container, rerender } = render(<SessionErrorBanner message={null} />);
    expect(container.firstChild).toBeNull();
    rerender(<SessionErrorBanner message="" />);
    expect(container.firstChild).toBeNull();
  });

  it("renders the error message inside a live error banner and supports dismiss", () => {
    const onDismiss = vi.fn();
    render(
      <SessionErrorBanner
        message='daemon rejected the conversation root: Error { code: Internal, message: Some("no root authorization matches this capability") }'
        onDismiss={onDismiss}
      />,
    );
    const banner = screen.getByTestId("session-error-banner");
    expect(banner.getAttribute("aria-live")).toBe("assertive");
    expect(banner.textContent).toContain("no root authorization matches this capability");
    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("omits the dismiss button when onDismiss is not provided", () => {
    render(<SessionErrorBanner message="boom" />);
    expect(screen.queryByRole("button", { name: "关闭错误提示" })).toBeNull();
    expect(screen.getByRole("button", { name: "复制" })).toBeTruthy();
  });

  it("omits horizontal padding so the banner stays flush with the centered composer card", () => {
    render(<SessionErrorBanner message="alignment check" />);
    const banner = screen.getByTestId("session-error-banner");
    expect(banner.className).toContain("shrink-0");
    expect(banner.className).toContain("pt-2.5");
    expect(banner.className).not.toMatch(/(^|\s)px-/);
  });

  it("defaults to the error tone", () => {
    render(<SessionErrorBanner message="boom" />);
    expect(screen.getByTestId("session-error-banner").getAttribute("data-tone")).toBe("error");
  });

  it("renders the warning tone and still supports dismiss", () => {
    const onDismiss = vi.fn();
    render(
      <SessionErrorBanner message="interrupted" tone="warning" onDismiss={onDismiss} />,
    );
    const banner = screen.getByTestId("session-error-banner");
    expect(banner.getAttribute("data-tone")).toBe("warning");
    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});
