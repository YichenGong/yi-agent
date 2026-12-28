import { describe, expect, it } from "vitest";

import type { KanbanCard } from "./kanbanColumns";
import {
  activityLevel,
  buildActivityHeatmap,
  formatLocalDateKey,
  parseKanbanActivity,
} from "./kanbanActivity";

function makeCard(overrides: Partial<KanbanCard> = {}): KanbanCard {
  return {
    id: "card-1",
    title: "Card 1",
    state: "done",
    column: "done",
    kind: "implementation",
    stale: false,
    merging: false,
    dependsOn: [],
    dependencyItems: [],
    blockedBy: [],
    dependents: [],
    ...overrides,
  };
}

describe("activityLevel", () => {
  it("returns 0 when count is 0 or negative", () => {
    expect(activityLevel(0, 0)).toBe(0);
    expect(activityLevel(0, 10)).toBe(0);
    expect(activityLevel(-1, 5)).toBe(0);
  });

  it("maps directly 1..4 when maxCount <= 4", () => {
    expect(activityLevel(1, 1)).toBe(1);
    expect(activityLevel(1, 3)).toBe(1);
    expect(activityLevel(2, 3)).toBe(2);
    expect(activityLevel(3, 3)).toBe(3);
    expect(activityLevel(4, 4)).toBe(4);
  });

  it("buckets proportionally into 1..4 when maxCount > 4", () => {
    expect(activityLevel(1, 8)).toBe(1);
    expect(activityLevel(2, 8)).toBe(1);
    expect(activityLevel(3, 8)).toBe(2);
    expect(activityLevel(4, 8)).toBe(2);
    expect(activityLevel(5, 8)).toBe(3);
    expect(activityLevel(6, 8)).toBe(3);
    expect(activityLevel(7, 8)).toBe(4);
    expect(activityLevel(8, 8)).toBe(4);
  });
});

describe("parseKanbanActivity", () => {
  it("extracts valid YYYY-MM-DD positive integer entries from board.activity.days", () => {
    const days = parseKanbanActivity(
      {
        activity: {
          days: {
            "2026-12-28": 3,
            "2026-01-01": 1,
            "bad-date": 5,
            "2026-02-02": 0,
            "2026-02-03": -2,
            "2026-02-04": "4",
          },
        },
      },
      [],
    );
    expect(days).toEqual({
      "2026-12-28": 3,
      "2026-01-01": 1,
    });
  });

  it("falls back to visible implementation cards when activity field is absent (legacy daemon)", () => {
    const d1 = new Date(2026, 11, 20, 10, 0, 0);
    const d2 = new Date(2026, 11, 20, 15, 30, 0);
    const key = formatLocalDateKey(d1);

    const days = parseKanbanActivity({}, [
      makeCard({ id: "a", kind: "implementation", enqueuedAt: d1.toISOString() }),
      makeCard({ id: "b", kind: "implementation", enqueuedAt: d2.toISOString() }),
      makeCard({ id: "m", kind: "merge", enqueuedAt: d1.toISOString() }),
      makeCard({ id: "no-ts", kind: "implementation", enqueuedAt: undefined }),
    ]);

    expect(days).toEqual({ [key]: 2 });
  });
});

describe("buildActivityHeatmap", () => {
  it("builds 53 weeks x 7 rows ending at today with null padding for future days", () => {
    // 2026-12-28 is a Monday (weekday = 1)
    const today = new Date(2026, 11, 28, 12, 0, 0);
    const heatmap = buildActivityHeatmap({ "2026-12-28": 2 }, today);

    expect(heatmap.weeks).toHaveLength(53);
    for (const week of heatmap.weeks) {
      expect(week).toHaveLength(7);
    }

    const lastWeek = heatmap.weeks[52];
    expect(lastWeek[0].date).toBe("2026-12-27");
    expect(lastWeek[1].date).toBe("2026-12-28");
    expect(lastWeek[1].count).toBe(2);
    expect(lastWeek[1].level).toBe(2);
    // Tue..Sat after Monday 2026-12-28 are future padding cells
    for (let d = 2; d <= 6; d += 1) {
      expect(lastWeek[d].date).toBeNull();
      expect(lastWeek[d].count).toBe(0);
      expect(lastWeek[d].level).toBe(0);
    }
  });

  it("computes 365-day summary stats (total, activeDays, longestStreak) accurately", () => {
    const today = new Date(2026, 11, 28, 12, 0, 0);
    const heatmap = buildActivityHeatmap(
      {
        "2026-12-20": 1,
        "2026-12-21": 2,
        "2026-12-22": 3,
        "2026-12-25": 4,
        "2026-12-26": 1,
        // 365 days before 2026-12-28 is 2025-12-29 (inclusive); 2025-12-28 is outside 365-day window
        "2025-12-28": 9,
      },
      today,
    );

    expect(heatmap.summary).toEqual({
      totalSubmissions: 11,
      activeDays: 5,
      longestStreak: 3,
    });
  });

  it("labels every month including one whose 1st falls in week 0", () => {
    // 2026-12-28 (Mon) → gridStart = 2025-12-28 (Sun); 2026-01-01 (Thu) falls in week 0.
    const today = new Date(2026, 11, 28, 12, 0, 0);
    const heatmap = buildActivityHeatmap({}, today);

    expect(heatmap.monthLabels[0]).toEqual({ weekIndex: 0, monthIndex: 0 });
    expect(heatmap.monthLabels.map((label) => label.monthIndex)).toEqual([
      0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
    ]);
  });

  it("suppresses colliding first month label when next month starts within 3 columns", () => {
    // 2026-12-15 (Tue) → gridStart = 2025-12-14 (Sun); 2026-01-01 falls in week 2,
    // so the week-0 December label (gap 2 < 3) must be dropped.
    const today = new Date(2026, 11, 15, 12, 0, 0);
    const heatmap = buildActivityHeatmap({}, today);

    expect(heatmap.monthLabels[0]).toEqual({ weekIndex: 2, monthIndex: 0 });
    for (let i = 1; i < heatmap.monthLabels.length; i += 1) {
      const gap =
        heatmap.monthLabels[i].weekIndex - heatmap.monthLabels[i - 1].weekIndex;
      expect(gap).toBeGreaterThanOrEqual(3);
    }
  });
});
