/**
 * 英文字典。类型是 `Record<MessageKey, string>`，与 `zh-CN.ts` 的 key 集合被
 * `tsc` 强制对齐——漏翻或多出 key 都会编译失败。
 *
 * 原生语言名（`简体中文`、`English`）在两个字典里都保持原生写法，见
 * `settings.general.language.*`。品牌名 `Yi-Agent`、斜杠命令名等不翻译。
 */
import type { MessageKey } from "./zh-CN";
import { enCommon } from "./messages/en/common";

export const en: Record<MessageKey, string> = {
  ...enCommon,
  // —— Common ——
  "common.ok": "OK",
  "common.cancel": "Cancel",
  "common.save": "Save",
  "common.delete": "Delete",
  "common.close": "Close",
  "common.retry": "Retry",
  "common.copy": "Copy",
  "common.copied": "Copied",
  "common.loading": "Loading…",
  "common.search": "Search",
  "common.refresh": "Refresh",
  "common.none": "None",
  "common.unknown": "Unknown",
  "common.enabled": "On",
  "common.disabled": "Off",
  "common.itemCount": "{count} items",

  // —— Settings: tabs ——
  "settings.tabs.general": "General",
  "settings.tabs.models": "Models",
  "settings.tabs.runtime": "Runtime",
  "settings.tabs.features": "Features",
  "settings.tabs.skills": "Skills",
  "settings.tabs.mcp": "MCP",
  "settings.tabs.webSearch": "Web Search",
  "settings.tabs.remote": "Remote",
  "settings.tabs.tags": "Tags",
  "settings.tabs.flags": "Flags",

  // —— Settings: general ——
  "settings.general.theme": "Theme",
  "settings.general.theme.auto": "System",
  "settings.general.theme.dark": "Dark",
  "settings.general.theme.light": "Light",
  "settings.general.fontSize": "Font Size",
  "settings.general.fontSize.small": "Small",
  "settings.general.fontSize.standard": "Standard",
  "settings.general.fontSize.large": "Large",
  "settings.general.language": "Language",
  "settings.general.language.auto": "System",
  "settings.general.language.hint":
    "When set to System, switches automatically between Simplified Chinese and English based on your OS language.",

  // —— Sidebar ——
  "sidebar.newThread": "New session",
  "sidebar.search": "Search sessions",

  // —— Chat / input ——
  "chat.send": "Send",
  "chat.stop": "Stop",
  "chat.placeholder": "Type a message, press Enter to send",

  // —— Kanban ——
  "kanban.title": "Kanban",
  "kanban.empty": "No tasks",

  // —— Dynamic Island ——
  "island.running": "Running",
  "island.finished": "Finished",
};
