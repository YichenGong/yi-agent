import type { zhSettings } from "../zh/settings";

export const enSettings: Record<keyof typeof zhSettings, string> = {
  "settings.dialog.title": "Settings",
  "settings.dialog.close": "Close settings",
  "settings.dialog.back": "Back to settings categories",

  "settings.tabs.general": "General",
  "settings.tabs.features": "Features",
  "settings.tabs.runtime": "Runtime",
  "settings.tabs.remote": "Remote",
  "settings.tabs.models": "Models",
  "settings.tabs.skills": "Skills",
  "settings.tabs.mcp": "MCP",
  "settings.tabs.webSearch": "Web Search",
  "settings.tabs.tags": "Tags",
  "settings.tabs.flags": "Flags",
};
