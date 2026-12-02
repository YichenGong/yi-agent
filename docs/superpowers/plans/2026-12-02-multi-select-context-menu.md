# 多选会话右键菜单批量操作 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 支持在侧栏多选若干会话后，通过右键菜单（及键盘菜单键）对全部已选会话批量执行打标签、移出/加入分组、创建副本、置顶/取消置顶与删除操作，并与单会话右键菜单共用同一套派生逻辑。

**Architecture:** 新增纯函数模块 `desktop/src/lib/threadContextMenu.ts` 统一负责目标集合解析与菜单状态派生（单选是 `targetIds.length === 1` 的特例）；`ThreadSidebar` 的 `menu` 状态升级为 `{ kind: "thread"; anchorId: string; targetIds: string[] }` 并新增可选批量回调 props（缺省降级循环单条回调）；`App.tsx` 抽离内部单条执行 helper 供单条与批量回调复用，批量执行完毕后统一触发一次 `sess.refreshThreads()` 并汇总部分失败错误。

**Tech Stack:** TypeScript, React 18, Vitest, @testing-library/react (`cd desktop && npx vitest run ...`).

## Global Constraints

- 纯前端改动（`desktop/src/`），不改动后端 Rust 代码、RPC 协议或 TypeScript bindings。
- 不做乐观更新：所有批量写 RPC 完成后统一调用 `sess.refreshThreads()` 以服务端状态为权威。
- 多选态触发规则：
  - `selected.size >= 2 && selected.has(clickedId)`：操作全部已选会话（按 `visibleThreadIds` 渲染顺序去重排列，不在 `visibleThreadIds` 中的已选 id 按 `selected` 迭代顺序附在末尾），不清空多选。
  - 其他情况：操作 `[clickedId]`；若 `selected.size > 0 && !selected.has(clickedId)` 则清空 `selected` 与 `selectionAnchor`。
- 多选菜单项规则：
  - 多选菜单（`targetIds.length >= 2`）顶部显示 `已选 N 个会话`，且**隐藏「重命名」**。
  - 标签：全同色高亮该色点，全无标签高亮「无标签」，混合态均不高亮；点击后设置全部目标。
  - 移出分组：涉及 1 个组显示 `移出分组（组名）`，涉及多个组显示 `移出所在分组`；点击后对每个涉及的组调用 `onSetGroupMembers` 摘除目标会话。
  - 加入分组：仅所有目标同属同一个 workspace 时显示；列出「并非全部目标已在其中」的组，点击 `加入 组名` 批量加入尚未在组里的目标。
  - 创建副本：多选显示 `创建副本（N）`；单选显示 `创建副本`。
  - 置顶/取消置顶：多选时过滤掉 lead 会话（全为 lead 则隐藏）；剩余全员已置顶显示 `取消置顶（M）` 并全部取消置顶，否则显示 `置顶（M）` 并仅对尚未置顶的会话执行置顶。
  - 删除：多选时过滤掉 lead 会话（全为 lead 则隐藏）；显示 `删除（M）`，点击后先 `window.confirm("确定删除选中的 M 个会话？")`，取消则保留多选态且不删，确认后串行逐条删除（沿用每条的服务端 `needs_confirmation`、worktree 提示、缓存清理与删除当前会话切走逻辑）。
  - 单选时保持既有文案（无数量后缀）与既有行为（不做 lead 过滤，不破坏既有测试）。
- 通过多选右键菜单触发并确认执行的任意动作，完成后清空 `selected` 与 `selectionAnchor`。
- 移动端长按（`isMobile`）行为不变。

---

### Task 1: 新增纯函数模块 `threadContextMenu.ts` 及其单测

**Files:**
- Create: `desktop/src/lib/threadContextMenu.ts`
- Create: `desktop/src/lib/threadContextMenu.test.ts`

**Interfaces:**
- Consumes: `SessionGroup`, `ThreadSummary`, `WorkspaceGroup` from `./protocol`; `isValidTagId`, `TagId` from `./threadTags`.
- Produces:
  - `resolveContextMenuTargets(clickedId: string, selected: ReadonlySet<string>, visibleThreadIds: readonly string[]): { targetIds: string[]; clearSelection: boolean }`
  - `ThreadMenuLeaveGroup = { workspace: string; group: SessionGroup; removeIds: string[] }`
  - `ThreadMenuJoinGroup = { workspace: string; group: SessionGroup; addIds: string[] }`
  - `ThreadMenuPinAction = { nextPinned: boolean; targetIds: string[]; displayCount: number }`
  - `ThreadMenuState = { isMulti: boolean; count: number; targetIds: string[]; checkedTag: TagId | "none" | null; leaveGroups: ThreadMenuLeaveGroup[]; joinableGroups: ThreadMenuJoinGroup[]; canRename: boolean; pinAction: ThreadMenuPinAction | null; deleteTargetIds: string[]; forkTargetIds: string[] }`
  - `buildThreadMenuState(params: { targetIds: readonly string[]; threadsById: ReadonlyMap<string, ThreadSummary>; workspaceOf: (id: string) => string | null; groupsFor: (id: string) => { workspace: string; group: SessionGroup }[]; workspaceGroups: readonly WorkspaceGroup[]; leadIds: ReadonlySet<string> }): ThreadMenuState`

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/lib/threadContextMenu.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import type { SessionGroup, ThreadSummary, WorkspaceGroup } from "./protocol";
import { buildThreadMenuState, resolveContextMenuTargets } from "./threadContextMenu";

const mkThread = (
  id: string,
  opts: { cwd?: string; tag?: string | null; pinned?: boolean; role?: string } = {},
): ThreadSummary => ({
  thread_id: id,
  title: id,
  cwd: opts.cwd ?? "/work/a",
  updated_at: 1000,
  created_at: 1000,
  tag: opts.tag ?? undefined,
  pinned: opts.pinned ?? false,
  role: opts.role,
});

describe("resolveContextMenuTargets", () => {
  it("returns clickedId alone when nothing is selected", () => {
    expect(resolveContextMenuTargets("b", new Set(), ["a", "b", "c"])).toEqual({
      targetIds: ["b"],
      clearSelection: false,
    });
  });

  it("returns all selected ids in visible order when right-clicking a selected row (>=2)", () => {
    expect(
      resolveContextMenuTargets("c", new Set(["c", "a"]), ["a", "b", "c", "a"]),
    ).toEqual({
      targetIds: ["a", "c"],
      clearSelection: false,
    });
  });

  it("appends selected ids missing from visibleThreadIds at the end", () => {
    expect(
      resolveContextMenuTargets("a", new Set(["x", "a", "b"]), ["a", "b"]),
    ).toEqual({
      targetIds: ["a", "b", "x"],
      clearSelection: false,
    });
  });

  it("clears selection and targets clickedId when right-clicking an unselected row during multi-select", () => {
    expect(
      resolveContextMenuTargets("b", new Set(["a", "c"]), ["a", "b", "c"]),
    ).toEqual({
      targetIds: ["b"],
      clearSelection: true,
    });
  });

  it("clears single selection when right-clicking a different row", () => {
    expect(
      resolveContextMenuTargets("b", new Set(["a"]), ["a", "b"]),
    ).toEqual({
      targetIds: ["b"],
      clearSelection: true,
    });
  });

  it("keeps single selection without clearing when right-clicking the same single selected row", () => {
    expect(
      resolveContextMenuTargets("a", new Set(["a"]), ["a", "b"]),
    ).toEqual({
      targetIds: ["a"],
      clearSelection: false,
    });
  });
});

describe("buildThreadMenuState", () => {
  function setup(
    workspaceGroups: WorkspaceGroup[],
    leadIds: ReadonlySet<string> = new Set(),
  ) {
    const threadsById = new Map<string, ThreadSummary>();
    const wsById = new Map<string, string>();
    for (const wg of workspaceGroups) {
      for (const t of wg.threads) {
        threadsById.set(t.thread_id, t);
        wsById.set(t.thread_id, wg.workspace);
      }
    }
    const groupsFor = (id: string) => {
      const res: { workspace: string; group: SessionGroup }[] = [];
      for (const wg of workspaceGroups) {
        for (const g of wg.groups ?? []) {
          if (g.threadIds.includes(id)) res.push({ workspace: wg.workspace, group: g });
        }
      }
      return res;
    };
    return (targetIds: string[]) =>
      buildThreadMenuState({
        targetIds,
        threadsById,
        workspaceOf: (id) => wsById.get(id) ?? null,
        groupsFor,
        workspaceGroups,
        leadIds,
      });
  }

  it("computes single-thread menu state matching existing single-row semantics", () => {
    const g1: SessionGroup = { id: "g1", name: "组一", description: "", threadIds: ["t1"] };
    const g2: SessionGroup = { id: "g2", name: "组二", description: "", threadIds: [] };
    const build = setup([
      {
        workspace: "/work/a",
        exists: true,
        threads: [mkThread("t1", { tag: "red", pinned: true })],
        groups: [g1, g2],
      },
    ]);

    const st = build(["t1"]);
    expect(st.isMulti).toBe(false);
    expect(st.count).toBe(1);
    expect(st.checkedTag).toBe("red");
    expect(st.canRename).toBe(true);
    expect(st.leaveGroups).toEqual([{ workspace: "/work/a", group: g1, removeIds: ["t1"] }]);
    expect(st.joinableGroups).toEqual([{ workspace: "/work/a", group: g2, addIds: ["t1"] }]);
    expect(st.pinAction).toEqual({ nextPinned: false, targetIds: ["t1"], displayCount: 1 });
    expect(st.deleteTargetIds).toEqual(["t1"]);
    expect(st.forkTargetIds).toEqual(["t1"]);
  });

  it("handles checkedTag for same tag, all untagged, and mixed tags in multi-select", () => {
    const build = setup([
      {
        workspace: "/work/a",
        exists: true,
        threads: [
          mkThread("r1", { tag: "red" }),
          mkThread("r2", { tag: "red" }),
          mkThread("b1", { tag: "blue" }),
          mkThread("n1"),
          mkThread("n2"),
        ],
      },
    ]);

    expect(build(["r1", "r2"]).checkedTag).toBe("red");
    expect(build(["n1", "n2"]).checkedTag).toBe("none");
    expect(build(["r1", "b1"]).checkedTag).toBeNull();
    expect(build(["r1", "n1"]).checkedTag).toBeNull();
  });

  it("aggregates leaveGroups across multiple groups and filters joinableGroups within same workspace", () => {
    const g1: SessionGroup = { id: "g1", name: "登录", description: "", threadIds: ["t1", "t9"] };
    const g2: SessionGroup = { id: "g2", name: "支付", description: "", threadIds: ["t2"] };
    const g3: SessionGroup = { id: "g3", name: "全部", description: "", threadIds: ["t1", "t2"] };
    const build = setup([
      {
        workspace: "/work/a",
        exists: true,
        threads: [mkThread("t1"), mkThread("t2"), mkThread("t9")],
        groups: [g1, g2, g3],
      },
    ]);

    const st = build(["t1", "t2"]);
    expect(st.isMulti).toBe(true);
    expect(st.canRename).toBe(false);
    expect(st.leaveGroups).toEqual([
      { workspace: "/work/a", group: g1, removeIds: ["t1"] },
      { workspace: "/work/a", group: g3, removeIds: ["t1", "t2"] },
      { workspace: "/work/a", group: g2, removeIds: ["t2"] },
    ]);
    // g3 already contains both t1 and t2 so it is not joinable; g1 misses t2, g2 misses t1.
    expect(st.joinableGroups).toEqual([
      { workspace: "/work/a", group: g1, addIds: ["t2"] },
      { workspace: "/work/a", group: g2, addIds: ["t1"] },
    ]);
  });

  it("hides joinableGroups when selected threads span multiple workspaces", () => {
    const gA: SessionGroup = { id: "gA", name: "A组", description: "", threadIds: [] };
    const build = setup([
      { workspace: "/work/a", exists: true, threads: [mkThread("t1", { cwd: "/work/a" })], groups: [gA] },
      { workspace: "/work/b", exists: true, threads: [mkThread("t2", { cwd: "/work/b" })], groups: [] },
    ]);

    expect(build(["t1", "t2"]).joinableGroups).toEqual([]);
  });

  it("pins only unpinned non-lead threads on mixed pin state, and unpins all when all pinned", () => {
    const build = setup(
      [
        {
          workspace: "/work/a",
          exists: true,
          threads: [
            mkThread("p1", { pinned: true }),
            mkThread("p2", { pinned: true }),
            mkThread("u1", { pinned: false }),
            mkThread("lead", { role: "lead", pinned: false }),
          ],
        },
      ],
      new Set(["lead"]),
    );

    // Mixed: p1 pinned, u1 unpinned, lead excluded -> pin only u1, displayCount = 2 (eligible)
    const mixed = build(["p1", "u1", "lead"]);
    expect(mixed.pinAction).toEqual({
      nextPinned: true,
      targetIds: ["u1"],
      displayCount: 2,
    });
    expect(mixed.deleteTargetIds).toEqual(["p1", "u1"]);
    expect(mixed.forkTargetIds).toEqual(["p1", "u1", "lead"]);

    // All non-lead pinned -> unpin both
    const allPinned = build(["p1", "p2", "lead"]);
    expect(allPinned.pinAction).toEqual({
      nextPinned: false,
      targetIds: ["p1", "p2"],
      displayCount: 2,
    });
  });

  it("hides pin and delete in multi-select when all selected threads are leads", () => {
    const build = setup(
      [
        {
          workspace: "/work/a",
          exists: true,
          threads: [mkThread("l1", { role: "lead" })],
        },
        {
          workspace: "/work/b",
          exists: true,
          threads: [mkThread("l2", { role: "lead" })],
        },
      ],
      new Set(["l1", "l2"]),
    );

    const st = build(["l1", "l2"]);
    expect(st.pinAction).toBeNull();
    expect(st.deleteTargetIds).toEqual([]);
    expect(st.forkTargetIds).toEqual(["l1", "l2"]);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/threadContextMenu.test.ts`
Expected: FAIL because `src/lib/threadContextMenu.ts` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/lib/threadContextMenu.ts`**

Create `desktop/src/lib/threadContextMenu.ts`:

```ts
import type { SessionGroup, ThreadSummary, WorkspaceGroup } from "./protocol";
import { isValidTagId, type TagId } from "./threadTags";

export interface ThreadMenuLeaveGroup {
  workspace: string;
  group: SessionGroup;
  removeIds: string[];
}

export interface ThreadMenuJoinGroup {
  workspace: string;
  group: SessionGroup;
  addIds: string[];
}

export interface ThreadMenuPinAction {
  nextPinned: boolean;
  /** 实际需要发 RPC 的 id（置顶时只含未置顶条目，取消置顶时含全部可操作条目）。 */
  targetIds: string[];
  /** 菜单文案里展示的可操作条目数（已剔除多选中的 lead）。 */
  displayCount: number;
}

export interface ThreadMenuState {
  isMulti: boolean;
  count: number;
  targetIds: string[];
  /** 全同色时为该 TagId，全无标签时为 "none"，混合态（或空目标）为 null。 */
  checkedTag: TagId | "none" | null;
  leaveGroups: ThreadMenuLeaveGroup[];
  joinableGroups: ThreadMenuJoinGroup[];
  canRename: boolean;
  pinAction: ThreadMenuPinAction | null;
  deleteTargetIds: string[];
  forkTargetIds: string[];
}

/**
 * 解析右键/键盘触发会话菜单时的目标集合，以及是否应清空既有选择态。
 *
 * 规则与 macOS Finder / VS Code 一致：
 * - 多选态（`selected.size >= 2`）下右键**已选**行：操作整批已选会话（按渲染序去重）。
 * - 右键**未选**行：清空原选择态，仅针对该行弹出单会话菜单。
 */
export function resolveContextMenuTargets(
  clickedId: string,
  selected: ReadonlySet<string>,
  visibleThreadIds: readonly string[],
): { targetIds: string[]; clearSelection: boolean } {
  if (selected.size >= 2 && selected.has(clickedId)) {
    const ordered: string[] = [];
    const seen = new Set<string>();
    for (const id of visibleThreadIds) {
      if (selected.has(id) && !seen.has(id)) {
        seen.add(id);
        ordered.push(id);
      }
    }
    for (const id of selected) {
      if (!seen.has(id)) {
        seen.add(id);
        ordered.push(id);
      }
    }
    return { targetIds: ordered, clearSelection: false };
  }
  const clearSelection = selected.size > 0 && !selected.has(clickedId);
  return { targetIds: [clickedId], clearSelection };
}

export function buildThreadMenuState(params: {
  targetIds: readonly string[];
  threadsById: ReadonlyMap<string, ThreadSummary>;
  workspaceOf: (id: string) => string | null;
  groupsFor: (id: string) => { workspace: string; group: SessionGroup }[];
  workspaceGroups: readonly WorkspaceGroup[];
  leadIds: ReadonlySet<string>;
}): ThreadMenuState {
  const { threadsById, workspaceOf, groupsFor, workspaceGroups, leadIds } = params;
  const targets: ThreadSummary[] = [];
  const seen = new Set<string>();
  for (const id of params.targetIds) {
    if (seen.has(id)) continue;
    const t = threadsById.get(id);
    if (!t) continue;
    seen.add(id);
    targets.push(t);
  }

  const targetIds = targets.map((t) => t.thread_id);
  const count = targetIds.length;
  const isMulti = count >= 2;

  let checkedTag: TagId | "none" | null = null;
  if (count > 0) {
    const first: TagId | "none" = isValidTagId(targets[0].tag) ? targets[0].tag : "none";
    const allSame = targets.every((t) => (isValidTagId(t.tag) ? t.tag : "none") === first);
    checkedTag = allSame ? first : null;
  }

  // 移出分组：单选沿用既有规则（只取所在第一个组），多选聚合所有涉及的组。
  const leaveGroups: ThreadMenuLeaveGroup[] = [];
  if (!isMulti && count === 1) {
    const first = groupsFor(targetIds[0])[0];
    if (first) {
      leaveGroups.push({
        workspace: first.workspace,
        group: first.group,
        removeIds: [targetIds[0]],
      });
    }
  } else if (isMulti) {
    const byGroup = new Map<string, ThreadMenuLeaveGroup>();
    for (const id of targetIds) {
      for (const entry of groupsFor(id)) {
        const key = `${entry.workspace}\0${entry.group.id}`;
        const existing = byGroup.get(key);
        if (existing) {
          existing.removeIds.push(id);
        } else {
          const item: ThreadMenuLeaveGroup = {
            workspace: entry.workspace,
            group: entry.group,
            removeIds: [id],
          };
          byGroup.set(key, item);
          leaveGroups.push(item);
        }
      }
    }
  }

  // 加入分组：仅所有目标同属同一个 workspace 时展示，且只列出「还有目标未加入」的组。
  const joinableGroups: ThreadMenuJoinGroup[] = [];
  if (count > 0) {
    const owner = workspaceOf(targetIds[0]);
    if (owner !== null && targetIds.every((id) => workspaceOf(id) === owner)) {
      const ws = workspaceGroups.find((g) => g.workspace === owner);
      for (const group of ws?.groups ?? []) {
        const members = new Set(group.threadIds);
        const addIds = targetIds.filter((id) => !members.has(id));
        if (addIds.length > 0) {
          joinableGroups.push({ workspace: owner, group, addIds });
        }
      }
    }
  }

  // 多选时跳过 lead 会话的置顶与删除；单选保持既有行为。
  const eligible = isMulti ? targets.filter((t) => !leadIds.has(t.thread_id)) : targets;
  let pinAction: ThreadMenuPinAction | null = null;
  if (eligible.length > 0) {
    const allPinned = eligible.every((t) => t.pinned === true);
    if (allPinned) {
      pinAction = {
        nextPinned: false,
        targetIds: eligible.map((t) => t.thread_id),
        displayCount: eligible.length,
      };
    } else {
      pinAction = {
        nextPinned: true,
        targetIds: eligible.filter((t) => !t.pinned).map((t) => t.thread_id),
        displayCount: eligible.length,
      };
    }
  }

  return {
    isMulti,
    count,
    targetIds,
    checkedTag,
    leaveGroups,
    joinableGroups,
    canRename: !isMulti && count === 1,
    pinAction,
    deleteTargetIds: eligible.map((t) => t.thread_id),
    forkTargetIds: targetIds,
  };
}
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/lib/threadContextMenu.test.ts`
Expected: PASS (all 6 test cases green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/threadContextMenu.ts desktop/src/lib/threadContextMenu.test.ts
git commit -m "feat(desktop): add thread context menu target and state helpers"
```

---

### Task 2: 在 `ThreadSidebar` 中接入多选右键菜单与批量动作

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `resolveContextMenuTargets`, `buildThreadMenuState` from `../lib/threadContextMenu`.
- Produces: `ThreadSidebar` 新增 4 个可选 props：
  - `onBatchDelete?: (ids: string[]) => void | Promise<void>`
  - `onBatchTogglePin?: (ids: string[], pinned: boolean) => void | Promise<void>`
  - `onBatchSetTag?: (ids: string[], tag: TagId | null) => void | Promise<void>`
  - `onBatchFork?: (ids: string[]) => void | Promise<void>`
  缺省时依次调用对应的单条回调（`onDelete` / `onTogglePin` / `onSetTag` / `onFork`）。

- [ ] **Step 1: Write failing tests in `desktop/src/components/ThreadSidebar.test.tsx`**

Append a new `describe("多选右键菜单", ...)` block at the end of `desktop/src/components/ThreadSidebar.test.tsx`:

```tsx
describe("多选右键菜单", () => {
  const mkGroups = (): WorkspaceGroup[] => [
    {
      workspace: "/work/projA",
      exists: true,
      threads: [
        { ...thread("a", "A", "/work/projA", "red"), pinned: true },
        { ...thread("b", "B", "/work/projA", "red"), pinned: false },
        { ...thread("c", "C", "/work/projA", "blue"), pinned: false },
      ],
      groups: [
        { id: "grp-1", name: "登录模块", description: "", threadIds: ["a"] },
        { id: "grp-2", name: "本周重点", description: "", threadIds: ["b"] },
      ],
    },
  ];

  it("多选后右键已选行弹出多选菜单（显示数量、隐藏重命名），右键未选行清空多选并弹单选菜单", () => {
    const { container } = renderSidebar({ groups: mkGroups() });
    // 展开两个组框以便点击 a / b
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });
    expect(container.querySelector("[data-selection-bar]")).toBeTruthy();

    // 右键已选行 A：弹多选菜单
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    const menu = container.querySelector<HTMLElement>("[data-thread-menu]")!;
    expect(menu).toBeTruthy();
    expect(menu.textContent).toContain("已选 2 个会话");
    expect(screen.queryByRole("menuitem", { name: "重命名" })).toBeNull();
    expect(screen.getByRole("menuitem", { name: "创建副本（2）" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "置顶（2）" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "删除（2）" })).toBeTruthy();
    // a 和 b 同为红色标签，红点高亮
    expect(screen.getByRole("menuitemradio", { name: "红" }).getAttribute("aria-checked")).toBe("true");

    // 右键未选行 C：清空多选，弹单会话菜单
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="c"]')!);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();
    expect(screen.getByRole("menuitem", { name: "重命名" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "删除" })).toBeTruthy();
  });

  it("多选右键支持批量打标签、置顶、创建副本、加入/移出分组，并在完成后清空多选", async () => {
    const onBatchSetTag = vi.fn();
    const onBatchTogglePin = vi.fn();
    const onBatchFork = vi.fn();
    const onSetGroupMembers = vi.fn().mockResolvedValue(true);

    const { container } = renderSidebar({
      groups: mkGroups(),
      onBatchSetTag,
      onBatchTogglePin,
      onBatchFork,
      onSetGroupMembers,
    });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    const selectAB = () => {
      fireEvent.click(screen.getByText("A"), { ctrlKey: true });
      fireEvent.click(screen.getByText("B"), { ctrlKey: true });
      fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    };

    // 1) 批量打标签
    selectAB();
    fireEvent.click(screen.getByRole("menuitemradio", { name: "绿" }));
    expect(onBatchSetTag).toHaveBeenCalledWith(["a", "b"], "green");
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 2) 混合置顶态：a 已置顶、b 未置顶 -> 只对 b 执行置顶
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "置顶（2）" }));
    expect(onBatchTogglePin).toHaveBeenCalledWith(["b"], true);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 3) 批量创建副本
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本（2）" }));
    expect(onBatchFork).toHaveBeenCalledWith(["a", "b"]);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 4) 批量加入分组（b 尚未在 登录模块 中）
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "加入 登录模块" }));
    await waitFor(() =>
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "grp-1", ["a", "b"]),
    );
    expect(container.querySelector("[data-selection-bar]")).toBeNull();

    // 5) 涉及多个组时显示「移出所在分组」并分别从各组摘除
    onSetGroupMembers.mockClear();
    selectAB();
    fireEvent.click(screen.getByRole("menuitem", { name: "移出所在分组" }));
    await waitFor(() => {
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "grp-1", []);
      expect(onSetGroupMembers).toHaveBeenCalledWith("/work/projA", "grp-2", []);
    });
    expect(container.querySelector("[data-selection-bar]")).toBeNull();
  });

  it("多选删除先弹确认框：取消时保留多选不删，确认后调用 onBatchDelete 并清空多选", () => {
    const confirmSpy = vi.spyOn(window, "confirm");
    const onBatchDelete = vi.fn();
    const { container } = renderSidebar({ groups: mkGroups(), onBatchDelete });
    fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
    fireEvent.click(screen.getByLabelText("展开分组 本周重点"));

    fireEvent.click(screen.getByText("A"), { ctrlKey: true });
    fireEvent.click(screen.getByText("B"), { ctrlKey: true });

    // 取消确认：不触发删除、保留多选
    confirmSpy.mockReturnValueOnce(false);
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    fireEvent.click(screen.getByRole("menuitem", { name: "删除（2）" }));
    expect(confirmSpy).toHaveBeenCalledWith("确定删除选中的 2 个会话？");
    expect(onBatchDelete).not.toHaveBeenCalled();
    expect(container.querySelector("[data-selection-bar]")).toBeTruthy();

    // 同意确认：触发批量删除并清空多选
    confirmSpy.mockReturnValueOnce(true);
    fireEvent.contextMenu(container.querySelector<HTMLElement>('[data-thread-row="a"]')!);
    fireEvent.click(screen.getByRole("menuitem", { name: "删除（2）" }));
    expect(onBatchDelete).toHaveBeenCalledWith(["a", "b"]);
    expect(container.querySelector("[data-selection-bar]")).toBeNull();
    confirmSpy.mockRestore();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "多选右键菜单"`
Expected: FAIL because `ThreadSidebar` still uses single-thread menu logic and does not accept `onBatch*` props.

- [ ] **Step 3: Update `desktop/src/components/ThreadSidebar.tsx`**

1. Import `buildThreadMenuState` and `resolveContextMenuTargets` from `../lib/threadContextMenu`.
2. Add optional props to `ThreadSidebar`:
   - `onBatchDelete?: (ids: string[]) => void | Promise<void>;`
   - `onBatchTogglePin?: (ids: string[], pinned: boolean) => void | Promise<void>;`
   - `onBatchSetTag?: (ids: string[], tag: TagId | null) => void | Promise<void>;`
   - `onBatchFork?: (ids: string[]) => void | Promise<void>;`
3. Update `menu` state type:
   ```ts
   const [menu, setMenu] = useState<
     | { kind: "group"; ws: string }
     | { kind: "child"; ws: string }
     | { kind: "thread"; anchorId: string; targetIds: string[] }
     | { kind: "groupBox"; ws: string; groupId: string }
     | null
   >(null);
   ```
   Update mobile `onLongPress` to set `{ kind: "thread", anchorId: t.id, targetIds: [t.id] }`.
4. Add helpers in `ThreadSidebar`:
   - `clearSelection = () => { setSelected(new Set()); setSelectionAnchor(null); };`
   - `threadsById`: `useMemo` building `Map<string, ThreadSummary>` from `pinned` and `groups.flatMap((g) => g.threads)` (preferring `groups` or `pinned` with `pinned` flag preserved; note: both hold the same `ThreadSummary` from server, merge `pinned` entries first then `groups` entries so `pinned` field is accurate).
   - `leadIds`: `useMemo` collecting `groupLeadId(g.threads)` for each workspace when `leadAgentEnabled` is true.
   - `openThreadMenu(clickedId: string)`: calls `resolveContextMenuTargets(clickedId, selected, visibleThreadIds)`, if `clearSelection` clears selection, sets `newMenuOpen(false)` and `setMenu({ kind: "thread", anchorId: clickedId, targetIds })`.
   - `threadMenuState`: computed when `menu?.kind === "thread"` via `buildThreadMenuState({ targetIds: menu.targetIds, threadsById, workspaceOf: workspaceOfThread, groupsFor: groupsForThread, workspaceGroups: groups, leadIds })`. (Remove old `joinableGroups` / `joinableFor`.)
   - Batch dispatchers with single-callback fallback:
     - `runSetTag(ids, tag)`: if `ids.length > 1` call `onBatchSetTag ? onBatchSetTag(ids, tag) : ids.forEach((id) => onSetTag(id, tag))`; else call `onSetTag(ids[0], tag)`.
     - `runTogglePin(ids, nextPinned)`: if `ids.length > 1` call `onBatchTogglePin ? onBatchTogglePin(ids, nextPinned) : ids.forEach((id) => onTogglePin(id, nextPinned))`; else call `onTogglePin(ids[0], nextPinned)`.
     - `runFork(ids)`: if `ids.length > 1` call `onBatchFork ? onBatchFork(ids) : ids.forEach((id) => onFork(id))`; else call `onFork(ids[0])`.
     - `runDelete(ids)`: if `ids.length > 1` call `onBatchDelete ? onBatchDelete(ids) : ids.forEach((id) => onDelete(id))`; else call `onDelete(ids[0])`.
5. Update `renderThread`:
   - `onContextMenu`: calls `openThreadMenu(t.thread_id)`.
   - `aria-expanded`: `menu?.kind === "thread" && menu.anchorId === t.thread_id`.
   - `onKeyDown`: toggles closed if `menu?.kind === "thread" && menu.anchorId === t.thread_id`, otherwise calls `openThreadMenu(t.thread_id)`.
   - `<Popover open={menu?.kind === "thread" && menu.anchorId === t.thread_id} ...>`: renders menu content from `threadMenuState`:
     - If `threadMenuState.isMulti`, render header `<div className="border-b border-line px-3 py-1 text-xs text-fg-subtle">已选 {threadMenuState.count} 个会话</div>`.
     - Tag radio group: `aria-checked={threadMenuState.checkedTag === id}` / `threadMenuState.checkedTag === "none"`; onClick closes menu, calls `runSetTag(threadMenuState.targetIds, id | null)`, and if `threadMenuState.isMulti` calls `clearSelection()`.
     - Leave group: if `threadMenuState.leaveGroups.length > 0`, render single button with label `threadMenuState.leaveGroups.length === 1 ? \`移出分组（${threadMenuState.leaveGroups[0].group.name}）\` : "移出所在分组"`; onClick closes menu, loops `threadMenuState.leaveGroups` calling `void onSetGroupMembers(workspace, group.id, group.threadIds.filter((id) => !removeSet.has(id)))`, and if `isMulti` calls `clearSelection()`.
     - Joinable groups: render `threadMenuState.joinableGroups`; onClick closes menu, calls `void onSetGroupMembers(workspace, group.id, [...group.threadIds, ...addIds])`, and if `isMulti` calls `clearSelection()`.
     - Fork: label `isMulti ? \`创建副本（${threadMenuState.forkTargetIds.length}）\` : "创建副本"`; onClick closes menu, calls `runFork(threadMenuState.forkTargetIds)`, if `isMulti` calls `clearSelection()`.
     - Rename: render only when `threadMenuState.canRename`.
     - Pin: render only when `threadMenuState.pinAction !== null`; label `${pinAction.nextPinned ? "置顶" : "取消置顶"}${isMulti ? \`（${pinAction.displayCount}）\` : ""}`; onClick closes menu, calls `runTogglePin(pinAction.targetIds, pinAction.nextPinned)`, if `isMulti` calls `clearSelection()`.
     - Delete: render only when `threadMenuState.deleteTargetIds.length > 0`; label `isMulti ? \`删除（${threadMenuState.deleteTargetIds.length}）\` : "删除"`; onClick:
       - closes menu;
       - if `isMulti`: if `!window.confirm(\`确定删除选中的 ${threadMenuState.deleteTargetIds.length} 个会话？\`)` return (preserving selection);
       - calls `runDelete(threadMenuState.deleteTargetIds)`;
       - if `isMulti` calls `clearSelection()`.

- [ ] **Step 4: Run `ThreadSidebar.test.tsx` to verify both new and existing tests pass**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: PASS (all new multi-select tests and all existing sidebar tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): support multi-select context menu in ThreadSidebar"
```

---

### Task 3: 在 `App.tsx` 中实现批量操作回调并接入 `ThreadSidebar`

**Files:**
- Modify: `desktop/src/App.tsx:2855-3017,5096-5115`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `ThreadSidebar` props `onBatchDelete`, `onBatchTogglePin`, `onBatchSetTag`, `onBatchFork` from Task 2.
- Produces: `App.tsx` 中的 `batchForkThreads`、`batchDeleteThreads`、`batchTogglePin`、`batchSetTag`，全部在完成后只触发一次 `sess.refreshThreads()` 并汇总失败错误。

- [ ] **Step 1: Write failing integration tests in `desktop/src/App.test.tsx`**

Append a new `describe("multi-select context menu batch actions", ...)` block to `desktop/src/App.test.tsx` covering:
1. Batch `thread/setTag`: select `t1` and `t2`, right-click `t1`, click "红" -> sends `thread/setTag` for both `t1` and `t2`, and triggers only 1 additional `thread/listAll`.
2. Batch `thread/setPinned`: `t1` already pinned, `t2` unpinned -> right-click `t1`, click "置顶（2）" -> sends `thread/setPinned` only for `t2` with `pinned: true`, refreshes once.
3. Batch `thread/fork` with partial failure: `t1` succeeds, `t2` rejects with error -> both requests sent, error banner surfaces `1/2 项操作失败：...`, refreshes once.
4. Batch `thread/delete`: select `t1` (current) and `t2`, right-click `t1`, click "删除（2）", confirm batch prompt -> `t1` requires `needs_confirmation` (user cancels), `t2` deletes normally -> `t1` stays, `t2` deleted, refreshes once. Also test when `t1` (current) is deleted in batch -> `currentId` resets and kanban clears.

```tsx
describe("multi-select context menu batch actions", () => {
  it("batches thread/setTag and refreshes thread list once", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByText("two")).toBeTruthy());
    const listBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    fireEvent.click(screen.getByText("one"), { ctrlKey: true });
    fireEvent.click(screen.getByText("two"), { ctrlKey: true });
    fireEvent.contextMenu(container.querySelector('[data-thread-row="t1"]')!);
    fireEvent.click(screen.getByRole("menuitemradio", { name: "红" }));

    await waitFor(() => {
      const tagCalls = clients[0].requests.filter((r) => r.method === "thread/setTag");
      expect(tagCalls).toHaveLength(2);
    });
    const tagParams = clients[0].requests
      .filter((r) => r.method === "thread/setTag")
      .map((r) => r.params);
    expect(tagParams).toContainEqual({ threadId: "t1", tag: "red" });
    expect(tagParams).toContainEqual({ threadId: "t2", tag: "red" });
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBe(listBefore + 1),
    );
  });

  it("summarizes partial failure on batch fork and still refreshes once", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.dataSources["thread/fork"] = (params) => {
      const { threadId } = params as { threadId: string };
      if (threadId === "t2") {
        return Promise.reject(Object.assign(new Error("turn_in_progress"), { code: -32001 }));
      }
      return { thread: { thread_id: "t1-fork", title: "one (fork)" } };
    };
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByText("two")).toBeTruthy());
    const listBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    fireEvent.click(screen.getByText("one"), { ctrlKey: true });
    fireEvent.click(screen.getByText("two"), { ctrlKey: true });
    fireEvent.contextMenu(container.querySelector('[data-thread-row="t1"]')!);
    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本（2）" }));

    await waitFor(() => expect(screen.getByText(/1\/2 项操作失败/)).toBeTruthy());
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBe(listBefore + 1),
    );
  });

  it("runs batch delete serially, respects per-thread confirmation, and refreshes once", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.dataSources["thread/delete"] = (params) => {
      const { threadId, force } = params as { threadId: string; force?: boolean };
      if (threadId === "t1" && !force) {
        return { status: "needs_confirmation", active_children: 1 };
      }
      return { status: "deleted" };
    };
    const confirmSpy = vi
      .spyOn(window, "confirm")
      .mockReturnValueOnce(true) // batch confirmation
      .mockReturnValueOnce(false); // cancel t1's needs_confirmation

    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByText("two")).toBeTruthy());
    const listBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    fireEvent.click(screen.getByText("one"), { ctrlKey: true });
    fireEvent.click(screen.getByText("two"), { ctrlKey: true });
    fireEvent.contextMenu(container.querySelector('[data-thread-row="t1"]')!);
    fireEvent.click(screen.getByRole("menuitem", { name: "删除（2）" }));

    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBe(listBefore + 1),
    );
    const deleteCalls = clients[0].requests.filter((r) => r.method === "thread/delete");
    expect(deleteCalls).toEqual([
      { method: "thread/delete", params: { threadId: "t1" } },
      { method: "thread/delete", params: { threadId: "t2" } },
    ]);
    confirmSpy.mockRestore();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "multi-select context menu batch actions"`
Expected: FAIL because `App.tsx` does not pass `onBatch*` props yet (so `thread/listAll` is called N times and errors are not summarized as `1/2 项操作失败`).

- [ ] **Step 3: Refactor single helpers and implement batch handlers in `desktop/src/App.tsx`**

1. Add a small helper in `App.tsx`:
   ```ts
   const summarizeBatchErrors = (errors: string[], total: number): string =>
     errors.length === 1 && total === 1
       ? errors[0]
       : `${errors.length}/${total} 项操作失败：${errors[0]}`;
   ```
2. Extract `deleteThreadInternal(id: string): Promise<string | null>` from `deleteThread` (contains the exact existing delete + `needs_confirmation` + worktree alert + local cleanup + `currentId` reset logic, returning an error string on catch or `null` on success/cancel, WITHOUT calling `force` or `sess.refreshThreads()`).
   - `deleteThread(id)`: calls `deleteThreadInternal(id)`, if error sets `setCurrentError(err)`, then `force((v) => v + 1)` and `await sess.refreshThreads()` (preserving exact existing behavior: note on catch/cancel it returns early without refreshing, so return a discriminated result `{ status: "deleted" | "cancelled" } | { status: "error"; message: string }`).
   - `batchDeleteThreads(ids)`: loops `for (const id of ids)` calling `await deleteThreadInternal(id)` serially; collects error messages; if any errors, calls `setCurrentError(summarizeBatchErrors(errors, ids.length))`; if any deleted or errored, calls `force((v) => v + 1)` and `await sess.refreshThreads()`.
3. Implement `batchForkThreads(ids: string[])`:
   - `Promise.allSettled(ids.map((id) => c.request("thread/fork", { threadId: id })))`
   - Collect rejected reasons via `formatError`; if any, `setCurrentError(summarizeBatchErrors(errors, ids.length))`.
   - Call `await sess.refreshThreads()` and `force((v) => v + 1)`.
4. Implement `batchTogglePin(ids: string[], next: boolean)`:
   - `Promise.allSettled(ids.map((id) => c.request("thread/setPinned", { threadId: id, pinned: next })))`
   - Collect rejected reasons via `formatError`; if any, `setCurrentError(summarizeBatchErrors(errors, ids.length))`.
   - Call `await sess.refreshThreads()` and `force((v) => v + 1)`.
5. Implement `batchSetTag(ids: string[], tag: TagId | null)`:
   - `Promise.allSettled(ids.map((id) => c.request("thread/setTag", { threadId: id, tag })))`
   - Collect rejected reasons via `formatError`; if any, `setCurrentError(summarizeBatchErrors(errors, ids.length))`.
   - Call `await sess.refreshThreads()` and `force((v) => v + 1)`.
6. Wire the four batch props into `<ThreadSidebar ... />` at `App.tsx:5096-5115`:
   ```tsx
   onBatchDelete={batchDeleteThreads}
   onBatchFork={(ids) => void batchForkThreads(ids)}
   onBatchTogglePin={batchTogglePin}
   onBatchSetTag={batchSetTag}
   ```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "multi-select context menu batch actions"`
Then run the full desktop test suite and typecheck:
`cd desktop && npm test && npm run build`
Expected: All tests pass and TypeScript/Vite build succeeds with 0 errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): wire batch context menu operations in App"
```

---

### Task 4: 最终验收检查

**Files:**
- Verify only (no code edits unless issues found).

- [ ] **Step 1: Run targeted & full desktop verification**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All Vitest suites pass and production bundle builds cleanly.

- [ ] **Step 2: Run project CI gate if applicable**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: All gates green.
