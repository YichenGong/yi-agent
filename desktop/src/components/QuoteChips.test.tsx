/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { QuoteChips } from "./QuoteChips";
import type { PendingQuote } from "../lib/textQuoteAnchor";

afterEach(cleanup);

function quote(overrides: Partial<PendingQuote> = {}): PendingQuote {
  return {
    id: "q1",
    itemId: "m1",
    text: "The quick brown fox",
    textOffset: 0,
    ...overrides,
  };
}

describe("QuoteChips", () => {
  it("renders one chip per quote with its excerpt preview", () => {
    render(
      <QuoteChips
        quotes={[quote(), quote({ id: "q2", itemId: "m2", text: "second excerpt" })]}
        activeQuoteId={null}
        onSelect={() => {}}
        onRemove={() => {}}
      />,
    );
    expect(screen.getByTestId("quote-chips")).toBeTruthy();
    expect(screen.getByText("The quick brown fox")).toBeTruthy();
    expect(screen.getByText("second excerpt")).toBeTruthy();
  });

  it("truncates long excerpts while keeping the full text in the title", () => {
    const long = "a".repeat(120);
    render(
      <QuoteChips
        quotes={[quote({ text: long })]}
        activeQuoteId={null}
        onSelect={() => {}}
        onRemove={() => {}}
      />,
    );
    const preview = screen.getByTestId("quote-chip-preview");
    expect(preview.textContent!.length).toBeLessThan(long.length);
    expect(preview.textContent!.endsWith("…")).toBe(true);
    expect(preview.closest("button")?.getAttribute("title")).toBe(long);
  });

  it("shows a comment indicator only when the quote has a non-empty comment", () => {
    const { rerender } = render(
      <QuoteChips
        quotes={[quote({ comment: "explain this" })]}
        activeQuoteId={null}
        onSelect={() => {}}
        onRemove={() => {}}
      />,
    );
    expect(screen.getByLabelText("已附批注")).toBeTruthy();

    rerender(
      <QuoteChips
        quotes={[quote({ comment: "   " })]}
        activeQuoteId={null}
        onSelect={() => {}}
        onRemove={() => {}}
      />,
    );
    expect(screen.queryByLabelText("已附批注")).toBeNull();
  });

  it("marks only the active quote chip as active", () => {
    render(
      <QuoteChips
        quotes={[quote(), quote({ id: "q2", text: "second excerpt" })]}
        activeQuoteId="q2"
        onSelect={() => {}}
        onRemove={() => {}}
      />,
    );
    const chips = screen.getAllByTestId("quote-chip");
    expect(chips).toHaveLength(2);
    expect(chips[0].getAttribute("data-active")).toBeNull();
    expect(chips[1].getAttribute("data-active")).toBe("true");
    expect(chips[1].className).toContain("bg-quote-highlight-active-bg");
    expect(chips[1].className).toContain("border-quote-highlight-active-border");
  });

  it("calls onSelect with the quote id when the chip body is clicked", () => {
    const onSelect = vi.fn();
    const onRemove = vi.fn();
    render(
      <QuoteChips
        quotes={[quote(), quote({ id: "q2", text: "second excerpt" })]}
        activeQuoteId={null}
        onSelect={onSelect}
        onRemove={onRemove}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "second excerpt" }));
    expect(onSelect).toHaveBeenCalledWith("q2");
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onRemove).not.toHaveBeenCalled();
  });

  it("calls onRemove with the quote id without triggering onSelect", () => {
    const onSelect = vi.fn();
    const onRemove = vi.fn();
    render(
      <QuoteChips
        quotes={[quote(), quote({ id: "q2", text: "second excerpt" })]}
        activeQuoteId={null}
        onSelect={onSelect}
        onRemove={onRemove}
      />,
    );
    // The remove button names WHICH quote: two chips must not be ambiguous.
    fireEvent.click(screen.getByRole("button", { name: "移除引用：second excerpt" }));
    expect(onRemove).toHaveBeenCalledWith("q2");
    expect(onRemove).toHaveBeenCalledTimes(1);
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("caps a quote chip to the width of a narrow composer column", () => {
    render(
      <QuoteChips
        quotes={[quote()]}
        activeQuoteId={null}
        onSelect={() => {}}
        onRemove={() => {}}
      />,
    );
    const chip = screen.getByTestId("quote-chip");
    // 上限与容器宽度取小者：18rem 的固定上限在窄主区里会撑破卡片。
    expect(chip.className).toContain("max-w-[min(18rem,100%)]");
  });

  it("renders nothing when there are no quotes", () => {
    const { container } = render(
      <QuoteChips quotes={[]} activeQuoteId={null} onSelect={() => {}} onRemove={() => {}} />,
    );
    expect(container.firstChild).toBeNull();
  });
});
