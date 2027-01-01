/** @vitest-environment jsdom */
import type { ReactElement } from "react";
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
  it("renders each feature toggle reflecting the current value, with its label and description", () => {
    const cases: Array<{
      name: string;
      label: string;
      title: string;
      description: string;
      element: ReactElement;
    }> = [
      {
        name: "dynamic island",
        label: "灵动岛开关",
        title: "灵动岛",
        description:
          "开启后在屏幕顶部显示常驻浮窗，实时展示进行中、待确认与已完成的任务。默认关闭。",
        element: (
          <SettingsFeaturesTab
            isMobile={false}
            dynamicIslandEnabled={false}
            onToggleDynamicIsland={() => {}}
          />
        ),
      },
      {
        name: "inference telemetry",
        label: "推理速度可视化开关",
        title: "推理速度可视化",
        description:
          "开启后实时采集 TTFT 与解码速率，在状态栏与右侧详情栏显示 tok/s 遥测仪。默认关闭。",
        element: (
          <SettingsFeaturesTab
            inferenceTelemetryEnabled={false}
            onToggleInferenceTelemetry={() => {}}
          />
        ),
      },
      {
        name: "Live Stage",
        label: "实时演播台开关",
        title: "实时演播台",
        description:
          "开启后在右侧详情栏提供本地 dev server 热重载预览、多文件变更节点记录与历史快照倒带回放。默认关闭。",
        element: (
          <SettingsFeaturesTab liveStageEnabled={false} onToggleLiveStage={() => {}} />
        ),
      },
      {
        name: "CES Demo Mode",
        label: "CES Demo 模式开关",
        title: "CES Demo 模式",
        description:
          "为 CES 现场演示启用专用限制与约束：开启后在单并发板卡下首轮会话自动重命名将推迟到主回复结束后执行，且历史图片数量上限自动设为 1（不改写运行参数，关闭后恢复原设置）。默认关闭。",
        element: (
          <SettingsFeaturesTab cesDemoEnabled={false} onToggleCesDemo={() => {}} />
        ),
      },
    ];

    for (const { name, label, title, description, element } of cases) {
      cleanup();
      render(element);
      const box = screen.getByRole("checkbox", { name: label }) as HTMLInputElement;
      expect(box.checked, name).toBe(false);
      expect(screen.getByText(title), name).toBeTruthy();
      expect(screen.getByText(description), name).toBeTruthy();
    }
    // CES Demo Mode 的描述里额外强调历史图片数量上限。
    cleanup();
    render(
      <SettingsFeaturesTab cesDemoEnabled={false} onToggleCesDemo={() => {}} />,
    );
    expect(screen.getByText(/历史图片数量上限自动设为 1/)).toBeTruthy();
  });

  it.each([
    {
      name: "dynamic island",
      label: "灵动岛开关",
      renderOn: () => (
        <SettingsFeaturesTab dynamicIslandEnabled onToggleDynamicIsland={() => {}} />
      ),
    },
    {
      name: "inference telemetry",
      label: "推理速度可视化开关",
      renderOn: () => (
        <SettingsFeaturesTab
          inferenceTelemetryEnabled
          onToggleInferenceTelemetry={() => {}}
        />
      ),
    },
    {
      name: "Live Stage",
      label: "实时演播台开关",
      renderOn: () => (
        <SettingsFeaturesTab liveStageEnabled onToggleLiveStage={() => {}} />
      ),
    },
  ])("shows the $name toggle as checked when the preference is on", ({ label, renderOn }) => {
    render(renderOn());
    expect(
      (screen.getByRole("checkbox", { name: label }) as HTMLInputElement).checked,
    ).toBe(true);
  });

  it("reports the requested next value on change for every feature toggle", () => {
    const cases: Array<{
      name: string;
      label: string;
      element: (onToggle: (next: boolean) => void) => ReactElement;
      expected: boolean;
    }> = [
      {
        name: "dynamic island",
        label: "灵动岛开关",
        element: (onToggle) => (
          <SettingsFeaturesTab
            dynamicIslandEnabled={false}
            onToggleDynamicIsland={onToggle}
          />
        ),
        expected: true,
      },
      {
        name: "inference telemetry",
        label: "推理速度可视化开关",
        element: (onToggle) => (
          <SettingsFeaturesTab
            inferenceTelemetryEnabled={false}
            onToggleInferenceTelemetry={onToggle}
          />
        ),
        expected: true,
      },
      {
        name: "Live Stage (off -> on)",
        label: "实时演播台开关",
        element: (onToggle) => (
          <SettingsFeaturesTab
            liveStageEnabled={false}
            onToggleLiveStage={onToggle}
          />
        ),
        expected: true,
      },
      {
        name: "CES Demo Mode",
        label: "CES Demo 模式开关",
        element: (onToggle) => (
          <SettingsFeaturesTab
            cesDemoEnabled={false}
            onToggleCesDemo={onToggle}
          />
        ),
        expected: true,
      },
    ];

    for (const { name, label, element, expected } of cases) {
      cleanup();
      const onToggle = vi.fn();
      render(element(onToggle));
      fireEvent.click(screen.getByRole("checkbox", { name: label }));
      expect(onToggle, name).toHaveBeenCalledWith(expected);
    }

    // Live Stage 的开启态取消勾选时也回报 false。
    cleanup();
    const onToggleBack = vi.fn();
    render(
      <SettingsFeaturesTab liveStageEnabled onToggleLiveStage={onToggleBack} />,
    );
    fireEvent.click(screen.getByRole("checkbox", { name: "实时演播台开关" }));
    expect(onToggleBack).toHaveBeenCalledWith(false);
  });

  it("renders nothing but the shell when the host cannot toggle it", () => {
    // 缺省（undefined）表示宿主没提供该能力：宁可整项不渲染，也不给一个拨不动的
    // 复选框——那会让人以为开关坏了。
    render(<SettingsFeaturesTab />);
    expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
    expect(screen.queryByText("灵动岛")).toBeNull();
    expect(screen.queryByRole("checkbox", { name: "推理速度可视化开关" })).toBeNull();
  });

  it("does not render a toggle when the host omits its props", () => {
    const cases: Array<{
      name: string;
      label: string;
      title: string;
      renderWith: () => ReactElement;
    }> = [
      {
        name: "inference telemetry",
        label: "推理速度可视化开关",
        title: "推理速度可视化",
        renderWith: () => (
          <SettingsFeaturesTab
            dynamicIslandEnabled={false}
            onToggleDynamicIsland={() => {}}
          />
        ),
      },
      {
        name: "Live Stage",
        label: "实时演播台开关",
        title: "实时演播台",
        renderWith: () => <SettingsFeaturesTab liveStageEnabled />,
      },
      {
        name: "CES Demo Mode",
        label: "CES Demo 模式开关",
        title: "CES Demo 模式",
        renderWith: () => <SettingsFeaturesTab cesDemoEnabled />,
      },
    ];

    for (const { name, label, title, renderWith } of cases) {
      cleanup();
      render(renderWith());
      expect(screen.queryByRole("checkbox", { name: label }), name).toBeNull();
      expect(screen.queryByText(title), name).toBeNull();
    }

    // 只有回调、缺状态开关（有 onToggle、无状态 prop）同样不渲染。
    cleanup();
    const { rerender } = render(<SettingsFeaturesTab liveStageEnabled />);
    rerender(<SettingsFeaturesTab onToggleLiveStage={() => {}} />);
    expect(screen.queryByRole("checkbox", { name: "实时演播台开关" })).toBeNull();
    expect(screen.queryByText("实时演播台")).toBeNull();

    cleanup();
    const ces = render(<SettingsFeaturesTab cesDemoEnabled />);
    ces.rerender(<SettingsFeaturesTab onToggleCesDemo={() => {}} />);
    expect(screen.queryByRole("checkbox", { name: "CES Demo 模式开关" })).toBeNull();
    expect(screen.queryByText("CES Demo 模式")).toBeNull();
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
        "Collects real-time TTFT and decode speed, showing a tok/s gauge in the status bar and right detail panel. Off by default.",
      ),
    ).toBeTruthy();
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

  it("keeps all four feature checkboxes independently clickable without outer label wrapping", () => {
    const onToggleIsland = vi.fn();
    const onToggleInference = vi.fn();
    const onToggleLiveStage = vi.fn();
    const onToggleCesDemo = vi.fn();

    const { container } = render(
      <SettingsFeaturesTab
        dynamicIslandEnabled={false}
        onToggleDynamicIsland={onToggleIsland}
        inferenceTelemetryEnabled={false}
        onToggleInferenceTelemetry={onToggleInference}
        liveStageEnabled={false}
        onToggleLiveStage={onToggleLiveStage}
        cesDemoEnabled={false}
        onToggleCesDemo={onToggleCesDemo}
      />,
    );

    const rows: Array<{
      title: string;
      ariaLabel: string;
      onToggle: ReturnType<typeof vi.fn>;
    }> = [
      { title: "灵动岛", ariaLabel: "灵动岛开关", onToggle: onToggleIsland },
      {
        title: "推理速度可视化",
        ariaLabel: "推理速度可视化开关",
        onToggle: onToggleInference,
      },
      { title: "实时演播台", ariaLabel: "实时演播台开关", onToggle: onToggleLiveStage },
      { title: "CES Demo 模式", ariaLabel: "CES Demo 模式开关", onToggle: onToggleCesDemo },
    ];

    const visualBoxes = container.querySelectorAll(".ui-checkbox-box");
    expect(visualBoxes.length).toBe(4);
    visualBoxes.forEach((box) => {
      expect(box.classList.contains("pointer-events-none")).toBe(true);
    });

    for (const { title, ariaLabel, onToggle } of rows) {
      const input = screen.getByRole("checkbox", { name: ariaLabel });
      // 未被外层 <label> 包裹，但原生 input 自身铺满热区而非 sr-only
      expect(input.closest("label")).toBeNull();
      expect(input.classList.contains("sr-only")).toBe(false);
      expect(input.classList.contains("size-full")).toBe(true);

      // 直接点击 checkbox 控件触发一次
      fireEvent.click(input);
      expect(onToggle).toHaveBeenCalledTimes(1);
      expect(onToggle).toHaveBeenCalledWith(true);

      // 点击左侧 <label htmlFor> 同样触发一次
      onToggle.mockClear();
      fireEvent.click(screen.getByText(title));
      expect(onToggle).toHaveBeenCalledTimes(1);
      expect(onToggle).toHaveBeenCalledWith(true);
    }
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
