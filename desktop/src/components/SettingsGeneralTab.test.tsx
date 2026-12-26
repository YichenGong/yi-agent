/** @vitest-environment jsdom */
import { describe, expect, it, vi, afterEach } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { SettingsGeneralTab } from "./SettingsGeneralTab";
import { I18nProvider, setActiveLocale } from "../lib/i18n";

afterEach(() => {
  cleanup();
  // Provider 会把模块级 locale 同步成界面语言，跨用例泄漏会让后续断言串语言。
  setActiveLocale("zh-CN");
  document.documentElement.lang = "";
});

/**
 * 「通用」页有两个关注点：主题与字体大小。
 */
describe("SettingsGeneralTab", () => {
  const theme = { theme: "dark" as const, onThemeChange: () => {} };

  it("keeps the theme choice", () => {
    const onThemeChange = vi.fn();
    render(<SettingsGeneralTab theme="dark" onThemeChange={onThemeChange} />);
    fireEvent.click(screen.getByRole("button", { name: "浅色" }));
    expect(onThemeChange).toHaveBeenCalledWith("light");
  });

  it("offers follow-system first, then dark, then light", () => {
    // 顺序是产品决定：默认档排最前，用户第一眼看到的就是自己现在的状态。
    render(<SettingsGeneralTab theme="auto" onThemeChange={() => {}} />);
    const labels = screen
      .getAllByRole("button")
      .map((button) => button.textContent)
      .filter((text) => ["跟随系统", "深色", "浅色"].includes(text ?? ""));
    expect(labels).toEqual(["跟随系统", "深色", "浅色"]);
  });

  it("reports auto when the user picks follow-system", () => {
    const onThemeChange = vi.fn();
    render(<SettingsGeneralTab theme="dark" onThemeChange={onThemeChange} />);
    fireEvent.click(screen.getByRole("button", { name: "跟随系统" }));
    expect(onThemeChange).toHaveBeenCalledWith("auto");
  });

  it("mentions following the system in the conversational hint", () => {
    render(<SettingsGeneralTab theme="auto" onThemeChange={() => {}} />);
    expect(screen.getByText(/主题跟随系统/)).toBeTruthy();
  });

  it("marks exactly the active choice as pressed", () => {
    render(<SettingsGeneralTab theme="auto" onThemeChange={() => {}} />);
    for (const [label, pressed] of [
      ["跟随系统", "true"],
      ["深色", "false"],
      ["浅色", "false"],
    ]) {
      expect(
        screen.getByRole("button", { name: label }).getAttribute("aria-pressed"),
      ).toBe(pressed);
    }
  });

  it("no longer offers a background watchman toggle", () => {
    // 该功能已整体移除：页面上不应再出现任何「后台值守」相关文字或控件。
    render(<SettingsGeneralTab {...theme} />);
    expect(screen.queryByText(/后台值守/)).toBeNull();
    expect(screen.queryByLabelText("后台值守（开机自启）开关")).toBeNull();
  });
});

/**
 * 字号档位：与主题同构的一组按钮，但**受平台影响**——配对手机默认小一档。
 *
 * 组件本身不探测平台（`<html data-mobile>` 只能有一个设置者），只渲染宿主给的
 * 当前档并把选择报回去。哪个默认、写到哪个键，全在 `useSettingsState`。
 */
describe("SettingsGeneralTab font size", () => {
  const base = {
    theme: "dark" as const,
    onThemeChange: () => {},
  };

  it("renders the three tiers and marks the current one", () => {
    render(
      <SettingsGeneralTab {...base} fontScale="small" onFontScaleChange={() => {}} />,
    );
    const small = screen.getByRole("button", { name: "小" });
    expect(small.getAttribute("aria-pressed")).toBe("true");
    expect(
      screen.getByRole("button", { name: "标准" }).getAttribute("aria-pressed"),
    ).toBe("false");
    expect(
      screen.getByRole("button", { name: "大" }).getAttribute("aria-pressed"),
    ).toBe("false");
  });

  it("reports the chosen tier", () => {
    const onFontScaleChange = vi.fn();
    render(
      <SettingsGeneralTab
        {...base}
        fontScale="standard"
        onFontScaleChange={onFontScaleChange}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "大" }));
    expect(onFontScaleChange).toHaveBeenCalledWith("large");
  });

  it("says the choice only affects this device", () => {
    // 档位按平台各存一份，用户在桌面上选了「大」不会改变手机上的观感。
    // 不写清楚会让用户以为这是全局设置。
    render(
      <SettingsGeneralTab {...base} fontScale="standard" onFontScaleChange={() => {}} />,
    );
    expect(screen.getByText(/只影响这台设备/)).toBeTruthy();
  });

  it("hides the font section when the host does not offer it", () => {
    // 只读 / 老宿主没有这个接缝：不渲染一个拨不动的控件。
    render(<SettingsGeneralTab {...base} />);
    expect(screen.queryByRole("button", { name: "大" })).toBeNull();
  });
});

/**
 * 语言：三态偏好（跟随系统 / 简体中文 / English），与主题、字号同一套分段按钮。
 *
 * 原生语言名（简体中文 / English）在两种界面语言下都保持原生写法——用户在自己
 * 读不懂的界面里也要能认出母语选项。只有「跟随系统」这一项随界面语言翻译。
 */
describe("SettingsGeneralTab language", () => {
  const base = {
    theme: "dark" as const,
    onThemeChange: () => {},
  };
  /**
   * 页面上有两组「跟随系统」（主题与语言各一组），按文字查会撞车——这正是
   * 分节标记的用处：语言用例只在自己那一节里找按钮。
   */
  const languageSection = () => {
    const el = document.querySelector<HTMLElement>('[data-settings-section="language"]');
    if (el === null) throw new Error("language section not rendered");
    return within(el);
  };

  it("renders the three choices and marks the active preference", () => {
    render(
      <SettingsGeneralTab
        {...base}
        language="zh-CN"
        onLanguageChange={() => {}}
      />,
    );
    const section = languageSection();
    expect(section.getByText("语言")).toBeTruthy();
    for (const [label, pressed] of [
      ["跟随系统", "false"],
      ["简体中文", "true"],
      ["English", "false"],
    ]) {
      expect(
        section.getByRole("button", { name: label }).getAttribute("aria-pressed"),
      ).toBe(pressed);
    }
  });

  it("reports the chosen language", () => {
    const onLanguageChange = vi.fn();
    render(
      <SettingsGeneralTab
        {...base}
        language="auto"
        onLanguageChange={onLanguageChange}
      />,
    );
    fireEvent.click(languageSection().getByRole("button", { name: "English" }));
    expect(onLanguageChange).toHaveBeenCalledWith("en");
    fireEvent.click(languageSection().getByRole("button", { name: "简体中文" }));
    expect(onLanguageChange).toHaveBeenCalledWith("zh-CN");
  });

  it("explains that the system option follows the OS language", () => {
    render(
      <SettingsGeneralTab {...base} language="auto" onLanguageChange={() => {}} />,
    );
    expect(languageSection().getByText(/根据操作系统语言/)).toBeTruthy();
  });

  it("hides the language section when the host does not offer it", () => {
    render(<SettingsGeneralTab {...base} />);
    expect(screen.queryByText("语言")).toBeNull();
    expect(
      document.querySelector('[data-settings-section="language"]'),
    ).toBeNull();
  });

  it("renders the whole tab in English under an English provider", () => {
    render(
      <I18nProvider language="en">
        <SettingsGeneralTab
          theme="auto"
          onThemeChange={() => {}}
          fontScale="standard"
          onFontScaleChange={() => {}}
          language="en"
          onLanguageChange={() => {}}
        />
      </I18nProvider>,
    );
    const heading = (text: string) =>
      screen.getAllByText(text).length > 0;

    expect(heading("Theme")).toBe(true);
    expect(heading("System")).toBe(true);
    expect(heading("Dark")).toBe(true);
    expect(heading("Light")).toBe(true);
    expect(heading("Font Size")).toBe(true);
    expect(heading("Small")).toBe(true);
    expect(heading("Standard")).toBe(true);
    expect(heading("Large")).toBe(true);
    expect(heading("Language")).toBe(true);
    // 原生语言名不随界面语言变化。
    expect(screen.getByRole("button", { name: "简体中文" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "English" })).toBeTruthy();
    // 中文文案必须一个不剩。
    expect(screen.queryByText("主题")).toBeNull();
    expect(screen.queryByText("字体大小")).toBeNull();
  });
});

describe("SettingsGeneralTab about / version", () => {
  const base = {
    theme: "dark" as const,
    onThemeChange: () => {},
  };

  const aboutSection = () => {
    const el = document.querySelector<HTMLElement>('[data-settings-section="about"]');
    if (el === null) throw new Error("about section not rendered");
    return within(el);
  };

  it("hides the about section when appVersion is omitted or blank", () => {
    render(<SettingsGeneralTab {...base} />);
    expect(document.querySelector('[data-settings-section="about"]')).toBeNull();

    cleanup();
    render(<SettingsGeneralTab {...base} appVersion="   " />);
    expect(document.querySelector('[data-settings-section="about"]')).toBeNull();
  });

  it("renders the normalized app version without a build badge on release builds", () => {
    render(
      <SettingsGeneralTab {...base} appVersion="0.1.26" buildKind="release" />,
    );
    const section = aboutSection();
    expect(section.getByText("关于")).toBeTruthy();
    expect(section.getByText("应用版本")).toBeTruthy();
    expect(section.getByText("v0.1.26")).toBeTruthy();
    expect(section.queryByText("dev")).toBeNull();
  });

  it("renders a dev badge when buildKind is dev", () => {
    render(<SettingsGeneralTab {...base} appVersion="v0.1.26" buildKind="dev" />);
    const section = aboutSection();
    expect(section.getByText("v0.1.26")).toBeTruthy();
    expect(section.getByText("dev")).toBeTruthy();
  });

  it("renders English labels under an English provider", () => {
    render(
      <I18nProvider language="en">
        <SettingsGeneralTab {...base} appVersion="0.1.26" buildKind="release" />
      </I18nProvider>,
    );
    const section = aboutSection();
    expect(section.getByText("About")).toBeTruthy();
    expect(section.getByText("Version")).toBeTruthy();
    expect(section.getByText("v0.1.26")).toBeTruthy();
  });
});
