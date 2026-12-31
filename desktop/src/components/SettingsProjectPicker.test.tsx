/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SettingsProjectPicker } from "./SettingsProjectPicker";

afterEach(cleanup);

const OPTIONS = ["/a", "/b"];

function renderPicker(onSelect = vi.fn()) {
  return render(
    <SettingsProjectPicker
      options={OPTIONS}
      selected="/a"
      onSelect={onSelect}
      ariaLabel="MCP 设置项目"
    />,
  );
}

describe("SettingsProjectPicker", () => {
  it("renders as a card matching SettingsSection instead of a full-bleed header bar", () => {
    // 两个宿主页都已套上 `<SettingsPageContainer>`（p-6）。原来的「整幅页头」写法
    // 只剩 16px 内边距、还带一条 border-b，会缩进在 24px 卡片里且横线悬在页面中间。
    const { container } = renderPicker();
    const card = container.firstElementChild as HTMLElement;
    const classes = card.className.split(/\s+/);

    expect(classes).toEqual(
      expect.arrayContaining([
        "rounded-xl",
        "border",
        "border-line",
        "bg-surface/55",
        "px-4",
        "py-3",
      ]),
    );
    expect(classes).not.toContain("border-b");
    expect(classes).not.toContain("p-4");
  });

  it("keeps the visible label and the select's accessible name", () => {
    const onSelect = vi.fn();
    renderPicker(onSelect);

    expect(screen.getByText("项目")).toBeTruthy();
    const select = screen.getByLabelText("MCP 设置项目") as HTMLSelectElement;
    expect(select.tagName).toBe("SELECT");
    expect(select.value).toBe("/a");
    expect(select.querySelectorAll("option")).toHaveLength(2);

    fireEvent.change(select, { target: { value: "/b" } });
    expect(onSelect).toHaveBeenCalledWith("/b");
  });

  it("dresses the select with the shared select token plus a mono face", () => {
    const { container } = renderPicker();
    const select = container.querySelector("select") as HTMLSelectElement;
    const classes = select.className.split(/\s+/);

    // 共享 token 自带 `w-full`，故尺寸由外层 `min-w-0 flex-1` 决定，行内不再叠
    // `flex-1`（两个同属性工具类只会看生成顺序，谁赢不可控）。
    expect(classes).toEqual(
      expect.arrayContaining([
        "w-full",
        "rounded-lg",
        "border",
        "border-line",
        "bg-surface",
        "px-3",
        "py-1.5",
      ]),
    );
    expect(classes).toContain("font-mono");
    // 与共享 token 的 `text-sm` 冲突的字号类不许出现：同属性工具类不能靠生成顺序定胜负。
    expect(classes).not.toContain("text-xs");
    expect(classes).not.toContain("flex-1");
  });

  it("renders nothing when there is no project to pick", () => {
    const { container } = render(
      <SettingsProjectPicker
        options={[]}
        selected=""
        onSelect={vi.fn()}
        ariaLabel="MCP 设置项目"
      />,
    );
    expect(container.innerHTML).toBe("");
  });
});
