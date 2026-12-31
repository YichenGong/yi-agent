/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { SideSession } from "../hooks/useSideSession";
import type { SideCommand } from "../lib/sideCommands";
import type { PendingSideQuote } from "../lib/textQuoteAnchor";
import { SideChatPanel } from "./SideChatPanel";

afterEach(() => {
  cleanup();
});

function makeSide(overrides: Partial<SideSession> = {}): SideSession {
  return {
    sideId: "side-1",
    parentId: "t1",
    hostKey: "local",
    status: "idle",
    items: [],
    draft: "",
    usage: {
      total: { input: 0, output: 0, cache_creation: 0, cache_read: 0, reasoning: 0 },
      complete: true,
    },
    running: false,
    stopping: false,
    error: null,
    notice: null,
    closed: false,
    ...overrides,
  };
}

function renderPanel(overrides: {
  side?: SideSession | null;
  phase?: "idle" | "opening" | "open";
  pendingSideQuote?: PendingSideQuote | null;
  active?: boolean;
  onSubmit?: (text: string) => Promise<boolean | void> | boolean | void;
  onClearQuote?: () => void;
  onStop?: () => void | Promise<void>;
  onSideCommand?: (command: SideCommand) => Promise<boolean> | boolean;
  supported?: boolean;
  canControl?: boolean;
  draft?: string;
  onDraftChange?: (text: string) => void;
} = {}) {
  const onSubmit = overrides.onSubmit ?? vi.fn().mockResolvedValue(true);
  const onClearQuote = overrides.onClearQuote ?? vi.fn();
  const onStop = overrides.onStop ?? vi.fn();
  const onDraftChange = overrides.onDraftChange ?? vi.fn();
  const onSideCommand =
    overrides.onSideCommand ?? vi.fn().mockResolvedValue(true);
  const utils = render(
    <SideChatPanel
      side={"side" in overrides ? (overrides.side ?? null) : makeSide()}
      phase={overrides.phase ?? "open"}
      pendingSideQuote={overrides.pendingSideQuote ?? null}
      active={overrides.active ?? true}
      onClearQuote={onClearQuote}
      onSubmit={onSubmit}
      onSideCommand={onSideCommand}
      supported={overrides.supported ?? true}
      canControl={overrides.canControl ?? true}
      onStop={onStop}
      draft={overrides.draft ?? ""}
      onDraftChange={onDraftChange}
    />,
  );
  return {
    ...utils,
    onSubmit,
    onClearQuote,
    onStop,
    onDraftChange,
    onSideCommand,
  };
}

describe("SideChatPanel", () => {
  it("renders as an embedded tab pane without an internal header or fixed width", () => {
    renderPanel();
    const panel = screen.getByTestId("side-chat-panel");
    expect(panel.tagName).toBe("DIV");
    expect(panel.className).toContain("flex-1");
    expect(panel.className).not.toContain("w-[400px]");
    expect(panel.className).not.toContain("border-l");
    expect(screen.queryByRole("heading", { name: "侧边聊天" })).toBeNull();
    expect(screen.queryByText("/side")).toBeNull();
    expect(screen.queryByRole("button", { name: "关闭侧边聊天" })).toBeNull();
  });

  it("anchors an empty bottom bar to the shared footer height token after the composer", () => {
    const { container } = renderPanel();
    const panel = screen.getByTestId("side-chat-panel");
    const footer = container.querySelector<HTMLElement>("[data-side-chat-footer]");
    expect(footer).not.toBeNull();
    expect(footer!.parentElement).toBe(panel);
    expect(panel.lastElementChild).toBe(footer);
    expect(footer!.getAttribute("aria-hidden")).toBe("true");
    expect(footer!.textContent).toBe("");

    const tokens = footer!.className.split(/\s+/);
    expect(tokens).toContain("h-[var(--app-footer-height)]");
    expect(tokens).toContain("shrink-0");
    expect(tokens).toContain("border-t");
    expect(tokens).toContain("border-line");
    expect(tokens).toContain("bg-panel");
    expect(tokens).not.toContain("app-statusbar");
  });

  it("aligns the side composer card structure and 3-row baseline with the main chat composer", () => {
    renderPanel();
    const card = screen.getByTestId("side-composer-card");
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    const tokens = card.className.split(/\s+/);
    expect(tokens).toContain("composer-card-surface");
    expect(tokens).toContain("flex");
    expect(tokens).toContain("flex-col");
    expect(input.rows).toBe(3);
  });

  it("auto-grows the side composer textarea with chat-variant metrics and caps overflow with scroll", () => {
    const origInnerHeight = window.innerHeight;
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 800,
    });
    const styleSpy = vi.spyOn(window, "getComputedStyle").mockReturnValue({
      fontSize: "14px",
      lineHeight: "20px",
      paddingTop: "10px",
      paddingBottom: "4px",
      borderTopWidth: "0px",
      borderBottomWidth: "0px",
    } as unknown as CSSStyleDeclaration);

    let mockScrollHeight = 74;
    const { rerender } = render(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={true}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />,
    );
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    Object.defineProperty(input, "scrollHeight", {
      configurable: true,
      get: () => mockScrollHeight,
    });

    try {
      // <= 3-row minHeight (74px): resets to native rows={3} height.
      mockScrollHeight = 74;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft="short"
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("");
      expect(input.style.overflowY).toBe("hidden");

      // Between minHeight (74px) and desktop chat cap (floor(800 * 0.36) = 288px): grows to scrollHeight.
      mockScrollHeight = 140;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft={"line1\nline2\nline3\nline4\nline5"}
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("140px");
      expect(input.style.overflowY).toBe("hidden");

      // Above desktop chat cap (288px): clamps to 288px and enables internal scroll.
      mockScrollHeight = 420;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft={"line\n".repeat(20)}
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("288px");
      expect(input.style.overflowY).toBe("auto");
    } finally {
      styleSpy.mockRestore();
      Object.defineProperty(window, "innerHeight", {
        configurable: true,
        writable: true,
        value: origInnerHeight,
      });
    }
  });

  it("re-syncs textarea height when the kept-alive side chat tab becomes active", () => {
    const origInnerHeight = window.innerHeight;
    Object.defineProperty(window, "innerHeight", {
      configurable: true,
      writable: true,
      value: 800,
    });
    const styleSpy = vi.spyOn(window, "getComputedStyle").mockReturnValue({
      fontSize: "14px",
      lineHeight: "20px",
      paddingTop: "10px",
      paddingBottom: "4px",
      borderTopWidth: "0px",
      borderBottomWidth: "0px",
    } as unknown as CSSStyleDeclaration);

    let mockScrollHeight = 0;
    const { rerender } = render(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={false}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft={"line1\nline2\nline3\nline4"}
        onDraftChange={vi.fn()}
      />,
    );
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    Object.defineProperty(input, "scrollHeight", {
      configurable: true,
      get: () => mockScrollHeight,
    });

    try {
      expect(input.style.height).toBe("");
      mockScrollHeight = 132;
      rerender(
        <SideChatPanel
          side={makeSide()}
          phase="open"
          active={true}
          pendingSideQuote={null}
          onClearQuote={vi.fn()}
          onSubmit={vi.fn()}
          onStop={vi.fn()}
          draft={"line1\nline2\nline3\nline4"}
          onDraftChange={vi.fn()}
        />,
      );
      expect(input.style.height).toBe("132px");
      expect(input.style.overflowY).toBe("hidden");
    } finally {
      styleSpy.mockRestore();
      Object.defineProperty(window, "innerHeight", {
        configurable: true,
        writable: true,
        value: origInnerHeight,
      });
    }
  });

  it("only focuses the input when active is true", () => {
    const { rerender } = render(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={false}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />,
    );
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    expect(document.activeElement).not.toBe(input);

    rerender(
      <SideChatPanel
        side={makeSide()}
        phase="open"
        active={true}
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />,
    );
    expect(document.activeElement).toBe(input);
  });

  it("renders the pending side quote card above the composer and dismisses it", () => {
    const onClearQuote = vi.fn();
    renderPanel({
      pendingSideQuote: { itemId: "a1", text: "quoted excerpt" },
      onClearQuote,
    });
    const card = screen.getByTestId("side-quote-card");
    expect(card.textContent).toContain("引用内容");
    expect(card.textContent).toContain("quoted excerpt");
    fireEvent.click(screen.getByRole("button", { name: "移除引用" }));
    expect(onClearQuote).toHaveBeenCalledTimes(1);
  });

  it("focuses the side composer and submits the formatted quote with a question, then clears the quote", async () => {
    const quote: PendingSideQuote = { itemId: "a1", text: "quoted excerpt" };
    const { onSubmit, onClearQuote } = renderPanel({ pendingSideQuote: quote });
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    expect(document.activeElement).toBe(input);
    expect(input.placeholder).toBe("围绕引用内容继续提问…");

    fireEvent.change(input, { target: { value: "why does this happen?" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith(
        "> quoted excerpt\n\nwhy does this happen?",
        "why does this happen?",
      ),
    );
    await waitFor(() => expect(onClearQuote).toHaveBeenCalledTimes(1));
  });

  it("submits the formatted quote alone when the question is empty", async () => {
    const quote: PendingSideQuote = { itemId: "a1", text: "line one\nline two" };
    const { onSubmit, onClearQuote } = renderPanel({ pendingSideQuote: quote });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith("> line one\n> line two", ""),
    );
    await waitFor(() => expect(onClearQuote).toHaveBeenCalledTimes(1));
  });

  it("keeps the quote and restores the typed question when submit fails", async () => {
    const quote: PendingSideQuote = { itemId: "a1", text: "quoted excerpt" };
    const onSubmit = vi.fn().mockResolvedValue(false);
    const { onClearQuote, onDraftChange } = renderPanel({
      pendingSideQuote: quote,
      onSubmit,
    });
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "my question" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith(
        "> quoted excerpt\n\nmy question",
        "my question",
      ),
    );
    await waitFor(() => expect(input.value).toBe("my question"));
    expect(onClearQuote).not.toHaveBeenCalled();
    expect(onDraftChange).toHaveBeenLastCalledWith("my question");
  });

  it("shows only Stop while the side turn is running and calls onStop", () => {
    const onStop = vi.fn();
    renderPanel({ side: makeSide({ running: true, status: "running" }), onStop });
    expect(screen.queryByRole("button", { name: /^send$/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^stop$/i }));
    expect(onStop).toHaveBeenCalledTimes(1);
  });

  it("renders the side Stop button with the shared 10px square icon inside a 32px circle", () => {
    renderPanel({ side: makeSide({ running: true, status: "running" }) });
    const stop = screen.getByRole("button", { name: /^stop$/i });
    // 外圈槽位不变。
    expect(stop.className).toContain("h-8");
    expect(stop.className).toContain("w-8");
    const svg = stop.querySelector("svg");
    expect(svg).not.toBeNull();
    expect(svg?.getAttribute("viewBox")).toBe("0 0 16 16");
    expect(svg?.getAttribute("class")).toContain("h-4");
    expect(svg?.getAttribute("class")).toContain("w-4");
    const rect = stop.querySelector("svg rect");
    expect(rect).not.toBeNull();
    expect(rect?.getAttribute("x")).toBe("3");
    expect(rect?.getAttribute("y")).toBe("3");
    expect(rect?.getAttribute("width")).toBe("10");
    expect(rect?.getAttribute("height")).toBe("10");
    expect(rect?.getAttribute("rx")).toBe("2");
    expect(rect?.getAttribute("fill")).toBe("currentColor");
  });

  it("shows the side error banner with a dismiss action", () => {
    const onDismissError = vi.fn();
    render(
      <SideChatPanel
        side={makeSide({ error: { message: "forced -32603", reason: null } })}
        phase="open"
        pendingSideQuote={null}
        onClearQuote={vi.fn()}
        onSubmit={vi.fn()}
        onStop={vi.fn()}
        onDismissError={onDismissError}
        draft=""
        onDraftChange={vi.fn()}
      />,
    );
    expect(screen.getByText("forced -32603")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(onDismissError).toHaveBeenCalledTimes(1);
  });

  it("dispatches side-scoped /usage through onSideCommand, never the model, and clears the command", async () => {
    const { onSideCommand, onSubmit, onDraftChange } = renderPanel();
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "/usage" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(onSideCommand).toHaveBeenCalledWith({
        kind: "command",
        name: "usage",
        args: null,
      }),
    );
    expect(onSubmit).not.toHaveBeenCalled();
    await waitFor(() => expect(input.value).toBe(""));
    expect(onDraftChange).toHaveBeenLastCalledWith("");
  });

  it("enables the Send button for valid side commands and dispatches them on click", async () => {
    const { onSideCommand, onSubmit, onDraftChange } = renderPanel();
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "/usage" } });
    const send = screen.getByRole("button", { name: /^send$/i }) as HTMLButtonElement;
    expect(send.disabled).toBe(false);

    fireEvent.click(send);
    await waitFor(() =>
      expect(onSideCommand).toHaveBeenCalledWith({
        kind: "command",
        name: "usage",
        args: null,
      }),
    );
    expect(onSubmit).not.toHaveBeenCalled();
    await waitFor(() => expect(input.value).toBe(""));
    expect(onDraftChange).toHaveBeenLastCalledWith("");
  });

  it("passes the raw question as the second argument when submitting a quoted message", async () => {
    const quote: PendingSideQuote = { itemId: "a1", text: "quoted excerpt" };
    const { onSubmit } = renderPanel({ pendingSideQuote: quote });
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "my question" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith(
        "> quoted excerpt\n\nmy question",
        "my question",
      ),
    );
  });

  it("blocks commands that are unsafe in a side conversation and keeps the draft", () => {
    const { onSideCommand, onSubmit } = renderPanel();
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "/clear" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(onSideCommand).not.toHaveBeenCalled();
    expect(onSubmit).not.toHaveBeenCalled();
    expect(input.value).toBe("/clear");
    expect(screen.getByRole("status").textContent).toContain("旁问里不能执行 /clear");
  });

  it("blocks a side command while a pending quote is attached", () => {
    const { onSideCommand, onSubmit } = renderPanel({
      pendingSideQuote: { itemId: "a1", text: "quoted excerpt" },
    });
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "/usage" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(onSideCommand).not.toHaveBeenCalled();
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getByRole("status").textContent).toContain("先处理待发附件");
  });

  it("keeps the command text when onSideCommand rejects it", async () => {
    const onSideCommand = vi.fn().mockResolvedValue(false);
    renderPanel({ onSideCommand });
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "/usage" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(onSideCommand).toHaveBeenCalledTimes(1));
    expect(input.value).toBe("/usage");
  });

  it("does not overwrite text typed while an accepted send is in flight", async () => {
    let resolveSubmit: ((value: boolean) => void) | null = null;
    const onSubmit = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveSubmit = resolve;
        }),
    );
    renderPanel({ onSubmit });
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "first question" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));

    fireEvent.change(input, { target: { value: "next draft" } });
    resolveSubmit!(true);
    await waitFor(() => expect(input.value).toBe("next draft"));
  });

  it("does not clear a newly attached quote when an in-flight submitted quote resolves", async () => {
    let resolveSubmit: ((value: boolean) => void) | null = null;
    const onSubmit = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveSubmit = resolve;
        }),
    );
    const onClearQuote = vi.fn();
    const quoteA: PendingSideQuote = { itemId: "a1", text: "first excerpt" };
    const quoteB: PendingSideQuote = { itemId: "a2", text: "second excerpt" };
    const makePanel = (quote: PendingSideQuote) => (
      <SideChatPanel
        side={makeSide()}
        phase="open"
        pendingSideQuote={quote}
        onClearQuote={onClearQuote}
        onSubmit={onSubmit}
        supported
        canControl
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />
    );
    const { rerender } = render(makePanel(quoteA));
    const input = screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(onSubmit).toHaveBeenCalledWith("> first excerpt", "");

    // 在途期间用户从主会话重新划词，侧边面板换上新的引用卡片。
    rerender(makePanel(quoteB));
    expect(screen.getByTestId("side-quote-card").textContent).toContain("second excerpt");

    await act(async () => {
      resolveSubmit!(true);
    });
    expect(screen.getByTestId("side-quote-card").textContent).toContain("second excerpt");
    expect(onClearQuote).not.toHaveBeenCalled();
  });

  it("does not clear a re-attached identical quote when an in-flight quote resolves", async () => {
    let resolveSubmit: ((value: boolean) => void) | null = null;
    const onSubmit = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveSubmit = resolve;
        }),
    );
    const onClearQuote = vi.fn();
    const quoteA: PendingSideQuote = { itemId: "a1", text: "first excerpt" };
    const makePanel = (quote: PendingSideQuote, quoteRevision: number) => (
      <SideChatPanel
        side={makeSide()}
        phase="open"
        pendingSideQuote={quote}
        quoteRevision={quoteRevision}
        onClearQuote={onClearQuote}
        onSubmit={onSubmit}
        supported
        canControl
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />
    );
    const { rerender } = render(makePanel(quoteA, 1));
    fireEvent.keyDown(screen.getByTestId("side-chat-input"), { key: "Enter" });
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));

    // 在途期间用户对同一段原文再次「在侧边聊天中提问」：内容相同但版本号递增。
    rerender(makePanel({ ...quoteA }, 2));

    await act(async () => {
      resolveSubmit!(true);
    });
    expect(screen.getByTestId("side-quote-card")).toBeTruthy();
    expect(onClearQuote).not.toHaveBeenCalled();
  });

  it("clears the submitted quote even if the host re-renders an equal object", async () => {
    let resolveSubmit: ((value: boolean) => void) | null = null;
    const onSubmit = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveSubmit = resolve;
        }),
    );
    const onClearQuote = vi.fn();
    const quoteA: PendingSideQuote = { itemId: "a1", text: "first excerpt" };
    const makePanel = (quote: PendingSideQuote) => (
      <SideChatPanel
        side={makeSide()}
        phase="open"
        pendingSideQuote={quote}
        onClearQuote={onClearQuote}
        onSubmit={onSubmit}
        supported
        canControl
        onStop={vi.fn()}
        draft=""
        onDraftChange={vi.fn()}
      />
    );
    const { rerender } = render(makePanel(quoteA));
    fireEvent.keyDown(screen.getByTestId("side-chat-input"), { key: "Enter" });
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));

    // 宿主每次渲染重建同值对象：不算换了引用，仍应清掉。
    rerender(makePanel({ itemId: "a1", text: "first excerpt" }));
    resolveSubmit!(true);
    await waitFor(() => expect(onClearQuote).toHaveBeenCalledTimes(1));
  });
});
