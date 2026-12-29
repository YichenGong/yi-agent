/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { UserMessageQuotes } from "./UserMessageQuotes";
import type { TextQuote } from "../lib/generated/TextQuote";

afterEach(cleanup);

function textQuote(overrides: Partial<TextQuote> = {}): TextQuote {
  return {
    id: "q1",
    itemId: "m1",
    text: "The quick brown fox",
    ...overrides,
  };
}

describe("UserMessageQuotes", () => {
  it("renders excerpt and optional comment per quote", () => {
    render(
      <UserMessageQuotes
        quotes={[
          textQuote({ id: "q1", text: "first excerpt", comment: "why does this work?" }),
          textQuote({ id: "q2", text: "second excerpt", comment: null }),
        ]}
        onSelect={() => {}}
      />,
    );
    expect(screen.getByTestId("user-message-quotes")).toBeTruthy();
    expect(screen.getByText("first excerpt")).toBeTruthy();
    expect(screen.getByText("why does this work?")).toBeTruthy();
    expect(screen.getByText("second excerpt")).toBeTruthy();
    // Only the first quote has a comment; null comments render no comment node.
    expect(screen.getAllByTestId("user-message-quote-comment")).toHaveLength(1);
  });

  it("handles undefined comments and extra optional fields", () => {
    render(
      <UserMessageQuotes
        quotes={[
          textQuote({ id: "q1", comment: undefined, prefix: null, suffix: "tail" }),
        ]}
        onSelect={() => {}}
      />,
    );
    expect(screen.getByText("The quick brown fox")).toBeTruthy();
    expect(screen.queryByTestId("user-message-quote-comment")).toBeNull();
  });

  it("calls onSelect with the whole TextQuote when a quote is clicked", () => {
    const onSelect = vi.fn();
    const quote = textQuote({
      id: "q1",
      text: "first excerpt",
      comment: "note",
      prefix: "before ",
      suffix: " after",
    });
    render(<UserMessageQuotes quotes={[quote]} onSelect={onSelect} />);
    fireEvent.click(screen.getByRole("button", { name: /first excerpt/ }));
    expect(onSelect).toHaveBeenCalledWith(quote);
    expect(onSelect).toHaveBeenCalledTimes(1);
  });

  it("renders nothing when there are no quotes", () => {
    const { container } = render(<UserMessageQuotes quotes={[]} onSelect={() => {}} />);
    expect(container.firstChild).toBeNull();
  });
});
