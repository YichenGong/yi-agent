/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { I18nProvider, setActiveLocale } from "../lib/i18n";
import { TurnProcessFold, type TurnProcessFoldProps } from "./TurnProcessFold";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  setActiveLocale("zh-CN");
});

function renderFold(overrides: Partial<TurnProcessFoldProps> = {}) {
  const onToggle = vi.fn();
  const props: TurnProcessFoldProps = {
    groupKey: "user-t1",
    isActive: false,
    expanded: false,
    onToggle,
    timing: null,
    stepCount: 3,
    toolCallCount: 1,
    children: <div data-testid="fold-child">process body</div>,
    ...overrides,
  };
  const utils = render(<TurnProcessFold {...props} />);
  return { ...utils, onToggle, props };
}

function shell(container: HTMLElement): HTMLElement {
  const el = container.querySelector<HTMLElement>("[data-turn-process-fold]");
  if (!el) throw new Error("TurnProcessFold shell not found");
  return el;
}

describe("TurnProcessFold", () => {
  it("active turn shows pulsing indicator, live ticking timer, and renders children", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(1_700_000_000_000));

    const { container } = renderFold({
      isActive: true,
      expanded: true,
      timing: { turnId: "t1", startedAt: 1_700_000_000_000 },
      stepCount: 2,
      toolCallCount: 1,
    });

    const el = shell(container);
    expect(el.getAttribute("data-collapsed")).toBe("false");
    expect(container.querySelector("[data-turn-process-spinner]")).toBeTruthy();
    expect(screen.getByText("正在执行 · 已耗时 < 1 秒")).toBeTruthy();
    expect(screen.getByTestId("fold-child")).toBeTruthy();

    // 可访问名必须带上可见标题本身，且 aria-expanded 反映展开态。
    const button = screen.getByRole("button", {
      name: /正在执行 · 已耗时 < 1 秒/,
    });
    expect(button.getAttribute("aria-expanded")).toBe("true");
    expect(button.hasAttribute("aria-label")).toBe(false);

    act(() => {
      vi.advanceTimersByTime(5_000);
    });

    expect(screen.getByText("正在执行 · 已耗时 5 秒")).toBeTruthy();
    expect(screen.queryByText("正在执行 · 已耗时 < 1 秒")).toBeNull();
  });

  it("active turn without startedAt falls back to the no-timer label and starts no interval", () => {
    vi.useFakeTimers();
    renderFold({
      isActive: true,
      expanded: true,
      timing: null,
    });

    expect(screen.getByText("正在执行")).toBeTruthy();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("completed turn with duration shows duration title, hides children, and reports toggle clicks", () => {
    const { container, onToggle } = renderFold({
      isActive: false,
      expanded: false,
      timing: { turnId: "t1", startedAt: 1_000, durationMs: 154_000 },
      stepCount: 6,
      toolCallCount: 3,
    });

    expect(screen.getByText("已完成开发工作 · 耗时 2 分 34 秒")).toBeTruthy();
    expect(screen.queryByTestId("fold-child")).toBeNull();
    // 非活跃态不显示脉动指示点。
    expect(container.querySelector("[data-turn-process-spinner]")).toBeNull();

    const button = container.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(button).toBeTruthy();
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    // 按钮的可访问名包含可见标题（aria-label 不得覆盖它）。
    expect(
      screen.getByRole("button", { name: /已完成开发工作 · 耗时 2 分 34 秒/ }),
    ).toBe(button);
    expect(button?.hasAttribute("aria-label")).toBe(false);
    // 标题不是步数兜底时，工具调用副标签出现。
    expect(
      container.querySelector("[data-turn-process-steps]")?.textContent,
    ).toBe("3 次工具调用");
    expect(
      container.querySelector("[data-turn-process-meta-sep]")?.textContent,
    ).toBe("·");
    expect(
      container
        .querySelector("[data-turn-process-meta-sep]")
        ?.getAttribute("aria-hidden"),
    ).toBe("true");

    fireEvent.click(button as HTMLButtonElement);
    expect(onToggle).toHaveBeenCalledTimes(1);
  });

  it("completed turn without duration falls back to step count and never shows a fake 0s", () => {
    const { container } = renderFold({
      isActive: false,
      expanded: false,
      timing: null,
      stepCount: 4,
      toolCallCount: 1,
    });

    expect(screen.getByText("查看执行过程（4 步）")).toBeTruthy();
    const text = container.textContent ?? "";
    expect(text).not.toContain("耗时");
    expect(text).not.toContain("0 秒");
    expect(text).not.toContain("< 1 秒");
    // 标题已是步数兜底时不再重复渲染工具调用副标签。
    expect(container.querySelector("[data-turn-process-steps]")).toBeNull();
    expect(container.querySelector("[data-turn-process-meta-sep]")).toBeNull();
    expect(
      screen.getByRole("button", { name: /查看执行过程（4 步）/ }),
    ).toBeTruthy();
  });

  it("exposes the fold DOM contract without ever emitting ChatItem row attributes", () => {
    const { container, rerender } = renderFold({
      groupKey: "user-abc",
      isActive: false,
      expanded: false,
      timing: null,
      stepCount: 5,
    });

    const el = shell(container);
    expect(el.getAttribute("data-turn-process-fold")).toBe("user-abc");
    expect(el.getAttribute("data-collapsed")).toBe("true");
    expect(el.hasAttribute("data-item-id")).toBe(false);
    expect(el.hasAttribute("data-item-index")).toBe(false);
    expect(el.hasAttribute("data-transcript-region")).toBe(false);
    expect(
      container.querySelectorAll(
        "[data-item-id], [data-item-index], [data-transcript-region]",
      ),
    ).toHaveLength(0);

    rerender(
      <TurnProcessFold
        groupKey="user-abc"
        isActive={false}
        expanded
        onToggle={() => {}}
        timing={null}
        stepCount={5}
        toolCallCount={0}
      >
        <div data-testid="fold-child">process body</div>
      </TurnProcessFold>,
    );

    expect(shell(container).getAttribute("data-collapsed")).toBe("false");
    expect(screen.getByTestId("fold-child")).toBeTruthy();
    expect(
      container.querySelectorAll(
        "[data-item-id], [data-item-index], [data-transcript-region]",
      ),
    ).toHaveLength(0);
  });

  it("cleans up the interval on unmount and stops it when the turn settles", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(1_700_000_000_000));

    const timing = { turnId: "t1", startedAt: 1_700_000_000_000 };
    const { rerender, unmount } = renderFold({
      isActive: true,
      expanded: true,
      timing,
    });
    expect(vi.getTimerCount()).toBeGreaterThan(0);

    rerender(
      <TurnProcessFold
        groupKey="user-t1"
        isActive={false}
        expanded={false}
        onToggle={() => {}}
        timing={{ ...timing, completedAt: 1_700_000_007_000, durationMs: 7_000 }}
        stepCount={2}
        toolCallCount={1}
      >
        <div data-testid="fold-child">process body</div>
      </TurnProcessFold>,
    );
    expect(vi.getTimerCount()).toBe(0);
    expect(screen.getByText("已完成开发工作 · 耗时 7 秒")).toBeTruthy();

    rerender(
      <TurnProcessFold
        groupKey="user-t1"
        isActive
        expanded
        onToggle={() => {}}
        timing={timing}
        stepCount={2}
        toolCallCount={1}
      >
        <div data-testid="fold-child">process body</div>
      </TurnProcessFold>,
    );
    expect(vi.getTimerCount()).toBeGreaterThan(0);

    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("renders English copy when the locale is en", () => {
    render(
      <I18nProvider language="en">
        <TurnProcessFold
          groupKey="user-t1"
          isActive={false}
          expanded={false}
          onToggle={() => {}}
          timing={{ turnId: "t1", startedAt: 1_000, durationMs: 154_000 }}
          stepCount={6}
          toolCallCount={3}
        >
          <div>process body</div>
        </TurnProcessFold>
      </I18nProvider>,
    );

    expect(screen.getByText("Worked for 2m 34s")).toBeTruthy();
  });

  it("shows the steps meta label only while toolCallCount > 0", () => {
    const { container, rerender } = renderFold({
      isActive: true,
      expanded: true,
      timing: { turnId: "t1", startedAt: 1_700_000_000_000 },
      stepCount: 2,
      toolCallCount: 2,
    });

    expect(
      container.querySelector("[data-turn-process-steps]")?.textContent,
    ).toBe("2 次工具调用");

    const renderWith = (toolCallCount: number) =>
      rerender(
        <TurnProcessFold
          groupKey="user-t1"
          isActive={false}
          expanded={false}
          onToggle={() => {}}
          timing={{ turnId: "t1", startedAt: 1_000, durationMs: 154_000 }}
          stepCount={2}
          toolCallCount={toolCallCount}
        >
          <div>process body</div>
        </TurnProcessFold>,
      );

    renderWith(0);
    expect(container.querySelector("[data-turn-process-steps]")).toBeNull();

    renderWith(3);
    expect(
      container.querySelector("[data-turn-process-steps]")?.textContent,
    ).toBe("3 次工具调用");
  });

  it("renders a · separator between title and tool-call count only when tool-call meta is shown", () => {
    const { container, rerender } = render(
      <TurnProcessFold
        groupKey="g-sep"
        isActive
        expanded
        onToggle={() => {}}
        timing={{ turnId: "t1", startedAt: Date.now() - 5_000 }}
        stepCount={2}
        toolCallCount={3}
      >
        <div>body</div>
      </TurnProcessFold>,
    );
    expect(
      container.querySelector("[data-turn-process-meta-sep]")?.textContent,
    ).toBe("·");
    expect(
      container.querySelector("[data-turn-process-steps]")?.textContent,
    ).toBe("3 次工具调用");

    rerender(
      <TurnProcessFold
        groupKey="g-sep"
        isActive={false}
        expanded={false}
        onToggle={() => {}}
        timing={{ turnId: "t1", startedAt: 0, durationMs: 171_000 }}
        stepCount={1}
        toolCallCount={0}
      >
        <div>body</div>
      </TurnProcessFold>,
    );
    expect(container.querySelector("[data-turn-process-meta-sep]")).toBeNull();
    expect(container.querySelector("[data-turn-process-steps]")).toBeNull();
  });

  it("renders bottom collapse button only when expanded and reports toggle source", () => {
    const { container, onToggle, rerender, props } = renderFold({
      isActive: false,
      expanded: false,
      timing: { turnId: "t1", startedAt: 1000, completedAt: 6000, durationMs: 5000 },
    });

    // Collapsed: no bottom button
    expect(container.querySelector("[data-turn-process-bottom-toggle]")).toBeNull();
    const topBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!;
    fireEvent.click(topBtn);
    expect(onToggle).toHaveBeenLastCalledWith("top");

    // Expanded: bottom button appears inside body and does not carry item row attributes
    rerender(<TurnProcessFold {...props} expanded={true} />);
    const body = container.querySelector<HTMLElement>("[data-turn-process-body]")!;
    const bottomBtn = body.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    expect(bottomBtn).toBeTruthy();
    expect(bottomBtn.textContent).toContain("收起执行过程");
    expect(bottomBtn.getAttribute("aria-expanded")).toBe("true");
    expect(bottomBtn.hasAttribute("data-item-id")).toBe(false);
    expect(bottomBtn.hasAttribute("data-item-index")).toBe(false);
    expect(bottomBtn.hasAttribute("data-transcript-region")).toBe(false);

    fireEvent.click(bottomBtn);
    expect(onToggle).toHaveBeenLastCalledWith("bottom");
  });

  it("renders English label for bottom collapse button", () => {
    setActiveLocale("en");
    const { container } = renderFold({
      isActive: false,
      expanded: true,
    });
    const bottomBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    expect(bottomBtn.textContent).toContain("Collapse process");
  });

  it("renders frameless body-sized top and bottom toggles with hover foreground transition", () => {
    const { container } = renderFold({
      isActive: false,
      expanded: true,
      timing: { turnId: "t1", startedAt: 1_000, durationMs: 66_000 },
      stepCount: 4,
      toolCallCount: 2,
    });

    const topBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!;
    const bottomBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;

    for (const btn of [topBtn, bottomBtn]) {
      expect(btn.className).toContain("inline-flex");
      expect(btn.className).toContain("text-base");
      expect(btn.className).toContain("text-fg-muted");
      expect(btn.className).toContain("hover:text-fg");
      expect(btn.className).toContain("bg-transparent");
      expect(btn.className).not.toContain("border-line");
      expect(btn.className).not.toContain("bg-raised");
      expect(btn.className).not.toContain("rounded-md");
      expect(btn.className).not.toContain("text-xs");
    }

    const stepsMeta = topBtn.querySelector<HTMLElement>("[data-turn-process-steps]")!;
    expect(stepsMeta.className).toContain("text-base");
    expect(stepsMeta.className).toContain("group-hover:text-fg");
  });

  it("places inline SVG chevrons on the right and rotates the top chevron when expanded", () => {
    const { container, rerender, props } = renderFold({
      isActive: false,
      expanded: false,
      timing: { turnId: "t1", startedAt: 1_000, durationMs: 66_000 },
      stepCount: 4,
      toolCallCount: 2,
    });

    const topBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!;
    const topChevronCollapsed = topBtn.querySelector<SVGSVGElement>(
      'svg[data-turn-process-chevron="top"]',
    )!;
    expect(topChevronCollapsed).toBeTruthy();
    expect(topChevronCollapsed.getAttribute("aria-hidden")).toBe("true");
    // Chevron must be the last element inside the top toggle (right side of text + steps meta).
    expect(topBtn.lastElementChild).toBe(topChevronCollapsed);
    expect(topChevronCollapsed.getAttribute("class") ?? "").not.toContain("rotate-90");

    rerender(<TurnProcessFold {...props} expanded={true} />);

    const topChevronExpanded = topBtn.querySelector<SVGSVGElement>(
      'svg[data-turn-process-chevron="top"]',
    )!;
    expect(topChevronExpanded.getAttribute("class") ?? "").toContain("rotate-90");

    const bottomBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    const bottomChevron = bottomBtn.querySelector<SVGSVGElement>(
      'svg[data-turn-process-chevron="bottom"]',
    )!;
    expect(bottomChevron).toBeTruthy();
    expect(bottomChevron.getAttribute("aria-hidden")).toBe("true");
    expect(bottomBtn.lastElementChild).toBe(bottomChevron);
  });

  it("adds a blank line of top spacing above the fold shell and constrains width within the transcript column", () => {
    const { container, rerender, props } = renderFold({
      isActive: true,
      expanded: true,
      timing: { turnId: "t1", startedAt: 1_700_000_000_000 },
      stepCount: 3,
      toolCallCount: 2,
    });

    const activeClasses = shell(container).className.split(/\s+/);
    expect(activeClasses).toContain("mt-6");
    expect(activeClasses).toContain("mb-1");
    expect(activeClasses).toContain("w-full");
    expect(activeClasses).toContain("min-w-0");
    expect(activeClasses).toContain("max-w-full");
    expect(activeClasses).not.toContain("self-start");
    expect(activeClasses).not.toContain("my-1");

    const body = container.querySelector<HTMLElement>("[data-turn-process-body]")!;
    const bodyClasses = body.className.split(/\s+/);
    expect(bodyClasses).toContain("min-w-0");
    expect(bodyClasses).toContain("max-w-full");

    rerender(
      <TurnProcessFold
        {...props}
        isActive={false}
        expanded={false}
        timing={{ turnId: "t1", startedAt: 1_000, durationMs: 66_000 }}
      />,
    );

    const collapsedClasses = shell(container).className.split(/\s+/);
    expect(collapsedClasses).toContain("mt-6");
    expect(collapsedClasses).toContain("mb-1");
    expect(collapsedClasses).toContain("w-full");
    expect(collapsedClasses).toContain("min-w-0");
    expect(collapsedClasses).toContain("max-w-full");
    expect(collapsedClasses).not.toContain("self-start");
    expect(collapsedClasses).not.toContain("my-1");
  });
});
