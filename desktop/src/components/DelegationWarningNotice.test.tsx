/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { DelegationWarningNotice } from "./DelegationWarningNotice";

afterEach(cleanup);

describe("DelegationWarningNotice", () => {
  it("renders nothing when warning is null", () => {
    const { container } = render(<DelegationWarningNotice warning={null} />);
    expect(container.firstChild).toBeNull();
  });

  it("shows concise Chinese message by default and toggles raw diagnostics", () => {
    const warning = {
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable: this conversation has no delegation root",
    };
    render(<DelegationWarningNotice warning={warning} />);

    const status = screen.getByRole("status");
    expect(status.getAttribute("title")).toBe(warning.detail);
    expect(screen.getByText(warning.message)).toBeTruthy();
    expect(screen.queryByText(warning.detail)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "详情" }));
    expect(screen.getByText(warning.detail)).toBeTruthy();
    expect(screen.getByRole("button", { name: "收起" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "收起" }));
    expect(screen.queryByText(warning.detail)).toBeNull();
  });

  it("collapses detail when warning changes", () => {
    const first = {
      code: "unavailable",
      message: "当前会话暂无法委派子 agent",
      detail: "unavailable: first error",
    };
    const second = {
      code: "authority_denied",
      message: "运行环境拒绝了当前会话的委派权限",
      detail: "authority_denied: second error",
    };
    const { rerender } = render(<DelegationWarningNotice warning={first} />);
    fireEvent.click(screen.getByRole("button", { name: "详情" }));
    expect(screen.getByText(first.detail)).toBeTruthy();

    rerender(<DelegationWarningNotice warning={second} />);
    expect(screen.getByText(second.message)).toBeTruthy();
    expect(screen.queryByText(second.detail)).toBeNull();
  });
});
