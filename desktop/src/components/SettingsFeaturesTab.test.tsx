/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SettingsFeaturesTab } from "./SettingsFeaturesTab";

afterEach(cleanup);

describe("SettingsFeaturesTab (desktop)", () => {
  it("renders the island toggle reflecting the current value", () => {
    render(
      <SettingsFeaturesTab
        isMobile={false}
        dynamicIslandEnabled={false}
        onToggleDynamicIsland={() => {}}
      />,
    );
    const box = screen.getByRole("checkbox", { name: "灵动岛开关" }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    expect(screen.getByText("灵动岛")).toBeTruthy();
    expect(
      screen.getByText(
        "开启后在屏幕顶部显示常驻浮窗，实时展示进行中、待确认与已完成的任务。默认关闭。",
      ),
    ).toBeTruthy();
  });

  it("shows the toggle as checked when the preference is on", () => {
    render(
      <SettingsFeaturesTab dynamicIslandEnabled onToggleDynamicIsland={() => {}} />,
    );
    expect(
      (screen.getByRole("checkbox", { name: "灵动岛开关" }) as HTMLInputElement).checked,
    ).toBe(true);
  });

  it("reports the requested next value on change", () => {
    const onToggle = vi.fn();
    render(
      <SettingsFeaturesTab
        dynamicIslandEnabled={false}
        onToggleDynamicIsland={onToggle}
      />,
    );
    fireEvent.click(screen.getByRole("checkbox", { name: "灵动岛开关" }));
    expect(onToggle).toHaveBeenCalledWith(true);
  });

  it("renders nothing but the shell when the host cannot toggle it", () => {
    // 缺省（undefined）表示宿主没提供该能力：宁可整项不渲染，也不给一个拨不动的
    // 复选框——那会让人以为开关坏了。
    render(<SettingsFeaturesTab />);
    expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
    expect(screen.queryByText("灵动岛")).toBeNull();
  });
});

describe("SettingsFeaturesTab (mobile)", () => {
  it("hides the island toggle and shows an empty state instead", () => {
    render(
      <SettingsFeaturesTab
        isMobile
        dynamicIslandEnabled
        onToggleDynamicIsland={() => {}}
      />,
    );
    // 即使宿主误传了开关状态，手机端也不显示灵动岛：它是桌面浮窗。
    expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
    expect(screen.getByText("当前没有适用于手机端的特色功能。")).toBeTruthy();
  });
});

describe("SettingsFeaturesTab (Windows)", () => {
  it("hides the island toggle on Windows (island is a macOS floating window)", () => {
    const spy = vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
    );
    try {
      render(
        <SettingsFeaturesTab
          dynamicIslandEnabled
          onToggleDynamicIsland={() => {}}
        />,
      );
      expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
      expect(screen.queryByText("灵动岛")).toBeNull();
    } finally {
      spy.mockRestore();
    }
  });
});
