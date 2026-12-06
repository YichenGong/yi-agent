import { describe, expect, it, vi } from "vitest";
import {
  parseDays,
  parseKanbanSettings,
  readKanbanSettings,
  renderDays,
  validateKanbanSettings,
  writeKanbanSettings,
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
      validateKanbanSettings({ default_max_tasks: -1, windows: [] }),
    ).toContain("默认并发数");
    expect(
      validateKanbanSettings({
        default_max_tasks: 3,
        windows: [{ days: "", start: "00:00", end: "09:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("至少选择一天");
    expect(
      validateKanbanSettings({
        default_max_tasks: 3,
        windows: [{ days: "Mon", start: "12:00", end: "09:00", all_day: false, max_tasks: 2 }],
      }),
    ).toContain("早于结束时间");
    expect(
      validateKanbanSettings({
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
      default_max_tasks: 0,
      effective_limit: 5,
      running_sessions: 2,
      windows: [{ days: "Mon-Fri", start: "00:00", end: "09:00", all_day: false, max_tasks: 5 }],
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

    await writeKanbanSettings(call, { default_max_tasks: 0, windows: [] });
    expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
      default_max_tasks: 0,
      windows: [],
    });
  });
});
