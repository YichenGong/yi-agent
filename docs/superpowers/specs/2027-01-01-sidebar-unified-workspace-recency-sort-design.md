# 左侧会话栏本地与已连接远程工作区按最近输入时间统一混排设计

## 1. 背景与问题

当前桌面端左侧会话栏（`ThreadSidebar`）中，远端 SSH 服务器的 Workspace 永远无法排到本地 Workspace 前面，且同一台服务器内部也无法随最近活跃度自动前置。原因有三层：

1. **渲染层硬分区**：`desktop/src/components/ThreadSidebar.tsx` 将本地工作区（`nested.top`）与远程工作区（`remoteNodes`）分别渲染在上下两个独立容器中，所有远程工作区在 DOM 上恒定位于全部本地工作区之后。
2. **数据合并层固定拼接**：`desktop/src/lib/unifiedWorkspace.ts` 的 `mergeUnifiedWorkspaces` 直接返回 `[...locals, ...remotes]`，不比较活跃时间。
3. **远程目录顺序被本机持久化锁死**：`remoteWorkspacesForServer` 优先按本机 `remote.json` 中 `server.workspaces` 的静态顺序排列，日常在远端会话发言不会重排该列表，远端 `workspace/list` 的最近顺序也被覆盖。

此前 `2026-12-31-remote-session-sidebar-sort-fix-design.md` 已保证了无论活动槽位在哪里，本机与所有已连接远端槽位的 `groupsBySlot[slot]` 都会及时刷新最新的 `last_input_at` / `updated_at`。在此基础上，前端侧栏已经具备跨本机与已连接远端工作区按最近会话输入时间统一混排的全部数据条件。

## 2. 目标与非目标

### 目标
- 左侧会话栏中，将**本地工作区**与**已连接的远程工作区**放在同一个列表容器中，按各自最新一条会话的输入时间降序统一混排。
- 暂无会话（或无有效时间戳）的空工作区排在有会话的工作区之后，保持原有相对顺序。
- 未连接的远程工作区排在最下方；连接成功并拉回 `groupsBySlot[serverId]` 后，自动按其最新会话时间升入上方混排区域。
- 本地工作区若挂有 `linked_to` 附属根，附属根中的会话活跃时间同样计入主根，确保在附属根发消息也能带动主根置顶。

### 非目标
- **不改动草稿页 `WorkspaceBubble` 的分组展示**：`WorkspaceBubble` 的下拉菜单仍保持按「本机 / 各服务器」分区，不改变 `mergeUnifiedWorkspaces` 的输出顺序。
- **不改动后端协议与持久化格式**：不新增 `added_at` 字段，不改写 `workspaces.json` 或 `remote.json`，不新增 RPC。
- **不改动单个工作区内部会话的排序逻辑**：会话级排序仍由服务端 `ThreadMeta::sort_key()` 决定。

## 3. 核心设计

### 3.1 新增纯排序模块：`desktop/src/lib/sidebarWorkspaceOrder.ts`

新增零副作用纯函数，供 `ThreadSidebar` 消费，与 React 状态和 RPC 完全解耦：

- 类型定义：
  - `RemoteUnifiedWorkspace = Extract<UnifiedWorkspace, { kind: "remote" }>`
  - `SidebarWorkspaceItem = { kind: "local"; node: NestedGroup } | { kind: "remote"; workspace: RemoteUnifiedWorkspace }`
- 单条会话时间戳口径（与服务端 `ThreadMeta::sort_key()` 及侧栏 `sidebarAge` 一致）：
  - `threadRecency(thread: ThreadSummary): number`
  - 取 `thread.last_input_at || thread.updated_at || 0`；若结果非有限正数，归零为 `0`。
- 工作区时间戳计算：
  - **本地工作区（`NestedGroup`）**：取 `node.group.threads` 以及所有 `node.children` 中 `child.threads` 的 `threadRecency` 最大值；无会话时为 `0`。
  - **已连接远程工作区（`connectionState === "connected"`）**：从 `groupsBySlot?.[ws.serverId] ?? []` 中筛选 `g.workspace === ws.path` 的全部 `threads`，取 `threadRecency` 最大值；无会话时为 `0`。
  - **未连接远程工作区（`connectionState !== "connected"`）**：不参与活跃时间比较，直接归入第 2 档。

### 3.2 三档分层与稳定排序规则

`orderSidebarWorkspaces(localNodes, remoteNodes, groupsBySlot)` 将所有条目按以下规则排序：

| 档位（`tier`） | 包含对象 | 档内排序规则 |
|---|---|---|
| `0`（活跃工作区） | 本地工作区、已连接远程工作区，且 `recency > 0` | 按 `recency` **降序**；同时间戳按原始输入顺序（稳定排序） |
| `1`（空/无时间戳工作区） | 本地工作区、已连接远程工作区，且 `recency === 0` | 保持原始输入顺序（本地按 `localNodes` 顺序在前，已连接远程按 `remoteNodes` 顺序在后） |
| `2`（未连接远程工作区） | `connectionState !== "connected"` 的远程工作区（`disconnected` / `connecting` / `installing` / `error`） | 保持原始 `remoteNodes` 顺序 |

原始输入序号 `originalIndex` 编码为：`localNodes` 占 `0 .. localNodes.length - 1`，`remoteNodes` 占 `localNodes.length .. localNodes.length + remoteNodes.length - 1`。

### 3.3 `ThreadSidebar.tsx` 单容器统一渲染

- 在 `desktop/src/components/ThreadSidebar.tsx` 中用 `useMemo` 计算：
  ```ts
  const orderedWorkspaces = useMemo(
    () => orderSidebarWorkspaces(nested.top, remoteNodes, groupsBySlot),
    [nested.top, remoteNodes, groupsBySlot],
  );
  ```
- 将原先上下分离的两个工作区列表容器（`nested.top` 的 `<div>` 与 `data-remote-workspaces` 的 `<div>`）合并为单个统一容器：
  ```tsx
  <div
    data-workspace-list=""
    className="space-y-2 [&>*+*]:border-t [&>*+*]:border-line"
  >
    {orderedWorkspaces.map((item) =>
      item.kind === "local"
        ? renderGroupNode(item.node.group, item.node.children, 0)
        : renderRemoteWorkspaceNode(item.workspace),
    )}
  </div>
  ```
- 本地工作区与远程工作区自然共用 `space-y-2` 间距与 `[&>*+*]:border-t [&>*+*]:border-line` 分割线，消除分区视觉断裂。经全仓检索，无其他代码或测试依赖 `data-remote-workspaces` 属性。

### 3.4 边界条件与行为矩阵

| 场景 | 预期行为 |
|---|---|
| 已连接远程工作区最近发过消息（`last_input_at` 大于本地工作区） | 该远程工作区排在该本地工作区之前 |
| 同一台服务器有多个已连接远程工作区 | 按各自最新会话输入时间降序排列，不再被 `remote.json` 的静态顺序锁死 |
| 多台已连接服务器与本地工作区并存 | 所有 `recency > 0` 的工作区跨本机与跨服务器统一按时间降序混排 |
| 本地主根自身较旧，但其 `linked_to` 附属根刚有新消息 | 主根取主根与附属根的最大时间戳，随附属根活跃度一起排到前面 |
| 本地或已连接远程工作区暂无会话（或全部时间戳为 0） | 落入第 1 档，排在所有活跃工作区之后，保持原有相对顺序 |
| 远程工作区处于 `disconnected` / `connecting` / `installing` / `error` | 落入第 2 档，排在最下方；连接成功并拿到 `groupsBySlot` 后自动按最新会话时间升位 |
| 旧数据仅含 `updated_at` 而无 `last_input_at`（或 `last_input_at === 0`） | 回落使用 `updated_at` 参与排序 |
| 两个工作区最新时间戳相同 | 保持原始相对顺序（稳定排序，不抖动） |
| 远端总闸关闭（`remoteEnabled === false`） | `remoteNodes` 为空，仅渲染本地工作区 |

## 4. 验证策略

- **纯函数单元测试**（`desktop/src/lib/sidebarWorkspaceOrder.test.ts`）：覆盖三档分层、跨本机/多服务器降序混排、`last_input_at` 优先与 `updated_at` 回落、附属根 `children` 带动主根置顶、空工作区与未连接远程工作区的档位与稳定排序、连接状态变化后的自动升位。
- **侧栏组件测试**（`desktop/src/components/ThreadSidebar.remote.test.tsx`）：验证渲染后的 DOM 顺序中，活跃的已连接远程工作区排在较旧的本地工作区之前、较新的本地工作区之后，且未连接远程工作区排在末尾。
- **类型检查与门禁**：`cd desktop && npm test -- src/lib/sidebarWorkspaceOrder.test.ts src/components/ThreadSidebar.remote.test.tsx src/components/ThreadSidebar.test.tsx && npx tsc --noEmit`，以及仓库 `just ci-fast` / `just ci`。
