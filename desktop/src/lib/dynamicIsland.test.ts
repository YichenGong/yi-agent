import { describe, expect, it } from "vitest";
import {
  DYNAMIC_ISLAND_KEY,
  dynamicIslandFromSettings,
  parseDynamicIsland,
  writeDynamicIsland,
  type HostSettingsCall,
} from "./dynamicIsland";

describe("parseDynamicIsland", () => {
  it("defaults to off for anything that is not the boolean true", () => {
    // 缺省必须是**关**：旧实验开关用户升级后不该莫名其妙冒出浮窗。
    for (const raw of [undefined, null, false, 0, 1, "true", "yes", {}, []]) {
      expect(parseDynamicIsland(raw)).toBe(false);
    }
  });

  it("accepts only a real true", () => {
    expect(parseDynamicIsland(true)).toBe(true);
  });
});

describe("dynamicIslandFromSettings", () => {
  it("treats a missing settings payload as off", () => {
    expect(dynamicIslandFromSettings(undefined)).toBe(false);
    expect(dynamicIslandFromSettings(null)).toBe(false);
    expect(dynamicIslandFromSettings({})).toBe(false);
  });

  it("reads the boolean out of a settings response", () => {
    expect(dynamicIslandFromSettings({ [DYNAMIC_ISLAND_KEY]: true })).toBe(true);
    expect(dynamicIslandFromSettings({ [DYNAMIC_ISLAND_KEY]: false })).toBe(false);
  });

  it("falls back to off for a non-boolean value", () => {
    expect(
      dynamicIslandFromSettings({ [DYNAMIC_ISLAND_KEY]: "true" }),
    ).toBe(false);
    expect(dynamicIslandFromSettings({ [DYNAMIC_ISLAND_KEY]: null })).toBe(false);
  });
});

describe("writeDynamicIsland", () => {
  const recorder = () => {
    const calls: Array<[string, unknown]> = [];
    const call: HostSettingsCall = async (method, params) => {
      calls.push([method, params]);
      return { ok: true };
    };
    return { calls, call };
  };

  it("writes the toggle as a ui/settings/write payload", async () => {
    const { calls, call } = recorder();
    await writeDynamicIsland(call, true);
    expect(calls).toEqual([
      ["ui/settings/write", { [DYNAMIC_ISLAND_KEY]: true }],
    ]);
  });

  it("writes the off state too (no optimizer that skips it)", async () => {
    const { calls, call } = recorder();
    await writeDynamicIsland(call, false);
    expect(calls).toEqual([
      ["ui/settings/write", { [DYNAMIC_ISLAND_KEY]: false }],
    ]);
  });
});
