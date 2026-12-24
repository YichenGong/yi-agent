/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { I18nProvider, type Locale } from "../lib/i18n";
import { LiveStageGuideCard } from "./LiveStageGuideCard";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function renderCard(onDismiss = vi.fn(), language: Locale = "zh-CN") {
  const utils = render(
    <I18nProvider language={language}>
      <LiveStageGuideCard onDismiss={onDismiss} />
    </I18nProvider>,
  );
  return { ...utils, onDismiss };
}

describe("LiveStageGuideCard", () => {
  it("renders title, three steps, and example prompt in zh-CN", () => {
    renderCard();
    expect(screen.getByTestId("live-stage-guide-card")).toBeTruthy();
    expect(screen.getByText("快速上手实时演播台")).toBeTruthy();
    expect(screen.getByText("连上本地页面")).toBeTruthy();
    expect(screen.getByText("边改边看")).toBeTruthy();
    expect(screen.getByText("时间轴回放")).toBeTruthy();
    expect(screen.getByTestId("live-stage-guide-prompt").textContent).toContain("dev server");
  });

  it("renders localized English copy when language is en", () => {
    renderCard(vi.fn(), "en");
    expect(screen.getByText("Quick start: Live Stage")).toBeTruthy();
    expect(screen.getByText("Connect a local page")).toBeTruthy();
    expect(screen.getByText("Live preview as you edit")).toBeTruthy();
    expect(screen.getByText("Timeline replay")).toBeTruthy();
    expect(screen.getByTestId("live-stage-guide-dismiss").textContent).toBe("Got it");
  });

  it("invokes onDismiss from both the close icon and the Got it button", () => {
    const onDismiss = vi.fn();
    renderCard(onDismiss);
    fireEvent.click(screen.getByTestId("live-stage-guide-close"));
    fireEvent.click(screen.getByTestId("live-stage-guide-dismiss"));
    expect(onDismiss).toHaveBeenCalledTimes(2);
  });

  it("copies the example prompt and shows transient copied feedback", async () => {
    vi.useFakeTimers();
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText } });

    renderCard();
    const copyBtn = screen.getByTestId("live-stage-guide-copy");
    expect(copyBtn.textContent).toBe("复制");

    await act(async () => {
      fireEvent.click(copyBtn);
      await Promise.resolve();
    });

    expect(writeText).toHaveBeenCalledWith(
      "帮我启动这个项目的本地 dev server，方便我在右侧实时演播台里预览效果。",
    );
    expect(copyBtn.textContent).toBe("已复制");

    act(() => {
      vi.advanceTimersByTime(1500);
    });
    expect(copyBtn.textContent).toBe("复制");
  });

  it("does not throw when clipboard is unavailable or rejects", async () => {
    const writeText = vi.fn().mockRejectedValue(new Error("denied"));
    vi.stubGlobal("navigator", { clipboard: { writeText } });

    renderCard();
    const copyBtn = screen.getByTestId("live-stage-guide-copy");

    await act(async () => {
      fireEvent.click(copyBtn);
      await Promise.resolve();
    });

    expect(copyBtn.textContent).toBe("复制");
  });
});
