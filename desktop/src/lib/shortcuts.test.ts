import { describe, expect, it } from "vitest";
import {
  MENU_ACTION_EVENT,
  SIDEBAR_COLLAPSED_STORAGE_KEY,
  matchShortcutKeydown,
  parseAppShortcutAction,
  readSidebarCollapsed,
  stepFontScale,
  writeSidebarCollapsed,
} from "./shortcuts";

function keyEvent(overrides: Partial<{
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  isComposing: boolean;
}> = {}) {
  return {
    key: "",
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
    isComposing: false,
    ...overrides,
  };
}

describe("shortcuts pure helpers", () => {
  it("exports the shared menu event channel", () => {
    expect(MENU_ACTION_EVENT).toBe("menu://action");
  });

  it("validates known menu actions and rejects unknown values", () => {
    expect(parseAppShortcutAction("open-settings")).toBe("open-settings");
    expect(parseAppShortcutAction("detail-tab-processes")).toBe("detail-tab-processes");
    expect(parseAppShortcutAction("detail-tab-diff")).toBeNull();
    expect(parseAppShortcutAction("unknown-action")).toBeNull();
    expect(parseAppShortcutAction(42)).toBeNull();
    expect(parseAppShortcutAction(null)).toBeNull();
  });

  it("matches all Command shortcuts", () => {
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true }))).toBe("open-settings");
    expect(matchShortcutKeydown(keyEvent({ key: "n", metaKey: true }))).toBe("new-thread");
    expect(matchShortcutKeydown(keyEvent({ key: "N", metaKey: true, shiftKey: true }))).toBe("open-workspace");
    expect(matchShortcutKeydown(keyEvent({ key: "b", metaKey: true }))).toBe("toggle-sidebar");
    expect(matchShortcutKeydown(keyEvent({ key: "=", metaKey: true }))).toBe("zoom-in");
    expect(matchShortcutKeydown(keyEvent({ key: "+", metaKey: true, shiftKey: true }))).toBe("zoom-in");
    expect(matchShortcutKeydown(keyEvent({ key: "-", metaKey: true }))).toBe("zoom-out");
    expect(matchShortcutKeydown(keyEvent({ key: "0", metaKey: true }))).toBe("zoom-reset");
    expect(matchShortcutKeydown(keyEvent({ key: ".", metaKey: true }))).toBe("stop-turn");
    expect(matchShortcutKeydown(keyEvent({ key: "1", metaKey: true }))).toBe("detail-tab-subagents");
    expect(matchShortcutKeydown(keyEvent({ key: "2", metaKey: true }))).toBe("detail-tab-processes");
    expect(matchShortcutKeydown(keyEvent({ key: "3", metaKey: true }))).toBeNull();
  });

  it("matches the same shortcuts with Ctrl as with Cmd (Windows/Linux)", () => {
    expect(matchShortcutKeydown(keyEvent({ key: ",", ctrlKey: true }))).toBe("open-settings");
    expect(matchShortcutKeydown(keyEvent({ key: "n", ctrlKey: true }))).toBe("new-thread");
    expect(matchShortcutKeydown(keyEvent({ key: "N", ctrlKey: true, shiftKey: true }))).toBe(
      "open-workspace",
    );
    expect(matchShortcutKeydown(keyEvent({ key: "b", ctrlKey: true }))).toBe("toggle-sidebar");
    expect(matchShortcutKeydown(keyEvent({ key: "=", ctrlKey: true }))).toBe("zoom-in");
    expect(matchShortcutKeydown(keyEvent({ key: "-", ctrlKey: true }))).toBe("zoom-out");
    expect(matchShortcutKeydown(keyEvent({ key: "0", ctrlKey: true }))).toBe("zoom-reset");
    expect(matchShortcutKeydown(keyEvent({ key: ".", ctrlKey: true }))).toBe("stop-turn");
    expect(matchShortcutKeydown(keyEvent({ key: "1", ctrlKey: true }))).toBe("detail-tab-subagents");
    expect(matchShortcutKeydown(keyEvent({ key: "2", ctrlKey: true }))).toBe("detail-tab-processes");
    expect(matchShortcutKeydown(keyEvent({ key: "3", ctrlKey: true }))).toBeNull();
  });

  it("ignores keys without Cmd/Ctrl, during IME composition, or with Alt", () => {
    expect(matchShortcutKeydown(keyEvent({ key: "," }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true, isComposing: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true, altKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", metaKey: true, shiftKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: "b", metaKey: true, shiftKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: "f", metaKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", ctrlKey: true, altKey: true }))).toBeNull();
    expect(matchShortcutKeydown(keyEvent({ key: ",", ctrlKey: true, isComposing: true }))).toBeNull();
  });

  it("steps font scale and clamps at both ends", () => {
    expect(stepFontScale("small", "in")).toBe("standard");
    expect(stepFontScale("standard", "in")).toBe("large");
    expect(stepFontScale("large", "in")).toBe("large");
    expect(stepFontScale("large", "out")).toBe("standard");
    expect(stepFontScale("standard", "out")).toBe("small");
    expect(stepFontScale("small", "out")).toBe("small");
  });

  it("reads and writes sidebarCollapsed state safely", () => {
    const map = new Map<string, string>();
    const storage = {
      getItem: (k: string) => map.get(k) ?? null,
      setItem: (k: string, v: string) => {
        map.set(k, v);
      },
    };
    expect(readSidebarCollapsed(storage)).toBe(false);
    writeSidebarCollapsed(true, storage);
    expect(map.get(SIDEBAR_COLLAPSED_STORAGE_KEY)).toBe("1");
    expect(readSidebarCollapsed(storage)).toBe(true);
    writeSidebarCollapsed(false, storage);
    expect(readSidebarCollapsed(storage)).toBe(false);
  });
});
