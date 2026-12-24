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

  it("renders the Live Stage toggle reflecting the current value", () => {
    render(
      <SettingsFeaturesTab
        liveStageEnabled={false}
        onToggleLiveStage={() => {}}
      />,
    );
    const box = screen.getByRole("checkbox", {
      name: "实时演播台开关",
    }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    expect(screen.getByText("实时演播台")).toBeTruthy();
    expect(
      screen.getByText(
        "开启后在右侧详情栏提供本地 dev server 热重载预览、多文件变更节点记录与历史快照倒带回放。默认关闭。",
      ),
    ).toBeTruthy();
  });

  it("shows the Live Stage toggle as checked when the preference is on", () => {
    render(<SettingsFeaturesTab liveStageEnabled onToggleLiveStage={() => {}} />);
    expect(
      (screen.getByRole("checkbox", { name: "实时演播台开关" }) as HTMLInputElement)
        .checked,
    ).toBe(true);
  });

  it("reports the requested next Live Stage value on change", () => {
    const onToggle = vi.fn();
    render(
      <SettingsFeaturesTab
        liveStageEnabled={false}
        onToggleLiveStage={onToggle}
      />,
    );
    fireEvent.click(screen.getByRole("checkbox", { name: "实时演播台开关" }));
    expect(onToggle).toHaveBeenCalledWith(true);

    cleanup();
    const onToggleBack = vi.fn();
    render(
      <SettingsFeaturesTab
        liveStageEnabled
        onToggleLiveStage={onToggleBack}
      />,
    );
    fireEvent.click(screen.getByRole("checkbox", { name: "实时演播台开关" }));
    expect(onToggleBack).toHaveBeenCalledWith(false);
  });

  it("renders the Live Stage toggle in English", () => {
    render(
      <I18nProvider language="en">
        <SettingsFeaturesTab
          liveStageEnabled={false}
          onToggleLiveStage={() => {}}
        />
      </I18nProvider>,
    );
    expect(
      screen.getByRole("checkbox", { name: "Live Stage toggle" }),
    ).toBeTruthy();
    expect(screen.getByText("Live Stage")).toBeTruthy();
    expect(
      screen.getByText(
        "Adds a Live Stage tab in the right detail panel with local dev server hot-reload preview, file change step recording, and snapshot time-travel replay. Off by default.",
      ),
    ).toBeTruthy();
  });

  it("does not render the Live Stage toggle when either prop is omitted", () => {
    const { rerender } = render(
      <SettingsFeaturesTab liveStageEnabled />,
    );
    expect(screen.queryByRole("checkbox", { name: "实时演播台开关" })).toBeNull();
    expect(screen.queryByText("实时演播台")).toBeNull();

    rerender(
      <SettingsFeaturesTab onToggleLiveStage={() => {}} />,
    );
    expect(screen.queryByRole("checkbox", { name: "实时演播台开关" })).toBeNull();
    expect(screen.queryByText("实时演播台")).toBeNull();
  });

  it("renders the CES Demo Mode toggle reflecting the current value", () => {
    render(
      <SettingsFeaturesTab
        cesDemoEnabled={false}
        onToggleCesDemo={() => {}}
      />,
    );
    const box = screen.getByRole("checkbox", {
      name: "CES Demo 模式开关",
    }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    expect(screen.getByText("CES Demo 模式")).toBeTruthy();
    expect(
      screen.getByText(
        "为 CES 现场演示启用专用限制与约束：开启后在单并发板卡下首轮会话自动重命名将推迟到主回复结束后执行，且历史图片数量上限自动设为 1（不改写运行参数，关闭后恢复原设置）。默认关闭。",
      ),
    ).toBeTruthy();
    expect(screen.getByText(/历史图片数量上限自动设为 1/)).toBeTruthy();
  });

  it("reports the requested next CES Demo Mode value on change", () => {
    const onToggle = vi.fn();
    render(
      <SettingsFeaturesTab
        cesDemoEnabled={false}
        onToggleCesDemo={onToggle}
      />,
    );
    fireEvent.click(screen.getByRole("checkbox", { name: "CES Demo 模式开关" }));
    expect(onToggle).toHaveBeenCalledWith(true);
  });

  it("does not render the CES Demo Mode toggle when either prop is omitted", () => {
    const { rerender } = render(<SettingsFeaturesTab cesDemoEnabled />);
    expect(screen.queryByRole("checkbox", { name: "CES Demo 模式开关" })).toBeNull();
    expect(screen.queryByText("CES Demo 模式")).toBeNull();

    rerender(<SettingsFeaturesTab onToggleCesDemo={() => {}} />);
    expect(screen.queryByRole("checkbox", { name: "CES Demo 模式开关" })).toBeNull();
    expect(screen.queryByText("CES Demo 模式")).toBeNull();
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
        liveStageEnabled
        onToggleLiveStage={() => {}}
        cesDemoEnabled
        onToggleCesDemo={() => {}}
      />,
    );
    // 即使宿主误传了开关状态，手机端也不显示灵动岛：它是桌面浮窗。
    expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
    expect(
      screen.queryByRole("checkbox", { name: "推理速度可视化开关" }),
    ).toBeNull();
    expect(screen.queryByRole("checkbox", { name: "实时演播台开关" })).toBeNull();
    expect(screen.queryByRole("checkbox", { name: "CES Demo 模式开关" })).toBeNull();
    expect(screen.queryByText("实时演播台")).toBeNull();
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
          liveStageEnabled
          onToggleLiveStage={() => {}}
        />
      </I18nProvider>,
    );
    expect(
      screen.queryByRole("checkbox", { name: "Dynamic Island toggle" }),
    ).toBeNull();
    expect(
      screen.queryByRole("checkbox", { name: "Inference speed telemetry toggle" }),
    ).toBeNull();
    expect(
      screen.queryByRole("checkbox", { name: "Live Stage toggle" }),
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
          liveStageEnabled={false}
          onToggleLiveStage={() => {}}
        />,
      );
      expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
      expect(screen.queryByText("灵动岛")).toBeNull();
      expect(
        screen.getByRole("checkbox", { name: "推理速度可视化开关" }),
      ).toBeTruthy();
      expect(
        screen.getByRole("checkbox", { name: "实时演播台开关" }),
      ).toBeTruthy();
    } finally {
      spy.mockRestore();
    }
  });
});
