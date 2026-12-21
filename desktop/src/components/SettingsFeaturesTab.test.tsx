/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SettingsFeaturesTab } from "./SettingsFeaturesTab";
import { I18nProvider, setActiveLocale } from "../lib/i18n";

afterEach(() => {
  cleanup();
  // Provider 渲染期会写模块级 locale，跨用例不清会让后续中文断言随机翻英文。
  setActiveLocale("zh-CN");
});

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
    expect(screen.queryByRole("checkbox", { name: "推理速度可视化开关" })).toBeNull();
  });

  it("renders the inference telemetry toggle reflecting the current value", () => {
    render(
      <SettingsFeaturesTab
        inferenceTelemetryEnabled={false}
        onToggleInferenceTelemetry={() => {}}
      />,
    );
    const box = screen.getByRole("checkbox", {
      name: "推理速度可视化开关",
    }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    expect(screen.getByText("推理速度可视化")).toBeTruthy();
    expect(
      screen.getByText(
        "开启后实时采集 TTFT 与解码速率，在状态栏与右侧详情栏显示 tok/s 遥测仪与演示模式。默认关闭。",
      ),
    ).toBeTruthy();
  });

  it("shows the inference telemetry toggle as checked when the preference is on", () => {
    render(
      <SettingsFeaturesTab
        inferenceTelemetryEnabled
        onToggleInferenceTelemetry={() => {}}
      />,
    );
    expect(
      (screen.getByRole("checkbox", { name: "推理速度可视化开关" }) as HTMLInputElement)
        .checked,
    ).toBe(true);
  });

  it("reports the requested next inference telemetry value on change", () => {
    const onToggleTelemetry = vi.fn();
    render(
      <SettingsFeaturesTab
        inferenceTelemetryEnabled={false}
        onToggleInferenceTelemetry={onToggleTelemetry}
      />,
    );
    fireEvent.click(
      screen.getByRole("checkbox", { name: "推理速度可视化开关" }),
    );
    expect(onToggleTelemetry).toHaveBeenCalledWith(true);
  });

  it("does not render the inference telemetry toggle when the host omits its props", () => {
    render(
      <SettingsFeaturesTab
        dynamicIslandEnabled={false}
        onToggleDynamicIsland={() => {}}
      />,
    );
    expect(
      screen.queryByRole("checkbox", { name: "推理速度可视化开关" }),
    ).toBeNull();
    expect(screen.queryByText("推理速度可视化")).toBeNull();
  });

  it("renders the inference telemetry toggle in English", () => {
    render(
      <I18nProvider language="en">
        <SettingsFeaturesTab
          inferenceTelemetryEnabled={false}
          onToggleInferenceTelemetry={() => {}}
        />
      </I18nProvider>,
    );
    expect(
      screen.getByRole("checkbox", { name: "Inference speed telemetry toggle" }),
    ).toBeTruthy();
    expect(screen.getByText("Inference speed telemetry")).toBeTruthy();
    expect(
      screen.getByText(
        "Collects real-time TTFT and decode speed, showing a tok/s gauge and demo mode in the status bar and right detail panel. Off by default.",
      ),
    ).toBeTruthy();
  });
});

describe("SettingsFeaturesTab (mobile)", () => {
  it("hides the island toggle and shows an empty state instead", () => {
    render(
      <SettingsFeaturesTab
        isMobile
        dynamicIslandEnabled
        onToggleDynamicIsland={() => {}}
        inferenceTelemetryEnabled
        onToggleInferenceTelemetry={() => {}}
      />,
    );
    // 即使宿主误传了开关状态，手机端也不显示灵动岛：它是桌面浮窗。
    expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
    expect(
      screen.queryByRole("checkbox", { name: "推理速度可视化开关" }),
    ).toBeNull();
    expect(screen.getByText("当前没有适用于手机端的特色功能。")).toBeTruthy();
  });

  it("hides both toggles and shows the English empty state on mobile", () => {
    render(
      <I18nProvider language="en">
        <SettingsFeaturesTab
          isMobile
          dynamicIslandEnabled
          onToggleDynamicIsland={() => {}}
          inferenceTelemetryEnabled
          onToggleInferenceTelemetry={() => {}}
        />
      </I18nProvider>,
    );
    expect(
      screen.queryByRole("checkbox", { name: "Dynamic Island toggle" }),
    ).toBeNull();
    expect(
      screen.queryByRole("checkbox", { name: "Inference speed telemetry toggle" }),
    ).toBeNull();
    expect(screen.getByText("No feature is available on phones yet.")).toBeTruthy();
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
          inferenceTelemetryEnabled={false}
          onToggleInferenceTelemetry={() => {}}
        />,
      );
      expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
      expect(screen.queryByText("灵动岛")).toBeNull();
      expect(
        screen.getByRole("checkbox", { name: "推理速度可视化开关" }),
      ).toBeTruthy();
    } finally {
      spy.mockRestore();
    }
  });
});
