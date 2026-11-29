/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { CompactCard } from "./CompactCard";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("CompactCard", () => {
  it("renders running state with live elapsed timer", () => {
    vi.useFakeTimers();
    vi.setSystemTime(10_000);
    render(<CompactCard body={{ kind: "compact", phase: "running", startedAt: 10_000 }} />);
    expect(screen.getByText("正在压缩上下文")).toBeTruthy();
    expect(screen.getByText("0s")).toBeTruthy();

    act(() => {
      vi.advanceTimersByTime(3_000);
    });
    expect(screen.getByText("3s")).toBeTruthy();
  });

  it("renders compacted state with token and message reduction stats", () => {
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "compacted",
          startedAt: 1_000,
          finishedAt: 7_200,
          stats: {
            beforeMessages: 36,
            afterMessages: 4,
            beforeTokens: 48_200,
            afterTokens: 12_400,
          },
        }}
      />,
    );
    expect(screen.getByText("上下文已压缩")).toBeTruthy();
    expect(screen.getByText("6.2s")).toBeTruthy();
    expect(screen.getByText("48,200 → 12,400")).toBeTruthy();
    expect(screen.getByText("-74%")).toBeTruthy();
    expect(screen.getByText("36 条 → 4 条")).toBeTruthy();
  });

  it("coerces non-finite message counts instead of rendering NaN", () => {
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "compacted",
          startedAt: 1_000,
          finishedAt: 7_200,
          stats: {
            beforeMessages: Number.NaN,
            afterMessages: 4,
            beforeTokens: 12_000,
            afterTokens: 3_000,
          },
        }}
      />,
    );
    expect(screen.getByText("0 条 → 4 条")).toBeTruthy();
    expect(screen.queryByText(/NaN/)).toBeNull();
  });

  it("degrades gracefully when legacy server omits stats", () => {
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "compacted",
          startedAt: 1_000,
          finishedAt: 1_040,
        }}
      />,
    );
    expect(screen.getByText("上下文已压缩")).toBeTruthy();
    expect(screen.getByText("<0.1s")).toBeTruthy();
    expect(screen.getByText("已完成历史摘要整理")).toBeTruthy();
  });

  it("renders not_reduced state", () => {
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "not_reduced",
          startedAt: 1_000,
          finishedAt: 1_500,
        }}
      />,
    );
    expect(screen.getByText("无需压缩")).toBeTruthy();
    expect(screen.getByText("当前对话历史较短，压缩不会减少上下文体积")).toBeTruthy();
  });

  it("renders failed state with error and working retry button", () => {
    const onRetry = vi.fn();
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "failed",
          startedAt: 1_000,
          finishedAt: 2_000,
          error: "provider timeout",
        }}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByText("压缩失败")).toBeTruthy();
    expect(screen.getByText("provider timeout")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("disables retry button when retryDisabled is true", () => {
    const onRetry = vi.fn();
    render(
      <CompactCard
        body={{
          kind: "compact",
          phase: "failed",
          startedAt: 1_000,
          finishedAt: 2_000,
          error: "boom",
        }}
        onRetry={onRetry}
        retryDisabled
      />,
    );
    const btn = screen.getByRole("button", { name: "重试" }) as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
  });
});
