/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { LeadAvatarPicker, LEAD_AVATAR_PRESETS } from "./LeadAvatarPicker";

afterEach(cleanup);

describe("LeadAvatarPicker", () => {
  it("renders the 30 curated presets", () => {
    render(<LeadAvatarPicker current={null} onSelect={vi.fn()} />);
    expect(LEAD_AVATAR_PRESETS).toHaveLength(30);
    for (const emoji of LEAD_AVATAR_PRESETS) {
      expect(screen.getByRole("button", { name: emoji })).toBeTruthy();
    }
  });

  it("clicking a preset applies it", () => {
    const onSelect = vi.fn();
    render(<LeadAvatarPicker current={null} onSelect={onSelect} />);
    fireEvent.click(screen.getByRole("button", { name: "🦊" }));
    expect(onSelect).toHaveBeenCalledWith("🦊");
  });

  it("highlights the currently applied emoji", () => {
    render(<LeadAvatarPicker current="🦊" onSelect={vi.fn()} />);
    const current = screen.getByRole("button", { name: "🦊" });
    expect(current.className).toContain("ring-fg");
  });

  it("submits a custom emoji via Enter", () => {
    const onSelect = vi.fn();
    render(<LeadAvatarPicker current={null} onSelect={onSelect} />);
    const input = screen.getByPlaceholderText("粘贴或输入 emoji");
    fireEvent.change(input, { target: { value: "🐧" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onSelect).toHaveBeenCalledWith("🐧");
  });

  it("restores the default via onSelect(null)", () => {
    const onSelect = vi.fn();
    render(<LeadAvatarPicker current="🦊" onSelect={onSelect} />);
    fireEvent.click(screen.getByRole("button", { name: "恢复默认" }));
    expect(onSelect).toHaveBeenCalledWith(null);
  });

  it("rejects a multi-character input with an inline error", () => {
    const onSelect = vi.fn();
    render(<LeadAvatarPicker current={null} onSelect={onSelect} />);
    const input = screen.getByPlaceholderText("粘贴或输入 emoji");
    fireEvent.change(input, { target: { value: "abc" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onSelect).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toBeTruthy();
  });
});
