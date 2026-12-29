# 移除侧栏会话右键菜单中的分组操作（加入 / 移出分组）设计

## 背景与目标

侧栏会话行（单选、多选以及手机端长按共用同一份 `data-thread-menu` 菜单）目前包含两段与会话分组相关的菜单项：

1. **移出分组**：单选显示 `移出分组（<组名>）`，多选跨组显示 `移出所在分组`（`data-leave-group`）。
2. **加入分组**：列出同 workspace 下目标会话尚未加入的所有分组，逐项显示 `加入 <组名>`（`data-join-group`）。

实际使用中，用户从未通过右键菜单将成员加入或移出分组；当 workspace 下分组较多时，「加入分组」区段还会把右键菜单拉长、干扰常用操作（标签、重命名、置顶、删除等）。同时，侧栏已具备完整的拖拽进组 / 拖出分组能力以及多选底部条的「新建组」入口。

**目标**：从侧栏会话右键菜单（单选、多选与手机端长按）中彻底移除「加入分组」与「移出分组 / 移出所在分组」两段入口及其派生状态、无用国际化文案和对应旧测试，并补齐回归断言；保持会话分组框本身、拖拽进出组、多选建组和后端 RPC 完全不变。

---

## 变更范围

### 1. 纯逻辑层：`desktop/src/lib/threadContextMenu.ts`

- 删除不再使用的导出类型：`ThreadMenuLeaveGroup`、`ThreadMenuJoinGroup`。
- 从 `ThreadMenuState` 中删除 `leaveGroups` 与 `joinableGroups` 两个字段。
- 精简 `buildThreadMenuState` 入参：删除 `workspaceOf`、`groupsFor`、`workspaceGroups`，签名收敛为：
  ```ts
  export function buildThreadMenuState(params: {
    targetIds: readonly string[];
    threadsById: ReadonlyMap<string, ThreadSummary>;
    leadIds: ReadonlySet<string>;
  }): ThreadMenuState
  ```
- 删除 `SessionGroup`、`WorkspaceGroup` 的无用类型导入，仅保留 `ThreadSummary`。
- 其余逻辑（`resolveContextMenuTargets`、`checkedTag`、`canRename`、`pinAction`、`deleteTargetIds`、`forkTargetIds`）原样保留。

### 2. 侧栏组件：`desktop/src/components/ThreadSidebar.tsx`

- 更新 `buildThreadMenuState` 调用点，仅传入 `{ targetIds: menu.targetIds, threadsById, leadIds }`。
- 在会话右键菜单（`data-thread-menu=""`）中，删除 `threadMenuState.leaveGroups` 按钮（`data-leave-group=""`）以及 `threadMenuState.joinableGroups` 分组容器（`role="group"` / `data-join-group`）。
- **明确保留**：
  - `workspaceOfThread`、`groupsForThread`、`groupOf`、`onSetGroupMembers`（均仍被拖拽进出组、`revealRequest` 揭示和多选「新建组」使用）。
  - 会话分组框渲染（`renderGroupBox`）、折叠/展开、就地编辑组名/描述、分组框右键「删除组」、多选底部条「新建组」、以及所有拖拽进组/拖出分组逻辑。
  - 会话右键菜单其余全部操作（标签、创建副本、重命名、置顶/取消置顶、删除）及多选批量行为。

### 3. 国际化文案

在以下两份消息文件中删除 4 个不再被引用的键：

- `desktop/src/lib/i18n/messages/zh/shell.ts`
- `desktop/src/lib/i18n/messages/en/shell.ts`

删除的键：
- `sidebar.menu.leaveGroupNamed`
- `sidebar.menu.leaveGroup`
- `sidebar.menu.joinGroupAria`
- `sidebar.menu.joinGroup`

### 4. 测试更新

- **`desktop/src/lib/threadContextMenu.test.ts`**：
  - 精简 `setup()`，不再构造 `wsById`、`groupsFor` 或传 `workspaceGroups`；清理无用的 `SessionGroup` / `WorkspaceGroup` 导入。
  - 移除单选测试里对 `leaveGroups` 与 `joinableGroups` 的断言。
  - 删除 2 条专测分组菜单项的用例：`aggregates leaveGroups across multiple groups and filters joinableGroups within same workspace`、`hides joinableGroups when selected threads span multiple workspaces`。
- **`desktop/src/components/ThreadSidebar.test.tsx`**：
  - 将原单选测试 `"会话菜单能在组件之间加组，也能移出当前组"` 改写为回归测试：分别对未归组会话与已归组会话打开右键菜单，断言菜单中不渲染 `[data-join-group]` 与 `[data-leave-group]`，也不出现 `"加入 "` / `"移出分组"` 文案。
  - 更新多选测试 `"多选右键支持批量打标签、置顶、创建副本、加入/移出分组，并在完成后清空多选"`：标题改为 `"多选右键支持批量打标签、置顶、创建副本，并在完成后清空多选"`，移除批量加入/移出分组步骤，补充断言多选右键菜单中不存在 `[data-join-group]` 与 `[data-leave-group]`。
- **i18n 完整性测试**：运行 `src/lib/i18n/i18n.test.tsx` 确认中英文消息键集合完全一致、无残留键。

### 5. 项目进度文档

- 更新 `docs/project-management/desktop.md` 中「侧栏会话分组框」条目，注明会话右键菜单已移除「加入分组 / 移出分组」入口，成员增删统一通过拖拽进出分组框完成，并附上最新验证命令。

---

## 非目标

- 不修改任何 Rust 后端代码（`yi-agent-app-server` 的 `thread/group/*` RPC 与 `group_store` 原样保留）。
- 不移除会话分组框本身、不移除拖拽进组/拖出分组、不移除多选底部条「新建组」。
- 不改动会话右键菜单中标签、创建副本、重命名、置顶/取消置顶、删除的既有行为与样式。

---

## 验收标准

1. 代码仓 `desktop/src/` 中不再存在 `joinableGroups`、`leaveGroups`、`ThreadMenuJoinGroup`、`ThreadMenuLeaveGroup`、`data-join-group`、`data-leave-group` 以及 4 个已删 i18n 键的引用。
2. 桌面端类型检查与相关单测全绿：
   ```bash
   cd desktop && npx tsc --noEmit && npx vitest run src/lib/threadContextMenu.test.ts src/components/ThreadSidebar.test.tsx src/lib/i18n/i18n.test.tsx
   ```
3. 拖拽进组 / 拖出分组、多选新建组、分组框折叠与删除组等既有测试全部继续通过。
