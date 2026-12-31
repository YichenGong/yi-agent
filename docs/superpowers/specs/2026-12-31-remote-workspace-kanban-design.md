# 远端服务器工作区支持看板设计（Remote Workspace Kanban Support）

**日期**：2026-12-31
**范围**：`desktop/`（桌面端前端；远端 `yi-agent-app-server` 后端已内置完整 `kanban/*` RPC 与本地 `yi-agent kanban run` 调度能力，无需修改后端）

---

## 1. 背景与问题

远端 SSH 服务器运行的是与本机同源的 `yi-agent`（`yi-agent-app-server`）二进制，`kanban/installed`、`kanban/add`、`kanban/remove`、`kanban/board`、`kanban/merge*`、`kanban/setDeps`、`kanban/resumeStale`、`kanban/cancelCard`、`kanban/settingsRead`、`kanban/settingsWrite` 及 `resolve_kanban_binary()`（`std::env::current_exe()`）均已完整支持。

但桌面端前端的看板能力目前完全绑定在单一本机槽位上，导致服务器工作区无法使用看板：

1. **侧栏无入口**：`ThreadSidebar.tsx` 的 `renderRemoteWorkspaceNode` 未渲染「添加看板 / 打开看板 / 移除看板」右键菜单项，也未在已装配看板的远端工作区下方渲染常驻看板入口行。
2. **状态无槽位隔离**：`App.tsx` 中 `kanbanProject` 为单一 `string | null`，`kanbanAdded` 为单一 `string[]`，且 `refreshKanbanAdded` 仅读取本机 `sess.groupsRef` 和 `clientRef.current`。不同机器上允许存在同名路径（例如本机与远端都有 `/srv/app`），单一路径模型无法区分归属。
3. **RPC 路由串台风险**：`ProjectKanban`、`addKanban`、`removeKanban` 和 `SettingsKanbanTab` 均通过随全局活动槽位漂移的 `clientRef` / `rpcCall` 发起请求，而非绑定到看板所属的 `Slot`。
4. **设置页不支持切机**：设置页的「看板」Tab（并发上限、时段规则、自动合并）只连活动客户端，无法像「模型」Tab 一样按本机 / 远端服务器切换管理；从远端看板顶栏点「并发设置」时也无法自动定位到对应服务器。

---

## 2. 目标与非目标

### 目标

- 已连接的远端服务器工作区具备与本机工作区对等的看板体验：右键「添加看板 / 打开看板 / 移除看板」、工作区下方常驻「看板」入口行、主区域四列看板视图、卡片操作与会话跳转。
- 所有看板状态与 RPC 通道按 `Slot` 显式隔离，支持多台远端服务器与本机存在同名路径且互不串台。
- 看板顶栏展示远端服务器标签徽标，一眼区分当前查看的板属于哪台机器。
- 设置页「看板」Tab 复用「模型」Tab 的目标机器选择器交互，支持切换读写本机或任意已配置远端服务器的并发与自动合并配置；从远端看板顶栏点击「并发设置」时自动定位到对应服务器。
- 远端服务器断开连接、被删除、工作区被移除、或关闭 `remote_ssh` 时，自动清理对应槽位的看板状态并在需要时关闭当前打开的远端看板。

### 非目标

- 不修改 Rust 后端 `yi-agent-app-server`、`yi-agent-kanban-*` 协议或守护进程逻辑。
- 未连接状态的远端工作区不猜测是否已装配看板，不展示看板菜单项或常驻行（需先连接服务器）。
- 不支持远端工作区的关联附属文件夹（`linked_to`）看板（远端工作区当前本身无附属文件夹模型）。

---

## 3. 核心架构设计

### 3.1 槽位绑定状态模型

定义显式看板目标类型：

```ts
export interface KanbanTarget {
  slot: Slot;
  project: string;
}
```

在 `App.tsx` 中：

- **当前打开的看板**：`kanbanTarget: KanbanTarget | null` 替代 `kanbanProject: string | null`。
- **已装配看板列表（按槽位分桶）**：`kanbanAddedBySlot: Record<Slot, string[]>` 替代 `kanbanAdded: string[]`。
- **兼容与派生**：
  - 本机槽位键恒为 `LOCAL_SLOT`（`"local"`）。
  - 既有单测或未传 `slot` 的调用方默认回退到 `LOCAL_SLOT`。

### 3.2 `kanban/installed` 刷新与 `addKanban` / `removeKanban`

#### 刷新（`refreshKanbanAddedForSlot(slot: Slot)` 与 `refreshKanbanAdded()`）

- 获取目标客户端：`getSlotClient(slot)`：
  - `slot === LOCAL_SLOT`：`registryRef.current.get(LOCAL_SLOT) ?? clientRef.current`
  - 其他槽位：`registryRef.current.get(slot) ?? null`
- 收集待检查的项目路径列表（去重）：
  - `slot === LOCAL_SLOT`：`sess.groupsRef.current.map((g) => g.workspace)`
  - 远端槽位：`sess.remoteWorkspacesBySlot[slot]` 中 `exists !== false` 的路径 与 `(sess.groupsBySlot[slot] ?? []).map((g) => g.workspace)` 的并集。
- 若路径列表为空或客户端未连接：将 `kanbanAddedBySlot[slot]` 置为 `[]`。
- 否则调用 `client.request<{ installed?: string[] }>("kanban/installed", { projects })`，写入 `kanbanAddedBySlot[slot]`；请求失败时仅清空该 `slot` 的条目，不影响其他槽位。
- 使用每槽位递增请求序号（`Map<Slot, number>`）防止乱序回写（后发先至覆盖最新状态）。
- **自动触发时机**：
  - 本机：沿用 `sess.groups` 与 `status` 变化触发 `refreshKanbanAddedForSlot(LOCAL_SLOT)`。
  - 远端：当某个远端槽位 `environmentStatuses[slot]?.status === "connected"`，或该槽位的 `remoteWorkspacesBySlot[slot]` / `groupsBySlot[slot]` 变化时，触发 `refreshKanbanAddedForSlot(slot)`；当槽位状态离开 `connected` 时清空该槽位的 `kanbanAddedBySlot[slot]`。
  - `refreshKanbanAdded()`（全量刷新，如手机端下拉刷新）：并发刷新 `LOCAL_SLOT` 以及当前所有 `connected` 远端槽位。

#### 装配（`addKanban(cwd: string, slot: Slot = LOCAL_SLOT)`）

1. 取 `client = getSlotClient(slot)`；无连接时直接返回。
2. 若 `slot !== LOCAL_SLOT`，先检查该路径是否已在远端 `remoteWorkspacesBySlot[slot]` 登记；若未登记（例如仅存于本机 `remote.json` 持久化列表），先幂等调用 `client.request("workspace/add", { path: cwd })` 再执行 `kanban/add`，避免后端因 `state.workspaces` 未知该目录而拒绝。
3. 调用 `client.request("kanban/add", { project: cwd })`。
4. 成功后调用 `await refreshKanbanAddedForSlot(slot)`。
5. 若 `!hasSeenKanbanGuide()`，打开看板 `setKanbanTarget({ slot, project: cwd })` 并弹出新手引导弹窗。
6. 失败时通过 `setCurrentError(tr("app.kanbanAddFailed", { error: formatError(e) }))` 展示原始错误。

#### 移除（`removeKanban(cwd: string, slot: Slot = LOCAL_SLOT)`）

1. 取 `client = getSlotClient(slot)`；无连接时直接返回。
2. 调用 `client.request("kanban/remove", { project: cwd })`。
3. 若当前打开的看板正好是 `{ slot, project: cwd }`，执行 `setKanbanTarget(null)`。
4. 调用 `await refreshKanbanAddedForSlot(slot)`。
5. 失败时通过 `setCurrentError(tr("app.kanbanRemoveFailed", { error: formatError(e) }))` 展示原始错误。

---

### 3.3 侧栏远端工作区入口（`ThreadSidebar` / `WorkspaceActionsContext` / `useWorkspaceActions`）

#### 回调与 Props 扩展（向后兼容）

- `WorkspaceActions` & `ThreadSidebarProps`：
  - `onOpenKanban?: (cwd: string, slot?: Slot) => void`
  - `onAddKanban?: (cwd: string, slot?: Slot) => void`
  - `onRemoveKanban?: (cwd: string, slot?: Slot) => void`
  - 新增 `kanbanAddedBySlot?: Record<Slot, string[]>`（未传时本机回退 `kanbanAdded ?? []`）。
  - 新增 `activeKanban?: KanbanTarget | null`（未传时本机回退 `activeKanbanProject ? { slot: LOCAL_SLOT, project: activeKanbanProject } : null`）。

#### 远端工作区右键菜单（`renderRemoteWorkspaceNode`）

- 仅当 `isConnected && ws.exists` 时渲染看板菜单项（位于「在此新建会话」之后、「断开服务器 / 从列表移除」之前）：
  - 判定 `added = (kanbanAddedBySlot?.[ws.slot] ?? []).includes(ws.path)`。
  - `!added && onAddKanban`：渲染「添加看板」（`data-remote-menu-add-kanban=""`），点击调用 `onAddKanban(ws.path, ws.slot)`。
  - `added`：
    - 渲染「打开看板」（`data-remote-menu-open-kanban=""`），点击调用 `onOpenKanban?.(ws.path, ws.slot)`。
    - 若 `onRemoveKanban` 存在，渲染「移除看板」（`data-remote-menu-remove-kanban=""`），点击调用 `onRemoveKanban(ws.path, ws.slot)`。

#### 远端工作区常驻看板行

- 当 `!isCollapsed && isConnected && added` 时，在工作区头部之下、会话行之上渲染与本机同样式的看板行按钮：
  - `data-kanban-row={ws.key}`
  - `aria-label={t("sidebar.openKanbanAria", { name: basename(ws.path) })}`
  - 选中态判据：`isActive = resolvedActiveKanban?.slot === ws.slot && resolvedActiveKanban?.project === ws.path`（与本机工作区行隔离，同名路径不会同时高亮）。
  - 点击调用 `onOpenKanban?.(ws.path, ws.slot)`。

---

### 3.4 看板主视图与跨槽位交互（`MainLayout` / `ProjectKanban` / `KanbanHeader`）

- **槽位绑定 `kanbanCall`**：
  - `MainLayout` 根据当前 `kanbanTarget` 构造稳定的槽位绑定 `RpcCall`：
    ```ts
    const kanbanCall: RpcCall = useCallback(
      (method, params) => {
        if (!kanbanTarget) {
          return Promise.reject(new ConnectionError("disconnected", "no kanban target"));
        }
        const c =
          kanbanTarget.slot === LOCAL_SLOT
            ? (registry.get(LOCAL_SLOT) ?? localRpc() ?? null)
            : (registry.get(kanbanTarget.slot) ?? null);
        if (!c) {
          return Promise.reject(new ConnectionError("disconnected", "slot not connected"));
        }
        return c.request(method, params);
      },
      [kanbanTarget, registry, localRpc],
    );
    ```
  - `<ProjectKanban key={`${kanbanTarget.slot}:${kanbanTarget.project}`} ... />`：通过 `key` 保证跨槽位同名路径切换时立刻重置内部状态与轮询周期，绝不闪现另一台机器的旧卡片。
- **远端服务器标签徽标**：
  - `ProjectKanban` 与 `KanbanHeader` 增加可选 prop `serverLabel?: string | null`。
  - 当 `kanbanTarget.slot !== LOCAL_SLOT` 时，`MainLayout` 从 `environmentServers` 解析 `serverLabel`（`server.label?.trim() || server.host || server.id`）传入 `ProjectKanban` → `KanbanHeader`。
  - `KanbanHeader` 在项目标题 `<h2>` 与计数徽标之间渲染 `<span data-kanban-server-badge="" className="max-w-[110px] shrink-0 truncate rounded bg-raised px-1.5 py-0.5 text-[10px] font-normal text-fg-subtle">{serverLabel}</span>`；本机看板不渲染。
- **从看板卡片跳进会话（`onOpenThread`）**：
  - 点击看板卡片的会话入口时：
    1. 关闭看板 `setKanbanTarget(null)`。
    2. 对齐目标槽位：`focusSlot(kanbanTarget.slot)`（若当前不在该槽位）。
    3. 调用 `void selectThread(threadId, { reveal: true, slot: kanbanTarget.slot })`。
- **从看板顶栏打开并发设置（`onOpenSettings`）**：
  - 调用 `setSettingsInitialKanbanSlot(kanbanTarget.slot)`、`setSettingsInitialTab("kanban")`、`prefs.setSettingsOpen(true)`。

---

### 3.5 设置页「看板」Tab 多服务器切换（`SettingsDialog` / `SettingsKanbanTab`）

完全复用 `SettingsModelsTab` 的多目标切换范式：

- **Props 扩展（向后兼容）**：
  - `SettingsKanbanTab` 在保留 `call: KanbanSettingsCall` 与 `isMobile?: boolean` 的基础上，新增可选 props：
    - `remoteEnabled?: boolean`
    - `remoteServers?: EnvironmentServer[]`
    - `initialTargetSlot?: Slot | null`
    - `getClientForSlot?: (slot: Slot) => RpcClient | null`
    - `onConnectServer?: (slot: Slot) => Promise<RpcClient | null>`
    - `onTargetChange?: (slot: Slot) => void`
- **选择器显隐规则**：
  - 仅当 `remoteEnabled && remoteServers.length > 0` 时渲染顶部的目标机器选择器（本机 + 各已配置远端服务器按钮组，复用 `settings.models.target.local` 等或新增对应 `settings.kanban.target.*` i18n 文案）。
  - 未启用远端或无服务器时，整页与现有实现完全一致（零额外 UI，兼容所有既有单测）。
- **目标槽位解析与按需连接**：
  - `targetSlot` 初始化为 `selectorActive ? (initialTargetSlot ?? LOCAL_SLOT) : LOCAL_SLOT`；当 `initialTargetSlot` 变化时同步切换；当所选服务器被删除时自动回落至 `LOCAL_SLOT`。
  - 取客户端：`activeClient = targetSlot === LOCAL_SLOT ? getClientForSlot?.(LOCAL_SLOT) : (connectedClient?.slot === targetSlot ? connectedClient.client : getClientForSlot?.(targetSlot))`。
  - 选中远端服务器且 `activeClient === null` 时，不渲染并发表单，改渲染「未连接 + 一键连接」占位卡片；点击连接调用 `onConnectServer(targetSlot)`，成功后保存 `connectedClient` 并自动加载该服务器的看板设置；失败时在卡片内显示错误信息。
  - 选中远端服务器且已连接时，在表单上方展示远端提示横幅，明确说明当前读写的是该服务器的并发上限、时段规则与自动合并配置（按该服务器本地时间生效）。
- **切换目标时的状态与写入隔离**：
  - `targetSlot` 变化时递增目标世代号（`targetSeqRef`），重置未保存的错误/提示、清空 `connectedClient`（若非目标槽位）、使在途的旧目标读取与写入回执失效，避免 A 机器的延迟回执覆盖 B 机器的表单状态。
  - 写入函数在入队前捕获当时的 `effectiveCall` 与 `targetSeq`，回执校验 `targetSeq === targetSeqRef.current` 后再回写 state。
- **`SettingsDialog` 接线**：
  - 维护 `kanbanSlot` 状态（与 `modelsSlot` 同构），透传 `remoteEnabled`、`remoteServers`、`initialTargetSlot={kanbanSlot ?? initialKanbanSlot ?? null}`、`getClientForSlot`、`onConnectServer`、`onTargetChange`。
  - 关闭设置弹窗时清空 `settingsInitialKanbanSlot`。

---

### 3.6 生命周期清理

以下事件发生时，必须同步清理对应的看板状态：

1. **断开远端服务器（`onDisconnectRemoteServer(serverId)`）**：
   - 清除 `kanbanAddedBySlot[serverId]`。
   - 若 `kanbanTarget?.slot === serverId`，执行 `setKanbanTarget(null)`。
2. **删除远端服务器（`onRemoteServerRemoved(serverId)`）**：
   - 清除 `kanbanAddedBySlot[serverId]`。
   - 若 `kanbanTarget?.slot === serverId`，执行 `setKanbanTarget(null)`。
3. **移除远端工作区（`onRemoveRemoteWorkspace(serverId, path)`）**：
   - 从 `kanbanAddedBySlot[serverId]` 过滤掉 `path`。
   - 若 `kanbanTarget?.slot === serverId && kanbanTarget.project === path`，执行 `setKanbanTarget(null)`。
4. **关闭 `remote_ssh` 实验开关**：
   - 仅保留 `kanbanAddedBySlot[LOCAL_SLOT]`，清除所有远端槽位条目。
   - 若 `kanbanTarget && kanbanTarget.slot !== LOCAL_SLOT`，执行 `setKanbanTarget(null)`。
5. **被动断连（`environmentStatuses[serverId]?.status !== "connected"`）**：
   - 清除 `kanbanAddedBySlot[serverId]`（若当前正开着该服务器的看板，`ProjectKanban` 的 `kanbanCall` 会 reject 并由 `useKanbanBoard` 展示不可用态，或待重新连接后点击重试恢复）。

---

## 4. 国际化文案（i18n）

在 `desktop/src/lib/i18n/messages/zh/settings.ts` 与 `en/settings.ts` 中新增少量 `settings.kanban.*` 键（确保中英文键集合完全对齐，`i18n.test.tsx` 通过）：

- `settings.kanban.target.label`：`看板设置目标环境` / `Kanban settings target`
- `settings.kanban.targetBanner`：`当前正在管理 {label}（{host}）的看板并发与自动合并配置，时段规则按该服务器本地时间生效。` / `Managing kanban concurrency and auto-merge settings on {label} ({host}). Time windows follow that server's local time.`
- `settings.kanban.remoteDisconnected`：`尚未连接到 {label}（{host}），连接后即可读取并修改该服务器的看板设置。` / `Not connected to {label} ({host}). Connect to view and edit its kanban settings.`
- `settings.kanban.remoteConnectAction`：`立即连接` / `Connect now`
- `settings.kanban.remoteConnecting`：`正在连接…` / `Connecting…`
- `settings.kanban.remoteConnectFailed`：`连接服务器失败，请检查远程配置后重试。` / `Failed to connect to server. Check remote settings and try again.`

---

## 5. 测试与验证计划

所有变更集中在 `desktop/`，后端无改动。

1. **`KanbanHeader.test.tsx` & `ProjectKanban.test.tsx`**：
   - 传 `serverLabel` 时顶栏渲染 `[data-kanban-server-badge]`；不传时不渲染。
2. **`ThreadSidebar.remote.test.tsx`**：
   - 未连接远端工作区右键菜单不渲染看板项；缺失目录不渲染看板项。
   - 已连接且未装配看板：右键菜单有「添加看板」，点击带 `(ws.path, ws.slot)`。
   - 已连接且已装配看板：右键菜单有「打开看板 / 移除看板」，展开时渲染常驻行 `[data-kanban-row="remote:<id>:<path>"]`，点击带 `(ws.path, ws.slot)`。
   - 同名路径同时存在于本机和远端时，`activeKanban` 仅高亮对应槽位的那一行。
3. **`SettingsKanbanTab.test.tsx`**：
   - 未传远端 props 时保持原样（零选择器渲染）。
   - `remoteEnabled && remoteServers.length > 0` 时渲染目标选择器；切换到已连接远端服务器后通过远端 client 读写 `kanban/settingsRead` / `kanban/settingsWrite` 并展示横幅。
   - 切换到未连接远端服务器时展示未连接占位与「立即连接」按钮，连接成功后自动加载设置；连接失败时展示错误。
   - 切换目标时旧目标的延迟请求不污染新目标表单。
4. **`App.test.tsx`**：
   - 远端工作区连接后自动查远端 `kanban/installed` 并露出常驻看板行。
   - 远端工作区点击「添加看板」调用远端 `kanban/add`（未登记工作区时先补 `workspace/add`），刷新远端列表。
   - 打开远端看板后 `kanban/board` 发往远端 client、顶栏显示服务器标签；点卡片会话时关闭看板并切到远端槽位选中该会话；点顶栏「并发设置」打开设置页「看板」Tab 并预选该远端服务器。
   - 断开远端服务器或移除远端工作区时自动关闭对应远端看板并清空该槽位的 `kanbanAddedBySlot`。
5. **回归命令**：
   - `cd desktop && npm test` 全绿
   - `cd desktop && npx tsc --noEmit` 零错误
