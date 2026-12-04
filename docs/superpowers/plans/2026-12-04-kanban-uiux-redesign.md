# Kanban UI/UX Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Overhaul the Kanban desktop and mobile UI/UX in `desktop/` without changing any Rust backend or RPC contracts: merge the duplicate top bar, surface full backend card/board metadata, add semantic status hierarchy, search & attention filtering, system health banners, and a slide-over card detail drawer.

**Architecture:** Split `ProjectKanban.tsx` into a focused state container plus four presentational components (`KanbanHeader`, `KanbanSystemBanners`, `KanbanCardItem`, `KanbanCardDrawer`), extend the pure data layer in `desktop/src/lib/kanbanColumns.ts` to parse all existing `kanban/board` fields, and synchronize `MobileKanbanView.tsx` and `App.tsx` with the new architecture.

**Tech Stack:** React 19, TypeScript 6, Tailwind CSS v4 (semantic CSS tokens in `desktop/src/index.css`), Vitest + `@testing-library/react`, headless Chrome screenshot verification (`npm run shot`).

## Global Constraints

- **No Rust / RPC changes**: Only modify files under `desktop/` (and `docs/project-management/desktop.md` + `docs/project-management/README.md` at completion). Do not touch `yi-agent-rs/`.
- **Four columns & state mapping preserved**: `COLUMN_ORDER = ["queued", "doing", "needDecision", "done"]` (`排队中` / `进行中` / `待处理` / `已完成`). Unknown states still map to `doing`. `done` column stays sorted newest-first (`terminalAt ?? enqueuedAt`) and defaults to collapsed `DONE_COLLAPSED_LIMIT = 10` (resets on project switch or disable).
- **Empty & unavailable states preserved**: Desktop ready-but-empty board still renders all 4 column frames with `暂无任务`. Mobile empty sections stay compact single-row. Unavailable states (`disabled` / `starting` / `busy` / `not_added` / `unavailable`) keep separate copy and collapsible `<details>` diagnostics.
- **Merge safety gates intact**: `uncertain` allows online recovery (`running` card MUST require user choice between `needs_you` and `done`, never auto-deciding); `corrupt` explains only and NEVER offers a delete button; `merging` shows no cancel button; `mergeBusy` is true when `mergeBlock !== null` or any card is `merging` or `merge_queued`. Never nest `<button>` inside `<button>`.
- **Semantic tokens only**: NEVER use literal `neutral-<n>` classes (enforced by `desktop/src/lib/themeTokens.test.ts`). Use `surface`, `panel`, `raised`, `line`, `line-strong`, `fg`, `fg-muted`, `fg-subtle`, `fg-faint`, and `trace-success` / `trace-warning` / `trace-danger` / `trace-info`. Use `--trace-*` only for dots and subtle borders, keeping body text on `fg` / `fg-muted` for ≥ 4.5:1 contrast in both dark and light themes.
- **No icon libraries**: Use inline `<svg aria-hidden="true">` or simple glyphs only.
- **Verification**: Every task runs its targeted Vitest suite. Final verification runs `cd desktop && npm test && npm run build`.

---

### Task 1: Extend Kanban Data Layer (`kanbanColumns.ts`)

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Test: `desktop/src/lib/kanbanColumns.test.ts`

**Interfaces:**
- Produces in `desktop/src/lib/kanbanColumns.ts`:
  - `export type KanbanCardKind = "implementation" | "merge";`
  - `export type KanbanSessionObservation = "loaded" | "not_loaded" | "unknown";`
  - `export type KanbanStatusTone = "neutral" | "info" | "warning" | "danger" | "success";`
  - `export interface KanbanStatusMeta { label: string; tone: KanbanStatusTone; needsAttention: boolean; }`
  - `export type KanbanDrainState = { state: "idle" } | { state: "other_plugin" } | { state: "draining"; phase?: string } | { state: "unknown"; detail?: string };`
  - `export interface KanbanConflict { name: string; paths: string[]; }`
  - `export interface KanbanBoardMeta { launchBlocked?: string; drain?: KanbanDrainState; conflicts: KanbanConflict[]; }`
  - Extended `KanbanCard` with optional fields: `kind: KanbanCardKind`, `originThreadId?: string`, `specPath?: string`, `planPath?: string`, `workdir?: string`, `source?: string`, `base?: string`, `originCard?: string`, `detail?: string`, `mergeQueuedAt?: string`, `sessionObservation?: KanbanSessionObservation`, `observedAt?: string`, `lastAliveAt?: string`
  - `export function parseBoardMeta(board: unknown): KanbanBoardMeta`
  - `export function cardStatusMeta(card: KanbanCard): KanbanStatusMeta`
  - `export function cardStatusLabel(card: KanbanCard): string` (delegates to `cardStatusMeta(card).label`)
  - `export function isCardAttention(card: KanbanCard): boolean`
  - `export function filterCards(cards: KanbanCard[], query: string, onlyAttention: boolean): KanbanCard[]`
  - `export function cardPrimaryTimestamp(card: KanbanCard): string | undefined`
  - `export function formatRelativeTime(iso: string | undefined, nowMs?: number): string | null`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/kanbanColumns.test.ts`**

Add tests at the bottom of `desktop/src/lib/kanbanColumns.test.ts` covering:
```ts
import {
  cardPrimaryTimestamp,
  cardStatusMeta,
  filterCards,
  formatRelativeTime,
  isCardAttention,
  parseBoardMeta,
  toCards,
} from "./kanbanColumns";

describe("extended card fields & board meta", () => {
  it("parses all backend card metadata fields with safe defaults", () => {
    const cards = toCards({
      cards: [
        {
          id: "c1",
          title: "Merge feature",
          state: "failed",
          kind: "merge",
          spec_path: "docs/spec.md",
          plan_path: "docs/plan.md",
          workdir: "/repo/.worktrees/kanban/c1",
          thread_id: "t-exec",
          origin_thread_id: "t-origin",
          source: "kanban/feat",
          base: "main",
          origin_card: "c0",
          detail: "merge conflict in App.tsx",
          enqueued_at: "2026-12-04T09:00:00Z",
          merge_queued_at: "2026-12-04T09:30:00Z",
          terminal_at: "2026-12-04T10:00:00Z",
          session_observation: "not_loaded",
          observed_at: "2026-12-04T09:50:00Z",
          last_alive_at: "2026-12-04T09:40:00Z",
          stale: true,
        },
        { id: "c2", state: "queued" },
      ],
    });
    expect(cards[0]).toMatchObject({
      id: "c1",
      kind: "merge",
      specPath: "docs/spec.md",
      planPath: "docs/plan.md",
      workdir: "/repo/.worktrees/kanban/c1",
      threadId: "t-exec",
      originThreadId: "t-origin",
      source: "kanban/feat",
      base: "main",
      originCard: "c0",
      detail: "merge conflict in App.tsx",
      mergeQueuedAt: "2026-12-04T09:30:00Z",
      sessionObservation: "not_loaded",
      observedAt: "2026-12-04T09:50:00Z",
      lastAliveAt: "2026-12-04T09:40:00Z",
    });
    expect(cards[1].kind).toBe("implementation");
    expect(cards[1].sessionObservation).toBeUndefined();
  });

  it("parses top-level launch_blocked, drain, and conflicts safely", () => {
    expect(parseBoardMeta(null)).toEqual({ conflicts: [] });
    expect(
      parseBoardMeta({
        launch_blocked: "missing skill: brainstorming",
        drain: { state: "draining", phase: "waiting_idle" },
        conflicts: [
          { name: "brainstorming", paths: ["/a/SKILL.md", "/b/SKILL.md"] },
          { name: "", paths: [] },
        ],
      }),
    ).toEqual({
      launchBlocked: "missing skill: brainstorming",
      drain: { state: "draining", phase: "waiting_idle" },
      conflicts: [{ name: "brainstorming", paths: ["/a/SKILL.md", "/b/SKILL.md"] }],
    });
  });

  it("computes cardStatusMeta tone and needsAttention accurately", () => {
    const cards = toCards({
      cards: [
        { id: "1", state: "done" },
        { id: "2", state: "failed" },
        { id: "3", state: "awaiting_merge" },
        { id: "4", state: "running", stale: true },
        { id: "5", state: "running", merging: true },
        { id: "6", state: "cancelled" },
      ],
    });
    expect(cardStatusMeta(cards[0])).toEqual({ label: "已完成", tone: "success", needsAttention: false });
    expect(cardStatusMeta(cards[1])).toEqual({ label: "失败", tone: "danger", needsAttention: true });
    expect(cardStatusMeta(cards[2])).toEqual({ label: "待合并", tone: "warning", needsAttention: true });
    expect(cardStatusMeta(cards[3])).toEqual({ label: "执行中 · 已失联", tone: "warning", needsAttention: true });
    expect(cardStatusMeta(cards[4])).toEqual({ label: "合并中", tone: "info", needsAttention: false });
    expect(cardStatusMeta(cards[5])).toEqual({ label: "已取消", tone: "neutral", needsAttention: false });
    expect(isCardAttention(cards[1])).toBe(true);
    expect(isCardAttention(cards[0])).toBe(false);
  });

  it("filters cards by query and attention flag", () => {
    const cards = toCards({
      cards: [
        { id: "a", title: "Fix login", state: "done" },
        { id: "b", title: "Refactor cache", state: "failed", detail: "OOM in worker" },
        { id: "c", title: "Add search", state: "awaiting_merge" },
      ],
    });
    expect(filterCards(cards, "", false)).toHaveLength(3);
    expect(filterCards(cards, "", true).map((c) => c.id)).toEqual(["b", "c"]);
    expect(filterCards(cards, "oom", false).map((c) => c.id)).toEqual(["b"]);
    expect(filterCards(cards, "待合并", true).map((c) => c.id)).toEqual(["c"]);
  });

  it("formats relative timestamps and picks primary timestamp by state", () => {
    const now = Date.parse("2026-12-04T12:00:00Z");
    expect(formatRelativeTime(undefined, now)).toBeNull();
    expect(formatRelativeTime("invalid", now)).toBeNull();
    expect(formatRelativeTime("2026-12-04T11:59:30Z", now)).toBe("刚刚");
    expect(formatRelativeTime("2026-12-04T11:45:00Z", now)).toBe("15 分钟前");
    expect(formatRelativeTime("2026-12-04T09:00:00Z", now)).toBe("3 小时前");
    expect(formatRelativeTime("2026-12-01T12:00:00Z", now)).toBe("3 天前");
    expect(formatRelativeTime("2026-10-01T12:00:00Z", now)).toBe("2026-10-01");

    const [doneCard] = toCards({
      cards: [{ id: "d", state: "done", enqueued_at: "2026-12-04T08:00:00Z", terminal_at: "2026-12-04T10:00:00Z" }],
    });
    expect(cardPrimaryTimestamp(doneCard)).toBe("2026-12-04T10:00:00Z");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: FAIL because `parseBoardMeta`, `cardStatusMeta`, `filterCards`, `formatRelativeTime`, `isCardAttention`, `cardPrimaryTimestamp` are not exported.

- [ ] **Step 3: Implement extended data types and pure helpers in `desktop/src/lib/kanbanColumns.ts`**

Update `desktop/src/lib/kanbanColumns.ts`:
- Add `KanbanCardKind`, `KanbanSessionObservation`, `KanbanStatusTone`, `KanbanStatusMeta`, `KanbanDrainState`, `KanbanConflict`, `KanbanBoardMeta`.
- Extend `KanbanCard` and populate all fields in `toCards()` using `nonEmptyString()` (and strict union narrowing for `kind` and `session_observation`).
- Implement `parseBoardMeta(board)`:
  - `launchBlocked: nonEmptyString(record.launch_blocked)`
  - `drain`: parse `{ state: "idle" | "other_plugin" | "draining" | "unknown", phase?, detail? }`
  - `conflicts`: filter entries with non-empty `name` and array of non-empty string `paths`.
- Implement `cardStatusMeta(card)` according to spec §4.1, and have `cardStatusLabel(card)` return `cardStatusMeta(card).label`.
- Implement `isCardAttention`, `filterCards`, `cardPrimaryTimestamp`, and `formatRelativeTime`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: PASS (all existing + new tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts
git commit -m "feat(desktop): extend kanban data model with metadata, status tones, and filters"
```

---

### Task 2: Create `KanbanHeader` Component

**Files:**
- Create: `desktop/src/components/KanbanHeader.tsx`
- Test: `desktop/src/components/KanbanHeader.test.tsx`

**Interfaces:**
- Consumes: `KanbanSyncNotice` from `../hooks/useKanbanBoard`
- Produces:
```ts
export interface KanbanHeaderProps {
  project: string;
  totalCount: number;
  filteredCount: number;
  attentionCount: number;
  isReadyBoard: boolean;
  isMobile: boolean;
  syncNotice: KanbanSyncNotice;
  searchQuery: string;
  onSearchQueryChange: (query: string) => void;
  onlyAttention: boolean;
  onToggleOnlyAttention: () => void;
  onRefresh: () => void;
  onOpenGuide?: () => void;
  onClose?: () => void;
}
export function KanbanHeader(props: KanbanHeaderProps): JSX.Element;
```

- [ ] **Step 1: Write failing tests in `desktop/src/components/KanbanHeader.test.tsx`**

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KanbanHeader } from "./KanbanHeader";

afterEach(cleanup);

describe("KanbanHeader", () => {
  it("renders project name, card counts, filter controls, and callbacks when ready", () => {
    const onSearchQueryChange = vi.fn();
    const onToggleOnlyAttention = vi.fn();
    const onRefresh = vi.fn();
    const onOpenGuide = vi.fn();
    const onClose = vi.fn();

    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={8}
        filteredCount={3}
        attentionCount={2}
        isReadyBoard
        isMobile={false}
        syncNotice="busy"
        searchQuery="fix"
        onSearchQueryChange={onSearchQueryChange}
        onlyAttention={false}
        onToggleOnlyAttention={onToggleOnlyAttention}
        onRefresh={onRefresh}
        onOpenGuide={onOpenGuide}
        onClose={onClose}
      />,
    );

    expect(screen.getByText("my-project")).toBeTruthy();
    expect(screen.getByText("3 / 8 张卡")).toBeTruthy();
    expect(screen.getByText("正在同步…")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "清除筛选" }));
    expect(onSearchQueryChange).toHaveBeenCalledWith("");

    fireEvent.click(screen.getByRole("button", { name: /需关注/ }));
    expect(onToggleOnlyAttention).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "刷新看板" }));
    expect(onRefresh).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "使用说明" }));
    expect(onOpenGuide).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "关闭看板" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("hides search and attention filter when board is not ready", () => {
    render(
      <KanbanHeader
        project="/Users/dev/my-project"
        totalCount={0}
        filteredCount={0}
        attentionCount={0}
        isReadyBoard={false}
        isMobile={false}
        syncNotice={null}
        searchQuery=""
        onSearchQueryChange={vi.fn()}
        onlyAttention={false}
        onToggleOnlyAttention={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    expect(screen.queryByRole("searchbox", { name: "筛选卡片" })).toBeNull();
    expect(screen.queryByRole("button", { name: /需关注/ })).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/KanbanHeader.test.tsx`
Expected: FAIL because `KanbanHeader.tsx` does not exist.

- [ ] **Step 3: Implement `desktop/src/components/KanbanHeader.tsx`**

Implement `KanbanHeader`:
- Extract display project name via `project.split("/").filter(Boolean).pop() ?? project`, set `title={project}` on the heading.
- Inline 2×2 grid SVG icon (`aria-hidden="true"`).
- Count pill: if `isReadyBoard && (searchQuery.trim() !== "" || onlyAttention)` show `${filteredCount} / ${totalCount} 张卡`, else `${totalCount} 张卡`.
- Sync notice: when `syncNotice !== null`, show pulsing `h-1.5 w-1.5 rounded-full bg-trace-info animate-pulse` + `"看板服务启动中…"` / `"正在同步…"`.
- When `isReadyBoard`:
  - Search input (`type="search"`, `aria-label="筛选卡片"`, `placeholder="筛选卡片…"`), clear button (`aria-label="清除筛选"`) when `searchQuery !== ""`.
  - Global `/` shortcut effect: when `isReadyBoard` and user presses `/` outside `INPUT` / `TEXTAREA` / `isContentEditable`, preventDefault and focus search input.
  - Attention filter button (`aria-pressed={onlyAttention}`): label `需关注`, shows warning dot + `attentionCount` when `attentionCount > 0`.
  - Refresh button (`aria-label="刷新看板"`, inline refresh SVG).
- Optional `使用说明` and `关闭看板` buttons.
- Responsive layout: when `isMobile`, split into two compact rows (top row: project name + actions; second row: full-width search + attention button, `min-h-9` touch targets).
- Semantic tokens only (`bg-surface`, `bg-raised`, `border-line`, `border-line-strong`, `text-fg`, `text-fg-muted`, `bg-trace-warning`, `bg-trace-info`).

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/KanbanHeader.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/KanbanHeader.tsx desktop/src/components/KanbanHeader.test.tsx
git commit -m "feat(desktop): add unified KanbanHeader with search, attention filter, and refresh"
```

---

### Task 3: Create `KanbanSystemBanners` Component

**Files:**
- Create: `desktop/src/components/KanbanSystemBanners.tsx`
- Test: `desktop/src/components/KanbanSystemBanners.test.tsx`

**Interfaces:**
- Consumes: `KanbanBoardMeta`, `KanbanCard`, `KanbanMergeBlock` from `../lib/kanbanColumns`
- Produces:
```ts
export type RecoverTarget = "done" | "needs_you";

export interface KanbanSystemBannersProps {
  actionError: string | null;
  onDismissActionError: () => void;
  mergeBlock: KanbanMergeBlock | null;
  blockedCard: KanbanCard | undefined;
  recovering: boolean;
  onOpenThread?: (threadId: string) => void;
  onRecover: (
    block: Extract<KanbanMergeBlock, { kind: "uncertain" }>,
    targetState?: RecoverTarget,
  ) => void;
  meta: KanbanBoardMeta;
  isMobile?: boolean;
}
export function KanbanSystemBanners(props: KanbanSystemBannersProps): JSX.Element | null;
```

- [ ] **Step 1: Write failing tests in `desktop/src/components/KanbanSystemBanners.test.tsx`**

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KanbanSystemBanners } from "./KanbanSystemBanners";
import { toCards } from "../lib/kanbanColumns";

afterEach(cleanup);

describe("KanbanSystemBanners", () => {
  it("returns null when there are no errors, merge blocks, or system notices", () => {
    const { container } = render(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={null}
        blockedCard={undefined}
        recovering={false}
        onRecover={vi.fn()}
        meta={{ conflicts: [] }}
      />,
    );
    expect(container.childNodes).toHaveLength(0);
  });

  it("renders actionError, uncertain merge block with running choices, launch_blocked, drain, and conflicts", () => {
    const onDismiss = vi.fn();
    const onRecover = vi.fn();
    const [runningCard] = toCards({
      cards: [{ id: "c1", title: "Card One", state: "running" }],
    });

    render(
      <KanbanSystemBanners
        actionError="merge denied"
        onDismissActionError={onDismiss}
        mergeBlock={{ kind: "uncertain", cardId: "c1", actionId: "a1", reason: "restart" }}
        blockedCard={runningCard}
        recovering={false}
        onRecover={onRecover}
        meta={{
          launchBlocked: "missing skill: brainstorming",
          drain: { state: "draining", phase: "waiting_idle" },
          conflicts: [{ name: "brainstorming", paths: ["/a", "/b"] }],
        }}
      />,
    );

    expect(screen.getByRole("alert").textContent).toContain("merge denied");
    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "标为已完成并解锁" }));
    expect(onRecover).toHaveBeenCalledWith(
      { kind: "uncertain", cardId: "c1", actionId: "a1", reason: "restart" },
      "done",
    );

    expect(screen.getByText(/当前暂停派发新任务/)).toBeTruthy();
    expect(screen.getByText(/missing skill: brainstorming/)).toBeTruthy();
    expect(screen.getByText(/队列排空中/)).toBeTruthy();
    expect(screen.getByText(/检测到 1 个 Skill 命名冲突/)).toBeTruthy();
  });

  it("renders corrupt merge block without any recovery or delete button", () => {
    render(
      <KanbanSystemBanners
        actionError={null}
        onDismissActionError={vi.fn()}
        mergeBlock={{ kind: "corrupt", reason: "bad json" }}
        blockedCard={undefined}
        recovering={false}
        onRecover={vi.fn()}
        meta={{ conflicts: [] }}
      />,
    );
    expect(screen.getByText("合并状态异常")).toBeTruthy();
    expect(screen.getByText("bad json")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/KanbanSystemBanners.test.tsx`
Expected: FAIL because `KanbanSystemBanners.tsx` does not exist.

- [ ] **Step 3: Implement `desktop/src/components/KanbanSystemBanners.tsx`**

Move and upgrade `MergeBlockBanner` from `ProjectKanban.tsx` into `KanbanSystemBanners.tsx`, preserving all safety gates and copy (`合并待确认` / `合并状态异常` / `转为待处理并解锁` / `标为已完成并解锁` / `确认并解锁` / `打开会话`), and add:
- `actionError` banner (`role="alert"`, `border-l-2 border-l-trace-danger`).
- `meta.launchBlocked` banner (`role="status"`, warning dot + `当前暂停派发新任务` + reason text).
- `meta.drain` banner when `state === "draining"` or `state === "other_plugin"`.
- `meta.conflicts` collapsible `<details>` showing `检测到 N 个 Skill 命名冲突` and listing each conflict's name + paths.
- Return `null` when none of the above are active.

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/KanbanSystemBanners.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/KanbanSystemBanners.tsx desktop/src/components/KanbanSystemBanners.test.tsx
git commit -m "feat(desktop): add KanbanSystemBanners for merge blocks, launch_blocked, drain, and conflicts"
```

---

### Task 4: Create `KanbanCardItem` Component (Desktop Card)

**Files:**
- Create: `desktop/src/components/KanbanCardItem.tsx`
- Test: `desktop/src/components/KanbanCardItem.test.tsx`

**Interfaces:**
- Consumes: `KanbanCard`, `cardPrimaryTimestamp`, `cardStatusMeta`, `formatRelativeTime` from `../lib/kanbanColumns`
- Produces:
```ts
export interface KanbanCardItemProps {
  card: KanbanCard;
  selected: boolean;
  pendingAction?: "request" | "cancel";
  mergeBusy: boolean;
  onSelect: (cardId: string) => void;
  onOpenThread?: (threadId: string) => void;
  onMergeRequest: (cardId: string) => void;
  onMergeCancel: (cardId: string) => void;
}
export function KanbanCardItem(props: KanbanCardItemProps): JSX.Element;
```

- [ ] **Step 1: Write failing tests in `desktop/src/components/KanbanCardItem.test.tsx`**

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KanbanCardItem } from "./KanbanCardItem";
import { toCards } from "../lib/kanbanColumns";

afterEach(cleanup);

describe("KanbanCardItem", () => {
  it("renders title, status badge, detail snippet, branch info, and non-nested buttons", () => {
    const onSelect = vi.fn();
    const onOpenThread = vi.fn();
    const onMergeRequest = vi.fn();

    const [card] = toCards({
      cards: [
        {
          id: "c1",
          title: "Improve kanban cards",
          state: "awaiting_merge",
          kind: "merge",
          source: "kanban/ui",
          base: "main",
          detail: "ready for review",
          thread_id: "t1",
          enqueued_at: "2026-12-04T11:00:00Z",
        },
      ],
    });

    const { container } = render(
      <ul>
        <KanbanCardItem
          card={card}
          selected={false}
          mergeBusy={false}
          onSelect={onSelect}
          onOpenThread={onOpenThread}
          onMergeRequest={onMergeRequest}
          onMergeCancel={vi.fn()}
        />
      </ul>,
    );

    // Ensure no nested buttons exist
    expect(container.querySelector("button button")).toBeNull();

    expect(screen.getByText("待合并")).toBeTruthy();
    expect(screen.getByText("ready for review")).toBeTruthy();
    expect(screen.getByText("kanban/ui → main")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Improve kanban cards/ }));
    expect(onSelect).toHaveBeenCalledWith("c1");

    fireEvent.click(screen.getByRole("button", { name: "打开会话" }));
    expect(onOpenThread).toHaveBeenCalledWith("t1");

    fireEvent.click(screen.getByRole("button", { name: "合并" }));
    expect(onMergeRequest).toHaveBeenCalledWith("c1");
  });

  it("shows merge queue position and cancel button for merge_queued, and no cancel for merging", () => {
    const onMergeCancel = vi.fn();
    const [queued, merging] = toCards({
      cards: [
        { id: "q1", title: "Queued", state: "merge_queued", merge_queue_position: 2 },
        { id: "m1", title: "Merging", state: "running", merging: true },
      ],
    });

    const { rerender } = render(
      <ul>
        <KanbanCardItem
          card={queued}
          selected={false}
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={onMergeCancel}
        />
      </ul>,
    );
    expect(screen.getByText("合并队列 #2")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "取消排队" }));
    expect(onMergeCancel).toHaveBeenCalledWith("q1");

    rerender(
      <ul>
        <KanbanCardItem
          card={merging}
          selected={false}
          mergeBusy
          onSelect={vi.fn()}
          onMergeRequest={vi.fn()}
          onMergeCancel={onMergeCancel}
        />
      </ul>,
    );
    expect(screen.getByText("合并中")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /取消/ })).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/KanbanCardItem.test.tsx`
Expected: FAIL because `KanbanCardItem.tsx` does not exist.

- [ ] **Step 3: Implement `desktop/src/components/KanbanCardItem.tsx`**

Implement `KanbanCardItem` as a `<li>` with:
- Selected styling (`border-line-strong bg-raised/50 ring-1 ring-line-strong/60`) vs default (`border-line bg-surface hover:border-line-strong hover:bg-raised/25`).
- Top row: sibling `<button>` for title (`line-clamp-2 text-left text-[13px] font-medium leading-snug text-fg`, calls `onSelect(card.id)`) + optional sibling icon `<button aria-label="打开会话" title="直接打开会话">` when `card.threadId && onOpenThread`.
- Meta row: semantic status pill with tone dot (`toneDotClass(meta.tone)` mapping to `bg-trace-success` / `bg-trace-warning` / `bg-trace-danger` / `bg-trace-info` / `bg-fg-faint`; pulsing dot when `card.merging`), plus right-aligned relative timestamp (`formatRelativeTime(cardPrimaryTimestamp(card))`).
- Optional branch line when `card.kind === "merge" && card.source`: `${card.source}${card.base ? ` → ${card.base}` : ""}` in `font-mono text-[11px] text-fg-subtle`.
- Optional 1-line detail snippet (`truncate text-[11px] text-fg-subtle`) when `card.detail` is non-empty.
- Footer action row for `awaiting_merge` (`合并` / `加入合并队列` / `提交中…`) and `merge_queued` (`取消排队` / `取消中…`).

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/KanbanCardItem.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/KanbanCardItem.tsx desktop/src/components/KanbanCardItem.test.tsx
git commit -m "feat(desktop): add KanbanCardItem with semantic status badges and quick actions"
```

---

### Task 5: Create `KanbanCardDrawer` Component

**Files:**
- Create: `desktop/src/components/KanbanCardDrawer.tsx`
- Test: `desktop/src/components/KanbanCardDrawer.test.tsx`

**Interfaces:**
- Consumes: `KanbanCard`, `cardStatusMeta`, `formatRelativeTime` from `../lib/kanbanColumns`
- Produces:
```ts
export interface KanbanCardDrawerProps {
  card: KanbanCard | null;
  pendingAction?: "request" | "cancel";
  mergeBusy: boolean;
  isMobile?: boolean;
  onClose: () => void;
  onOpenThread?: (threadId: string) => void;
  onMergeRequest: (cardId: string) => void;
  onMergeCancel: (cardId: string) => void;
}
export function KanbanCardDrawer(props: KanbanCardDrawerProps): JSX.Element | null;
```

- [ ] **Step 1: Write failing tests in `desktop/src/components/KanbanCardDrawer.test.tsx`**

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { KanbanCardDrawer } from "./KanbanCardDrawer";
import { toCards } from "../lib/kanbanColumns";

afterEach(cleanup);

describe("KanbanCardDrawer", () => {
  it("returns null when card is null", () => {
    const { container } = render(
      <KanbanCardDrawer
        card={null}
        mergeBusy={false}
        onClose={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );
    expect(container.childNodes).toHaveLength(0);
  });

  it("displays full card details, triggers thread & merge callbacks, and closes on Escape", () => {
    const onClose = vi.fn();
    const onOpenThread = vi.fn();
    const onMergeRequest = vi.fn();
    const [card] = toCards({
      cards: [
        {
          id: "card-42",
          title: "Full detail card",
          state: "awaiting_merge",
          kind: "implementation",
          thread_id: "t-exec",
          origin_thread_id: "t-origin",
          spec_path: "docs/spec.md",
          plan_path: "docs/plan.md",
          workdir: "/repo/.worktrees/kanban/card-42",
          detail: "All tests green",
          enqueued_at: "2026-12-04T09:00:00Z",
          session_observation: "not_loaded",
          stale: true,
        },
      ],
    });

    render(
      <KanbanCardDrawer
        card={card}
        mergeBusy={false}
        onClose={onClose}
        onOpenThread={onOpenThread}
        onMergeRequest={onMergeRequest}
        onMergeCancel={vi.fn()}
      />,
    );

    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByText("Full detail card")).toBeTruthy();
    expect(screen.getByText("card-42")).toBeTruthy();
    expect(screen.getByText("All tests green")).toBeTruthy();
    expect(screen.getByText("docs/spec.md")).toBeTruthy();
    expect(screen.getByText("docs/plan.md")).toBeTruthy();
    expect(screen.getByText("/repo/.worktrees/kanban/card-42")).toBeTruthy();
    expect(screen.getByText(/当前宿主未加载/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "打开执行会话" }));
    expect(onOpenThread).toHaveBeenCalledWith("t-exec");

    fireEvent.click(screen.getByRole("button", { name: "打开来源讨论" }));
    expect(onOpenThread).toHaveBeenCalledWith("t-origin");

    fireEvent.click(screen.getByRole("button", { name: "合并" }));
    expect(onMergeRequest).toHaveBeenCalledWith("card-42");

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/KanbanCardDrawer.test.tsx`
Expected: FAIL because `KanbanCardDrawer.tsx` does not exist.

- [ ] **Step 3: Implement `desktop/src/components/KanbanCardDrawer.tsx`**

Implement `KanbanCardDrawer`:
- Return `null` when `card === null`.
- `useEffect` listening for `keydown` Escape to call `onClose()`.
- Backdrop overlay (`bg-black/30`) clicking directly on backdrop calls `onClose()`.
- Slide-over panel (`role="dialog"`, `aria-modal="true"`, `aria-labelledby="kanban-drawer-title"`):
  - Desktop: `w-[380px] max-w-[90%] border-l border-line-strong bg-panel shadow-xl`
  - Mobile: `w-full max-w-[92%] border-l border-line-strong bg-panel shadow-xl`
- Header: status pill + kind pill (`实现任务` / `合并任务`) + close button (`aria-label="关闭详情"`), full title, monospace `card.id` with copy button.
- Action bar: `打开执行会话` (`card.threadId`), `打开来源讨论` (`card.originThreadId && card.originThreadId !== card.threadId`), and merge / cancel button for `awaiting_merge` / `merge_queued`.
- Conditional sections (only render when data exists):
  - `detail` block (`border-trace-danger/50` when `card.state === "failed"`, else `border-line`).
  - Session observation / stale diagnostic (`当前宿主未加载（历史可能仍存在）` when `stale || sessionObservation === "not_loaded"`, `当前宿主未观测到（历史可能仍存在）` when `sessionObservation === "unknown"`).
  - Branch / originCard info (`source`, `base`, `originCard`).
  - Timeline (`enqueuedAt`, `mergeQueuedAt`, `terminalAt`, `lastAliveAt`, `observedAt`) with relative + formatted local time.
  - Files & workdir (`specPath`, `planPath`, `workdir`) with copy-to-clipboard button (`navigator.clipboard?.writeText`, showing `已复制` feedback for 1.5s).

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/KanbanCardDrawer.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/KanbanCardDrawer.tsx desktop/src/components/KanbanCardDrawer.test.tsx
git commit -m "feat(desktop): add KanbanCardDrawer slide-over detail panel"
```

---

### Task 6: Upgrade `MobileKanbanView`, Wire `ProjectKanban` & `App.tsx`, and Update Tests

**Files:**
- Modify: `desktop/src/components/MobileKanbanView.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/App.tsx` (lines ~5531-5559)
- Test: `desktop/src/components/MobileKanbanView.test.tsx`
- Test: `desktop/src/components/ProjectKanban.test.tsx`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `KanbanHeader`, `KanbanSystemBanners`, `KanbanCardItem`, `KanbanCardDrawer`, extended `kanbanColumns.ts`
- Updates `ProjectKanban` props: adds optional `onClose?: () => void`
- Updates `MobileKanbanViewProps`: adds optional `selectedCardId?: string | null`, `onSelectCard?: (cardId: string) => void`, `totalColumns?: Record<KanbanColumn, KanbanCard[]>`, `isFiltered?: boolean`, `onClearFilters?: () => void`

- [ ] **Step 1: Update `MobileKanbanView.tsx`**

- Add 6px semantic tone dot to each of the 4 overview tiles (`queued`: `bg-fg-faint`, `doing`: `bg-trace-info`, `needDecision`: `bg-trace-warning`, `done`: `bg-trace-success`).
- When `isFiltered && totalCardsInFilteredBoard === 0`, render a centered empty-filter block (`没有匹配的卡片` + `清除筛选` button).
- In card items:
  - Clicking title button calls `onSelectCard ? onSelectCard(card.id) : (card.threadId && onOpenThread?.(card.threadId))` (keeps backward compatibility for standalone tests while enabling drawer in `ProjectKanban`).
  - Add sibling quick-open button (`aria-label="打开会话"`) when `onSelectCard && card.threadId && onOpenThread`.
  - Render semantic status pill with tone dot (`cardStatusMeta(card)`), relative timestamp, and 1-line `card.detail` snippet if present.
- Show `visible / total` in section headers when `totalColumns` has more cards than `columns`.

- [ ] **Step 2: Refactor `ProjectKanban.tsx` to compose the new components**

- Add `onClose?: () => void` prop.
- Parse `boardMeta = useMemo(() => parseBoardMeta(displayBoard), [displayBoard])`.
- Add filter & selection state:
  - `searchQuery` (`string`, default `""`)
  - `onlyAttention` (`boolean`, default `false`)
  - `selectedCardId` (`string | null`, default `null`)
  - Reset all three when `project` changes or `enabled` becomes `false`.
- Compute `filteredCards = useMemo(() => filterCards(cards, searchQuery, onlyAttention), [cards, searchQuery, onlyAttention])`, `filteredColumns = useMemo(() => boardColumns(filteredCards), [filteredCards])`, `attentionCount = useMemo(() => cards.filter(isCardAttention).length, [cards])`.
- Derive `selectedCard = useMemo(() => cards.find((c) => c.id === selectedCardId) ?? null, [cards, selectedCardId])`.
- Render `<section className="relative flex min-h-0 flex-1 flex-col overflow-hidden bg-surface">`:
  - `<KanbanHeader ... />`
  - Ready mobile branch: `<MobileKanbanView ... topNotices={notices} onSelectCard={setSelectedCardId} ... />`
  - Ready desktop branch: `<KanbanSystemBanners ... />` + 4-column grid using `KanbanCardItem`, semantic column header dots, `needDecision` active highlight (`border-trace-warning/50`), `暂无任务` vs `无匹配卡片` empty copy, and `done` collapse button.
  - Unavailable / loading / `not_added` / `disabled` states preserved with clean spacing and collapsible `<Diagnostics />`.
  - `<KanbanCardDrawer card={selectedCard} ... />` inside the `<section>` so it slides over the board cleanly.

- [ ] **Step 3: Remove duplicate header bar in `desktop/src/App.tsx`**

In `desktop/src/App.tsx` (~lines 5531-5558), remove the outer `<div className="flex shrink-0 items-center justify-between border-b border-line px-3 py-1">` containing the redundant project name & `关闭看板` button, and pass `onClose={() => setKanbanProject(null)}` directly to `<ProjectKanban />`.

- [ ] **Step 4: Update & expand tests in `ProjectKanban.test.tsx`, `MobileKanbanView.test.tsx`, and `App.test.tsx`**

- Run existing suites to see which assertions need alignment with the new drawer/header interaction:
  `cd desktop && npx vitest run src/components/ProjectKanban.test.tsx src/components/MobileKanbanView.test.tsx src/App.test.tsx`
- Update card-click tests in `ProjectKanban.test.tsx` to verify:
  1. Clicking a card opens `KanbanCardDrawer` with full details, and clicking `打开执行会话` or the card's quick `打开会话` button calls `onOpenThread`.
  2. Searching and toggling `需关注` filters cards and updates header counts.
  3. `launch_blocked`, `drain`, and `conflicts` render in the system banner area.
  4. All existing safety-gate, empty-state, cold-start, fallback, and done-collapse tests remain green.
- Add mobile filter-empty and drawer-open assertions in `MobileKanbanView.test.tsx`.
- Verify `App.test.tsx` confirms `关闭看板` works from the unified header.

- [ ] **Step 5: Run full desktop test suite & build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest suites (including `themeTokens.test.ts` and `themeContrast.test.ts`) PASS, `tsc && vite build` exits 0.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/MobileKanbanView.tsx desktop/src/components/MobileKanbanView.test.tsx desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): integrate redesigned kanban board, drawer, and unified header"
```

---

### Task 7: Visual Verification & Project Management Sync

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Capture and inspect headless Chrome screenshots**

Verify dark & light themes and desktop & mobile viewports using the `ui-screenshot` workflow (`cd desktop && npm run shot -- ...` or fixture check if kanban fixture exists; if no kanban fixture exists, verify build + contrast tests and note in completion report).

- [ ] **Step 2: Update project management docs**

Add the completed Kanban UI/UX redesign item with verifiable code references and test command to `docs/project-management/desktop.md`, and increment the count in `docs/project-management/README.md`.

- [ ] **Step 3: Final verification & commit**

Run: `cd desktop && npm test && npm run build`
Expected: PASS.

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs: record kanban UI/UX redesign completion in project management"
```
