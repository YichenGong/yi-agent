import type { FontScale } from "./fontScale";

export const MENU_ACTION_EVENT = "menu://action";

export const APP_SHORTCUT_ACTIONS = [
  "open-settings",
  "new-thread",
  "open-workspace",
  "toggle-sidebar",
  "zoom-in",
  "zoom-out",
  "zoom-reset",
  "stop-turn",
  "detail-tab-subagents",
  "detail-tab-diff",
  "detail-tab-processes",
] as const;

export type AppShortcutAction = (typeof APP_SHORTCUT_ACTIONS)[number];

const ACTION_SET: ReadonlySet<string> = new Set(APP_SHORTCUT_ACTIONS);

export function parseAppShortcutAction(value: unknown): AppShortcutAction | null {
  if (typeof value !== "string") return null;
  return ACTION_SET.has(value) ? (value as AppShortcutAction) : null;
}

export interface ShortcutKeyEvent {
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  isComposing: boolean;
}

export function matchShortcutKeydown(e: ShortcutKeyEvent): AppShortcutAction | null {
  if (e.isComposing || e.altKey) return null;
  if (!(e.metaKey || e.ctrlKey)) return null;

  const key = e.key;
  const lower = key.toLowerCase();

  if (key === "," && !e.shiftKey) return "open-settings";
  if (lower === "n") return e.shiftKey ? "open-workspace" : "new-thread";
  if (lower === "b" && !e.shiftKey) return "toggle-sidebar";
  if (key === "=" || key === "+") return "zoom-in";
  if (key === "-" && !e.shiftKey) return "zoom-out";
  if (key === "0" && !e.shiftKey) return "zoom-reset";
  if (key === "." && !e.shiftKey) return "stop-turn";
  if (key === "1" && !e.shiftKey) return "detail-tab-subagents";
  if (key === "2" && !e.shiftKey) return "detail-tab-diff";
  if (key === "3" && !e.shiftKey) return "detail-tab-processes";
  return null;
}

const FONT_SCALE_ORDER: readonly FontScale[] = ["small", "standard", "large"];

export function stepFontScale(current: FontScale, direction: "in" | "out"): FontScale {
  const idx = FONT_SCALE_ORDER.indexOf(current);
  if (idx === -1) return "standard";
  const nextIdx =
    direction === "in"
      ? Math.min(FONT_SCALE_ORDER.length - 1, idx + 1)
      : Math.max(0, idx - 1);
  return FONT_SCALE_ORDER[nextIdx];
}

export const SIDEBAR_COLLAPSED_STORAGE_KEY = "app.sidebarCollapsed";

export function readSidebarCollapsed(
  storage: Pick<Storage, "getItem"> | undefined = globalThis.localStorage,
): boolean {
  try {
    return storage?.getItem(SIDEBAR_COLLAPSED_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

export function writeSidebarCollapsed(
  collapsed: boolean,
  storage: Pick<Storage, "setItem"> | undefined = globalThis.localStorage,
): void {
  try {
    storage?.setItem(SIDEBAR_COLLAPSED_STORAGE_KEY, collapsed ? "1" : "0");
  } catch {
    // Ignore storage write errors in restricted environments.
  }
}
