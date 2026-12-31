/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import { render, screen, cleanup } from "@testing-library/react";
import { ContextCard } from "./ContextCard";
import type { ThreadContextStatus } from "../lib/protocol";

afterEach(cleanup);

/** 一个「七桶之和 == estimated_total_tokens」的自洽快照，供各用例按需覆盖。 */
function status(over: Partial<ThreadContextStatus> = {}): ThreadContextStatus {
  const breakdown = {
    system_prompt_tokens: 1_000,
    builtin_tools: { tokens: 2_000, count: 3 },
    mcp_tools: { tokens: 0, count: 0 },
    user_messages: { tokens: 500, count: 2 },
    assistant_messages: { tokens: 1_500, thinking_tokens: 0, count: 2 },
    tool_activity: { tokens: 3_000, count: 4 },
    images: { tokens: 0, count: 0 },
  };
  const estimated =
    breakdown.system_prompt_tokens +
    breakdown.builtin_tools.tokens +
    breakdown.mcp_tools.tokens +
    breakdown.user_messages.tokens +
    breakdown.assistant_messages.tokens +
    breakdown.tool_activity.tokens +
    breakdown.images.tokens;
  return {
    model: "claude-sonnet-4-20250514",
    used_tokens: 12_345,
    used_source: "measured",
    estimated_total_tokens: estimated,
    context_window: 160_000,
    context_window_is_default: false,
    compact_threshold: 128_000,
    compact_ratio: 80,
    remaining_to_window: 160_000 - 12_345,
    remaining_to_compact: 128_000 - 12_345,
    request_max_images: 5,
    preserve_thinking: false,
    message_count: 4,
    breakdown,
    is_cold: false,
    ...over,
  };
}

describe("ContextCard", () => {
  it("renders the measured view with a threshold tick", () => {
    render(<ContextCard data={status()} error={null} />);
    // 来源徽标：实测。
    expect(screen.getByText("实测")).toBeTruthy();
    expect(screen.queryByText("估算")).toBeNull();
    // 总览：已用 / 上限 (7.7%)。
    expect(screen.getByText("12,345 / 160,000 (7.7%)")).toBeTruthy();
    // 阈值刻度：128,000 / 160,000 处必须画出来。
    expect(screen.getByTestId("context-threshold-tick")).toBeTruthy();
    // 自动压缩余量文案。
    expect(
      screen.getByText(/距自动压缩余量 115,655 tokens · 距窗口上限余量 147,655 tokens/),
    ).toBeTruthy();
    // 政策摘要：阈值带比例。
    expect(screen.getByText("128,000 (80%)")).toBeTruthy();
    expect(screen.getByText("当前 0 / 上限 5 张")).toBeTruthy();
    expect(screen.getByText("关")).toBeTruthy();
    expect(screen.getByText("4 条")).toBeTruthy();
  });

  it("renders an empty, estimated session with the default-window badge and no NaN", () => {
    const { container } = render(
      <ContextCard
        data={status({
          used_tokens: 0,
          used_source: "estimated",
          estimated_total_tokens: 0,
          context_window: 200_000,
          context_window_is_default: true,
          compact_threshold: undefined,
          compact_ratio: undefined,
          remaining_to_window: 200_000,
          remaining_to_compact: undefined,
          request_max_images: undefined,
          message_count: 0,
          breakdown: {
            system_prompt_tokens: 0,
            builtin_tools: { tokens: 0, count: 0 },
            mcp_tools: { tokens: 0, count: 0 },
            user_messages: { tokens: 0, count: 0 },
            assistant_messages: { tokens: 0, thinking_tokens: 0, count: 0 },
            tool_activity: { tokens: 0, count: 0 },
            images: { tokens: 0, count: 0 },
          },
        })}
      />,
    );
    expect(screen.getByText("估算")).toBeTruthy();
    expect(screen.getByText("默认窗口")).toBeTruthy();
    // 分母为 0 也不能出现 NaN。
    expect(container.textContent).not.toMatch(/NaN/);
    // 自动压缩关闭。
    expect(screen.getByText(/自动压缩已关闭/)).toBeTruthy();
    expect(screen.getByText("已关闭")).toBeTruthy();
    // 没有刻度线。
    expect(screen.queryByTestId("context-threshold-tick")).toBeNull();
    // 无图片上限时只显示当前张数。
    expect(screen.getByText("当前 0 张")).toBeTruthy();
  });

  it("marks a cold historical snapshot", () => {
    render(<ContextCard data={status({ is_cold: true, used_source: "estimated" })} />);
    expect(screen.getByText("历史快照")).toBeTruthy();
    expect(screen.getByText("估算")).toBeTruthy();
  });

  it("omits the tick and says auto-compact is off when the threshold is disabled", () => {
    render(
      <ContextCard
        data={status({ compact_threshold: undefined, remaining_to_compact: undefined })}
      />,
    );
    expect(screen.queryByTestId("context-threshold-tick")).toBeNull();
    expect(screen.getByText(/自动压缩已关闭 · 距窗口上限余量 147,655 tokens/)).toBeTruthy();
    expect(screen.getByText("已关闭")).toBeTruthy();
  });

  it("caps the bar at 100% but shows the real over-limit percentage", () => {
    const { container } = render(
      <ContextCard
        data={status({
          used_tokens: 180_000,
          context_window: 160_000,
          compact_threshold: 128_000,
          remaining_to_window: 0,
          remaining_to_compact: 0,
        })}
      />,
    );
    expect(screen.getByText("180,000 / 160,000 (112.5%)")).toBeTruthy();
    // 已超过阈值：不再报负余量，改成即将压缩提示。
    expect(screen.getByText("已超过自动压缩阈值，将在下一轮前自动压缩")).toBeTruthy();
    // 段容器宽度封顶 100%，永远不超过。
    const fill = screen.getByTestId("context-bar").firstElementChild as HTMLElement;
    const width = Number.parseFloat(fill.style.width);
    expect(width).toBeLessThanOrEqual(100);
    expect(container.textContent).not.toMatch(/NaN/);
  });

  it("annotates the assistant row with its thinking tokens", () => {
    render(
      <ContextCard
        data={status({
          breakdown: {
            ...status().breakdown,
            assistant_messages: { tokens: 1_500, thinking_tokens: 600, count: 2 },
          },
        })}
      />,
    );
    expect(screen.getByText("含 thinking 600")).toBeTruthy();
  });

  it("renders a read failure as an error line", () => {
    render(<ContextCard data={null} error="boom" />);
    expect(screen.getByText("读取上下文状态失败: boom")).toBeTruthy();
    // 错误态不渲染总览/徽标。
    expect(screen.queryByText("实测")).toBeNull();
    expect(screen.queryByTestId("context-bar")).toBeNull();
  });

  it("keeps percentages finite when estimated_total_tokens is zero but used is not", () => {
    // 实测值存在、但本地分桶全为 0（刚 /clear 后实测未清、或冷快照缺分桶）：
    // 分桶百分比必须归 0，进度条段为空，DOM 里不得出现 NaN。
    const { container } = render(
      <ContextCard
        data={status({
          used_tokens: 5_000,
          estimated_total_tokens: 0,
          breakdown: {
            system_prompt_tokens: 0,
            builtin_tools: { tokens: 0, count: 0 },
            mcp_tools: { tokens: 0, count: 0 },
            user_messages: { tokens: 0, count: 0 },
            assistant_messages: { tokens: 0, thinking_tokens: 0, count: 0 },
            tool_activity: { tokens: 0, count: 0 },
            images: { tokens: 0, count: 0 },
          },
        })}
      />,
    );
    expect(container.textContent).not.toMatch(/NaN/);
    expect(screen.getByText("5,000 / 160,000 (3.1%)")).toBeTruthy();
  });

  it("handles wire null values on optional fields without rendering 'null'", () => {
    // 兼容旧服务端把 Option::None 序列化成 JSON null 的情况。
    const wireWithNulls = {
      ...status(),
      compact_ratio: null,
      request_max_images: null,
    } as unknown as ThreadContextStatus;
    const { container } = render(<ContextCard data={wireWithNulls} />);
    expect(container.textContent).not.toMatch(/null/);
    expect(screen.getByText("128,000")).toBeTruthy();
    expect(screen.getByText("当前 0 张")).toBeTruthy();
  });

  it("lets the header row wrap its badges", () => {
    render(<ContextCard data={status()} />);
    const header = screen.getByText("上下文状态").parentElement;
    expect(header).toBeTruthy();
    expect(header!.className.split(/\s+/)).toContain("flex-wrap");
  });

  it("lets a breakdown row wrap its label and numbers", () => {
    render(<ContextCard data={status()} />);
    const breakdownRow = screen.getByText("System Prompt").parentElement?.parentElement;
    expect(breakdownRow).toBeTruthy();
    expect(breakdownRow!.className.split(/\s+/)).toContain("flex-wrap");
  });
});
