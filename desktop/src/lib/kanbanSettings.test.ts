import { describe, expect, it, vi } from "vitest";
import {
  parseDays,
  parseKanbanSettings,
  readKanbanSettings,
  renderDays,
  validateDefaultMaxTasks,
  validateKanbanSettings,
  validateKanbanWindows,
  writeKanbanSettings,
  writeKanbanSettingsPatch,
} from "./kanbanSettings";

describe("kanbanSettings days helpers", () => {
  it("parses ranges and lists into 7 weekday flags", () => {
    expect(parseDays("Mon-Fri")).toEqual([true, true, true, true, true, false, false]);
    expect(parseDays("Sat,Sun")).toEqual([false, false, false, false, false, true, true]);
    expect(parseDays("Mon,Wed-Fri")).toEqual([true, false, true, true, true, false, false]);
  });

  it("renders weekday flags back into compressed ranges", () => {
    expect(renderDays([true, true, true, true, true, false, false])).toBe("Mon-Fri");
    expect(renderDays([false, false, false, false, false, true, true])).toBe("Sat,Sun");
    expect(renderDays([true, false, true, true, true, false, false])).toBe("Mon,Wed-Fri");
  });
});

describe("validateKanbanSettings", () => {
  it("accepts zero limits and 24:00 end time", () => {
    expect(
      validateKanbanSettings({
        auto_merge: false,
        default_max_tasks: 0,
        windows: [
          { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
          { days: "Mon-Fri", start: "09:00", end: "24:00", all_day: false, max_tasks: 0 },
        ],
      }),
    ).toBeNull();
  });

  it("rejects start >= end, invalid time format, empty days, and out-of-range limits", () => {
    expect(
      validateKanbanSettings({
        auto_merge: false,
        default_max_tasks: -1,
        windows: [],
      }),
    ).toContain("默认并发数");
    expect(
      validateKanbanSettings({
        auto_merge: false,
        default_max_tasks: 3,
        windows: [{ days: "", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("至少选择一天");
    expect(
      validateKanbanSettings({
        auto_merge: false,
        default_max_tasks: 3,
        windows: [{ days: "Mon", start: "12:00", end: "09:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("早于结束时间");
    expect(
      validateKanbanSettings({
        auto_merge: false,
        default_max_tasks: 3,
        windows: [{ days: "Mon", start: "24:00", end: "24:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("开始时间");
  });
});

describe("parseKanbanSettings & RPC wrappers", () => {
  it("normalizes partial/malformed payloads safely", () => {
    const parsed = parseKanbanSettings({
      default_max_tasks: 0,
      effective_limit: 5,
      running_sessions: 2,
      windows: [
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
        "bad-entry",
      ],
    });
    expect(parsed).toEqual({
      auto_merge: false,
      default_max_tasks: 0,
      effective_limit: 5,
      running_sessions: 2,
      windows: [{ days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 }],
    });
  });

  it("parses auto_merge safely and sends it on write", async () => {
    expect(parseKanbanSettings({}).auto_merge).toBe(false);
    expect(parseKanbanSettings({ auto_merge: "yes" }).auto_merge).toBe(false);
    expect(parseKanbanSettings({ auto_merge: true }).auto_merge).toBe(true);

    const call = vi.fn().mockResolvedValue({
      default_max_tasks: 3,
      windows: [],
      auto_merge: true,
      effective_limit: 3,
      running_sessions: 0,
    });
    await writeKanbanSettings(call, {
      default_max_tasks: 3,
      windows: [],
      auto_merge: true,
    });
    expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
      default_max_tasks: 3,
      windows: [],
      auto_merge: true,
    });
  });

  it("invokes kanban/settingsRead and kanban/settingsWrite", async () => {
    const call = vi.fn().mockResolvedValue({
      default_max_tasks: 2,
      windows: [],
      effective_limit: 2,
      running_sessions: 1,
    });
    await readKanbanSettings(call);
    expect(call).toHaveBeenCalledWith("kanban/settingsRead", {});

    await writeKanbanSettings(call, { default_max_tasks: 0, windows: [], auto_merge: false });
    expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
      default_max_tasks: 0,
      windows: [],
      auto_merge: false,
    });
  });
});

describe("parseKanbanSettings all-day windows", () => {
  it("keeps an all_day window serialized with 24:00 boundaries", () => {
    const parsed = parseKanbanSettings({
      default_max_tasks: 10,
      windows: [
        { days: "Sat,Sun", start: "24:00", end: "24:00", all_day: true, max_tasks: 10 },
      ],
    });
    expect(parsed.windows).toEqual([
      { days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 10 },
    ]);
  });

  it("keeps an all_day window with empty times by normalizing them", () => {
    const parsed = parseKanbanSettings({
      windows: [{ days: "Mon-Fri", start: "", end: "", all_day: true, max_tasks: 5 }],
    });
    expect(parsed.windows).toEqual([
      { days: "Mon-Fri", start: "00:00", end: "24:00", all_day: true, max_tasks: 5 },
    ]);
  });

  it("still drops a non-all-day window with invalid times", () => {
    const parsed = parseKanbanSettings({
      windows: [
        { days: "Mon", start: "25:00", end: "09:00", all_day: false, max_tasks: 2 },
        { days: "Tue", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 },
      ],
    });
    expect(parsed.windows).toEqual([
      { days: "Tue", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 },
    ]);
  });
});

describe("parseKanbanSettings round-trips", () => {
  it("keeps a midnight-start non-all-day window unchanged", () => {
    const parsed = parseKanbanSettings({
      windows: [
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
      ],
    });
    expect(parsed.windows).toEqual([
      { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
    ]);
  });

  it("normalizes a 24:00 start on a non-all-day window to 00:00 instead of dropping it", () => {
    const parsed = parseKanbanSettings({
      windows: [
        { days: "Mon-Fri", start: "24:00", end: "09:00", all_day: false, max_tasks: 5 },
      ],
    });
    expect(parsed.windows).toEqual([
      { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
    ]);
  });

  it("round-trips an all_day window serialized with 24:00 boundaries", () => {
    const parsed = parseKanbanSettings({
      windows: [
        { days: "Sat,Sun", start: "24:00", end: "24:00", all_day: true, max_tasks: 10 },
      ],
    });
    expect(parsed.windows).toEqual([
      { days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 10 },
    ]);
  });

  it("drops rows whose days parse to nothing (reversed range or unknown name)", () => {
    const parsed = parseKanbanSettings({
      windows: [
        { days: "Fri-Mon", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 },
        { days: "Foo", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 },
        { days: "Mon", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 },
      ],
    });
    expect(parsed.windows).toEqual([
      { days: "Mon", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 },
    ]);
  });
});

describe("granular validators and partial patch write", () => {
  it("validates default_max_tasks and windows independently", () => {
    expect(validateDefaultMaxTasks(0)).toBeNull();
    expect(validateDefaultMaxTasks(65535)).toBeNull();
    expect(validateDefaultMaxTasks(-1)).toContain("默认并发数");
    expect(validateDefaultMaxTasks(Number.NaN)).toContain("默认并发数");

    expect(
      validateKanbanWindows([
        { days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 },
      ]),
    ).toBeNull();
    expect(
      validateKanbanWindows([
        { days: "Mon", start: "12:00", end: "09:00", all_day: false, max_tasks: 2 },
      ]),
    ).toContain("早于结束时间");
  });

  it("sends only defined keys in writeKanbanSettingsPatch", async () => {
    const call = vi.fn().mockResolvedValue({
      default_max_tasks: 3,
      windows: [],
      auto_merge: true,
      effective_limit: 3,
      running_sessions: 0,
    });

    await writeKanbanSettingsPatch(call, { auto_merge: true });
    expect(call).toHaveBeenLastCalledWith("kanban/settingsWrite", { auto_merge: true });

    await writeKanbanSettingsPatch(call, { default_max_tasks: 0 });
    expect(call).toHaveBeenLastCalledWith("kanban/settingsWrite", { default_max_tasks: 0 });

    await writeKanbanSettingsPatch(call, {
      windows: [{ days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 8 }],
    });
    expect(call).toHaveBeenLastCalledWith("kanban/settingsWrite", {
      windows: [{ days: "Sat,Sun", start: "00:00", end: "24:00", all_day: true, max_tasks: 8 }],
    });
  });
});
