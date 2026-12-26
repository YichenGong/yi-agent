/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { SettingsDialog } from "./SettingsDialog";
import { I18nProvider, setActiveLocale } from "../lib/i18n";
import {
  AppServicesProvider,
  useAppServices,
  type AppServices,
} from "../contexts/AppServicesContext";
import { useState } from "react";
import { ClientRegistry } from "../lib/clientRegistry";
import type { RpcClient } from "../lib/rpc";
import { SubagentRailStore } from "../lib/subagents";
import { ThreadStore } from "../lib/threadStore";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

/**
 * 只满足 `AppServices` 类型、行为无意义的替身。
 *
 * 本组用例只验证「Context 提供的能力接缝能否被面板取到」，与其它接缝真正做什么
 * 无关；`kanbanSettingsCall` 由调用方覆盖成可断言的 spy。
 */
function makeServices(overrides: Partial<AppServices> = {}): AppServices {
  return {
    store: new ThreadStore(),
    railStore: new SubagentRailStore(),
    registry: new ClientRegistry<RpcClient>(),
    rpc: () => null,
    localRpc: () => null,
    remoteCall: async () => ({}),
    hostInvoke: async () => {
      throw new Error("hostInvoke stub: not exercised in this test");
    },
    modelCall: async () => ({}),
    skillsCall: async () => ({}),
    mcpCall: async () => ({}),
    websearchCall: async () => ({}),
    runtimeSettingsCall: async () => ({}),
    runtimeSettingsSubscribe: () => () => {},
    kanbanSettingsCall: async () => ({}),
    flagsCall: async () => ({}),
    imageCall: async () => ({}),
    loadFullToolItem: async () => {},
    ...overrides,
  };
}

beforeEach(() => {
  // 绝大多数用例断言的是 Tauri 桌面宿主下的设置页（含「远程访问」Tab）。
  stubTauriHost();
});

afterEach(() => {
  cleanup();
  restoreTauriHost();
  // Provider 渲染期会写模块级 locale，跨用例不清会让后续中文断言随机翻英文。
  setActiveLocale("zh-CN");
  document.documentElement.lang = "";
});

describe("SettingsDialog", () => {
  it("renders nothing while closed", () => {
    render(
      <SettingsDialog open={false} theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows the 通用 tab with all three theme choices", () => {
    render(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByRole("tab", { name: "通用" })).toBeTruthy();
    // 三档都要在：少了「跟随系统」，自动档就无处可选。
    expect(screen.getByRole("button", { name: "跟随系统" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "深色" }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByRole("button", { name: "浅色" }).getAttribute("aria-pressed")).toBe("false");
    expect(
      screen.getByRole("button", { name: "跟随系统" }).getAttribute("aria-pressed"),
    ).toBe("false");
  });

  it("shows follow-system as pressed when the preference is auto", () => {
    render(
      <SettingsDialog open theme="auto" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(
      screen.getByRole("button", { name: "跟随系统" }).getAttribute("aria-pressed"),
    ).toBe("true");
    expect(screen.getByRole("button", { name: "深色" }).getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByRole("button", { name: "浅色" }).getAttribute("aria-pressed")).toBe("false");
  });

  it("renders the 网页搜索 tab and reads config through the injected seam", async () => {
    const call = vi.fn(async (m: string) =>
      m === "websearch/get"
        ? {
            enabled: true,
            active_engine: "bocha",
            path: "/p/websearch.json",
            engines: {
              bocha: {
                api_key_masked: "••••1234",
                has_key: true,
                base_url: "https://api.bocha.cn/v1",
                count: 25,
                freshness: "noLimit",
              },
            },
          }
        : { ok: true },
    );
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        websearchCall={call}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "网页搜索" }));
    expect(await screen.findByLabelText("API Key")).toBeTruthy();
    expect(call).toHaveBeenCalledWith("websearch/get", {});
  });

  it("reports the chosen theme", () => {
    const onThemeChange = vi.fn();
    render(
      <SettingsDialog open theme="dark" onThemeChange={onThemeChange} onClose={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "浅色" }));
    expect(onThemeChange).toHaveBeenCalledWith("light");
  });

  it("closes on Escape and on the backdrop", () => {
    const onClose = vi.fn();
    const { container } = render(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={onClose} />,
    );
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
    const backdrop = container.querySelector("[data-settings-backdrop]");
    expect(backdrop).toBeTruthy();
    fireEvent.click(backdrop!);
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("closes from the explicit close button", () => {
    const onClose = vi.fn();
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={onClose} />);
    fireEvent.click(screen.getByRole("button", { name: "关闭设置" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("starts on the 通用 tab", () => {
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    expect(screen.getByRole("tab", { name: "通用" }).getAttribute("aria-selected")).toBe("true");
    expect(screen.getByRole("tab", { name: "远程访问" }).getAttribute("aria-selected")).toBe("false");
  });

  it("switches to the 远程访问 tab and shows its panel", () => {
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);

    const tab = screen.getByRole("tab", { name: "远程访问" });
    fireEvent.click(tab);

    expect(tab.getAttribute("aria-selected")).toBe("true");
    expect(screen.getByRole("button", { name: "生成配对码" })).toBeTruthy();
    expect(screen.getByLabelText("中继地址")).toBeTruthy();
    // 面板互斥：离开「通用」后它的主题按钮不再渲染。
    expect(screen.queryByRole("button", { name: "深色" })).toBeNull();
  });

  it("shows a 模型 tab backed by the injected modelCall", async () => {
    const modelCall = async (method: string) =>
      method === "model/list" ? { models: [], default_model: null, subagent_model: null } : { ok: true };
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        modelCall={modelCall}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "模型" }));
    expect(await screen.findByText("还没有配置任何模型")).toBeTruthy();
  });

  it("shows a 技能 tab backed by the injected skillsCall", async () => {
    const skillsCall = async (method: string) =>
      method === "skill/list"
        ? {
            groups: [{ scope: "user", skills: [{ name: "user-skill", description: "用户级。", path: "/u/SKILL.md" }] }],
            roots: { project: "/p", user: "/u", system: "/s" },
          }
        : { body: "" };
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        skillsCall={skillsCall}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "技能" }));
    expect(await screen.findByText("user-skill")).toBeTruthy();
  });

  it("shows a MCP tab backed by the injected mcpCall", async () => {
    const mcpCall = async () => ({
      configured: true,
      path: "/p/.yi-agent/mcp.json",
      enabled: true,
      servers: [{ name: "horizon-websearch", kind: "http", url: "https://x/mcp", tools: null }],
    });
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        mcpCall={mcpCall}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "MCP" }));
    expect(await screen.findByText("horizon-websearch")).toBeTruthy();
  });

  it("shows the 标签 tab and forwards a name edit", async () => {
    const saveTagName = vi.fn();
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        saveTagName={saveTagName}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "标签" }));
    const input = document.querySelector<HTMLInputElement>('[data-tag-name-input="red"]')!;
    fireEvent.change(input, { target: { value: "紧急" } });
    fireEvent.blur(input);
    expect(saveTagName).toHaveBeenCalledWith("red", "紧急");
  });

  it("lists all nine categories on the desktop", () => {
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    const names = screen.getAllByRole("tab").map((t) => t.textContent);
    // 「特色功能」紧跟在「通用」之后、「运行参数」之前。
    expect(names).toEqual([
      "通用",
      "特色功能",
      "运行参数",
      "远程访问",
      "模型",
      "技能",
      "MCP",
      "网页搜索",
      "标签",
    ]);
  });

  it("keeps 特色功能 visible and right after 通用 in a release build", () => {
    // 灵动岛已从 dev-only 实验开关毕业为正式功能：release 版同样要能进这一页。
    const call = vi.fn().mockResolvedValue({ flags: [] });
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        buildKind="release"
        flagsCall={call}
      />,
    );
    const names = screen.getAllByRole("tab").map((t) => t.textContent);
    const features = names.indexOf("特色功能");
    expect(features).toBeGreaterThanOrEqual(0);
    expect(names.indexOf("通用")).toBeLessThan(features);
    expect(features).toBeLessThan(names.indexOf("运行参数"));
    // 实验功能仍然只在 dev 出现。
    expect(screen.queryByRole("tab", { name: "实验功能" })).toBeNull();
  });

  it("hides the flags tab in a stable build", () => {
    const call = vi.fn().mockResolvedValue({ flags: [] });
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        buildKind="release"
        flagsCall={call}
      />,
    );
    expect(screen.queryByRole("tab", { name: "实验功能" })).toBeNull();
    // 稳定版里连请求都不该发：面板根本没挂载。
    expect(call).not.toHaveBeenCalled();
  });

  it("shows the flags tab and lists flags in a dev build", async () => {
    const call = vi.fn().mockResolvedValue({
      flags: [
        {
          name: "a_flag",
          summary: "实验 A",
          enabled: false,
          expires_on: "2026-12-31",
          source: "default",
        },
      ],
    });
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        buildKind="dev"
        flagsCall={call}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "实验功能" }));
    expect(await screen.findByText("a_flag")).toBeTruthy();
    expect(call).toHaveBeenCalledWith("flags/list");
  });

  it("passes appVersion and buildKind down to the general tab", () => {
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        appVersion="0.1.26"
        buildKind="dev"
      />,
    );
    const about = document.querySelector<HTMLElement>('[data-settings-section="about"]');
    expect(about).not.toBeNull();
    expect(within(about!).getByText("v0.1.26")).toBeTruthy();
    expect(within(about!).getByText("dev")).toBeTruthy();
  });
});

describe("SettingsDialog focus management & tab wiring", () => {
  it("moves focus into the dialog on open", () => {
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    const dialog = screen.getByRole("dialog");
    expect(dialog.contains(document.activeElement)).toBe(true);
  });

  it("restores focus to the previously focused element on close", () => {
    const trigger = document.createElement("button");
    trigger.textContent = "打开设置";
    document.body.appendChild(trigger);
    // 打开前的焦点落在触发按钮上——关闭后必须还给它。
    trigger.focus();
    expect(document.activeElement).toBe(trigger);

    const { rerender } = render(
      <SettingsDialog open={false} theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    rerender(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    expect(screen.getByRole("dialog").contains(document.activeElement)).toBe(true);

    rerender(
      <SettingsDialog open={false} theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(document.activeElement).toBe(trigger);

    trigger.remove();
  });

  it("wires each tab to its panel with aria-controls / role=tabpanel / aria-labelledby", () => {
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);

    const generalTab = screen.getByRole("tab", { name: "通用" });
    const panel = screen.getByRole("tabpanel");
    const panelId = panel.getAttribute("id");
    expect(panelId).toBeTruthy();
    expect(generalTab.getAttribute("aria-controls")).toBe(panelId);
    expect(panel.getAttribute("aria-labelledby")).toBe(generalTab.getAttribute("id"));

    // 选中「远程访问」后接线跟着走，且同一时刻只有一个面板。
    fireEvent.click(screen.getByRole("tab", { name: "远程访问" }));
    const remoteTab = screen.getByRole("tab", { name: "远程访问" });
    const remotePanel = screen.getByRole("tabpanel");
    expect(remoteTab.getAttribute("aria-controls")).toBe(remotePanel.getAttribute("id"));
    expect(remotePanel.getAttribute("aria-labelledby")).toBe(remoteTab.getAttribute("id"));
    expect(screen.getAllByRole("tabpanel")).toHaveLength(1);
  });

  it("moves selection with ArrowRight and keeps roving tabIndex", () => {
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    const generalTab = screen.getByRole("tab", { name: "通用" });
    // 「特色功能」紧跟在「通用」之后，故 ArrowRight 落在这里。
    const remoteTab = screen.getByRole("tab", { name: "特色功能" });
    // tablist 只占一个 Tab 停靠点：选中的是 0，其余是 -1。
    expect(generalTab.getAttribute("tabindex")).toBe("0");
    expect(remoteTab.getAttribute("tabindex")).toBe("-1");

    fireEvent.keyDown(generalTab, { key: "ArrowRight" });
    expect(remoteTab.getAttribute("aria-selected")).toBe("true");
    expect(remoteTab.getAttribute("tabindex")).toBe("0");
    expect(generalTab.getAttribute("tabindex")).toBe("-1");
    // 焦点跟着选区走，键盘用户才看得到。
    expect(document.activeElement).toBe(remoteTab);
  });
});

describe("SettingsDialog wires phone layout down to the models tab", () => {
  it("passes isMobile to the models panel, so it renders cards not a table", async () => {
    // 接线缺口：`SettingsModelsTab` 有了 `isMobile`，但如果 `SettingsDialog` 不把它
    // 传下去，模型 Tab 在手机上仍会渲染那张固有 463px 的表格、继续横向溢出。这条
    // 用例穿过真实接线（Dialog → Tab），比只测子组件更能挡住这类断线。
    const modelCall = async (method: string) =>
      method === "model/list"
        ? {
            models: [
              { name: "A", provider: "anthropic", api_url: "u", model: "m", has_key: true, api_key_masked: "••••1234" },
            ],
            default_model: null,
            subagent_model: null,
            effective: null,
          }
        : { ok: true };
    const { container } = render(
      <SettingsDialog
        open
        isMobile
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        modelCall={modelCall}
      />,
    );
    // 手机端没有 tablist，改从分类列表进入「模型」。
    fireEvent.click(
      document.querySelector('[data-settings-category="models"]') as HTMLElement,
    );
    await screen.findByText("m");
    expect(container.querySelector("[data-model-card]")).toBeTruthy();
    expect(container.querySelector("table")).toBeNull();
  });
});

// 手机端把设置从「居中弹窗 + 左侧竖栏」改成「全屏页 + 顶部横条」：导航方向随之由
// 竖变横，`aria-orientation` 必须跟着翻——这是语义，CSS 表达不了。挂点类是外观
// 覆写（index.css 里 `[data-mobile="true"] .settings-*`）的抓手，两个平台都渲染，
// 桌面无样式命中。
describe("SettingsDialog phone layout hooks", () => {
/** 手机上按分类 id 取那一行（文本里含 `›` 装饰，故不按文本查）。 */
  const categoryRow = (id: string) =>
    document.querySelector(`[data-settings-category="${id}"]`) as HTMLElement;

  it("renders a category list, not a tablist, on the phone", () => {
    // 手机上分类很多，等宽横条放不下（5 格时 320pt 每格仅 64px，「远程访问」四字
    // 会溢出）。改成「分类列表 → 点进内容」的两级结构，横向宽度不再是约束。
    // 同时必须真的没有 tablist：留着一个隐藏的 tablist 会与可见列表争可访问名。
    render(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(screen.queryByRole("tablist")).toBeNull();
    expect(screen.queryByRole("tab")).toBeNull();
    expect(document.querySelector(".settings-categories")).toBeTruthy();
    const rows = Array.from(document.querySelectorAll("[data-settings-category]"));
    // 「远程访问」不在其中：它配的是桌面主机侧的配对与中继端点，手机端
    // 既铸不出配对码、也改不了另一台机器的侧车地址。
    // 「特色功能」在手机上仍然出现（进入后是空状态），「远程访问」才整页不显示。
    expect(rows.map((r) => r.getAttribute("data-settings-category"))).toEqual([
      "general",
      "features",
      "runtime",
      "models",
      "skills",
      "mcp",
      "websearch",
      "tags",
    ]);
  });

  it("drills into a category and comes back", () => {
    render(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    fireEvent.click(categoryRow("general"));
    // 子页：返回按钮 + 该分类的面板（「通用」里是主题选择）。
    expect(screen.getByRole("button", { name: "返回设置分类" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "深色" })).toBeTruthy();
    // 列表已不在。
    expect(document.querySelector(".settings-categories")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "返回设置分类" }));
    expect(document.querySelector(".settings-categories")).toBeTruthy();
  });

  it("returns focus to the category row it came from", () => {
    render(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    fireEvent.click(categoryRow("models"));
    fireEvent.click(screen.getByRole("button", { name: "返回设置分类" }));
    // 返回后焦点落在刚才那一行，键盘/读屏用户不用重新找位置。
    expect(document.activeElement).toBe(categoryRow("models"));
  });

  it("starts on the category list every time settings opens", () => {
    // 上次停在哪个子页与本次打开无关；留着会让人以为设置只有那一页。
    const { rerender } = render(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    fireEvent.click(categoryRow("models"));
    expect(document.querySelector(".settings-categories")).toBeNull();
    rerender(
      <SettingsDialog open={false} isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    rerender(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(document.querySelector(".settings-categories")).toBeTruthy();
  });

  it("renders the class hooks the phone CSS targets, on both platforms", () => {
    const { container, rerender } = render(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    // 手机端首页是分类列表：shell 与 header 齐备，导航条与面板都不渲染
    // （面板要等点进某个分类才出现，见下一条用例）。
    expect(container.querySelector(".settings-shell")).toBeTruthy();
    expect(container.querySelector(".settings-header")).toBeTruthy();
    expect(container.querySelector(".settings-nav")).toBeNull();
    expect(container.querySelector(".settings-panel")).toBeNull();
    expect(container.querySelector(".settings-categories")).toBeTruthy();

    // 桌面端四类挂点齐备（`.settings-categories` 是手机专属，桌面不渲染）。
    rerender(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    expect(container.querySelector(".settings-shell")).toBeTruthy();
    expect(container.querySelector(".settings-header")).toBeTruthy();
    expect(container.querySelector(".settings-nav")).toBeTruthy();
    expect(container.querySelector(".settings-panel")).toBeTruthy();
    expect(container.querySelector(".settings-categories")).toBeNull();
  });

  it("keeps the vertical orientation on the desktop", () => {
    render(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    expect(screen.getByRole("tablist").getAttribute("aria-orientation")).toBe("vertical");
  });

  it("renders the runtime tab and reads settings on open", async () => {
    const call = vi.fn(async () => ({ fields: [], path: "" }));
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        runtimeSettingsCall={call}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "运行参数" }));
    await screen.findByText("读取中…");
    expect(call).toHaveBeenCalledWith("settings/read", {});
  });

  it("keeps the close button reachable on the phone (44px touch target)", () => {
    render(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={vi.fn()} />,
    );
    const close = screen.getByRole("button", { name: "关闭设置" });
    // 手机上遮罩被 CSS 隐藏，关闭只能靠这颗按钮或 Escape——触控目标不能还是桌面的
    // 小尺寸。44px 是 Apple HIG 下限，与抽屉按钮 `size-11` 同一标准。
    expect(close.className).toContain("size-11");
  });
});

/**
 * 字号档位的接线，以及「只显示当前平台需要的参数」。
 *
 * 两条都穿过真实接线（Dialog → GeneralTab），因为断线时子组件测试仍然全绿：
 * Dialog 忘了透传 `fontScale` 就什么都不渲染。
 */
describe("SettingsDialog general tab per platform", () => {
  it("passes the font scale down and reports the choice", () => {
    const onFontScaleChange = vi.fn();
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        fontScale="small"
        onFontScaleChange={onFontScaleChange}
        onClose={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "大" }));
    expect(onFontScaleChange).toHaveBeenCalledWith("large");
  });

  it("renders the 特色功能 panel with the island toggle on the desktop", () => {
    const onToggle = vi.fn();
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        dynamicIslandEnabled={false}
        onToggleDynamicIsland={onToggle}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "特色功能" }));
    const box = screen.getByRole("checkbox", { name: "灵动岛开关" }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    fireEvent.click(box);
    expect(onToggle).toHaveBeenCalledWith(true);
  });

  it("renders the 特色功能 panel with the inference telemetry toggle", () => {
    const onToggleTelemetry = vi.fn();
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        inferenceTelemetryEnabled={false}
        onToggleInferenceTelemetry={onToggleTelemetry}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "特色功能" }));
    const box = screen.getByRole("checkbox", {
      name: "推理速度可视化开关",
    }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    fireEvent.click(box);
    expect(onToggleTelemetry).toHaveBeenCalledWith(true);
  });

  it("renders the 特色功能 panel with the Live Stage toggle", () => {
    const onToggleLiveStage = vi.fn();
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        liveStageEnabled={false}
        onToggleLiveStage={onToggleLiveStage}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "特色功能" }));
    const box = screen.getByRole("checkbox", {
      name: "实时演播台开关",
    }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    fireEvent.click(box);
    expect(onToggleLiveStage).toHaveBeenCalledWith(true);
  });

  it("renders the 特色功能 panel with the CES Demo Mode toggle", () => {
    const onToggleCesDemo = vi.fn();
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        cesDemoEnabled={false}
        onToggleCesDemo={onToggleCesDemo}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "特色功能" }));
    const box = screen.getByRole("checkbox", {
      name: "CES Demo 模式开关",
    }) as HTMLInputElement;
    expect(box.checked).toBe(false);
    fireEvent.click(box);
    expect(onToggleCesDemo).toHaveBeenCalledWith(true);
  });

  it("keeps 特色功能 on the phone but hides the island toggle inside it", () => {
    // 手机端的分类列表里必须有「特色功能」（与桌面同一份 Tab 表），进子页后
    // 灵动岛整项消失、只剩一句空状态——浮窗是桌面上的东西。
    render(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    const row = document.querySelector(
      '[data-settings-category="features"]',
    ) as HTMLElement;
    expect(row).toBeTruthy();
    fireEvent.click(row);
    expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
    expect(screen.getByText("当前没有适用于手机端的特色功能。")).toBeTruthy();
  });
});

describe("SettingsDialog hides desktop-only runtime groups on the phone", () => {
  const runtimeFields = [
    {
      key: "agent.max_turns",
      group: "agent",
      label: "最大轮次",
      type: "number",
      value: null,
      default: "200",
      description: "最多执行的轮数",
      options: [],
      min: 1,
      max: null,
    },
    {
      key: "tui.notifications",
      group: "tui",
      label: "通知方式",
      type: "select",
      value: null,
      default: "auto",
      description: "回合结束时的提示",
      options: ["auto", "osc9"],
      min: null,
      max: null,
    },
  ];
  const runtimeCall = async (method: string) =>
    method === "settings/read"
      ? { fields: runtimeFields, path: "/x/settings.json" }
      : { ok: true };

  it("drops the tui group on the phone but keeps it on the desktop", async () => {
    // 桌面上先确认基线：同一份数据要能渲染出「终端通知」。
    const desktop = render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        runtimeSettingsCall={runtimeCall}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "运行参数" }));
    expect(await screen.findByRole("heading", { name: "终端通知" })).toBeTruthy();
    desktop.unmount();

    // 手机端：进入「运行参数」子页后，桌面专属组消失，但普通组还在。
    render(
      <SettingsDialog
        open
        isMobile
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        runtimeSettingsCall={runtimeCall}
      />,
    );
    fireEvent.click(
      document.querySelector('[data-settings-category="runtime"]') as HTMLElement,
    );
    expect(await screen.findByRole("heading", { name: "Agent" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "终端通知" })).toBeNull();
  });

  it("forwards modelsTargetServer to SettingsModelsTab when on a remote slot", async () => {
    const modelCall = vi.fn(async (method: string) =>
      method === "model/list"
        ? { models: [], default_model: null, path: "/remote/.yi-agent/models.json" }
        : { ok: true },
    );
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        modelCall={modelCall}
        modelsTargetServer={{ label: "构建机", host: "dev@build-box" }}
      />,
    );
    fireEvent.click(screen.getByRole("tab", { name: "模型" }));
    expect(
      await screen.findByText(/正在为服务器 构建机 \(dev@build-box\) 配置/),
    ).toBeTruthy();
  });
});

/**
 * 界面语言：对话框外壳把 `language`/`onLanguageChange` 透给「通用」页，并让自己的
 * 外壳文案（标题、Tab 名、aria-label）跟着当前语言走。
 */
describe("SettingsDialog language", () => {
  it("forwards the language preference to the General tab", () => {
    const onLanguageChange = vi.fn();
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        language="zh-CN"
        onLanguageChange={onLanguageChange}
        onClose={() => {}}
      />,
    );
    const section = document.querySelector<HTMLElement>(
      '[data-settings-section="language"]',
    );
    expect(section).not.toBeNull();
    const buttons = Array.from(
      section!.querySelectorAll<HTMLButtonElement>("button"),
    );
    const english = buttons.find((b) => b.textContent === "English")!;
    fireEvent.click(english);
    expect(onLanguageChange).toHaveBeenCalledWith("en");
  });

  it("does not render the language section when the host does not offer it", () => {
    // 只传主题的既有调用方（测试、只读宿主）不该突然多出一节拨不动的控件。
    render(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(
      document.querySelector('[data-settings-section="language"]'),
    ).toBeNull();
  });

  it("translates the shell and tab labels under an English provider", () => {
    render(
      <I18nProvider language="en">
        <SettingsDialog
          open
          theme="dark"
          onThemeChange={() => {}}
          language="auto"
          onLanguageChange={() => {}}
          onClose={() => {}}
        />
      </I18nProvider>,
    );
    expect(screen.getByRole("tab", { name: "General" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "Features" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "Runtime" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "Models" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "Skills" })).toBeTruthy();
    // MCP 是专名，两种语言同形——但必须仍在（key 走字典不等于文案会变）。
    expect(screen.getByRole("tab", { name: "MCP" })).toBeTruthy();
    expect(screen.getByLabelText("Close settings")).toBeTruthy();
    expect(screen.getByRole("dialog").getAttribute("aria-label")).toBe("Settings");
    // 中文 Tab 名一个不剩。
    expect(screen.queryByRole("tab", { name: "通用" })).toBeNull();
  });

  it("keeps tab ids and aria wiring intact after translation", () => {
    // id 是 `aria-controls`/`aria-labelledby` 的配对依据，翻译只该换文案。
    render(
      <I18nProvider language="en">
        <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />
      </I18nProvider>,
    );
    const tab = screen.getByRole("tab", { name: "General" });
    expect(tab.id).toBe("settings-tab-general");
    expect(tab.getAttribute("aria-controls")).toBe("settings-panel-general");
    expect(screen.getByRole("tabpanel").getAttribute("aria-labelledby")).toBe(
      "settings-tab-general",
    );
  });

  it("still hides the flags tab outside dev builds", () => {
    render(
      <I18nProvider language="en">
        <SettingsDialog
          open
          theme="dark"
          onThemeChange={() => {}}
          buildKind="release"
          onClose={() => {}}
        />
      </I18nProvider>,
    );
    expect(screen.queryByRole("tab", { name: "Flags" })).toBeNull();
    expect(screen.queryByRole("tab", { name: "实验功能" })).toBeNull();
  });
});

describe("SettingsDialog kanban settings tab", () => {
  const kanbanSettings = {
    default_max_tasks: 3,
    windows: [],
    effective_limit: 3,
    running_sessions: 0,
  };

  it("selects the 看板 tab on open when initialTab is kanban and a seam is provided", async () => {
    const kanbanSettingsCall = vi.fn(async () => kanbanSettings);
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="kanban"
        kanbanSettingsCall={kanbanSettingsCall}
      />,
    );

    expect(
      screen.getByRole("tab", { name: "看板" }).getAttribute("aria-selected"),
    ).toBe("true");
    // 面板真正挂载并走注入接缝读到设置，而不是只把 Tab 选中。
    expect(await screen.findByTestId("kanban-effective-limit")).toBeTruthy();
    expect(kanbanSettingsCall).toHaveBeenCalledWith("kanban/settingsRead", {});
  });

  it("opens straight into the kanban panel on mobile when initialTab is kanban", async () => {
    const kanbanSettingsCall = vi.fn(async () => kanbanSettings);
    render(
      <SettingsDialog
        open
        isMobile
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="kanban"
        kanbanSettingsCall={kanbanSettingsCall}
      />,
    );

    // 手机端要越过分类列表直接落到该分类页。
    expect(
      screen.queryByRole("button", { name: "通用" }),
    ).toBeNull();
    expect(await screen.findByTestId("kanban-effective-limit")).toBeTruthy();
  });

  it("hides the 看板 tab when no kanbanSettingsCall is provided", () => {
    render(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(screen.queryByRole("tab", { name: "看板" })).toBeNull();
  });

  it("hides the remote tab in a plain browser but keeps models, mcp, runtime and kanban", () => {
    restoreTauriHost();
    render(
      <SettingsDialog
        open
        isMobile={false}
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        kanbanSettingsCall={async () => ({})}
      />,
    );
    expect(screen.queryByRole("tab", { name: "远程访问" })).toBeNull();
    expect(screen.getByRole("tab", { name: "模型" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "MCP" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "运行参数" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "看板" })).toBeTruthy();
  });

  it("falls back to 通用 when initialTab is requested but the tab is hidden", () => {
    // 没有接缝 → 看板 Tab 不在可见表里，不能留下一个选中却没有面板的死状态。
    render(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="kanban"
      />,
    );
    expect(
      screen.getByRole("tab", { name: "通用" }).getAttribute("aria-selected"),
    ).toBe("true");
  });
});

describe("SettingsDialog AppServicesContext wiring", () => {
  it("reads a capability seam from the context when no prop is passed", async () => {
    // 没有 `kanbanSettingsCall` prop：若 Context 回退生效，「看板」Tab 应当出现，
    // 并走 Context 里的接缝读到设置。反之该 Tab 会整块缺席——这正是要防的回归。
    const kanbanSettingsCall = vi.fn(async () => ({
      default_max_tasks: 3,
      windows: [],
      effective_limit: 3,
      running_sessions: 0,
    }));
    render(
      <AppServicesProvider value={makeServices({ kanbanSettingsCall })}>
        <SettingsDialog
          open
          theme="dark"
          onThemeChange={() => {}}
          onClose={() => {}}
          initialTab="kanban"
        />
      </AppServicesProvider>,
    );

    expect(
      screen.queryByRole("tab", { name: "看板" }),
    ).not.toBeNull();
    expect(await screen.findByTestId("kanban-effective-limit")).toBeTruthy();
    expect(kanbanSettingsCall).toHaveBeenCalledWith("kanban/settingsRead", {});
  });

  it("lets an explicit prop win over the context seam", async () => {
    // props 优先是既有单测与「面板脱离 App 单独渲染」的前提：Context 里那份只在
    // 宿主没显式给的时候兜底，绝不该悄悄覆盖调用方的显式注入。
    const fromContext = vi.fn(async () => ({
      default_max_tasks: 3,
      windows: [],
      effective_limit: 3,
      running_sessions: 0,
    }));
    const fromProp = vi.fn(async () => ({
      default_max_tasks: 3,
      windows: [],
      effective_limit: 7,
      running_sessions: 0,
    }));
    render(
      <AppServicesProvider value={makeServices({ kanbanSettingsCall: fromContext })}>
        <SettingsDialog
          open
          theme="dark"
          onThemeChange={() => {}}
          onClose={() => {}}
          initialTab="kanban"
          kanbanSettingsCall={fromProp}
        />
      </AppServicesProvider>,
    );

    expect(await screen.findByTestId("kanban-effective-limit")).toBeTruthy();
    expect(fromProp).toHaveBeenCalledWith("kanban/settingsRead", {});
    expect(fromContext).not.toHaveBeenCalled();
  });
});

describe("AppServices value stability", () => {
  it("hands consumers the identical value object across parent re-renders", () => {
    // 这是整次重构的立论：宿主用 `useMemo(..., [])` 构造一次值，消费方在任何
    // 无关重渲染里都拿到**同一个对象**。若值每次渲染换身份，订阅它的组件会跟着
    // 级联重渲染，Context 就等于白做——所以这条身份断言必须存在。
    const services = makeServices();
    const seen: AppServices[] = [];
    function Capture() {
      seen.push(useAppServices());
      return null;
    }
    function Host() {
      const [tick, setTick] = useState(0);
      return (
        <>
          <button onClick={() => setTick((n) => n + 1)}>bump{tick}</button>
          <AppServicesProvider value={services}>
            <Capture />
          </AppServicesProvider>
        </>
      );
    }
    render(<Host />);
    fireEvent.click(screen.getByRole("button", { name: /bump/ }));
    fireEvent.click(screen.getByRole("button", { name: /bump/ }));
    expect(seen.length).toBeGreaterThan(1);
    for (const value of seen) expect(value).toBe(services);
  });
});
