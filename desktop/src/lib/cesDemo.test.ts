import { describe, expect, it, vi } from "vitest";
import {
  CES_DEMO_KEY,
  cesDemoFromSettings,
  parseCesDemo,
  writeCesDemo,
} from "./cesDemo";
import { RPC } from "./routes";

describe("cesDemo helpers", () => {
  it("parses only strict boolean true", () => {
    expect(parseCesDemo(true)).toBe(true);
    expect(parseCesDemo(false)).toBe(false);
    expect(parseCesDemo("true")).toBe(false);
    expect(parseCesDemo(1)).toBe(false);
    expect(parseCesDemo(null)).toBe(false);
    expect(parseCesDemo(undefined)).toBe(false);
  });

  it("extracts ces_demo_enabled from settings payload with fail-closed fallback", () => {
    expect(cesDemoFromSettings({ [CES_DEMO_KEY]: true })).toBe(true);
    expect(cesDemoFromSettings({ [CES_DEMO_KEY]: false })).toBe(false);
    expect(cesDemoFromSettings({})).toBe(false);
    expect(cesDemoFromSettings(null)).toBe(false);
  });

  it("writes ces_demo_enabled via ui/settings/write", async () => {
    const call = vi.fn().mockResolvedValue({ ok: true });
    await writeCesDemo(call, true);
    expect(call).toHaveBeenCalledWith(RPC.uiSettingsWrite, {
      [CES_DEMO_KEY]: true,
    });
  });
});
