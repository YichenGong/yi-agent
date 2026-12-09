# 侧栏工作区默认收起与展开状态持久化设计

日期：2026-12-09
状态：已确认（方案 A：新建会话与外部导航均自动展开并持久化）

## 1. 问题与根因

每次打开桌面应用时，左侧栏里的所有工作区（workspace）都会处于展开状态，项目多时列表冗长、不够整洁。

根因在 `desktop/src/components/ThreadSidebar.tsx`：

1. **纯内存状态，无持久化**：第 461 行使用组件本地 state 保存折叠集合：
   ```ts
   const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
   ```
   没有任何 `localStorage` 或后端偏好读写（对照同文件里的侧栏宽度 `yi-agent.sidebarWidth`，宽度通过 `desktop/src/lib/sidebarWidth.ts` 持久化在 `localStorage`）。
2. **负向集合语义，空集即全展开**：第 2130 行渲染判定为：
   ```ts
   const isCollapsed = searching ? false : collapsed.has(g.workspace);
   ```
   不在 `collapsed` 集合中就默认展开。因此每次冷启动或组件重新挂载，`collapsed` 为空集，所有工作区（含异步加载到达的和新加入的）默认全部展开。
3. **与同文件其他折叠区不一致**：组框（`expandedGroups`）和看板驱动会话小节（`boardCollapsed`）默认都是收起态，仅工作区列表是默认展开。

## 2. 目标与约束

### 目标

1. **优先保留上次展开状态**：跨应用重启保留每个 workspace（含附属根 `linked_to` 子目录）的展开/收起状态。
2. **无记录或存储不可用时默认全部收起**：首次启动、清缓存后、`localStorage` 不可用/受限（隐私模式）、或存储内容损坏时，所有 workspace 保持收起，保持侧栏整洁。
3. **自动展开并记住（方案 A）**：
   - 用户在已收起的 workspace 里通过「+ New thread」新建会话后，自动展开该 workspace 并滚动到新会话，且将展开态持久化。
   - 外部导航触发 `revealRequest`（灵动岛、看板卡片、审批横幅、fork）展开目标 workspace 时，同样将展开态持久化。

### 约束

- **零新依赖**：不引入任何新的 npm 包或 Tauri 插件。
- **不改后端协议与 Rust 代码**：工作区展开状态属于纯本地视图状态（与 `yi-agent.sidebarWidth`、`yi-agent.panelWidth` 同层），不写入 `preferences.json`，不新增 RPC。
- **不改变既有视觉样式、DOM 语义与 i18n 文案**：折叠箭头（`▸` / `▾`）、`aria-label`（`sidebar.expand` / `sidebar.collapse`）、`data-ws-header` / `data-linked-child` 等保持不变。
- **搜索期间不污染持久化状态**：搜索关键词非空时强制临时展开以显示命中会话，既不修改内存 `expanded` 集合，也不写 `localStorage`，清空搜索后原样恢复。
- **冷启动异步加载安全**：绝不因为首帧 `groups` 为空或未包含某个路径就裁剪持久化的展开集合（防止冷启动瞬间清空历史展开状态）。
- **验证门禁**：`cd desktop && npx tsc --noEmit`、`cd desktop && npx vitest run`（对应 `cd yi-agent-rs && just desktop-check`）全部通过。

## 3. 详细设计

### 3.1 持久化模块：`desktop/src/lib/workspaceExpansion.ts`

新增纯函数模块，封装 `localStorage` 读写与防御性解析，风格对齐 `desktop/src/lib/selectedThread.ts` 和 `desktop/src/lib/sidebarWidth.ts`：

- **存储键**：
  ```ts
  export const EXPANDED_WORKSPACES_STORAGE_KEY = "yi-agent.expandedWorkspaces";
  ```
- **落盘格式**：JSON 字符串数组，存放已展开的 workspace 路径，例如 `["/work/projA","/work/projB"]`。
- **读取函数**：
  ```ts
  export function loadExpandedWorkspaces(
    storage: StorageLike | undefined = defaultStorage(),
  ): Set<string>
  ```
  - `storage` 为空、`getItem` 抛错、`raw === null`、`JSON.parse` 抛错、或解析结果不是数组 → 返回空 `Set<string>`（即默认全部收起）。
  - 数组内逐项过滤：只保留 `typeof item === "string" && item.length > 0` 的元素并去重，容忍单个脏元素而不丢弃其余合法项。
- **写入函数**：
  ```ts
  export function saveExpandedWorkspaces(
    expanded: ReadonlySet<string>,
    storage: StorageLike | undefined = defaultStorage(),
  ): void
  ```
  - 将 `Array.from(expanded)` 序列化为 JSON 写入 `EXPANDED_WORKSPACES_STORAGE_KEY`。
  - `storage` 为空或 `setItem` 抛错（配额满 / 隐私模式）时静默吞掉，绝不打断用户交互。
- **移除单个路径辅助函数**（供显式移除工作区时清理残留键）：
  ```ts
  export function removeExpandedWorkspace(
    workspace: string,
    storage: StorageLike | undefined = defaultStorage(),
  ): void
  ```
  - 读取当前集合，若包含 `workspace` 则删除并写回；不包含则不做写入。

### 3.2 远端换服隔离：`desktop/src/lib/cacheScope.ts`

手机/远端客户端切换服务端 URL 时（`syncCacheScope` 与 `resetCacheScope`），原有逻辑会清空 `THREAD_LIST_CACHE_KEY`、`SELECTED_THREAD_KEY`、`CONTENT_META_INDEX_KEY`。
一并调用 `storage.removeItem(EXPANDED_WORKSPACES_STORAGE_KEY)`，避免把旧电脑的目录路径展开状态带到新电脑。桌面本地端（无 `yi-agent.remote`）沿用现有短路逻辑，不读不写不清。

### 3.3 侧栏状态模型翻转：`desktop/src/components/ThreadSidebar.tsx`

1. **状态定义与初始化**：
   将：
   ```ts
   const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
   ```
   替换为：
   ```ts
   const [expanded, setExpanded] = useState<Set<string>>(() => loadExpandedWorkspaces());
   ```
   使用惰性初始化函数，仅在挂载时读取一次 `localStorage`。

2. **统一更新与落盘辅助**：
   任何对 `expanded` 的变更都通过 `updateExpanded`（或在 setter 中同步落盘），确保集合实际发生变化时调用 `saveExpandedWorkspaces(next)`：
   - **手动切换 `toggleCollapse(ws)`**：若 `prev.has(ws)` 则 `delete(ws)`，否则 `add(ws)`，并落盘。
   - **展开单个目录 `expandWorkspace(ws)`**：若 `!prev.has(ws)` 则 `add(ws)` 并落盘；已在集合中则直接返回 `prev`（不触发多余渲染和写盘）。
   - **显式移除工作区**：在工作区右键菜单的「移除」回调触发 `onRemoveWorkspace(g.workspace)` 时，顺带从 `expanded` 中移除该路径并落盘（若该路径原本在集合中），避免同名路径重新加入时带着过时状态。

3. **渲染判定**：
   `renderGroupNode` 中将：
   ```ts
   const isCollapsed = searching ? false : collapsed.has(g.workspace);
   ```
   替换为：
   ```ts
   const isCollapsed = searching ? false : !expanded.has(g.workspace);
   ```
   `isCollapsed` 的含义（`true` = 收起、`false` = 展开）不变，下游所有 JSX（箭头、看板行、驱动会话、普通会话、组框、附属根）无需改动逻辑。

4. **外部导航揭示（`revealRequest` phase-1 effect）**：
   原 3 处 `setCollapsed` 删除 `workspace`/`owner` 的逻辑改为向 `expanded` 添加 `workspace`/`owner` 并落盘：
   - 组框场景（②）：`expandWorkspace(workspace)`
   - 驱动会话场景（③）：`expandWorkspace(owner)`
   - 普通会话场景（④）：`expandWorkspace(owner)`
   依然遵守「只增不减」不变量：只展开目标路径，绝不收起用户已展开的其他目录。
   同时阶段 2 `useLayoutEffect` 的依赖数组将 `collapsed` 替换为 `expanded`。

### 3.4 新建会话自动展开并持久化：`desktop/src/App.tsx`

在 `newThread`（`App.tsx:2786-2846`）中，`await sess.refreshThreads()` 刷新侧栏列表之后，发出一次 `revealRequest`：
```ts
revealNonce.current += 1;
setRevealRequest({ threadId: t.thread_id, nonce: revealNonce.current });
```
为什么放在 `refreshThreads()` 之后：
- `ThreadSidebar` 的 `revealRequest` phase-1 effect 会通过 `workspaceOfThread(threadId)` 在当前 `groups` 里查找新会话所属工作区；只有在 `refreshThreads()` 完成后，`groups` 才包含新建的 `t.thread_id`。
- 复用 `revealRequest` 通道可一次性获得三件事：展开对应 workspace、落盘持久化、滚动到新会话行（并清除搜索/多选等干扰态），不引入第二套侧栏通信机制。

## 4. 边界情况与不变量

| 场景 | 预期行为 |
|---|---|
| 首次打开 app（无 `localStorage` 键） | 所有 workspace 收起 |
| 展开 A、保持 B 收起后重启 app | A 保持展开，B 保持收起 |
| `localStorage` 不可用（隐私模式抛错）或值损坏 | 回退空集，所有 workspace 收起，点击切换仅在内存中生效、不抛错 |
| 异步 `thread/listAll` 晚于挂载到达 | 首帧空列表不修改持久化键；列表到达后按 `expanded` 决定展开/收起，未记录的新 workspace 默认收起 |
| 附属根（`linked_to` 子目录） | 按自身路径独立记录在 `expanded` 中，默认收起，手动展开或 reveal 命中其下会话时展开并持久化 |
| 搜索期间 | 所有命中组临时展开，箭头按钮禁用，不改 `expanded`、不写 `localStorage`；清空搜索恢复原状 |
| 在已收起的 workspace 中新建会话 | 自动展开该 workspace，滚入可视区，写入持久化 |
| 外部导航（灵动岛 / 看板卡片 / 审批横幅 / fork） | 自动展开目标 workspace，滚入可视区，写入持久化，不关闭其他已展开目录 |
| 用户手动移除 workspace | 从 `expanded` 和 `localStorage` 中清理该路径 |
| 远端客户端切换服务端 URL | `syncCacheScope` / `resetCacheScope` 清除 `yi-agent.expandedWorkspaces` |

## 5. 测试计划

1. **单元测试 `desktop/src/lib/workspaceExpansion.test.ts`**（`@vitest-environment jsdom`）：
   - 空存储返回空 Set。
   - 读写往返保留多个路径。
   - 损坏 JSON、非数组 JSON（对象/数字/字符串/null）安全回退空 Set。
   - 数组混入非字符串/空字符串/重复项时过滤并去重。
   - `getItem` / `setItem` 抛错时静默降级不抛异常。
   - `removeExpandedWorkspace` 仅在命中时删除并写回。
2. **换服清理测试 `desktop/src/lib/cacheScope.test.ts`**：
   - 验证远端 URL 变更与 `resetCacheScope` 会清除 `EXPANDED_WORKSPACES_STORAGE_KEY`，桌面端保持不动。
3. **组件测试 `desktop/src/components/ThreadSidebar.test.tsx`**：
   - 新增「默认收起与持久化」describe 块（在空 `localStorage` 下直接渲染，验证：初始全部收起、点击展开写盘、重启/重挂载恢复展开态、再次收起写盘、损坏存储回退全收起、搜索期间临时展开但不写盘、`revealRequest` 展开并写盘、右键移除工作区清理持久化键）。
   - 既有大量非折叠相关用例依赖挂载后直接看到会话行：在 `renderSidebar` 测试辅助中增加可选选项（默认将传入 `groups` 的 workspace 预置为展开态，除非测试显式传 `seedExpanded: false` 或 `localStorage` 已有值），从而最小化既有 3200 行测试的改动面，同时让所有折叠/默认收起用例传 `seedExpanded: false` 测真实冷启动行为。
   - 更新原有 `"hides a group's thread rows when collapsed and restores them on expand"` 等显式测折叠的用例，使其同时覆盖冷启动默认收起语义。
4. **集成测试 `desktop/src/App.test.tsx`**：
   - 验证在已收起的 workspace 中通过「+ New thread」新建会话后，该 workspace 自动展开并写入 `yi-agent.expandedWorkspaces`。
