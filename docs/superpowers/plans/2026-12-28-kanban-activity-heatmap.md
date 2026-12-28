# Kanban Yearly Activity Heatmap Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a GitHub-style past-year card submission activity heatmap modal to the desktop project kanban view, backed by full `board.json` history (including archived implementation cards).

**Architecture:** Extend `Board` in `yi-agent-kanban-core` with a pure `submission_activity(today, window_days)` aggregator and expose it as a sparse `activity.days` map on the existing `list` (`kanban/board`) response in `yi-agent-kanban-runner`. On the desktop frontend, build a pure calendar/scale/summary module (`kanbanActivity.ts`), a dual-themed `KanbanActivityModal` component with hover/focus tooltips, and wire an icon trigger into `KanbanHeader` and `ProjectKanban` with graceful fallback for older daemons.

**Tech Stack:** Rust (`yi-agent-kanban-core`, `yi-agent-kanban-runner`, `chrono`, `serde_json`, `cargo nextest`), TypeScript, React 19, Tailwind CSS v4, Vitest + Testing Library.

## Global Constraints

- **Spec reference:** `docs/superpowers/specs/2026-12-28-kanban-activity-heatmap-design.md`
- **Inclusion rule:** Count all `CardKind::Implementation` cards in `board.json` regardless of `archived` or `CardState`; exclude `CardKind::Merge`.
- **Date attribution:** Local timezone (`chrono::Local` on backend, local calendar date on frontend) based on `enqueued_at`, formatted as `YYYY-MM-DD`.
- **Backend window:** `[today - 371 days, today]` inclusive (`window_days = 371`); ignore dates strictly after `today`.
- **Summary window:** Past 365 days inclusive (`[today - 364 days, today]`) for Total Submissions, Active Days, and Longest Streak.
- **Grid shape:** 53 columns (weeks, Sun=row 0 through Sat=row 6) ending at `today`; future cells after `today` are empty/unrendered.
- **Intensity levels (0–4):** `count === 0 -> 0`; if grid `maxCount <= 4`, `Math.min(count, 4)`; else `Math.min(4, Math.max(1, Math.ceil((count / maxCount) * 4)))`.
- **Dual theme:** Define `--heatmap-0` .. `--heatmap-4` and `--heatmap-cell-border` in `desktop/src/index.css` for both `:root` (dark) and `[data-theme="light"]`.
- **No third-party icon/chart libraries:** Use inline SVG and plain HTML/CSS grid.
- **i18n parity:** Every key added to `desktop/src/lib/i18n/messages/zh/kanban.ts` MUST have a matching entry in `desktop/src/lib/i18n/messages/en/kanban.ts` (enforced by TypeScript `Record<keyof typeof zhKanban, string>`).
- **Commit / CI discipline:** Never commit on `main`; work in a worktree, run `cargo fmt --all`, `just ci-fast` (in `yi-agent-rs/`), and `npm test` (in `desktop/`) before committing; do not add `Co-Authored-By` trailers.

---

## File Map

- **Modify:** `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs` — add `Board::submission_activity` and unit tests.
- **Modify:** `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` — include `"activity": { "days": ... }` in `list` JSON payload and add regression test proving archived cards remain counted.
- **Create:** `desktop/src/lib/kanbanActivity.ts` — pure parser (with fallback to visible `cards[]`), 53×7 grid builder, month label layout, intensity level calculation, and 365-day summary stats.
- **Create:** `desktop/src/lib/kanbanActivity.test.ts` — unit tests for `kanbanActivity.ts`.
- **Modify:** `desktop/src/index.css` — add `--heatmap-0`..`--heatmap-4` and `--heatmap-cell-border` for dark and light themes.
- **Modify:** `desktop/src/lib/i18n/messages/zh/kanban.ts` and `desktop/src/lib/i18n/messages/en/kanban.ts` — add zh/en strings for header button, modal title, summary metrics, weekday/month labels, legend, and tooltip.
- **Create:** `desktop/src/components/KanbanActivityModal.tsx` — modal dialog rendering summary bar, 53×7 heatmap grid, hover/focus tooltip, legend, and mobile right-aligned horizontal scroll.
- **Create:** `desktop/src/components/KanbanActivityModal.test.tsx` — component tests for modal rendering, tooltip, keyboard/backdrop close, and empty state.
- **Modify:** `desktop/src/components/KanbanHeader.tsx` & `desktop/src/components/KanbanHeader.test.tsx` — add `onOpenActivity?: () => void` prop and icon button (visible only when `isReadyBoard`).
- **Modify:** `desktop/src/components/ProjectKanban.tsx` & `desktop/src/components/ProjectKanban.test.tsx` — hold `activityOpen` state, reset on project/enabled change, pass `onOpenActivity` to `KanbanHeader`, render `KanbanActivityModal`.

---

### Task 1: Backend `Board::submission_activity` in `yi-agent-kanban-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs`
- Test: `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs` (`mod tests`)

**Interfaces:**
- Consumes: `Board::cards`, `Card::kind` (`CardKind::Implementation`), `Card::enqueued_at` (`DateTime<Local>`).
- Produces:
  ```rust
  pub fn submission_activity(
      &self,
      today: chrono::NaiveDate,
      window_days: u32,
  ) -> std::collections::BTreeMap<String, u32>
  ```

- [ ] **Step 1: Write the failing unit tests in `board.rs`**

Add the following tests inside `mod tests` of `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs`:

```rust
    #[test]
    fn submission_activity_counts_implementation_cards_including_archived_and_excludes_merge() {
        use chrono::{NaiveDate, TimeZone};

        let mut board = Board::new();
        let make_dt = |y, m, d, h| {
            Local
                .with_ymd_and_hms(y, m, d, h, 0, 0)
                .single()
                .expect("valid local datetime")
        };

        // Two implementation cards on the same day; one will be archived.
        board.enqueue(
            CardId::new("impl-1"),
            PathBuf::from("a.spec.md"),
            PathBuf::from("a.plan.md"),
            make_dt(2026, 12, 20, 9),
        );
        board.enqueue(
            CardId::new("impl-2"),
            PathBuf::from("b.spec.md"),
            PathBuf::from("b.plan.md"),
            make_dt(2026, 12, 20, 18),
        );
        board.transition(&CardId::new("impl-1"), CardState::Done).unwrap();
        board.archive(&CardId::new("impl-1")).unwrap();

        // PreQueued card is also a user-submitted implementation card.
        board.enqueue_prequeued(
            CardId::new("pre-1"),
            "Future idea".into(),
            None,
            make_dt(2026, 12, 28, 10),
        );

        // Merge card must be excluded.
        board.enqueue_merge(
            CardId::new("merge-1"),
            "feat/a".into(),
            "main".into(),
            Some(CardId::new("impl-1")),
            make_dt(2026, 12, 20, 20),
        );

        // Out-of-window (too old) and future cards must be ignored.
        board.enqueue(
            CardId::new("too-old"),
            PathBuf::from("old.spec.md"),
            PathBuf::from("old.plan.md"),
            make_dt(2025, 12, 20, 10),
        );
        board.enqueue(
            CardId::new("future"),
            PathBuf::from("fut.spec.md"),
            PathBuf::from("fut.plan.md"),
            make_dt(2026, 12, 29, 10),
        );

        let today = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        let activity = board.submission_activity(today, 371);

        assert_eq!(activity.len(), 2);
        assert_eq!(activity.get("2026-12-20"), Some(&2));
        assert_eq!(activity.get("2026-12-28"), Some(&1));
        assert!(!activity.contains_key("2025-12-20"));
        assert!(!activity.contains_key("2026-12-29"));
    }

    #[test]
    fn submission_activity_on_empty_board_is_empty() {
        let board = Board::new();
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        assert!(board.submission_activity(today, 371).is_empty());
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-kanban-core -E 'test(submission_activity)'
```
Expected: FAIL to compile (`no method named submission_activity found for struct Board`).

- [ ] **Step 3: Implement `Board::submission_activity`**

In `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs`, add `std::collections::BTreeMap` and `chrono::{Duration, NaiveDate}` imports if not already present, and add the method right after `pub fn visible(&self)` inside `impl Board`:

```rust
    /// 按本地自然日（`YYYY-MM-DD`）统计过去 `window_days` 天内（含 `today` 与起点）
    /// 用户提交的实现卡数量，包含已归档及所有状态卡片，排除自动派生的合并卡。
    ///
    /// 返回稀疏映射（仅保留计数 > 0 的日期），键按日期升序排列。
    pub fn submission_activity(
        &self,
        today: chrono::NaiveDate,
        window_days: u32,
    ) -> std::collections::BTreeMap<String, u32> {
        let start = today - chrono::Duration::days(i64::from(window_days));
        let mut counts = std::collections::BTreeMap::new();
        for card in &self.cards {
            if card.kind != CardKind::Implementation {
                continue;
            }
            let day = card.enqueued_at.date_naive();
            if day < start || day > today {
                continue;
            }
            let key = day.format("%Y-%m-%d").to_string();
            *counts.entry(key).or_insert(0) += 1;
        }
        counts
    }
```

- [ ] **Step 4: Run test to verify it passes**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-kanban-core -E 'test(submission_activity)'
```
Expected: PASS (2 tests passed).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs
git commit -m "feat(kanban-core): add Board::submission_activity aggregator"
```

---

### Task 2: Expose `activity.days` in `yi-agent-kanban-runner` `list` payload

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (around line 3718 in `list` JSON construction, plus unit test in `mod tests`)

**Interfaces:**
- Consumes: `Board::submission_activity(today: chrono::NaiveDate, window_days: u32) -> BTreeMap<String, u32>`.
- Produces: Top-level JSON field in `list` response:
  ```json
  "activity": {
    "days": { "YYYY-MM-DD": 3 }
  }
  ```

- [ ] **Step 1: Write the failing test in `yi-agent-kanban-runner/src/service.rs`**

Locate `list_hides_archived_cards_but_archive_due_sweeps_terminal_ones` in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` and add a sibling test right after it:

```rust
    #[test]
    fn list_exposes_submission_activity_including_archived_cards() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let now = chrono::Local::now();
        let today_key = now.date_naive().format("%Y-%m-%d").to_string();

        crate::persist::with_board(&state_dir, |board| {
            board.enqueue(
                CardId::new("active-card"),
                PathBuf::from("a.spec.md"),
                PathBuf::from("a.plan.md"),
                now,
            );
            board.enqueue(
                CardId::new("archived-card"),
                PathBuf::from("b.spec.md"),
                PathBuf::from("b.plan.md"),
                now,
            );
            board
                .transition(&CardId::new("archived-card"), CardState::Done)
                .unwrap();
            board.archive(&CardId::new("archived-card")).unwrap();
            board.enqueue_merge(
                CardId::new("merge-card"),
                "feat/b".into(),
                "main".into(),
                Some(CardId::new("archived-card")),
                now,
            );
            Ok::<_, anyhow::Error>(())
        })
        .unwrap();

        // Use the same list helper as `list_hides_archived_cards_but_archive_due_sweeps_terminal_ones`
        let payload = service_list_json_for_test(&state_dir);
        let cards = payload["cards"].as_array().expect("cards array");
        assert!(
            cards.iter().all(|c| c["id"] != "archived-card"),
            "archived card must stay hidden from cards[]"
        );
        assert_eq!(
            payload["activity"]["days"][&today_key].as_u64(),
            Some(2),
            "activity.days must include both active and archived implementation cards, excluding merge cards"
        );
    }
```

*(Note: Match the exact test harness setup used by `list_hides_archived_cards_but_archive_due_sweeps_terminal_ones` in `service.rs` — inspect lines 4240–4278 before pasting so the helper call matches existing tests.)*

- [ ] **Step 2: Run test to verify it fails**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(list_exposes_submission_activity_including_archived_cards)'
```
Expected: FAIL (`payload["activity"]["days"][&today_key]` is `None`, expected `Some(2)`).

- [ ] **Step 3: Add `"activity"` to `list` JSON in `service.rs`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`, inside the `json!({ ... })` response for `list` (right above `"cards": board.visible()...` around line 3720), add:

```rust
            // 过去一年（53 周 = 371 天）每日实现卡提交计数，包含已归档历史卡，
            // 供桌面端「年度提交活跃度」热力图渲染（稀疏 map，体积通常 < 2 KB）。
            "activity": {
                "days": board.submission_activity(chrono::Local::now().date_naive(), 371),
            },
```

- [ ] **Step 4: Run test to verify it passes**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(list_exposes_submission_activity_including_archived_cards)'
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "feat(kanban-runner): expose submission activity days in board list"
```

---

### Task 3: Frontend Pure Activity Module (`desktop/src/lib/kanbanActivity.ts`)

**Files:**
- Create: `desktop/src/lib/kanbanActivity.ts`
- Create: `desktop/src/lib/kanbanActivity.test.ts`

**Interfaces:**
- Consumes: `KanbanCard` from `./kanbanColumns`.
- Produces:
  ```ts
  export type ActivityLevel = 0 | 1 | 2 | 3 | 4;

  export interface ActivityDayCell {
    /** Local date key `YYYY-MM-DD`, or `null` for future padding cells after `today`. */
    date: string | null;
    count: number;
    level: ActivityLevel;
    /** 0 = Sunday .. 6 = Saturday */
    weekday: number;
    /** 0..52 */
    weekIndex: number;
  }

  export interface ActivityMonthLabel {
    weekIndex: number;
    /** 0 = Jan .. 11 = Dec */
    monthIndex: number;
  }

  export interface ActivitySummary {
    totalSubmissions: number;
    activeDays: number;
    longestStreak: number;
  }

  export interface ActivityHeatmapData {
    /** 53 columns × 7 rows (Sun..Sat). */
    weeks: ActivityDayCell[][];
    monthLabels: ActivityMonthLabel[];
    summary: ActivitySummary;
    maxCount: number;
  }

  export function formatLocalDateKey(date: Date): string;
  export function parseKanbanActivity(
    board: unknown,
    fallbackCards: KanbanCard[],
  ): Record<string, number>;
  export function activityLevel(count: number, maxCount: number): ActivityLevel;
  export function buildActivityHeatmap(
    days: Record<string, number>,
    today?: Date,
  ): ActivityHeatmapData;
  ```

- [ ] **Step 1: Write the failing unit tests in `desktop/src/lib/kanbanActivity.test.ts`**

Create `desktop/src/lib/kanbanActivity.test.ts`:

```ts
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

  it("suppresses colliding first month label when next month starts within 3 columns", () => {
    const today = new Date(2026, 11, 28, 12, 0, 0);
    const heatmap = buildActivityHeatmap({}, today);
    for (let i = 1; i < heatmap.monthLabels.length; i += 1) {
      const gap =
        heatmap.monthLabels[i].weekIndex - heatmap.monthLabels[i - 1].weekIndex;
      expect(gap).toBeGreaterThanOrEqual(3);
    }
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run from `desktop/`:
```bash
npx vitest run src/lib/kanbanActivity.test.ts
```
Expected: FAIL (`Cannot find module './kanbanActivity'`).

- [ ] **Step 3: Implement `desktop/src/lib/kanbanActivity.ts`**

Create `desktop/src/lib/kanbanActivity.ts`:

```ts
/**
 * 看板年度提交活跃度热力图纯逻辑层。
 *
 * 职责：
 * 1. 从 `kanban/board` 应答的 `activity.days` 提取每日计数；旧版 daemon 缺字段时
 *    自动回退为基于当前可见 `cards[]` 中实现卡的 `enqueuedAt` 聚合。
 * 2. 构造仿 GitHub Contribution Graph 的 53 周 × 7 天网格（周日到周六），最后
 *    一列截止到今天，未来日期留空（`date: null`）。
 * 3. 计算 5 档色阶（0..4）、月份标签（防首列重叠）与过去 365 天 3 项汇总指标。
 */

import type { KanbanCard } from "./kanbanColumns";

export type ActivityLevel = 0 | 1 | 2 | 3 | 4;

export interface ActivityDayCell {
  /** 本地日期键 `YYYY-MM-DD`；`today` 之后的未来补位格为 `null`。 */
  date: string | null;
  count: number;
  level: ActivityLevel;
  /** 0 = 周日 .. 6 = 周六 */
  weekday: number;
  /** 0..52 */
  weekIndex: number;
}

export interface ActivityMonthLabel {
  weekIndex: number;
  /** 0 = Jan .. 11 = Dec */
  monthIndex: number;
}

export interface ActivitySummary {
  totalSubmissions: number;
  activeDays: number;
  longestStreak: number;
}

export interface ActivityHeatmapData {
  weeks: ActivityDayCell[][];
  monthLabels: ActivityMonthLabel[];
  summary: ActivitySummary;
  maxCount: number;
}

const DATE_KEY_RE = /^\d{4}-\d{2}-\d{2}$/;
const TOTAL_WEEKS = 53;
const SUMMARY_WINDOW_DAYS = 365;
const MIN_MONTH_LABEL_GAP = 3;

export function formatLocalDateKey(date: Date): string {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

function startOfLocalDay(date: Date): Date {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate());
}

function addLocalDays(date: Date, delta: number): Date {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + delta);
}

/**
 * 从 `board` 载荷解析每日提交数；缺失 `activity.days` 时回退到可见实现卡。
 */
export function parseKanbanActivity(
  board: unknown,
  fallbackCards: KanbanCard[],
): Record<string, number> {
  if (board !== null && typeof board === "object") {
    const rawActivity = (board as Record<string, unknown>).activity;
    if (rawActivity !== null && typeof rawActivity === "object") {
      const rawDays = (rawActivity as Record<string, unknown>).days;
      if (rawDays !== null && typeof rawDays === "object" && !Array.isArray(rawDays)) {
        const result: Record<string, number> = {};
        for (const [key, value] of Object.entries(rawDays as Record<string, unknown>)) {
          if (
            DATE_KEY_RE.test(key) &&
            typeof value === "number" &&
            Number.isInteger(value) &&
            value > 0
          ) {
            result[key] = value;
          }
        }
        return result;
      }
    }
  }

  // 旧版 daemon 降级路径：基于可见实现卡的 `enqueuedAt` 按本地日期聚合。
  const fallback: Record<string, number> = {};
  for (const card of fallbackCards) {
    if (card.kind !== "implementation" || !card.enqueuedAt) continue;
    const parsed = new Date(card.enqueuedAt);
    if (Number.isNaN(parsed.getTime())) continue;
    const key = formatLocalDateKey(parsed);
    fallback[key] = (fallback[key] ?? 0) + 1;
  }
  return fallback;
}

/**
 * 5 档色阶算法（0..4）：低峰值（<=4）直接按数值映射，高峰值按比例四等分。
 */
export function activityLevel(count: number, maxCount: number): ActivityLevel {
  if (count <= 0) return 0;
  if (maxCount <= 4) {
    return Math.min(4, count) as ActivityLevel;
  }
  return Math.min(4, Math.max(1, Math.ceil((count / maxCount) * 4))) as ActivityLevel;
}

/**
 * 构造 53×7 热力图网格、月份标注与过去 365 天汇总指标。
 */
export function buildActivityHeatmap(
  days: Record<string, number>,
  todayInput: Date = new Date(),
): ActivityHeatmapData {
  const today = startOfLocalDay(todayInput);
  const todayTime = today.getTime();
  // 最后一列（第 52 列）的周日
  const lastWeekSunday = addLocalDays(today, -today.getDay());
  // 第 0 列的周日（往前 52 周）
  const gridStart = addLocalDays(lastWeekSunday, -(TOTAL_WEEKS - 1) * 7);

  // 第一遍：收集 53 周内所有有效日期与计数，计算网格内 maxCount。
  let maxCount = 0;
  const rawWeeks: Array<Array<{ date: string | null; count: number; localDate: Date | null }>> = [];
  for (let weekIndex = 0; weekIndex < TOTAL_WEEKS; weekIndex += 1) {
    const column: Array<{ date: string | null; count: number; localDate: Date | null }> = [];
    for (let weekday = 0; weekday < 7; weekday += 1) {
      const cellDate = addLocalDays(gridStart, weekIndex * 7 + weekday);
      if (cellDate.getTime() > todayTime) {
        column.push({ date: null, count: 0, localDate: null });
      } else {
        const key = formatLocalDateKey(cellDate);
        const count = days[key] ?? 0;
        if (count > maxCount) maxCount = count;
        column.push({ date: key, count, localDate: cellDate });
      }
    }
    rawWeeks.push(column);
  }

  // 第二遍：映射色阶并计算月份标签。
  const weeks: ActivityDayCell[][] = [];
  const monthLabels: ActivityMonthLabel[] = [];

  for (let weekIndex = 0; weekIndex < TOTAL_WEEKS; weekIndex += 1) {
    const column = rawWeeks[weekIndex];
    const cells: ActivityDayCell[] = column.map((entry, weekday) => ({
      date: entry.date,
      count: entry.count,
      level: entry.date === null ? 0 : activityLevel(entry.count, maxCount),
      weekday,
      weekIndex,
    }));
    weeks.push(cells);

    if (weekIndex === 0) {
      const firstDate = column[0].localDate;
      if (firstDate) {
        monthLabels.push({ weekIndex: 0, monthIndex: firstDate.getMonth() });
      }
    } else {
      const firstOfMonth = column.find(
        (entry) => entry.localDate !== null && entry.localDate.getDate() === 1,
      );
      if (firstOfMonth?.localDate) {
        monthLabels.push({
          weekIndex,
          monthIndex: firstOfMonth.localDate.getMonth(),
        });
      }
    }
  }

  // 首列月份标签若与次月过近（< 3 列），隐藏首列标签避免文字重叠。
  if (
    monthLabels.length >= 2 &&
    monthLabels[1].weekIndex - monthLabels[0].weekIndex < MIN_MONTH_LABEL_GAP
  ) {
    monthLabels.shift();
  }

  // 过去 365 天（含今天：[today - 364, today]）汇总统计。
  let totalSubmissions = 0;
  let activeDays = 0;
  let longestStreak = 0;
  let currentStreak = 0;

  for (let offset = SUMMARY_WINDOW_DAYS - 1; offset >= 0; offset -= 1) {
    const d = addLocalDays(today, -offset);
    const count = days[formatLocalDateKey(d)] ?? 0;
    if (count > 0) {
      totalSubmissions += count;
      activeDays += 1;
      currentStreak += 1;
      if (currentStreak > longestStreak) longestStreak = currentStreak;
    } else {
      currentStreak = 0;
    }
  }

  return {
    weeks,
    monthLabels,
    summary: {
      totalSubmissions,
      activeDays,
      longestStreak,
    },
    maxCount,
  };
}
```

- [ ] **Step 4: Run test to verify it passes**

Run from `desktop/`:
```bash
npx vitest run src/lib/kanbanActivity.test.ts
```
Expected: PASS (all tests in `kanbanActivity.test.ts` pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanActivity.ts desktop/src/lib/kanbanActivity.test.ts
git commit -m "feat(desktop): add kanban activity heatmap calendar and scale logic"
```

---

### Task 4: Theme Tokens, i18n Copy, and `KanbanActivityModal` Component

**Files:**
- Modify: `desktop/src/index.css`
- Modify: `desktop/src/lib/i18n/messages/zh/kanban.ts`
- Modify: `desktop/src/lib/i18n/messages/en/kanban.ts`
- Create: `desktop/src/components/KanbanActivityModal.tsx`
- Create: `desktop/src/components/KanbanActivityModal.test.tsx`

**Interfaces:**
- Consumes: `buildActivityHeatmap`, `ActivityDayCell` from `../lib/kanbanActivity`; `useI18n` from `../lib/i18n`; `pathBasename` from `../lib/pathUtil`.
- Produces:
  ```ts
  export interface KanbanActivityModalProps {
    open: boolean;
    project: string;
    days: Record<string, number>;
    onClose: () => void;
    /** Optional fixed reference date for deterministic tests / screenshots. */
    today?: Date;
  }
  export function KanbanActivityModal(props: KanbanActivityModalProps): JSX.Element | null;
  ```

- [ ] **Step 1: Add heatmap CSS tokens to `desktop/src/index.css`**

In `desktop/src/index.css`:
1. Inside `:root { ... }` (dark theme, e.g. after `--trace-info`), add:
```css
  /* 看板年度提交活跃度热力图色阶（深色主题，仿 GitHub 经典绿） */
  --heatmap-0: #161b22;
  --heatmap-1: #0e4429;
  --heatmap-2: #006d32;
  --heatmap-3: #26a641;
  --heatmap-4: #39d353;
  --heatmap-cell-border: rgb(255 255 255 / 0.06);
```
2. Inside `[data-theme="light"] { ... }` (e.g. after `--trace-info`), add:
```css
  /* 看板年度提交活跃度热力图色阶（浅色主题） */
  --heatmap-0: #ebedf0;
  --heatmap-1: #9be9a8;
  --heatmap-2: #40c463;
  --heatmap-3: #30a14e;
  --heatmap-4: #216e39;
  --heatmap-cell-border: rgb(27 31 35 / 0.06);
```

- [ ] **Step 2: Add i18n keys to `zh/kanban.ts` and `en/kanban.ts`**

In `desktop/src/lib/i18n/messages/zh/kanban.ts`, add under `// —— 看板：顶栏 ——` and a new `// —— 看板：年度活跃度热力图 ——` block:
```ts
  "kanban.header.activity": "活跃度",
  "kanban.activity.title": "年度提交活跃度",
  "kanban.activity.subtitle": "过去一年",
  "kanban.activity.close": "关闭活跃度弹窗",
  "kanban.activity.metric.total": "过去一年提交",
  "kanban.activity.metric.totalUnit": "{count} 张",
  "kanban.activity.metric.activeDays": "活跃天数",
  "kanban.activity.metric.activeDaysUnit": "{count} 天",
  "kanban.activity.metric.longestStreak": "最长连续活跃",
  "kanban.activity.metric.longestStreakUnit": "{count} 天",
  "kanban.activity.legend.less": "少",
  "kanban.activity.legend.more": "多",
  "kanban.activity.footnote": "按每日提交的实现卡片统计，含已归档记录",
  "kanban.activity.tooltip.some": "{date} · 提交 {count} 张卡片",
  "kanban.activity.tooltip.none": "{date} · 无提交",
  "kanban.activity.weekday.mon": "一",
  "kanban.activity.weekday.wed": "三",
  "kanban.activity.weekday.fri": "五",
  "kanban.activity.month.0": "1月",
  "kanban.activity.month.1": "2月",
  "kanban.activity.month.2": "3月",
  "kanban.activity.month.3": "4月",
  "kanban.activity.month.4": "5月",
  "kanban.activity.month.5": "6月",
  "kanban.activity.month.6": "7月",
  "kanban.activity.month.7": "8月",
  "kanban.activity.month.8": "9月",
  "kanban.activity.month.9": "10月",
  "kanban.activity.month.10": "11月",
  "kanban.activity.month.11": "12月",
```

In `desktop/src/lib/i18n/messages/en/kanban.ts`, add matching keys:
```ts
  "kanban.header.activity": "Activity",
  "kanban.activity.title": "Yearly Submission Activity",
  "kanban.activity.subtitle": "Past year",
  "kanban.activity.close": "Close activity dialog",
  "kanban.activity.metric.total": "Submitted (past year)",
  "kanban.activity.metric.totalUnit": "{count} cards",
  "kanban.activity.metric.activeDays": "Active days",
  "kanban.activity.metric.activeDaysUnit": "{count} days",
  "kanban.activity.metric.longestStreak": "Longest streak",
  "kanban.activity.metric.longestStreakUnit": "{count} days",
  "kanban.activity.legend.less": "Less",
  "kanban.activity.legend.more": "More",
  "kanban.activity.footnote": "Counts daily submitted implementation cards, including archived",
  "kanban.activity.tooltip.some": "{date} · {count} cards submitted",
  "kanban.activity.tooltip.none": "{date} · No submissions",
  "kanban.activity.weekday.mon": "Mon",
  "kanban.activity.weekday.wed": "Wed",
  "kanban.activity.weekday.fri": "Fri",
  "kanban.activity.month.0": "Jan",
  "kanban.activity.month.1": "Feb",
  "kanban.activity.month.2": "Mar",
  "kanban.activity.month.3": "Apr",
  "kanban.activity.month.4": "May",
  "kanban.activity.month.5": "Jun",
  "kanban.activity.month.6": "Jul",
  "kanban.activity.month.7": "Aug",
  "kanban.activity.month.8": "Sep",
  "kanban.activity.month.9": "Oct",
  "kanban.activity.month.10": "Nov",
  "kanban.activity.month.11": "Dec",
```

- [ ] **Step 3: Write the failing component tests in `desktop/src/components/KanbanActivityModal.test.tsx`**

Create `desktop/src/components/KanbanActivityModal.test.tsx`:

```tsx
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { KanbanActivityModal } from "./KanbanActivityModal";

afterEach(cleanup);

describe("KanbanActivityModal", () => {
  const fixedToday = new Date(2026, 11, 28, 12, 0, 0);

  it("renders nothing when closed", () => {
    const { container } = render(
      <KanbanActivityModal
        open={false}
        project="/repo/yi-agent"
        days={{}}
        onClose={() => {}}
        today={fixedToday}
      />,
    );
    expect(container.firstChild).toBeNull();
  });

  it("renders summary metrics, heatmap cells, and hover/focus tooltip", () => {
    render(
      <KanbanActivityModal
        open={true}
        project="/repo/yi-agent"
        days={{
          "2026-12-27": 1,
          "2026-12-28": 3,
        }}
        onClose={() => {}}
        today={fixedToday}
      />,
    );

    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByText("4 张")).toBeTruthy();
    expect(screen.getAllByText("2 天").length).toBeGreaterThanOrEqual(2);

    const activeCell = screen.getByTestId("heatmap-cell-2026-12-28");
    expect(activeCell.getAttribute("data-level")).toBe("3");

    fireEvent.mouseEnter(activeCell);
    expect(screen.getByRole("tooltip").textContent).toContain("2026-12-28");
    expect(screen.getByRole("tooltip").textContent).toContain("3");

    const emptyCell = screen.getByTestId("heatmap-cell-2026-12-26");
    expect(emptyCell.getAttribute("data-level")).toBe("0");
    fireEvent.focus(emptyCell);
    expect(screen.getByRole("tooltip").textContent).toContain("2026-12-26");
    expect(screen.getByRole("tooltip").textContent).toContain("无提交");
  });

  it("closes on Escape key, backdrop click, and close button", () => {
    const onClose = vi.fn();
    render(
      <KanbanActivityModal
        open={true}
        project="/repo/yi-agent"
        days={{}}
        onClose={onClose}
        today={fixedToday}
      />,
    );

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByTestId("kanban-activity-backdrop"));
    expect(onClose).toHaveBeenCalledTimes(2);

    fireEvent.click(screen.getByLabelText("关闭活跃度弹窗"));
    expect(onClose).toHaveBeenCalledTimes(3);
  });
});
```

- [ ] **Step 4: Run test to verify it fails**

Run from `desktop/`:
```bash
npx vitest run src/components/KanbanActivityModal.test.tsx
```
Expected: FAIL (`Cannot find module './KanbanActivityModal'`).

- [ ] **Step 5: Implement `desktop/src/components/KanbanActivityModal.tsx`**

Create `desktop/src/components/KanbanActivityModal.tsx`:

```tsx
/**
 * 看板年度提交活跃度热力图弹窗。
 *
 * 仿 GitHub Contribution Graph：53 周 × 7 天绿色网格 + 过去一年 3 项汇总指标 +
 * 悬浮/聚焦 Tooltip。色阶走 CSS 变量 `--heatmap-0`..`--heatmap-4`，自动适配深浅主题。
 */

import { useEffect, useId, useMemo, useRef, useState } from "react";

import { useI18n } from "../lib/i18n";
import {
  type ActivityDayCell,
  type ActivityLevel,
  buildActivityHeatmap,
} from "../lib/kanbanActivity";
import { pathBasename } from "../lib/pathUtil";

export interface KanbanActivityModalProps {
  open: boolean;
  project: string;
  days: Record<string, number>;
  onClose: () => void;
  /** 仅用于测试或固定截图的基准日期；缺省取当前本地日期。 */
  today?: Date;
}

const CELL_SIZE = 11;
const CELL_GAP = 3;
const COLUMN_PITCH = CELL_SIZE + CELL_GAP;

const LEVEL_VAR: Record<ActivityLevel, string> = {
  0: "var(--heatmap-0)",
  1: "var(--heatmap-1)",
  2: "var(--heatmap-2)",
  3: "var(--heatmap-3)",
  4: "var(--heatmap-4)",
};

type MonthKey =
  | "kanban.activity.month.0"
  | "kanban.activity.month.1"
  | "kanban.activity.month.2"
  | "kanban.activity.month.3"
  | "kanban.activity.month.4"
  | "kanban.activity.month.5"
  | "kanban.activity.month.6"
  | "kanban.activity.month.7"
  | "kanban.activity.month.8"
  | "kanban.activity.month.9"
  | "kanban.activity.month.10"
  | "kanban.activity.month.11";

const MONTH_KEYS: MonthKey[] = [
  "kanban.activity.month.0",
  "kanban.activity.month.1",
  "kanban.activity.month.2",
  "kanban.activity.month.3",
  "kanban.activity.month.4",
  "kanban.activity.month.5",
  "kanban.activity.month.6",
  "kanban.activity.month.7",
  "kanban.activity.month.8",
  "kanban.activity.month.9",
  "kanban.activity.month.10",
  "kanban.activity.month.11",
];

export function KanbanActivityModal({
  open,
  project,
  days,
  onClose,
  today,
}: KanbanActivityModalProps) {
  const { t } = useI18n();
  const titleId = useId();
  const panelRef = useRef<HTMLDivElement | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [hoveredCell, setHoveredCell] = useState<ActivityDayCell | null>(null);

  const heatmap = useMemo(
    () => buildActivityHeatmap(days, today),
    [days, today],
  );

  // 打开时聚焦弹窗、重置悬浮态，并在窄屏下默认滚到最右侧（最近月份）。
  useEffect(() => {
    if (!open) {
      setHoveredCell(null);
      return;
    }
    panelRef.current?.focus();
    const scroller = scrollRef.current;
    if (scroller) {
      scroller.scrollLeft = scroller.scrollWidth;
    }
  }, [open]);

  // Esc 关闭弹窗。
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) return null;

  const projectName = pathBasename(project) || project;
  const gridWidth = heatmap.weeks.length * COLUMN_PITCH - CELL_GAP;

  const tooltipText =
    hoveredCell && hoveredCell.date
      ? hoveredCell.count > 0
        ? t("kanban.activity.tooltip.some", {
            date: hoveredCell.date,
            count: hoveredCell.count,
          })
        : t("kanban.activity.tooltip.none", { date: hoveredCell.date })
      : null;

  // Tooltip 水平对齐：靠近左右边界时防裁切。
  const tooltipLeftPx = hoveredCell
    ? hoveredCell.weekIndex * COLUMN_PITCH + CELL_SIZE / 2
    : 0;
  const tooltipTopPx = hoveredCell
    ? hoveredCell.weekday * COLUMN_PITCH - 8
    : 0;
  const tooltipAlignClass =
    hoveredCell && hoveredCell.weekIndex <= 6
      ? "translate-x-0"
      : hoveredCell && hoveredCell.weekIndex >= heatmap.weeks.length - 7
        ? "-translate-x-full"
        : "-translate-x-1/2";

  return (
    <div
      data-testid="kanban-activity-backdrop"
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className="w-full max-w-[820px] rounded-xl border border-line bg-panel p-5 text-fg shadow-xl outline-none"
      >
        {/* 标题栏 */}
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <h2 id={titleId} className="truncate text-sm font-semibold text-fg">
                {t("kanban.activity.title")}
              </h2>
              <span className="shrink-0 rounded-full bg-raised px-2 py-0.5 text-[11px] text-fg-muted">
                {t("kanban.activity.subtitle")}
              </span>
            </div>
            <p className="mt-0.5 truncate text-xs text-fg-muted" title={project}>
              {projectName}
            </p>
          </div>
          <button
            type="button"
            aria-label={t("kanban.activity.close")}
            onClick={onClose}
            className="shrink-0 rounded px-2 py-1 text-xs text-fg-muted hover:bg-raised hover:text-fg"
          >
            ×
          </button>
        </div>

        {/* 3 项汇总指标 */}
        <div className="mt-4 grid grid-cols-3 gap-2.5">
          <div className="rounded-lg border border-line bg-surface/60 px-3 py-2">
            <div className="text-[11px] text-fg-muted">
              {t("kanban.activity.metric.total")}
            </div>
            <div className="mt-0.5 text-base font-semibold tabular-nums text-fg">
              {t("kanban.activity.metric.totalUnit", {
                count: heatmap.summary.totalSubmissions,
              })}
            </div>
          </div>
          <div className="rounded-lg border border-line bg-surface/60 px-3 py-2">
            <div className="text-[11px] text-fg-muted">
              {t("kanban.activity.metric.activeDays")}
            </div>
            <div className="mt-0.5 text-base font-semibold tabular-nums text-fg">
              {t("kanban.activity.metric.activeDaysUnit", {
                count: heatmap.summary.activeDays,
              })}
            </div>
          </div>
          <div className="rounded-lg border border-line bg-surface/60 px-3 py-2">
            <div className="text-[11px] text-fg-muted">
              {t("kanban.activity.metric.longestStreak")}
            </div>
            <div className="mt-0.5 text-base font-semibold tabular-nums text-fg">
              {t("kanban.activity.metric.longestStreakUnit", {
                count: heatmap.summary.longestStreak,
              })}
            </div>
          </div>
        </div>

        {/* 热力图网格 */}
        <div className="mt-4 rounded-lg border border-line bg-surface/60 p-3.5">
          <div
            ref={scrollRef}
            className="overflow-x-auto pb-1"
            onMouseLeave={() => setHoveredCell(null)}
          >
            <div className="inline-flex items-start gap-2">
              {/* 左侧星期标注：周一 / 周三 / 周五 */}
              <div
                aria-hidden="true"
                className="relative shrink-0 pt-[20px] text-[10px] leading-none text-fg-faint select-none"
                style={{ width: 22, height: 20 + 7 * COLUMN_PITCH - CELL_GAP }}
              >
                <span
                  className="absolute left-0"
                  style={{ top: 20 + 1 * COLUMN_PITCH + 1 }}
                >
                  {t("kanban.activity.weekday.mon")}
                </span>
                <span
                  className="absolute left-0"
                  style={{ top: 20 + 3 * COLUMN_PITCH + 1 }}
                >
                  {t("kanban.activity.weekday.wed")}
                </span>
                <span
                  className="absolute left-0"
                  style={{ top: 20 + 5 * COLUMN_PITCH + 1 }}
                >
                  {t("kanban.activity.weekday.fri")}
                </span>
              </div>

              {/* 右侧月份头 + 53×7 格子 */}
              <div className="relative" style={{ width: gridWidth }}>
                {/* 月份标注 */}
                <div
                  aria-hidden="true"
                  className="relative h-[16px] mb-[4px] text-[10px] text-fg-faint select-none"
                >
                  {heatmap.monthLabels.map((label) => (
                    <span
                      key={`${label.weekIndex}-${label.monthIndex}`}
                      className="absolute top-0 whitespace-nowrap"
                      style={{ left: label.weekIndex * COLUMN_PITCH }}
                    >
                      {t(MONTH_KEYS[label.monthIndex])}
                    </span>
                  ))}
                </div>

                {/* 53 周网格 */}
                <div
                  className="relative flex"
                  style={{ gap: CELL_GAP }}
                >
                  {heatmap.weeks.map((week, weekIdx) => (
                    <div
                      key={weekIdx}
                      className="flex flex-col"
                      style={{ gap: CELL_GAP }}
                    >
                      {week.map((cell) => {
                        if (cell.date === null) {
                          return (
                            <span
                              key={`${weekIdx}-${cell.weekday}`}
                              aria-hidden="true"
                              style={{ width: CELL_SIZE, height: CELL_SIZE }}
                            />
                          );
                        }
                        const label =
                          cell.count > 0
                            ? t("kanban.activity.tooltip.some", {
                                date: cell.date,
                                count: cell.count,
                              })
                            : t("kanban.activity.tooltip.none", {
                                date: cell.date,
                              });
                        return (
                          <button
                            key={cell.date}
                            type="button"
                            data-testid={`heatmap-cell-${cell.date}`}
                            data-level={cell.level}
                            aria-label={label}
                            onMouseEnter={() => setHoveredCell(cell)}
                            onFocus={() => setHoveredCell(cell)}
                            onBlur={() =>
                              setHoveredCell((prev) =>
                                prev?.date === cell.date ? null : prev,
                              )
                            }
                            style={{
                              width: CELL_SIZE,
                              height: CELL_SIZE,
                              backgroundColor: LEVEL_VAR[cell.level],
                              boxShadow: "inset 0 0 0 1px var(--heatmap-cell-border)",
                            }}
                            className="block rounded-[2px] p-0 outline-none hover:ring-1 hover:ring-fg-muted focus-visible:ring-1 focus-visible:ring-fg"
                          />
                        );
                      })}
                    </div>
                  ))}

                  {/* 悬浮 Tooltip */}
                  {hoveredCell && tooltipText && (
                    <div
                      role="tooltip"
                      style={{
                        left: tooltipLeftPx,
                        top: tooltipTopPx,
                      }}
                      className={`pointer-events-none absolute z-10 -translate-y-full whitespace-nowrap rounded border border-line-strong bg-raised px-2 py-1 text-[11px] text-fg shadow-md ${tooltipAlignClass}`}
                    >
                      {tooltipText}
                    </div>
                  )}
                </div>
              </div>
            </div>
          </div>

          {/* 底部说明与图例 */}
          <div className="mt-3 flex flex-wrap items-center justify-between gap-2 text-[11px] text-fg-muted">
            <span>{t("kanban.activity.footnote")}</span>
            <div className="flex items-center gap-1 select-none">
              <span>{t("kanban.activity.legend.less")}</span>
              {([0, 1, 2, 3, 4] as ActivityLevel[]).map((level) => (
                <span
                  key={level}
                  aria-hidden="true"
                  style={{
                    width: CELL_SIZE,
                    height: CELL_SIZE,
                    backgroundColor: LEVEL_VAR[level],
                    boxShadow: "inset 0 0 0 1px var(--heatmap-cell-border)",
                  }}
                  className="inline-block rounded-[2px]"
                />
              ))}
              <span>{t("kanban.activity.legend.more")}</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
```

- [ ] **Step 6: Run tests to verify they pass**

Run from `desktop/`:
```bash
npx vitest run src/components/KanbanActivityModal.test.tsx src/lib/i18n/i18n.test.tsx
```
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add desktop/src/index.css desktop/src/lib/i18n/messages/zh/kanban.ts desktop/src/lib/i18n/messages/en/kanban.ts desktop/src/components/KanbanActivityModal.tsx desktop/src/components/KanbanActivityModal.test.tsx
git commit -m "feat(desktop): add KanbanActivityModal heatmap dialog and theme tokens"
```

---

### Task 5: Wire Activity Button into `KanbanHeader` and `ProjectKanban` + Verification

**Files:**
- Modify: `desktop/src/components/KanbanHeader.tsx`
- Modify: `desktop/src/components/KanbanHeader.test.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: `parseKanbanActivity` from `../lib/kanbanActivity`, `KanbanActivityModal` from `./KanbanActivityModal`.
- Produces: Optional `onOpenActivity?: () => void` prop on `KanbanHeaderProps`.

- [ ] **Step 1: Add failing tests for header button and `ProjectKanban` integration**

In `desktop/src/components/KanbanHeader.test.tsx`, add a test asserting:
- When `isReadyBoard={true}` and `onOpenActivity` is provided, clicking the button with accessible label `"活跃度"` invokes `onOpenActivity`.
- When `isReadyBoard={false}`, the `"活跃度"` button is not rendered.

In `desktop/src/components/ProjectKanban.test.tsx`, add a test asserting:
- Clicking the `"活跃度"` button opens the dialog (`role="dialog"`) showing the past-year activity counts from `board.activity.days`.
- Switching `project` prop closes the open activity dialog automatically.

- [ ] **Step 2: Run tests to verify they fail**

Run from `desktop/`:
```bash
npx vitest run src/components/KanbanHeader.test.tsx src/components/ProjectKanban.test.tsx
```
Expected: FAIL (`onOpenActivity` prop not wired / button not rendered).

- [ ] **Step 3: Update `KanbanHeader.tsx`**

1. Add `onOpenActivity?: () => void;` to `KanbanHeaderProps`.
2. Add an inline 3×3 grid SVG icon `ActivityIcon`:
```tsx
/** 3×3 活跃度网格图标：热力图的缩略形状，不依赖图标库。 */
function ActivityIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      className="size-4"
      fill="currentColor"
      aria-hidden="true"
    >
      <rect x="2" y="2" width="3" height="3" rx="0.6" opacity="0.35" />
      <rect x="6.5" y="2" width="3" height="3" rx="0.6" opacity="0.65" />
      <rect x="11" y="2" width="3" height="3" rx="0.6" opacity="1" />
      <rect x="2" y="6.5" width="3" height="3" rx="0.6" opacity="0.65" />
      <rect x="6.5" y="6.5" width="3" height="3" rx="0.6" opacity="1" />
      <rect x="11" y="6.5" width="3" height="3" rx="0.6" opacity="0.35" />
      <rect x="2" y="11" width="3" height="3" rx="0.6" opacity="0.35" />
      <rect x="6.5" y="11" width="3" height="3" rx="0.6" opacity="0.65" />
      <rect x="11" y="11" width="3" height="3" rx="0.6" opacity="1" />
    </svg>
  );
}
```
3. In `actions`, right after the Refresh button, render the Activity button only when `isReadyBoard && onOpenActivity`:
```tsx
      {isReadyBoard && onOpenActivity && (
        <button
          type="button"
          aria-label={t("kanban.header.activity")}
          title={t("kanban.header.activity")}
          onClick={onOpenActivity}
          className={
            isMobile
              ? "flex min-h-9 min-w-9 shrink-0 items-center justify-center rounded text-fg-muted hover:bg-raised hover:text-fg"
              : "shrink-0 rounded p-1 text-fg-muted hover:bg-raised hover:text-fg"
          }
        >
          <ActivityIcon />
        </button>
      )}
```

- [ ] **Step 4: Update `ProjectKanban.tsx`**

1. Import `parseKanbanActivity` from `../lib/kanbanActivity` and `KanbanActivityModal` from `./KanbanActivityModal`.
2. Add state `const [activityOpen, setActivityOpen] = useState(false);`.
3. Compute `const activityDays = useMemo(() => parseKanbanActivity(displayBoard, cards), [displayBoard, cards]);`.
4. Reset `setActivityOpen(false)` inside both the `useEffect(..., [project])` and `useEffect(..., [enabled])` reset blocks.
5. Pass `onOpenActivity={() => setActivityOpen(true)}` to `<KanbanHeader />`.
6. Render `<KanbanActivityModal open={activityOpen && isReadyBoard} project={project} days={activityDays} onClose={() => setActivityOpen(false)} />` right after `<KanbanCardDrawer />`.

- [ ] **Step 5: Run frontend tests and typecheck**

Run from `desktop/`:
```bash
npm test && npm run build
```
Expected: All Vitest tests pass and `tsc && vite build` succeeds cleanly.

- [ ] **Step 6: Run Rust formatting & CI gates**

Run from `yi-agent-rs/`:
```bash
cargo fmt --all && just ci-fast
```
Expected: Format, clippy, affected tests, and secret-check all green.

- [ ] **Step 7: Commit**

```bash
git add desktop/src/components/KanbanHeader.tsx desktop/src/components/KanbanHeader.test.tsx desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): wire activity heatmap modal into ProjectKanban header"
```

---

## Final Verification Checklist (Before Marking Card `awaiting_merge`)

- [ ] `cd desktop && npm test && npm run build` passes.
- [ ] `cd yi-agent-rs && just ci` passes.
- [ ] Visually inspect the activity modal in both dark and light themes via `ui-screenshot` (if a fixture is added/used) or verify zero CSS/layout regressions.
- [ ] Update `docs/project-management/` if applicable per `CLAUDE.md`.
