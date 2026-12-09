/** @vitest-environment jsdom */
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { zhCN } from "./zh-CN";
import { en } from "./en";
import { zhCommon } from "./messages/zh/common";
import { zhSettingsGeneral } from "./messages/zh/settings-general";
import { zhSettings } from "./messages/zh/settings";
import { zhShell } from "./messages/zh/shell";
import { zhCards } from "./messages/zh/cards";
import { zhKanban } from "./messages/zh/kanban";
import { I18nProvider, getActiveLocale, setActiveLocale, t, useI18n } from "./index";

function Sample() {
  const { t: tr, locale } = useI18n();
  return <div data-locale={locale}>{tr("settings.general.language")}</div>;
}

/** No provider: the module-level locale must still serve the component. */
function Bare() {
  const { t: tr, locale } = useI18n();
  return <div data-locale={locale}>{tr("settings.general.language")}</div>;
}

describe("i18n", () => {
  afterEach(() => {
    cleanup();
    setActiveLocale("zh-CN");
    document.documentElement.lang = "";
  });

  it("keeps zh-CN and en dictionaries aligned in keys, non-empty values, and placeholders", () => {
    const zhKeys = Object.keys(zhCN).sort();
    const enKeys = Object.keys(en).sort();
    expect(enKeys).toEqual(zhKeys);

    const placeholders = (text: string) =>
      [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();

    for (const key of zhKeys as Array<keyof typeof zhCN>) {
      expect(zhCN[key].trim().length, `zhCN.${key} must be non-empty`).toBeGreaterThan(0);
      expect(en[key].trim().length, `en.${key} must be non-empty`).toBeGreaterThan(0);
      expect(
        placeholders(en[key]),
        `placeholder mismatch for ${key}`,
      ).toEqual(placeholders(zhCN[key]));
    }
  });

  /**
   * 防止跨任务 key 冲突：聚合器用对象展开，同一 key 出现在两个领域模块时后者
   * 静默覆盖前者——两边的文案都"存在"，但只有一个能渲染出来，而 key 对齐测试
   * 看不出来。用「总数 == 各模块之和」把重复暴露成失败。
   */
  it("has no key defined in more than one domain module", () => {
    const modules = [
      zhCommon,
      zhSettingsGeneral,
      zhSettings,
      zhShell,
      zhCards,
      zhKanban,
    ];
    const sum = modules.reduce<number>((n, m) => n + Object.keys(m).length, 0);
    expect(Object.keys(zhCN).length).toBe(sum);
  });

  it("interpolates placeholders and switches locale via I18nProvider", () => {
    expect(t("settings.general.language", undefined, "zh-CN")).toBe("语言");
    expect(t("settings.general.language", undefined, "en")).toBe("Language");

    const { rerender } = render(
      <I18nProvider language="zh-CN">
        <Sample />
      </I18nProvider>,
    );
    expect(screen.getByText("语言").getAttribute("data-locale")).toBe("zh-CN");
    expect(document.documentElement.lang).toBe("zh-CN");

    rerender(
      <I18nProvider language="en">
        <Sample />
      </I18nProvider>,
    );
    expect(screen.getByText("Language").getAttribute("data-locale")).toBe("en");
    expect(document.documentElement.lang).toBe("en");
  });

  it("substitutes named params and leaves unknown placeholders intact", () => {
    expect(t("common.itemCount", { count: 42 }, "zh-CN")).toBe("共 42 项");
    expect(t("common.itemCount", { count: 42 }, "en")).toBe("42 items");
    expect(t("common.itemCount", undefined, "en")).toBe("{count} items");
  });

  it("falls back to the module-level locale outside a provider", () => {
    setActiveLocale("en");
    expect(getActiveLocale()).toBe("en");
    render(<Bare />);
    expect(screen.getByText("Language").getAttribute("data-locale")).toBe("en");
  });

  /**
   * Regression: the provider must align the module-level locale during render, not in
   * an effect. Later `lib/` helpers call the module-level `t()` from a component's
   * render body; with an effect-based sync the first commit after a language switch
   * renders in the old locale and is never re-rendered.
   */
  it("lets a render-time module-level t() see the new locale on the first commit", () => {
    // Snapshot of what the child saw during render, in commit order.
    const seen: Array<{ text: string; lang: string }> = [];
    function ModuleReader() {
      // Deliberately the module-level helper, not `useI18n().t`.
      const text = t("settings.general.language");
      seen.push({ text, lang: document.documentElement.lang });
      return <div>{text}</div>;
    }

    const { rerender } = render(
      <I18nProvider language="zh-CN">
        <ModuleReader />
      </I18nProvider>,
    );
    expect(seen[0]).toEqual({ text: "语言", lang: "zh-CN" });

    seen.length = 0;
    rerender(
      <I18nProvider language="en">
        <ModuleReader />
      </I18nProvider>,
    );

    // The very first render of the new commit must already be English.
    expect(seen[0]).toEqual({ text: "Language", lang: "en" });
    expect(seen.every((s) => s.text === "Language")).toBe(true);
  });

  it("translates kanban UI copy in English as Kanban rather than Board", () => {
    expect(en["sidebar.kanbanRow"]).toBe("Kanban");
    expect(en["sidebar.openKanban"]).toBe("Open Kanban");
    expect(en["sidebar.addKanban"]).toBe("Add Kanban");
    expect(en["sidebar.removeKanban"]).toBe("Remove Kanban");
    expect(en["sidebar.openKanbanAria"]).toBe("Open Kanban for {name}");
    expect(en["app.kanbanAddFailed"]).toBe("Failed to add Kanban: {error}");
    expect(en["app.kanbanRemoveFailed"]).toBe("Failed to remove Kanban: {error}");

    for (const [key, value] of Object.entries(en)) {
      expect(value, `en.${key} should not translate kanban as board`).not.toMatch(/\bboards?\b/i);
    }
  });
});
