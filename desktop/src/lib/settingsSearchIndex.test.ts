import { describe, expect, it } from "vitest";
import {
  buildSettingsSearchIndex,
  searchSettingsEntries,
} from "./settingsSearchIndex";
import type { SettingsTabId } from "../components/SettingsDialog";

const ALL_TABS = new Set<SettingsTabId>([
  "general",
  "features",
  "runtime",
  "remote",
  "models",
  "skills",
  "mcp",
  "websearch",
  "kanban",
  "tags",
  "flags",
]);

describe("settingsSearchIndex", () => {
  it("finds runtime Level-2 fields by Chinese label, English label, or raw key", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const byZh = searchSettingsEntries(zh, "压缩比例", {
      visibleTabIds: ALL_TABS,
      isMobile: false,
      buildKind: "release",
    });
    expect(byZh.some((e) => e.runtimeGroup === "compact" && e.settingKey === "compact.ratio")).toBe(true);

    const byKey = searchSettingsEntries(zh, "max_turns", {
      visibleTabIds: ALL_TABS,
      isMobile: false,
      buildKind: "release",
    });
    expect(byKey[0]?.runtimeGroup).toBe("agent");
    expect(byKey[0]?.settingKey).toBe("agent.max_turns");
  });

  it("filters out desktop-only entries on mobile and dev-only entries on release", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const mobileTui = searchSettingsEntries(zh, "终端通知", {
      visibleTabIds: ALL_TABS,
      isMobile: true,
      buildKind: "release",
    });
    expect(mobileTui).toHaveLength(0);

    const releaseFlags = searchSettingsEntries(zh, "实验功能", {
      visibleTabIds: new Set<SettingsTabId>(["general", "runtime"]),
      isMobile: false,
      buildKind: "release",
    });
    expect(releaseFlags).toHaveLength(0);
  });

  it("ranks exact title matches ahead of keyword-only matches", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const results = searchSettingsEntries(zh, "看板", {
      visibleTabIds: ALL_TABS,
      isMobile: false,
      buildKind: "release",
    });
    expect(results[0]?.tabId).toBe("kanban");
  });

  it("indexes every tab exactly once and every runtime field", () => {
    const entries = buildSettingsSearchIndex("zh-CN");

    for (const tabId of ALL_TABS) {
      const tabEntries = entries.filter((e) => e.id === `tab.${tabId}`);
      expect(tabEntries, `tab entry for ${tabId}`).toHaveLength(1);
      expect(tabEntries[0]?.tabId).toBe(tabId);
      expect(tabEntries[0]?.title).not.toBe("");
    }

    const fieldKeys = entries
      .filter((e) => e.runtimeGroup !== undefined && e.settingKey?.includes("."))
      .map((e) => e.settingKey)
      .sort();
    expect(fieldKeys).toEqual(
      [
        "agent.max_turns",
        "agent.max_direct_children",
        "agent.max_resident_subagents",
        "agent.system_prompt",
        "agent.skills_catalog_budget",
        "compact.ratio",
        "compact.max_context_length",
        "compact.user_budget_tokens",
        "compact.tool_budget_tokens",
        "vision.max_history_images",
        "vision.max_image_dimension",
        "tui.notifications",
        "tui.terminal_title",
        "tui.notification_method",
        "tui.notification_condition",
        "startup.sandbox",
        "power.prevent_idle_sleep",
        "power.idle_grace_minutes",
        "power.remote_touch_minutes",
      ].sort(),
    );

    // 6 个 Runtime 分组都在索引里，且标题非空。
    const groups = entries
      .filter((e) => e.runtimeGroup !== undefined && !e.settingKey?.includes("."))
      .map((e) => e.runtimeGroup)
      .sort();
    expect(groups).toEqual(["agent", "compact", "power", "startup", "tui", "vision"]);
  });

  it("gives every entry a unique id and a non-empty title", () => {
    for (const locale of ["zh-CN", "en"] as const) {
      const entries = buildSettingsSearchIndex(locale);
      const ids = new Set(entries.map((e) => e.id));
      expect(ids.size).toBe(entries.length);
      for (const entry of entries) {
        expect(entry.title.length, `empty title for ${entry.id}`).toBeGreaterThan(0);
      }
    }
  });

  it("localizes titles and keeps both languages searchable", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const en = buildSettingsSearchIndex("en");

    const enTitle = en.find((e) => e.settingKey === "compact.ratio")?.title;
    const zhTitle = zh.find((e) => e.settingKey === "compact.ratio")?.title;
    expect(enTitle).not.toBe(zhTitle);
    expect(enTitle).not.toBe("");

    // 英文界面下搜英文标签，与中文界面下搜中文标签，命中的是同一条目。
    const opts = { visibleTabIds: ALL_TABS, isMobile: false, buildKind: "release" } as const;
    const hitEn = searchSettingsEntries(en, "compaction trigger ratio", opts);
    const hitZh = searchSettingsEntries(zh, "压缩触发占比", opts);
    expect(hitEn[0]?.settingKey).toBe("compact.ratio");
    expect(hitZh[0]?.settingKey).toBe("compact.ratio");
  });

  it("marks tui entries desktop-only and flags entries dev-only", () => {
    const entries = buildSettingsSearchIndex("zh-CN");
    const tui = entries.filter((e) => e.runtimeGroup === "tui");
    expect(tui.length).toBeGreaterThan(0);
    expect(tui.every((e) => e.desktopOnly === true)).toBe(true);

    const flagEntries = entries.filter((e) => e.tabId === "flags");
    expect(flagEntries.length).toBeGreaterThan(0);
    expect(flagEntries.every((e) => e.devOnly === true)).toBe(true);

    const opts = { visibleTabIds: ALL_TABS, isMobile: false, buildKind: "dev" } as const;
    const devFlags = searchSettingsEntries(entries, "实验功能", opts);
    expect(devFlags.some((e) => e.tabId === "flags")).toBe(true);
  });

  it("returns nothing for a blank query and requires every token to match", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const opts = { visibleTabIds: ALL_TABS, isMobile: false, buildKind: "release" } as const;
    expect(searchSettingsEntries(zh, "   ", opts)).toHaveLength(0);

    expect(searchSettingsEntries(zh, "看板 自动合并", opts)[0]?.settingKey).toBe("kanban.autoMerge");
    expect(searchSettingsEntries(zh, "看板 不存在的词", opts)).toHaveLength(0);
  });

  it("hides entries whose tab is not visible", () => {
    const zh = buildSettingsSearchIndex("zh-CN");
    const results = searchSettingsEntries(zh, "自动合并", {
      visibleTabIds: new Set<SettingsTabId>(["general"]),
      isMobile: false,
      buildKind: "release",
    });
    expect(results).toHaveLength(0);
  });
});
