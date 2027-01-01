/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { useRef, useState } from "react";
import { SettingsSearchBar, usePullDownSearch } from "./SettingsSearchBar";

afterEach(cleanup);

function Harness() {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const inputRef = useRef<HTMLInputElement | null>(null);
  const handlers = usePullDownSearch({ open, query, onOpenChange: setOpen });
  return (
    <div data-testid="scroller" {...handlers}>
      <SettingsSearchBar
        open={open}
        query={query}
        onQueryChange={setQuery}
        onClose={() => {
          setQuery("");
          setOpen(false);
        }}
        inputRef={inputRef}
      />
    </div>
  );
}

describe("SettingsSearchBar & usePullDownSearch", () => {
  it("stays collapsed by default and reveals on upward wheel at scrollTop=0", () => {
    render(<Harness />);
    expect(screen.queryByRole("searchbox")).toBeNull();
    const scroller = screen.getByTestId("scroller");
    Object.defineProperty(scroller, "scrollTop", {
      value: 0,
      configurable: true,
    });
    fireEvent.wheel(scroller, { deltaY: -40 });
    expect(screen.getByRole("searchbox")).toBeTruthy();
  });

  it("collapses on downward wheel when query is empty, but stays open when query is non-empty", () => {
    render(<Harness />);
    const scroller = screen.getByTestId("scroller");
    Object.defineProperty(scroller, "scrollTop", {
      value: 0,
      configurable: true,
    });
    fireEvent.wheel(scroller, { deltaY: -40 });
    const input = screen.getByRole("searchbox");
    fireEvent.change(input, { target: { value: "主题" } });
    fireEvent.wheel(scroller, { deltaY: 50 });
    expect(screen.getByRole("searchbox")).toBeTruthy();
    fireEvent.change(input, { target: { value: "" } });
    fireEvent.wheel(scroller, { deltaY: 50 });
    expect(screen.queryByRole("searchbox")).toBeNull();
  });

  it("reveals on mobile touch pull-down at scrollTop=0", () => {
    render(<Harness />);
    const scroller = screen.getByTestId("scroller");
    Object.defineProperty(scroller, "scrollTop", {
      value: 0,
      configurable: true,
    });
    fireEvent.touchStart(scroller, { touches: [{ clientY: 100 }] });
    fireEvent.touchMove(scroller, { touches: [{ clientY: 145 }] });
    fireEvent.touchEnd(scroller);
    expect(screen.getByRole("searchbox")).toBeTruthy();
  });
});
