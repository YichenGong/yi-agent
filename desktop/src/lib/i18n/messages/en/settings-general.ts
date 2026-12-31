import type { zhSettingsGeneral } from "../zh/settings-general";

export const enSettingsGeneral: Record<keyof typeof zhSettingsGeneral, string> = {
  "settings.general.appearance": "Appearance",
  "settings.general.theme": "Theme",
  "settings.general.theme.auto": "System",
  "settings.general.theme.dark": "Dark",
  "settings.general.theme.light": "Light",
  "settings.general.theme.hint":
    "You can also ask Yi-Agent to switch themes in chat, e.g. \"switch to light\" or \"follow the system theme\".",
  "settings.general.fontSize": "Font Size",
  "settings.general.fontSize.small": "Small",
  "settings.general.fontSize.standard": "Standard",
  "settings.general.fontSize.large": "Large",
  "settings.general.fontSize.hint":
    "Affects this device only; the desktop and the phone each remember their own setting.",
  "settings.general.language": "Language",
  "settings.general.language.auto": "System",
  "settings.general.language.hint":
    "When set to System, switches automatically between Simplified Chinese and English based on your OS language.",
  "settings.general.about": "About",
  "settings.general.version": "Version",
};
