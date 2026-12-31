/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ReasoningBlock } from "./ReasoningBlock";

function mockRafQueue() {
  const callbacks: FrameRequestCallback[] = [];
  const spy = vi
    .spyOn(window, "requestAnimationFrame")
    .mockImplementation((cb: FrameRequestCallback) => {
      callbacks.push(cb);
      return callbacks.length;
    });
  const cancelSpy = vi
    .spyOn(window, "cancelAnimationFrame")
    .mockImplementation(() => {});
  const flushFrame = (count = 1) => {
    for (let i = 0; i < count; i += 1) {
      const next = callbacks.shift();
      if (!next) break;
      act(() => {
        next(performance.now());
      });
    }
  };
  return { spy, cancelSpy, callbacks, flushFrame };
}

describe("ReasoningBlock", () => {
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("renders static 3-line preview for settled/history block without scheduling rAF", () => {
    const rafSpy = vi.spyOn(window, "requestAnimationFrame");
    render(
      <ReasoningBlock
        text={"第一行历史思考。\n第二行历史思考。\n第三行历史思考。\n第四行历史思考。"}
        streaming={false}
      />,
    );
    const block = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(block.querySelector("[data-reasoning-cursor]")).toBeNull();

    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.getAttribute("aria-hidden")).toBe("true");
    expect(preview?.getAttribute("data-reasoning-masked")).toBe("true");
    expect(preview?.textContent).toContain("第二行历史思考。");
    expect(preview?.textContent).toContain("第三行历史思考。");
    expect(preview?.textContent).toContain("第四行历史思考。");
    expect(preview?.textContent).not.toContain("第一行历史思考。");
    expect(rafSpy).not.toHaveBeenCalled();
  });

  it("does not apply top fade mask when total lines <= 3", () => {
    render(<ReasoningBlock text={"短思考第一行。\n短思考第二行。"} streaming={false} />);
    const block = screen.getByTestId("reasoning-block");
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.getAttribute("data-reasoning-masked")).toBe("false");
    expect(preview?.textContent).toContain("短思考第一行。");
    expect(preview?.textContent).toContain("短思考第二行。");
  });

  it("reveals characters via rAF with fresh pop-in spans and trailing cursor while streaming", () => {
    const { flushFrame } = mockRafQueue();
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();

    rerender(<ReasoningBlock text="你好世界" streaming={true} />);
    // Frame 1: backlog = 4 -> reveals 1 char ("你")
    flushFrame(1);
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview?.textContent).toBe("你");
    expect(block.querySelectorAll("[data-reasoning-fresh]").length).toBe(1);
    expect(block.querySelector("[data-reasoning-cursor]")).not.toBeNull();

    // Frame 2..4: reveals remaining 3 chars one by one
    flushFrame(3);
    expect(preview?.textContent).toBe("你好世界");
  });

  it("keeps last 3 lines statically and removes cursor/spinner after streaming settles", () => {
    const { flushFrame } = mockRafQueue();
    const text = "第一行。\n第二行。\n第三行。\n第四行。";
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    rerender(<ReasoningBlock text={text} streaming={true} />);
    // Advance partially so some backlog remains when streaming ends
    flushFrame(2);

    rerender(<ReasoningBlock text={text} streaming={false} />);
    // Flush remaining frames (<= 40 chars flushes rapidly)
    flushFrame(10);

    const block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-spinner]")).toBeNull();
    expect(block.querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(block.querySelectorAll("[data-reasoning-fresh]").length).toBe(0);
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("第二行。");
    expect(preview?.textContent).toContain("第三行。");
    expect(preview?.textContent).toContain("第四行。");
    expect(preview?.textContent).not.toContain("第一行。");
  });

  it("triggers 4-row vertical push-up animation when a 4th line appears", () => {
    vi.useFakeTimers();
    const { flushFrame } = mockRafQueue();
    const initial = "第一行内容。\n第二行内容。\n第三行内容。";
    const { rerender } = render(<ReasoningBlock text={initial} streaming={true} />);
    const block = screen.getByTestId("reasoning-block");

    rerender(
      <ReasoningBlock text={`${initial}\n第四行内容。`} streaming={true} />,
    );
    flushFrame(6);

    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track).not.toBeNull();
    expect(track?.style.transform).toBe("translateY(-1lh)");

    act(() => {
      vi.advanceTimersByTime(150);
    });
    expect(track?.style.transform).toBe("translateY(0px)");
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).toContain(
      "第四行内容。",
    );
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).not.toContain(
      "第一行内容。",
    );
  });

  it("toggles between 3-line preview and expanded full text without replaying history on collapse", () => {
    const { flushFrame } = mockRafQueue();
    const text = "第一行。\n第二行。\n第三行。\n第四行。";
    const { rerender } = render(<ReasoningBlock text={text} streaming={true} />);
    const block = screen.getByTestId("reasoning-block");
    const toggle = screen.getByRole("button", { name: /思考/ });

    expect(block.querySelector("[data-reasoning-preview]")).not.toBeNull();

    // Expand -> preview hidden, full text shown outside toggle button
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    const body = screen.getByText(/第一行。/);
    expect(body.closest("button")).toBeNull();

    // New text arrives while expanded
    const grown = `${text}\n第五行。`;
    rerender(<ReasoningBlock text={grown} streaming={true} />);

    // Collapse -> immediately at latest text without replaying from char 0
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    const preview = block.querySelector("[data-reasoning-preview]");
    expect(preview).not.toBeNull();
    expect(preview?.textContent).toContain("第五行。");
    flushFrame(1);
    expect(preview?.textContent).toContain("第五行。");
  });

  it("hides preview for empty or redacted blocks even while streaming", () => {
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);
    let block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    expect(block.querySelector("[data-reasoning-spinner]")).not.toBeNull();

    rerender(<ReasoningBlock text="secret" redacted={true} streaming={true} />);
    block = screen.getByTestId("reasoning-block");
    expect(block.querySelector("[data-reasoning-preview]")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(screen.getByText("已加密的思考")).toBeTruthy();
  });

  it("skips rAF stepping, pop-in, and push-up transform under prefers-reduced-motion", () => {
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
    const rafSpy = vi.spyOn(window, "requestAnimationFrame");

    const { rerender } = render(
      <ReasoningBlock text={"一\n二\n三"} streaming={true} />,
    );
    rerender(<ReasoningBlock text={"一\n二\n三\n四"} streaming={true} />);

    const block = screen.getByTestId("reasoning-block");
    const track = block.querySelector("[data-reasoning-track]") as HTMLElement | null;
    expect(track?.style.transform).toBe("translateY(0px)");
    expect(track?.style.transition).toBe("none");
    expect(block.querySelector("[data-reasoning-cursor]")).toBeNull();
    expect(block.querySelectorAll("[data-reasoning-fresh]").length).toBe(0);
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).toContain("四");
    expect(rafSpy).not.toHaveBeenCalled();
  });

  it("flushes remaining chars via rAF after streaming ends instead of snapping to full text", () => {
    const { flushFrame } = mockRafQueue();
    const text = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸";
    const fullLen = Array.from(text).length;
    const { rerender } = render(<ReasoningBlock text="" streaming={true} />);

    rerender(<ReasoningBlock text={text} streaming={true} />);
    // Reveal only the first frame so a backlog (< 40) remains when streaming ends.
    flushFrame(1);
    const block = screen.getByTestId("reasoning-block");
    const preview = block.querySelector("[data-reasoning-preview]");
    const partial = preview?.textContent ?? "";
    expect(Array.from(partial).length).toBeLessThan(fullLen);
    expect(Array.from(partial).length).toBeGreaterThan(0);

    // streaming true -> false with backlog: MUST keep partial text + cursor, not snap.
    rerender(<ReasoningBlock text={text} streaming={false} />);
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).toBe(partial);
    expect(Array.from(block.querySelector("[data-reasoning-preview]")?.textContent ?? "").length)
      .toBe(Array.from(partial).length);
    expect(block.querySelector("[data-reasoning-cursor]")).not.toBeNull();

    // Flush the remaining frames -> reaches full text, cursor gone.
    flushFrame(10);
    expect(block.querySelector("[data-reasoning-preview]")?.textContent).toBe(text);
    expect(block.querySelector("[data-reasoning-cursor]")).toBeNull();
  });

  it("stretches the card to the expanded 38rem width cap in both collapsed and expanded states", () => {
    render(
      <ReasoningBlock
        text={"第一行历史思考。\n第二行历史思考。\n第三行历史思考。\n第四行历史思考。"}
        streaming={false}
      />,
    );
    const block = screen.getByTestId("reasoning-block");

    // Collapsed: fill the available width but keep the expanded-state 38rem cap.
    expect(block.className).toContain("w-full");
    expect(block.className).toContain("max-w-[min(100%,38rem)]");
    expect(block.className).not.toContain("self-start");

    // Expanded: the same width rules must stay applied after toggling.
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    expect(block.className).toContain("w-full");
    expect(block.className).toContain("max-w-[min(100%,38rem)]");
    expect(block.className).not.toContain("self-start");
  });

  it("expanded reasoning body wraps long words and paths without clipping", () => {
    render(
      <ReasoningBlock
        text={"查看路径 /very/long/path/without/any/break/opportunity/at/all/anywhere"}
        streaming={false}
      />,
    );
    const block = screen.getByTestId("reasoning-block");
    fireEvent.click(screen.getByRole("button", { name: /思考/ }));
    const body = block.querySelector(".mt-1");
    expect(body).not.toBeNull();
    expect(body!.className).toContain("break-words");
    expect(body!.className).toContain("[overflow-wrap:anywhere]");
  });
});

describe("ReasoningBlock 搜索高亮与命中自动展开", () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("折叠态静态预览与展开态全文均按 query 渲染 mark.search-hit", () => {
    const { container } = render(
      <ReasoningBlock text="先检查 needle 关键词，再验证结果" query="needle" />,
    );
    // 折叠态 3 行静态预览包含高亮
    const previewMarks = container.querySelectorAll("mark.search-hit");
    expect(previewMarks.length).toBe(1);
    expect(previewMarks[0]?.textContent).toBe("needle");

    // 展开态全文同样包含高亮
    fireEvent.click(container.querySelector("button")!);
    const expandedMarks = container.querySelectorAll("mark.search-hit");
    expect(expandedMarks.length).toBe(1);
    expect(expandedMarks[0]?.textContent).toBe("needle");
  });

  it("searchRevealKey 变化时自动展开，允许用户手动收起且不反弹", () => {
    const { container, rerender } = render(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey={null}
      />,
    );
    const btn = container.querySelector("button")!;
    expect(btn.getAttribute("aria-expanded")).toBe("false");

    // 命中指向本思考块 -> 同步自动展开
    rerender(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey="t1:r1:0"
      />,
    );
    expect(btn.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelectorAll("mark.search-hit").length).toBe(1);

    // 用户手动收起后，同 key 重渲染不会被再次顶开
    fireEvent.click(btn);
    expect(btn.getAttribute("aria-expanded")).toBe("false");
    rerender(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey="t1:r1:0"
      />,
    );
    expect(btn.getAttribute("aria-expanded")).toBe("false");

    // 切到下一个命中（新 key）-> 再次自动展开
    rerender(
      <ReasoningBlock
        text={"第一行\n第二行\n第三行\n第四行含 needle"}
        query="needle"
        searchRevealKey="t1:r1:1"
      />,
    );
    expect(btn.getAttribute("aria-expanded")).toBe("true");
  });

  it("searchRevealKey 回到 null 后同一个 key 再次命中会重新自动展开", () => {
    const text = "第一行\n第二行\n第三行\n第四行含 needle";
    const { container, rerender } = render(
      <ReasoningBlock text={text} query="needle" searchRevealKey={null} />,
    );
    const btn = container.querySelector("button")!;
    expect(btn.getAttribute("aria-expanded")).toBe("false");

    // 命中指向本思考块 -> 同步自动展开
    rerender(<ReasoningBlock text={text} query="needle" searchRevealKey="t1:r1:0" />);
    expect(btn.getAttribute("aria-expanded")).toBe("true");

    // 用户手动收起
    fireEvent.click(btn);
    expect(btn.getAttribute("aria-expanded")).toBe("false");

    // 命中离开本块（如换 query 后本块不再命中）：保持收起，但要清掉「已展示过」的记忆
    rerender(<ReasoningBlock text={text} query="needle" searchRevealKey={null} />);
    expect(btn.getAttribute("aria-expanded")).toBe("false");

    // 同一 key 再次命中（如换 query 后 offset 仍为 0）-> 重新自动展开
    rerender(<ReasoningBlock text={text} query="needle" searchRevealKey="t1:r1:0" />);
    expect(btn.getAttribute("aria-expanded")).toBe("true");
  });

  it("query 为空时不渲染任何 mark", () => {
    const { container } = render(
      <ReasoningBlock text="包含 needle 的思考" query="" />,
    );
    expect(container.querySelectorAll("mark.search-hit").length).toBe(0);
  });
});
