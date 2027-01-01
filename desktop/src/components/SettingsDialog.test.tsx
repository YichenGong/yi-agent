/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactElement } from "react";
import { SettingsDialog } from "./SettingsDialog";
import { I18nProvider, setActiveLocale } from "../lib/i18n";
import {
  AppServicesProvider,
  type AppServices,
} from "../contexts/AppServicesContext";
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
    // `rpcCall` 是泛型签名，普通替身经 `asRpc` 断言即可；各用例按需覆盖。
    rpcCall: asRpc(async () => ({})),
    hostInvoke: async () => {
      throw new Error("hostInvoke stub: not exercised in this test");
    },
    runtimeSettingsSubscribe: () => () => {},
    kanbanSettingsCall: async () => ({}),
    flagsCall: async () => ({}),
    loadFullToolItem: async () => {},
    ...overrides,
  };
}

/**
 * 把非泛型的 mock 断言成泛型 `RpcCall`。
 *
 * `RpcCall = <T>(method, params) => Promise<T>`：写死返回类型的替身无法直接赋值，
 * 而这批用例关心的是「方法名与参数有没有传对」，故统一经此函数过一下。
 */
function asRpc(fn: (...args: never[]) => unknown): AppServices["rpcCall"] {
  return fn as unknown as AppServices["rpcCall"];
}

/** 给元素套上 `AppServicesProvider`。`SettingsDialog` 的接缝只从 Context 取。 */
function withServices(ui: ReactElement, services: Partial<AppServices> = {}) {
  return <AppServicesProvider value={makeServices(services)}>{ui}</AppServicesProvider>;
}

/** `render` + 默认 `AppServicesProvider`。 */
function renderS(ui: ReactElement, services: Partial<AppServices> = {}) {
  return render(withServices(ui, services));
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
    renderS(
      <SettingsDialog open={false} theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows the 通用 tab with all three theme choices", () => {
    renderS(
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
    renderS(
      <SettingsDialog open theme="auto" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(
      screen.getByRole("button", { name: "跟随系统" }).getAttribute("aria-pressed"),
    ).toBe("true");
    expect(screen.getByRole("button", { name: "深色" }).getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByRole("button", { name: "浅色" }).getAttribute("aria-pressed")).toBe("false");
  });

  it("renders the 网页搜索 tab and reads config through the context rpcCall", async () => {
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
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(call),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "网页搜索" }));
    expect(await screen.findByLabelText("API Key")).toBeTruthy();
    expect(call).toHaveBeenCalledWith("websearch/get", {});
  });

  it("reports the chosen theme", () => {
    const onThemeChange = vi.fn();
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={onThemeChange} onClose={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "浅色" }));
    expect(onThemeChange).toHaveBeenCalledWith("light");
  });

  it("closes on Escape and on the backdrop", () => {
    const onClose = vi.fn();
    const { container } = renderS(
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
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={onClose} />);
    fireEvent.click(screen.getByRole("button", { name: "关闭设置" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("starts on the 通用 tab", () => {
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    expect(screen.getByRole("tab", { name: "通用" }).getAttribute("aria-selected")).toBe("true");
    expect(screen.getByRole("tab", { name: "远程访问" }).getAttribute("aria-selected")).toBe("false");
  });

  it("switches to the 远程访问 tab and shows its panel", () => {
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);

    const tab = screen.getByRole("tab", { name: "远程访问" });
    fireEvent.click(tab);

    expect(tab.getAttribute("aria-selected")).toBe("true");
    expect(screen.getByRole("button", { name: "生成配对码" })).toBeTruthy();
    expect(screen.getByLabelText("中继地址")).toBeTruthy();
    // 面板互斥：离开「通用」后它的主题按钮不再渲染。
    expect(screen.queryByRole("button", { name: "深色" })).toBeNull();
  });

  it("shows a 模型 tab backed by the context rpcCall", async () => {
    const modelCall = async (method: string) =>
      method === "model/list" ? { models: [], default_model: null, subagent_model: null } : { ok: true };
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(modelCall),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "模型" }));
    expect(await screen.findByText("还没有配置任何模型")).toBeTruthy();
  });

  it("shows a 技能 tab backed by the context rpcCall", async () => {
    const skillsCall = async (method: string) =>
      method === "skill/list"
        ? {
            groups: [{ scope: "user", skills: [{ name: "user-skill", description: "用户级。", path: "/u/SKILL.md" }] }],
            roots: { project: "/p", user: "/u", system: "/s" },
          }
        : { body: "" };
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(skillsCall),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "技能" }));
    expect(await screen.findByText("user-skill")).toBeTruthy();
  });

  it("shows a MCP tab backed by the context rpcCall", async () => {
    const mcpCall = async () => ({
      configured: true,
      path: "/p/.yi-agent/mcp.json",
      enabled: true,
      servers: [{ name: "horizon-websearch", kind: "http", url: "https://x/mcp", tools: null }],
    });
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(mcpCall),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "MCP" }));
    expect(await screen.findByText("horizon-websearch")).toBeTruthy();
  });

  it("shows the 标签 tab and forwards a name edit", async () => {
    const saveTagName = vi.fn();
    renderS(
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

  it("lists all ten categories on the desktop", () => {
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    const names = screen.getAllByRole("tab").map((t) => t.textContent);
    // 「特色功能」紧跟在「通用」之后、「运行参数」之前；「看板」现在恒可见
    // （Context 必提供 `kanbanSettingsCall`，不再有「没接缝就隐藏」的分支）。
    expect(names).toEqual([
      "通用",
      "特色功能",
      "运行参数",
      "远程访问",
      "模型",
      "技能",
      "MCP",
      "网页搜索",
      "看板",
      "标签",
    ]);
  });

  it("keeps 特色功能 visible and right after 通用 in a release build", () => {
    // 灵动岛已从 dev-only 实验开关毕业为正式功能：release 版同样要能进这一页。
    const call = vi.fn().mockResolvedValue({ flags: [] });
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        buildKind="release"
      />,
      {
        flagsCall: call,
      },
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
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        buildKind="release"
      />,
      {
        flagsCall: call,
      },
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
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        buildKind="dev"
      />,
      {
        flagsCall: call,
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "实验功能" }));
    expect(await screen.findByText("a_flag")).toBeTruthy();
    expect(call).toHaveBeenCalledWith("flags/list");
  });

  it("passes appVersion and buildKind down to the general tab", () => {
    renderS(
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
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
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

    const { rerender } = renderS(
      <SettingsDialog open={false} theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    rerender(withServices(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />));
    expect(screen.getByRole("dialog").contains(document.activeElement)).toBe(true);

    rerender(
      withServices(<SettingsDialog open={false} theme="dark" onThemeChange={() => {}} onClose={() => {}} />),
    );
    expect(document.activeElement).toBe(trigger);

    trigger.remove();
  });

  it("wires each tab to its panel with aria-controls / role=tabpanel / aria-labelledby", () => {
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);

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
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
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
    const { container } = renderS(
      <SettingsDialog
        open
        isMobile
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(modelCall),
      },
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
    renderS(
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
      "kanban",
      "tags",
    ]);
  });

  it("drills into a category and comes back", () => {
    renderS(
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
    renderS(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    fireEvent.click(categoryRow("models"));
    fireEvent.click(screen.getByRole("button", { name: "返回设置分类" }));
    // 返回后焦点落在刚才那一行，键盘/读屏用户不用重新找位置。
    expect(document.activeElement).toBe(categoryRow("models"));
  });

  it("starts on the category list every time settings opens", () => {
    // 上次停在哪个子页与本次打开无关；留着会让人以为设置只有那一页。
    const { rerender } = renderS(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    fireEvent.click(categoryRow("models"));
    expect(document.querySelector(".settings-categories")).toBeNull();
    rerender(
      withServices(<SettingsDialog open={false} isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />),
    );
    rerender(
      withServices(<SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />),
    );
    expect(document.querySelector(".settings-categories")).toBeTruthy();
  });

  it("renders the class hooks the phone CSS targets, on both platforms", () => {
    const { container, rerender } = renderS(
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
    rerender(withServices(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />));
    expect(container.querySelector(".settings-shell")).toBeTruthy();
    expect(container.querySelector(".settings-header")).toBeTruthy();
    expect(container.querySelector(".settings-nav")).toBeTruthy();
    expect(container.querySelector(".settings-panel")).toBeTruthy();
    expect(container.querySelector(".settings-categories")).toBeNull();
  });

  it("keeps the vertical orientation on the desktop", () => {
    renderS(<SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />);
    expect(screen.getByRole("tablist").getAttribute("aria-orientation")).toBe("vertical");
  });

  it("renders the runtime tab and reads settings on open", async () => {
    const call = vi.fn(async () => ({ fields: [], path: "" }));
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(call),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "运行参数" }));
    await screen.findByText("读取中…");
    expect(call).toHaveBeenCalledWith("settings/read", {});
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
    renderS(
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

  it("renders each 特色功能 toggle through the dialog and reports the change", () => {
    const cases: Array<{
      name: string;
      label: string;
      props: () => Record<string, unknown>;
      key: string;
    }> = [
      {
        name: "island",
        label: "灵动岛开关",
        props: () => ({ dynamicIslandEnabled: false }),
        key: "onToggleDynamicIsland",
      },
      {
        name: "inference telemetry",
        label: "推理速度可视化开关",
        props: () => ({ inferenceTelemetryEnabled: false }),
        key: "onToggleInferenceTelemetry",
      },
      {
        name: "Live Stage",
        label: "实时演播台开关",
        props: () => ({ liveStageEnabled: false }),
        key: "onToggleLiveStage",
      },
      {
        name: "CES Demo Mode",
        label: "CES Demo 模式开关",
        props: () => ({ cesDemoEnabled: false }),
        key: "onToggleCesDemo",
      },
    ];

    for (const { name, label, props, key } of cases) {
      cleanup();
      const onToggle = vi.fn();
      renderS(
        <SettingsDialog
          open
          theme="dark"
          onThemeChange={() => {}}
          onClose={() => {}}
          {...props()}
          {...{ [key]: onToggle }}
        />,
      );
      fireEvent.click(screen.getByRole("tab", { name: "特色功能" }));
      const box = screen.getByRole("checkbox", { name: label }) as HTMLInputElement;
      expect(box.checked, name).toBe(false);
      fireEvent.click(box);
      expect(onToggle, name).toHaveBeenCalledWith(true);
    }
  });

  it("keeps 特色功能 on the phone but hides the island toggle inside it", () => {
    // 手机端的分类列表里必须有「特色功能」（与桌面同一份 Tab 表），进子页后
    // 灵动岛整项消失、只剩一句空状态——浮窗是桌面上的东西。
    renderS(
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
    const desktop = renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(runtimeCall),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "运行参数" }));
    // 运行参数页现在是两级目录：桌面专属组先以 Level-1 目录行的形式出现，
    // 点进去才展开它的字段（Level-2）。这条用例只关心「桌面上这个组存在」，
    // 故断言目录行可达，并顺带确认它能展开出「终端通知」明细页。
    const tuiRow = await screen.findByRole("button", { name: /终端通知/ });
    expect(tuiRow.getAttribute("data-runtime-group")).toBe("tui");
    fireEvent.click(tuiRow);
    expect(await screen.findByRole("heading", { name: "终端通知" })).toBeTruthy();
    desktop.unmount();

    // 手机端：进入「运行参数」子页后，桌面专属组消失，但普通组还在。
    renderS(
      <SettingsDialog
        open
        isMobile
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(runtimeCall),
      },
    );
    fireEvent.click(
      document.querySelector('[data-settings-category="runtime"]') as HTMLElement,
    );
    // 手机端的「Agent」组同样是 Level-1 目录行。
    expect(await screen.findByRole("button", { name: /Agent/ })).toBeTruthy();
    // 桌面专属的 tui 组连目录行都不该出现（也就不可能展开出它的明细页）。
    expect(document.querySelector('[data-runtime-group="tui"]')).toBeNull();
    expect(screen.queryByRole("button", { name: /终端通知/ })).toBeNull();
    expect(screen.queryByRole("heading", { name: "终端通知" })).toBeNull();
  });

  it("forwards modelsTargetServer to SettingsModelsTab when on a remote slot", async () => {
    const modelCall = vi.fn(async (method: string) =>
      method === "model/list"
        ? { models: [], default_model: null, path: "/remote/.yi-agent/models.json" }
        : { ok: true },
    );
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}

        modelsTargetServer={{ label: "构建机", host: "dev@build-box" }}
      />,
      {
        rpcCall: asRpc(modelCall),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "模型" }));
    expect(
      await screen.findByText(/正在为服务器 构建机 \(dev@build-box\) 配置/),
    ).toBeTruthy();
  });

  it("Configure models in RemoteSettings jumps to the models tab targeted at that server", async () => {
    const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
    const remoteCall = vi.fn(async (method: string) =>
      method === "model/list"
        ? { models: [], default_model: null, subagent_model: null, effective: null }
        : { ok: true },
    );
    const registry = new ClientRegistry<RpcClient>();
    registry.put("gpu-1", {
      request: remoteCall,
      dispose: () => {},
    } as unknown as RpcClient);
    const onBrowseRemoteServer = vi.fn();
    const onClose = vi.fn();
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={onClose}
        initialTab="remote"
        remoteEnabled
        remoteServers={[GPU]}
        onBrowseRemoteServer={onBrowseRemoteServer}
        onRemoveRemoteWorkspace={() => {}}
        onConnectServer={async () => null}
      />,
      {
        registry,
        hostInvoke: (async (command: string) => {
          if (command === "remote_enabled") return true;
          if (command === "remote_list") return { enabled: true, servers: [GPU] };
          if (command === "remote_status") return { slots: { "gpu-1": { status: "connected" } } };
          return null;
        }) as unknown as AppServices["hostInvoke"],
      },
    );
    const configure = await screen.findByRole("button", { name: "配置模型" });
    fireEvent.click(screen.getByRole("button", { name: "添加文件夹" }));
    // 设置弹窗先关掉，否则 RemoteDirPicker（同为 z-50 且先渲染）会被它遮住。
    expect(onClose).toHaveBeenCalled();
    expect(onBrowseRemoteServer).toHaveBeenCalledWith("gpu-1");

    fireEvent.click(configure);
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "模型" }).getAttribute("aria-selected")).toBe(
        "true",
      ),
    );
    expect(await screen.findByText(/正在为服务器 构建机 \(dev@build-box\) 配置/)).toBeTruthy();
    expect(remoteCall).toHaveBeenCalledWith("model/list", {});
  });

  it("preselects initialModelsSlot on the models tab", async () => {
    const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
    const remoteCall = vi.fn(async (method: string) =>
      method === "model/list"
        ? { models: [], default_model: null, subagent_model: null, effective: null }
        : { ok: true },
    );
    const registry = new ClientRegistry<RpcClient>();
    registry.put("gpu-1", {
      request: remoteCall,
      dispose: () => {},
    } as unknown as RpcClient);
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="models"
        initialModelsSlot="gpu-1"
        remoteEnabled
        remoteServers={[GPU]}
        onConnectServer={async () => null}
      />,
      { registry },
    );
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));
    expect(await screen.findByText(/正在为服务器 构建机 \(dev@build-box\) 配置/)).toBeTruthy();
  });

  it("resets the models target when settings closes and reopens without a preset", async () => {
    const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
    const remoteCall = vi.fn(async (method: string) =>
      method === "model/list"
        ? { models: [], default_model: null, subagent_model: null, effective: null }
        : { ok: true },
    );
    const registry = new ClientRegistry<RpcClient>();
    registry.put("gpu-1", {
      request: remoteCall,
      dispose: () => {},
    } as unknown as RpcClient);
    const services = { registry };
    const { rerender } = renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="models"
        initialModelsSlot="gpu-1"
        remoteEnabled
        remoteServers={[GPU]}
        onConnectServer={async () => null}
      />,
      services,
    );
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));

    rerender(
      withServices(
        <SettingsDialog
          open={false}
          theme="dark"
          onThemeChange={() => {}}
          onClose={() => {}}
          initialTab="models"
          initialModelsSlot="gpu-1"
          remoteEnabled
          remoteServers={[GPU]}
          onConnectServer={async () => null}
        />,
        services,
      ),
    );
    // 正常重开：不带 initialModelsSlot，不应沿用上次的远端目标。
    rerender(
      withServices(
        <SettingsDialog
          open
          theme="dark"
          onThemeChange={() => {}}
          onClose={() => {}}
          remoteEnabled
          remoteServers={[GPU]}
          onConnectServer={async () => null}
        />,
        services,
      ),
    );
    expect(
      (await screen.findByRole("button", { name: "本机" })).getAttribute("aria-pressed"),
    ).toBe("true");
    expect(remoteCall).toHaveBeenCalledTimes(1);
  });
});

/**
 * 界面语言：对话框外壳把 `language`/`onLanguageChange` 透给「通用」页，并让自己的
 * 外壳文案（标题、Tab 名、aria-label）跟着当前语言走。
 */
describe("SettingsDialog language", () => {
  it("forwards the language preference to the General tab", () => {
    const onLanguageChange = vi.fn();
    renderS(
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
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
    );
    expect(
      document.querySelector('[data-settings-section="language"]'),
    ).toBeNull();
  });

  it("translates the shell and tab labels under an English provider", () => {
    renderS(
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
    renderS(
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
    renderS(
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

  it("selects the 看板 tab on open when initialTab is kanban", async () => {
    const kanbanSettingsCall = vi.fn(async () => kanbanSettings);
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="kanban"
      />,
      {
        kanbanSettingsCall,
      },
    );

    expect(
      screen.getByRole("tab", { name: "看板" }).getAttribute("aria-selected"),
    ).toBe("true");
    // 面板真正挂载并走 Context 里的接缝读到设置，而不是只把 Tab 选中。
    expect(await screen.findByTestId("kanban-effective-limit")).toBeTruthy();
    expect(kanbanSettingsCall).toHaveBeenCalledWith("kanban/settingsRead", {});
  });

  it("opens straight into the kanban panel on mobile when initialTab is kanban", async () => {
    const kanbanSettingsCall = vi.fn(async () => kanbanSettings);
    renderS(
      <SettingsDialog
        open
        isMobile
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="kanban"
      />,
      {
        kanbanSettingsCall,
      },
    );

    // 手机端要越过分类列表直接落到该分类页。
    expect(
      screen.queryByRole("button", { name: "通用" }),
    ).toBeNull();
    expect(await screen.findByTestId("kanban-effective-limit")).toBeTruthy();
  });

  it("hides the remote tab in a plain browser but keeps models, mcp, runtime and kanban", () => {
    restoreTauriHost();
    renderS(
      <SettingsDialog
        open
        isMobile={false}
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
    );
    expect(screen.queryByRole("tab", { name: "远程访问" })).toBeNull();
    expect(screen.getByRole("tab", { name: "模型" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "MCP" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "运行参数" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "看板" })).toBeTruthy();
  });

  it("falls back to 通用 when initialTab requests a hidden tab", () => {
    // dev-only 的「实验功能」在 release 构建里不在可见表里：不能留下一个选中却
    // 没有面板的死状态。
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        buildKind="release"
        initialTab="flags"
      />,
    );
    expect(
      screen.getByRole("tab", { name: "通用" }).getAttribute("aria-selected"),
    ).toBe("true");
  });

  it("preselects initialKanbanSlot and routes kanban reads to the remote client", async () => {
    const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
    const remoteCall = vi.fn(async (method: string) =>
      method === "kanban/settingsRead"
        ? { ...kanbanSettings, default_max_tasks: 7, effective_limit: 4 }
        : { ...kanbanSettings, default_max_tasks: 7 },
    );
    const registry = new ClientRegistry<RpcClient>();
    registry.put("gpu-1", {
      request: remoteCall,
      dispose: () => {},
    } as unknown as RpcClient);
    const kanbanSettingsCall = vi.fn(async () => kanbanSettings);
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="kanban"
        initialKanbanSlot="gpu-1"
        remoteEnabled
        remoteServers={[GPU]}
        onConnectServer={async () => null}
      />,
      { registry, kanbanSettingsCall },
    );

    await waitFor(() =>
      expect(remoteCall).toHaveBeenCalledWith("kanban/settingsRead", {}),
    );
    expect(
      (await screen.findByRole("button", { name: "构建机" })).getAttribute("aria-pressed"),
    ).toBe("true");
    expect(document.querySelector("[data-kanban-target-banner]")).toBeTruthy();
    expect((await screen.findByLabelText("默认并发数") as HTMLInputElement).value).toBe("7");
    // 预选远端后不再走本机接缝读设置。
    expect(kanbanSettingsCall).not.toHaveBeenCalledWith("kanban/settingsRead", {});
  });
});

describe("SettingsDialog AppServicesContext wiring", () => {
  it("reads rpcCall from the context and forwards it to the models tab", async () => {
    // 面板不再接受 `modelCall` prop：所有设置 Tab 的 RPC 都经 Context 的
    // `rpcCall` 走。若接线断了，模型 Tab 读不到数据、也发不出 `model/list`。
    const rpcCall = vi.fn(async (method: string) =>
      method === "model/list"
        ? { models: [], default_model: null, subagent_model: null }
        : { ok: true },
    );
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
      />,
      {
        rpcCall: asRpc(rpcCall),
      },
    );
    fireEvent.click(screen.getByRole("tab", { name: "模型" }));
    expect(await screen.findByText("还没有配置任何模型")).toBeTruthy();
    expect(rpcCall).toHaveBeenCalledWith("model/list", {});
  });
});

describe("SettingsDialog redesigned shell", () => {
  it("displays the active category title in the desktop header and wraps remote tab in unified container", () => {
    renderS(
      <SettingsDialog
        open
        theme="dark"
        onThemeChange={() => {}}
        onClose={() => {}}
        initialTab="remote"
      />,
    );

    // 桌面端头部栏要给出「设置 / 当前分类」的面包屑，用户不必回头看左侧选中的是哪一项。
    const header = document.querySelector(".settings-header");
    expect(header?.textContent).toContain("远程访问");

    // 根标签不许被长分类名挤压换行：`shrink-0` 让它保持单行，由分类名自己截断。
    const rootLabel = Array.from(header?.querySelectorAll("span") ?? []).find(
      (node) => node.textContent === "设置",
    );
    expect(rootLabel).toBeTruthy();
    expect(rootLabel!.className.split(/\s+/)).toContain("shrink-0");

    // 「远程访问」页的两块内容（远端服务器 + 中继配对）统一收进共享页面容器。
    const remotePage = document.querySelector('[data-settings-page="remote"]');
    expect(remotePage).toBeTruthy();

    // Tab 上带图标装饰，但图标必须对读屏隐藏，可访问名仍是文案本身。
    const remoteTab = screen.getByRole("tab", { name: "远程访问" });
    expect(remoteTab.getAttribute("aria-selected")).toBe("true");
    expect(remoteTab.querySelector("svg")?.getAttribute("aria-hidden")).toBe("true");
  });
});

describe("pull-down search & runtime two-level breadcrumb", () => {
  /** Runtime 字段替身：compact 组齐全，够验证「搜索 → 跳转 → 高亮」整条链路。 */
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
      key: "compact.ratio",
      group: "compact",
      label: "压缩触发占比",
      type: "number",
      value: null,
      default: "0.8",
      description: "上下文占用达到这个百分比时触发自动压缩",
      options: [],
      min: 0,
      max: 1,
    },
    {
      key: "compact.max_context_length",
      group: "compact",
      label: "最大上下文长度",
      type: "number",
      value: null,
      default: "200000",
      description: "单次请求可用的上下文窗口上限",
      options: [],
      min: 1,
      max: null,
    },
    {
      key: "compact.user_budget_tokens",
      group: "compact",
      label: "压缩保留用户 token",
      type: "number",
      value: null,
      default: "20000",
      description: "压缩时保留的真实用户输入 token 数",
      options: [],
      min: 0,
      max: null,
    },
    {
      key: "compact.tool_budget_tokens",
      group: "compact",
      label: "压缩保留工具 token",
      type: "number",
      value: null,
      default: "20000",
      description: "压缩时保留的完整工具交互 token 数",
      options: [],
      min: 0,
      max: null,
    },
  ];
  const runtimeCall = async (method: string) =>
    method === "settings/read"
      ? { fields: runtimeFields, path: "/x/settings.json" }
      : { ok: true };

  /** 头部栏：面包屑与返回按钮都在这里，按它定位避免与面板里的同名文字撞车。 */
  function header(): HTMLElement {
    const node = document.querySelector(".settings-header");
    expect(node).toBeTruthy();
    return node as HTMLElement;
  }

  /** 面包屑的扁平文本（去掉 JSX 换行带来的空白）。 */
  function breadcrumbText(): string {
    return (header().textContent ?? "").replace(/\s+/g, "");
  }

  /** 用 Cmd+F 展开搜索并敲入查询串，返回输入框。 */
  async function openSearchWith(query: string): Promise<HTMLInputElement> {
    fireEvent.keyDown(document.body, { key: "f", metaKey: true });
    const input = await screen.findByRole("searchbox", { name: "搜索设置" });
    fireEvent.change(input, { target: { value: query } });
    return input as HTMLInputElement;
  }

  it("Cmd+F reveals the search, and picking the compact result opens Runtime Level 2 with a three-part breadcrumb", async () => {
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    // 收起态下没有搜索框：不占 tab 停靠点，也不进无障碍树。
    expect(screen.queryByRole("searchbox")).toBeNull();

    const input = await openSearchWith("压缩");
    // 展开即落焦，键盘用户可以直接打字。
    expect(document.activeElement).toBe(input);

    const listbox = screen.getByRole("listbox", { name: "设置搜索结果" });
    // 组条目以「上下文压缩」开头（字段条目的标题是「压缩触发占比（%）」等）。
    fireEvent.click(within(listbox).getByRole("option", { name: /^上下文压缩/ }));

    // 面板切到「运行参数」。
    await waitFor(() => expect(document.getElementById("settings-panel-runtime")).toBeTruthy());
    // 且直接停在 compact 的二级页：分组标题是 h3，字段行已渲染。
    expect(await screen.findByRole("heading", { name: "上下文压缩" })).toBeTruthy();
    expect(document.querySelector('[data-setting-key="compact.ratio"]')).toBeTruthy();
    // 头部面包屑变三段：设置 / 运行参数 / 上下文压缩。
    expect(breadcrumbText()).toContain("设置/运行参数/上下文压缩");
  });

  it("Ctrl+F also opens the search (non-macOS hosts)", async () => {
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    fireEvent.keyDown(document.body, { key: "f", ctrlKey: true });
    const input = await screen.findByRole("searchbox", { name: "搜索设置" });
    // 没命中时给空态文案，而不是一张空列表。
    fireEvent.change(input, { target: { value: "zzzz-没有这一项" } });
    expect(screen.getByText("未找到匹配的设置项")).toBeTruthy();
    expect(screen.queryByRole("listbox", { name: "设置搜索结果" })).toBeNull();
  });

  it("clicking 运行参数 in the desktop breadcrumb returns from Level 2 to the Runtime directory", async () => {
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    await openSearchWith("压缩");
    fireEvent.click(
      within(screen.getByRole("listbox", { name: "设置搜索结果" })).getByRole("option", {
        name: /^上下文压缩/,
      }),
    );
    expect(await screen.findByRole("heading", { name: "上下文压缩" })).toBeTruthy();

    fireEvent.click(within(header()).getByRole("button", { name: "运行参数" }));

    // 回到一级目录：分组行回来了，二级标题没了。
    expect(document.querySelector('[data-runtime-group="compact"]')).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "上下文压缩" })).toBeNull();
    expect(document.querySelector('[data-setting-key="compact.ratio"]')).toBeNull();
    // 面包屑退回两段，「运行参数」不再是可点的按钮。
    expect(within(header()).queryByRole("button", { name: "运行参数" })).toBeNull();
    expect(breadcrumbText()).toBe("设置/运行参数");
  });

  it("on the phone, back ‹ steps Runtime Level 2 -> Level 1 -> category list", async () => {
    renderS(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    fireEvent.click(
      document.querySelector('[data-settings-category="runtime"]') as HTMLElement,
    );
    // 一级目录 → 进 compact 二级页。
    const compactRow = await waitFor(() => {
      const row = document.querySelector('[data-runtime-group="compact"]');
      expect(row).toBeTruthy();
      return row as HTMLElement;
    });
    fireEvent.click(compactRow);
    expect(await screen.findByRole("heading", { name: "上下文压缩" })).toBeTruthy();

    // 第一次点 ‹：只把二级收成一级目录，不离开「运行参数」子页。
    fireEvent.click(screen.getByRole("button", { name: "返回设置分类" }));
    expect(document.querySelector('[data-runtime-group="compact"]')).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "上下文压缩" })).toBeNull();
    expect(document.querySelector("[data-settings-category]")).toBeNull();

    // 第二次点 ‹：退回手机端分类列表。
    fireEvent.click(screen.getByRole("button", { name: "返回设置分类" }));
    expect(document.querySelector('[data-settings-category="runtime"]')).toBeTruthy();
  });

  it("layers Escape: clear query -> close search -> close dialog", async () => {
    const onClose = vi.fn();
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={onClose} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    const input = await openSearchWith("压缩");

    // 第一下：查询串非空 → 只清空查询，搜索框仍展开、对话框不关。
    fireEvent.keyDown(input, { key: "Escape" });
    expect((screen.getByRole("searchbox", { name: "搜索设置" }) as HTMLInputElement).value).toBe(
      "",
    );
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(onClose).not.toHaveBeenCalled();

    // 第二下：查询串已空 → 收起搜索，对话框仍不关。
    fireEvent.keyDown(screen.getByRole("searchbox", { name: "搜索设置" }), { key: "Escape" });
    expect(screen.queryByRole("searchbox")).toBeNull();
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(onClose).not.toHaveBeenCalled();

    // 第三下：搜索已收 → 交回 Modal，关闭对话框。
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("Enter on a result jumps to the runtime field, scrolls it into view and pulses its row", async () => {
    const originalScrollIntoView = Element.prototype.scrollIntoView;
    const scrollSpy = vi.fn();
    Element.prototype.scrollIntoView = scrollSpy;
    try {
      renderS(
        <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
        { rpcCall: asRpc(runtimeCall) },
      );
      const input = await openSearchWith("压缩");
      const listbox = screen.getByRole("listbox", { name: "设置搜索结果" });
      const options = within(listbox).getAllByRole("option");
      // 标题前缀命中排在标题子串命中之前：「压缩触发占比」是第一项。
      expect(options[0].textContent).toContain("压缩触发占比");
      expect(options[0].getAttribute("aria-selected")).toBe("true");
      // 输入框指到当前高亮项。
      expect(input.getAttribute("aria-activedescendant")).toBe(options[0].id);

      // ↓ 把高亮移到第二项（「压缩保留用户 token」）。
      fireEvent.keyDown(input, { key: "ArrowDown" });
      const moved = within(listbox).getAllByRole("option");
      expect(moved[1].textContent).toContain("压缩保留用户");
      expect(moved[1].getAttribute("aria-selected")).toBe("true");
      expect(input.getAttribute("aria-activedescendant")).toBe(moved[1].id);

      // Enter 激活它：切到运行参数 compact 二级页并高亮对应字段行。
      fireEvent.keyDown(input, { key: "Enter" });
      expect(await screen.findByRole("heading", { name: "上下文压缩" })).toBeTruthy();
      await waitFor(() => {
        const row = document.querySelector('[data-setting-key="compact.user_budget_tokens"]');
        expect(row?.classList.contains("settings-highlight-pulse")).toBe(true);
      });
      expect(scrollSpy).toHaveBeenCalledWith({ block: "center", behavior: "smooth" });
    } finally {
      Element.prototype.scrollIntoView = originalScrollIntoView;
    }
  });

  it("ArrowDown in the empty open search box does not steal the tablist keys", async () => {
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    const input = await openSearchWith("");
    // 空查询：结果集顶不掉 Tab 列表，nav 的 onKeyDown 此时仍然挂着。
    expect(screen.queryByRole("listbox", { name: "设置搜索结果" })).toBeNull();
    expect(
      document.getElementById("settings-tab-general")?.getAttribute("aria-selected"),
    ).toBe("true");

    fireEvent.keyDown(input, { key: "ArrowDown" });

    // 键是给输入框的：选区不动，焦点也不被拽到 Tab 上。
    expect(
      document.getElementById("settings-tab-general")?.getAttribute("aria-selected"),
    ).toBe("true");
    expect(
      document.getElementById("settings-tab-features")?.getAttribute("aria-selected"),
    ).toBe("false");
    expect(document.activeElement).toBe(input);
  });

  it("keyboard-switching tabs resets the runtime Level-2 group", async () => {
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    fireEvent.click(document.getElementById("settings-tab-runtime") as HTMLElement);
    const compactRow = await waitFor(() => {
      const row = document.querySelector('[data-runtime-group="compact"]');
      expect(row).toBeTruthy();
      return row as HTMLElement;
    });
    fireEvent.click(compactRow);
    expect(await screen.findByRole("heading", { name: "上下文压缩" })).toBeTruthy();

    // ↑ 键切到上一个 Tab（特色功能），再用 ↓ 键切回「运行参数」。
    fireEvent.keyDown(document.getElementById("settings-tab-runtime") as HTMLElement, {
      key: "ArrowUp",
    });
    expect(
      document.getElementById("settings-tab-features")?.getAttribute("aria-selected"),
    ).toBe("true");
    fireEvent.keyDown(document.getElementById("settings-tab-features") as HTMLElement, {
      key: "ArrowDown",
    });

    // 与点击切换同一口径：回来落在一级目录，而不是上次那个二级分组。
    expect(
      document.getElementById("settings-tab-runtime")?.getAttribute("aria-selected"),
    ).toBe("true");
    await waitFor(() => {
      expect(document.querySelector('[data-runtime-group="compact"]')).toBeTruthy();
    });
    expect(screen.queryByRole("heading", { name: "上下文压缩" })).toBeNull();
  });

  it("收起搜索 clears the query, so reopening starts empty", async () => {
    renderS(
      <SettingsDialog open theme="dark" onThemeChange={() => {}} onClose={() => {}} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    await openSearchWith("压缩");
    expect(screen.getByRole("listbox", { name: "设置搜索结果" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "收起搜索" }));
    expect(screen.queryByRole("searchbox")).toBeNull();

    // Cmd+F 再开：输入框是空的，上一轮的结果不会复活。
    fireEvent.keyDown(document.body, { key: "f", metaKey: true });
    const reopened = (await screen.findByRole("searchbox", {
      name: "搜索设置",
    })) as HTMLInputElement;
    expect(reopened.value).toBe("");
    expect(screen.queryByRole("listbox", { name: "设置搜索结果" })).toBeNull();
    // 结果列表让位给 Tab 列表，说明旧查询已被清掉。
    expect(document.getElementById("settings-tab-runtime")).toBeTruthy();
  });

  it("on the phone, Escape on a subpage closes the dialog instead of hitting the hidden search", async () => {
    const onClose = vi.fn();
    renderS(
      <SettingsDialog open isMobile theme="dark" onThemeChange={() => {}} onClose={onClose} />,
      { rpcCall: asRpc(runtimeCall) },
    );
    // 手机端搜索框只长在分类列表上：Cmd+F 先把人送回去再展开。
    fireEvent.keyDown(document.body, { key: "f", metaKey: true });
    const input = await screen.findByRole("searchbox", { name: "搜索设置" });
    fireEvent.change(input, { target: { value: "压缩" } });
    fireEvent.click(
      within(screen.getByRole("listbox", { name: "设置搜索结果" })).getByRole("option", {
        name: /^上下文压缩/,
      }),
    );
    // 钻进子页：搜索条随分类列表一起卸载，但 `searchOpen` 仍为 true。
    expect(await screen.findByRole("heading", { name: "上下文压缩" })).toBeTruthy();
    expect(screen.queryByRole("searchbox")).toBeNull();

    fireEvent.keyDown(document.body, { key: "Escape" });

    // 隐藏的搜索不再吞键：Escape 落到 Modal 上关弹窗。
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
