/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ReasoningBlock } from "./ReasoningBlock";

describe("ReasoningBlock", () => {
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("renders minimal collapsed label when settled (streaming=false)", () => {
    render(<ReasoningBlock text="一段历史思考内容。" streaming={false} />);
    const block = screen.getByTestId("reasoning-block");
    expect(block.className).toContain("text-fg-subtle");
    const toggle = screen.getByRole("button", { name: /思考/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(screen.queryByText("一段历史思考内容。")).toBeNull();
  });

  it("shows single-line marquee and spinner while streaming and collapsed", () => {
    render(<ReasoningBlock text="正在检查 session.ts 里的事件路由逻辑。" streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    const marquee = block.querySelector("[data-reasoning-marquee]");
    expect(marquee).not.toBeNull();
    expect(marquee?.getAttribute("aria-hidden")).toBe("true");
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();
    expect(marquee?.textContent).toContain("正在检查 session.ts 里的事件路由逻辑。");
  });

  it("scrolls vertically to new lines as streaming text grows and settles cleanly", () => {
    vi.useFakeTimers();
    const { rerender } = render(
      <ReasoningBlock text="第一段思考内容完成。" streaming={true} />,
    );
    const block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-marquee]")?.textContent).toContain(
      "第一段思考内容完成。",
    );

    rerender(
      <ReasoningBlock
        text="第一段思考内容完成。第二段思考内容正在生成。"
        streaming={true}
      />,
    );
    // Moving phase renders 2-row track with translateY(-1lh)
    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track).not.toBeNull();
    expect(track?.style.transform).toBe("translateY(-1lh)");

    // Fallback timer lands on the new line
    act(() => {
      vi.advanceTimersByTime(170);
    });
    expect(block.querySelector("[data-reasoning-marquee]")?.textContent).toBe(
      "第二段思考内容正在生成。",
    );

    // Streaming ends -> marquee and spinner disappear, minimal header remains
    rerender(
      <ReasoningBlock
        text="第一段思考内容完成。第二段思考内容正在生成。"
        streaming={false}
      />,
    );
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
  });

  it("hides marquee when expanded and restores it when collapsed again while streaming", () => {
    render(<ReasoningBlock text="完整思考正文。" streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });

    expect(block.querySelector("[data-reasoning-marquee]")).not.toBeNull();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();
    expect(screen.getByText("完整思考正文。")).toBeTruthy();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(block.querySelector("[data-reasoning-marquee]")).not.toBeNull();
  });

  it("does not render marquee for redacted or empty text even while streaming", () => {
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    let block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();

    rerender(<ReasoningBlock text="secret" redacted={true} streaming={true} />);
    block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-marquee]")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(screen.getByText("已加密的思考")).toBeTruthy();
  });

  it("jumps directly to the latest line without transform animation under prefers-reduced-motion", () => {
    vi.spyOn(window, "matchMedia").mockImplementation(
      (query: string) =>
        ({
          matches: query === "(prefers-reduced-motion: reduce)",
          media: query,
          onchange: null,
          addListener: vi.fn(),
          removeListener: vi.fn(),
          addEventListener: vi.fn(),
          removeEventListener: vi.fn(),
          dispatchEvent: vi.fn(),
        }) as unknown as MediaQueryList,
    );

    const { rerender } = render(
      <ReasoningBlock text="第一段思考内容完成。" streaming={true} />,
    );
    rerender(
      <ReasoningBlock
        text="第一段思考内容完成。第二段思考内容正在生成。"
        streaming={true}
      />,
    );
    const block = screen.getByTestId("reasoning-block");
    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track?.style.transform).toBe("translateY(0px)");
    expect(track?.style.transition).toBe("none");
    expect(block.querySelector("[data-reasoning-marquee]")?.textContent).toBe(
      "第二段思考内容正在生成。",
    );
  });
});
