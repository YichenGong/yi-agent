# 移除侧栏会话右键菜单中的分组操作 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 从侧栏会话右键菜单（单选、多选与手机端长按共用）中彻底移除「加入分组」与「移出分组 / 移出所在分组」入口，同步精简 `threadContextMenu.ts` 派生状态、清理 4 个无用 i18n 键，并更新单测与项目进度文档。

**Architecture:** 仅修改前端桌面端（`desktop/src/`）的纯菜单状态计算模块、侧栏菜单渲染与中英文 i18n 字典；侧栏的 `workspaceOfThread`、`groupsForThread`、`onSetGroupMembers` 以及会话分组框、拖拽进出组、多选「新建组」和后端 `thread/group/*` RPC 全部保持不变。

**Tech Stack:** TypeScript, React 18, Vitest, Testing Library

## Global Constraints

- 仅移除会话右键菜单中的「加入分组」与「移出分组 / 移出所在分组」；**保留**分组框渲染、折叠、改名/改描述、分组框右键删除、多选底部条「新建组」、以及拖拽进组/拖出分组。
- 不修改任何 Rust 后端代码（`yi-agent-rs/` 零改动）。
- 保留 `ThreadSidebar.tsx` 中的 `workspaceOfThread`、`groupsForThread`、`groupOf`、`onSetGroupMembers`（均仍被拖拽进出组、搜索揭示和多选建组使用）。
- Commit message 遵循 conventional commits（首行 <= 72 字符），不加 `Co-Authored-By`。

---

### Task 1: 精简 `threadContextMenu.ts` 状态模型与单测

**Files:**
- Modify: `desktop/src/lib/threadContextMenu.ts:1-181`
- Modify: `desktop/src/lib/threadContextMenu.test.ts:1-190`

**Interfaces:**
- Consumes: `ThreadSummary` (`desktop/src/lib/protocol.ts`), `isValidTagId`, `TagId` (`desktop/src/lib/threadTags.ts`)
- Produces:
  ```ts
  export interface ThreadMenuState {
    isMulti: boolean;
    count: number;
    targetIds: string[];
    checkedTag: TagId | "none" | null;
    canRename: boolean;
    pinAction: ThreadMenuPinAction | null;
    deleteTargetIds: string[];
    forkTargetIds: string[];
  }

  export function buildThreadMenuState(params: {
    targetIds: readonly string[];
    threadsById: ReadonlyMap<string, ThreadSummary>;
    leadIds: ReadonlySet<string>;
  }): ThreadMenuState;
  ```

- [ ] **Step 1: 更新 `desktop/src/lib/threadContextMenu.test.ts`（先写目标形态测试）**

1. 将顶部导入从：
   ```ts
   import type { SessionGroup, ThreadSummary, WorkspaceGroup } from "./protocol";
   ```
   改为：
   ```ts
   import type { ThreadSummary } from "./protocol";
   ```
2. 将 `describe("buildThreadMenuState", ...)` 里的 `setup` 简化为接收 `threads: ThreadSummary[]`（不再构造 `wsById`、`groupsFor` 或传 `workspaceGroups`）：
   ```ts
   function setup(
     threads: ThreadSummary[],
     leadIds: ReadonlySet<string> = new Set(),
   ) {
     const threadsById = new Map<string, ThreadSummary>();
     for (const t of threads) {
       threadsById.set(t.thread_id, t);
     }
     return (targetIds: string[]) =>
       buildThreadMenuState({
         targetIds,
         threadsById,
         leadIds,
       });
   }
   ```
3. 将 `"computes single-thread menu state matching existing single-row semantics"` 更新为不再构造 `g1`/`g2`、不再断言 `leaveGroups`/`joinableGroups`，并断言返回对象不包含这两个键：
   ```ts
   it("computes single-thread menu state matching existing single-row semantics", () => {
     const build = setup([mkThread("t1", { tag: "red", pinned: true })]);

     const st = build(["t1"]);
     expect(st.isMulti).toBe(false);
     expect(st.count).toBe(1);
     expect(st.checkedTag).toBe("red");
     expect(st.canRename).toBe(true);
     expect("leaveGroups" in st).toBe(false);
     expect("joinableGroups" in st).toBe(false);
     expect(st.pinAction).toEqual({ nextPinned: false, targetIds: ["t1"], displayCount: 1 });
     expect(st.deleteTargetIds).toEqual(["t1"]);
     expect(st.forkTargetIds).toEqual(["t1"]);
   });
   ```
4. 删除以下两条专测分组菜单项的用例：
   - `"aggregates leaveGroups across multiple groups and filters joinableGroups within same workspace"`
   - `"hides joinableGroups when selected threads span multiple workspaces"`
5. 将该文件中其余 `setup([{ workspace: ..., exists: true, threads: [...] }], ...)` 调用统一改为 `setup([...], ...)`（保留所有标签、置顶、lead 过滤与空目标测试断言不变）。

- [ ] **Step 2: 运行单测确认当前失败**

Run: `cd desktop && npx vitest run src/lib/threadContextMenu.test.ts`
Expected: FAIL（`leaveGroups` / `joinableGroups` 仍在返回值中，或 `workspaceOf`/`groupsFor` 为 undefined 报错）。

- [ ] **Step 3: 精简 `desktop/src/lib/threadContextMenu.ts`**

1. 第 1 行导入改为：
   ```ts
   import type { ThreadSummary } from "./protocol";
   ```
2. 删除 `ThreadMenuLeaveGroup`（4–8 行）与 `ThreadMenuJoinGroup`（10–14 行）两个接口。
3. 从 `ThreadMenuState` 中删除 `leaveGroups` 与 `joinableGroups` 字段。
4. 更新 `buildThreadMenuState` 参数与函数体：
   ```ts
   export function buildThreadMenuState(params: {
     targetIds: readonly string[];
     threadsById: ReadonlyMap<string, ThreadSummary>;
     leadIds: ReadonlySet<string>;
   }): ThreadMenuState {
     const { threadsById, leadIds } = params;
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
       canRename: !isMulti && count === 1,
       pinAction,
       deleteTargetIds: eligible.map((t) => t.thread_id),
       forkTargetIds: targetIds,
     };
   }
   ```

- [ ] **Step 4: 运行单测确认通过**

Run: `cd desktop && npx vitest run src/lib/threadContextMenu.test.ts`
Expected: PASS（全部用例通过）。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/threadContextMenu.ts desktop/src/lib/threadContextMenu.test.ts
git commit -m "refactor(desktop): remove group actions from threadContextMenu state"
```

---

### Task 2: 移除 `ThreadSidebar` 右键菜单中的加组 / 移组项、清理 i18n 键并更新测试与文档

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:1244-1255,1866-1915`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:340-343`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:322-325`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx:2022-2052,2922-2980`
- Modify: `docs/project-management/desktop.md`

**Interfaces:**
- Consumes: Task 1 的 `buildThreadMenuState({ targetIds, threadsById, leadIds })` 与 `ThreadMenuState`
- Produces: 不再包含 `[data-join-group]` / `[data-leave-group]` 的会话右键菜单（`[data-thread-menu]`），以及同步收敛后的中英文 i18n 字典

- [ ] **Step 1: 更新 `desktop/src/components/ThreadSidebar.test.tsx` 中的单选与多选测试（先写回归断言）**

1. 将 2022–2052 行的 `"会话菜单能在组件之间加组，也能移出当前组"` 替换为负向回归测试：
   ```tsx
   it("会话右键菜单不再显示加入分组或移出分组入口", () => {
     const withTwo: WorkspaceGroup[] = [
       {
         workspace: "/work/projA",
         exists: true,
         threads: boxThreads,
         groups: [
           { id: "grp-1", name: "登录模块", description: "", threadIds: ["b"] },
           { id: "grp-2", name: "本周重点", description: "", threadIds: [] },
         ],
       },
     ];
     const { container } = renderSidebar({ groups: withTwo });

     // 未归组会话 a 的右键菜单不包含任何加入分组项。
     fireEvent.contextMenu(screen.getByText("A"));
     expect(container.querySelector("[data-thread-menu]")).not.toBeNull();
     expect(container.querySelector("[data-join-group]")).toBeNull();
     expect(container.querySelector("[data-leave-group]")).toBeNull();
     expect(screen.queryByText("加入 本周重点")).toBeNull();
     expect(screen.queryByText("加入 登录模块")).toBeNull();

     // 已归组会话 b 的右键菜单同样不包含移出分组或加入其它分组项。
     fireEvent.click(screen.getByLabelText("展开分组 登录模块"));
     fireEvent.contextMenu(screen.getByText("B"));
     expect(container.querySelector("[data-thread-menu]")).not.toBeNull();
     expect(container.querySelector("[data-join-group]")).toBeNull();
     expect(container.querySelector("[data-leave-group]")).toBeNull();
     expect(screen.queryByText("移出分组（登录模块）")).toBeNull();
     expect(screen.queryByText("加入 本周重点")).toBeNull();
   });
   ```
2. 更新 2922–2979 行的多选右键菜单测试：
   - 标题改为 `"多选右键支持批量打标签、置顶、创建副本，并在完成后清空多选"`。
   - 移除 `onSetGroupMembers` mock 与步骤 4（批量加入分组）、步骤 5（移出所在分组）。
   - 在打开多选右键菜单后（如步骤 1 之前）补充断言：
     ```tsx
     selectAB();
     expect(container.querySelector("[data-join-group]")).toBeNull();
     expect(container.querySelector("[data-leave-group]")).toBeNull();
     fireEvent.click(screen.getByRole("menuitemradio", { name: "绿" }));
     ```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "会话右键菜单不再显示加入分组或移出分组入口|多选右键支持批量打标签"`
Expected: FAIL（`ThreadSidebar.tsx` 仍渲染 `[data-join-group]` 与 `[data-leave-group]`）。

- [ ] **Step 3: 更新 `desktop/src/components/ThreadSidebar.tsx`**

1. 将 1244–1254 行的 `threadMenuState` 计算改为：
   ```ts
   const threadMenuState =
     menu?.kind === "thread"
       ? buildThreadMenuState({
           targetIds: menu.targetIds,
           threadsById,
           leadIds,
         })
       : null;
   ```
2. 删除 1866–1915 行的两段渲染块：
   - `{threadMenuState.leaveGroups.length > 0 && ( ... )}`
   - `{threadMenuState.joinableGroups.length > 0 && ( ... )}`
3. 确认 `workspaceOfThread`、`groupsForThread`、`groupOf`、`onSetGroupMembers` 保持不动。

- [ ] **Step 4: 清理中英文 i18n 字典中 4 个已无引用的键**

1. 在 `desktop/src/lib/i18n/messages/zh/shell.ts` 中删除 340–343 行：
   ```ts
   "sidebar.menu.leaveGroupNamed": "移出分组（{name}）",
   "sidebar.menu.leaveGroup": "移出所在分组",
   "sidebar.menu.joinGroupAria": "加入分组",
   "sidebar.menu.joinGroup": "加入 {name}",
   ```
2. 在 `desktop/src/lib/i18n/messages/en/shell.ts` 中删除 322–325 行：
   ```ts
   "sidebar.menu.leaveGroupNamed": "Remove from group ({name})",
   "sidebar.menu.leaveGroup": "Remove from its groups",
   "sidebar.menu.joinGroupAria": "Add to group",
   "sidebar.menu.joinGroup": "Add to {name}",
   ```

- [ ] **Step 5: 更新 `docs/project-management/desktop.md`**

在 `docs/project-management/desktop.md` 的「侧栏会话分组框」条目（约第 592 行）中，补充说明（2026-12-29）：会话右键菜单已移除「加入分组 / 移出分组」入口，成员增删统一通过拖拽进出分组框完成；附上回归判据（`ThreadSidebar.test.tsx` 的 `"会话右键菜单不再显示加入分组或移出分组入口"` 与 `threadContextMenu.test.ts`）以及本设计与计划文档链接。

- [ ] **Step 6: 运行类型检查、相关单测与残留引用检查**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/lib/threadContextMenu.test.ts src/components/ThreadSidebar.test.tsx src/lib/i18n/i18n.test.tsx
```
Expected: 全部 PASS，0 错误。

检查无残留符号：
```bash
rg "joinableGroups|leaveGroups|ThreadMenuJoinGroup|ThreadMenuLeaveGroup|data-join-group|data-leave-group|sidebar\.menu\.joinGroup|sidebar\.menu\.leaveGroup" desktop/src/
```
Expected: 无任何命中（exit code 1）。

- [ ] **Step 7: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts docs/project-management/desktop.md
git commit -m "feat(desktop): remove join/leave group actions from thread context menu"
```
