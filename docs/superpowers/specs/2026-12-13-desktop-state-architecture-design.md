# Desktop 前端核心状态架构设计

## 1. 背景与问题

当前 `desktop/src/` 在前端状态管理层面存在显著的架构缺失（Under-design）：

1. **`App.tsx` 承担了过重的全局状态与编排职责**：单文件 6,611 行，集中持有 30 个 `useState`、66 个 `useRef`、18 个 `useEffect`，直接编排会话选择（`selectThread` 669 行）、消息发送与命令（`send` 265 行、`onSlashCommand` 174 行、`runCompact` 120 行）、会话与工作区变更（`newThread`、`deleteThreadInternal`、置顶/标签/批量操作）以及 10+ 个 RPC 代理函数。
2. **可变外部 Store 缺乏响应式订阅机制**：`ThreadStore`（`desktop/src/lib/threadStore.ts`）与 `SubagentRailStore`（`desktop/src/lib/subagents.ts`）均为纯可变容器，没有 `subscribe` / `version` 机制。整个前端被迫依赖 `App.tsx` 顶层的 `const [, force] = useState(0)` 手动触发整棵组件树重渲染——非测试代码中共有 **117 处** `force()` 调用（`App.tsx` 100 处、`useNotificationRouter` 8 处、`useSessionState` 3 处、`useSettingsState` 3 处、`useHandshakeRecovery` 1 处、`useProcessState` 1 处，另有 1 处注释）。同时 5 个业务 hooks 被迫接收 `force` 作为参数。
3. **重度 Prop Drilling 与循环依赖补丁**：RPC 代理函数和工作区动作回调逐层透传——`SettingsDialog` 接收 35 个 props，`ThreadSidebar` 接收 41 个 props（其中 26 个是动作回调）。`App.tsx` 内部还存在大量仅用于打破 hook 声明顺序循环依赖的转发 ref（如 `ensureRuntimeActiveRef`、`changeDraftRef`、`changeDetailTabRef` 等）。

本设计在不引入任何第三方状态管理依赖的前提下，建立一套基于 React 19 原生能力的分层状态架构，彻底消除 `force()`，收敛 prop drilling，并将 `App.tsx` 瘦身为清晰的顶层组装容器。

---

## 2. 设计原则与范围边界

### 核心原则

1. **零新增运行时依赖**：严格使用 React 19 原生 `useSyncExternalStore` + `React.Context`，不引入 Zustand 等第三方库，与仓库现有外部 store 先例（`InferenceTelemetryStore`、`runtimeSettingsBus.ts`、`modelCapabilitiesBus.ts`）保持一致。
2. **增量、可测试、向后兼容单测**：
   - `desktop/src/App.test.tsx`（12,398 行黑盒 DOM 交互测试）全程不改写断言语义，作为核心回归护栏。
   - 独立组件单测（如 `SettingsDialog.test.tsx`、`ThreadSidebar.test.tsx`）中显式传入的 props 仍被支持（props 覆盖 Context），避免大规模破坏既有组件测试。
3. **单向数据流与最小渲染范围**：可变 store 内部的所有写操作自动递增版本号并广播订阅者；支持按 `threadId` 的细粒度订阅与 `batch()` 事务合并。

### 明确不在本设计范围内（Non-goals）

- 不重做 `Session` 内部数据结构（`desktop/src/lib/session.ts` 保持现有 `items` 折叠逻辑不变，仅通过 `ThreadStore` 的显式写入口驱动通知）。
- 不引入路由库或重写 Tauri IPC / JSON-RPC 协议层。
- 不顺带删除或重写无关的死模块（如 `boardRefresh.ts`、`scrollCompensation.ts` 等），保持变更边界干净。

---

## 3. 目标架构（四层分层）

```
┌────────────────────────────────────────────────────────────────────┐
│ Layer 4: App.tsx (< 3,000 行)                                      │
│ 顶层布局组装、Provider 装配、主连接生命周期连接                    │
├────────────────────────────────────────────────────────────────────┤
│ Layer 3: 领域编排 Hooks (desktop/src/hooks/)                        │
│ - useThreadSelection   (selectThread / loadOlder / ensureActive)   │
│ - useComposerActions   (send / slash / compact / pickFiles)        │
│ - useThreadMutations   (new / delete / rename / fork / pin / ws)   │
│ - 既有 hooks 去掉 force 依赖                                       │
├────────────────────────────────────────────────────────────────────┤
│ Layer 2: 双稳定引用 Context (desktop/src/contexts/)                 │
│ - AppServicesContext      (RPC 代理 + 宿主调用 + store/registry)    │
│ - WorkspaceActionsContext (会话/批量/分组/工作区/看板/设置动作)      │
├────────────────────────────────────────────────────────────────────┤
│ Layer 1: 可订阅外部 Store (desktop/src/lib/ + hooks/)               │
│ - ThreadStore         (version + per-thread version + batch)       │
│ - SubagentRailStore   (version + per-thread version)               │
│ - useThreadStore.ts   (useSyncExternalStore 桥接 hooks)            │
└────────────────────────────────────────────────────────────────────┘
```

---

## 4. 详细设计

### 4.1 Layer 1：可订阅的 `ThreadStore` 与 `SubagentRailStore`

#### 4.1.1 `ThreadStore`（`desktop/src/lib/threadStore.ts`）

在保留全部既有公共语义的基础上，新增以下订阅与写入能力：

- **订阅与版本管理**：
  - `private version = 0`（全局单调递增版本号）
  - `private threadVersions = new Map<string, number>()`（按 `threadId` 的版本号）
  - `private listeners = new Set<() => void>()`
  - `private threadListeners = new Map<string, Set<() => void>>()`
  - `private batchDepth = 0`
  - `private pendingGlobalNotify = false`
  - `private pendingThreadNotifies = new Set<string>()`
  - 公开方法：
    - `subscribe(listener: () => void): () => void`
    - `subscribeThread(id: string, listener: () => void): () => void`
    - `getVersion(): number`
    - `getThreadVersion(id: string): number`
    - `batch<T>(fn: () => T): T`：支持嵌套；期间所有变更只记录待通知集合，最外层 `batch` 退出时一次性递增版本并派发通知。
  - 内部辅助 `private emit(threadId?: string)`：
    - 若在 `batch` 中，记入 `pendingGlobalNotify` 及 `pendingThreadNotifies`（若有 `threadId`）。
    - 否则立即递增 `this.version`（及对应 `threadVersions`），同步通知全局 `listeners` 与对应 `threadListeners`。

- **既有写方法自动触发 `emit`**：
  - `select(id)` → `emit(id)`（仅当 `currentId` 变化或清除了未读红点时）
  - `seed(threads)` → 在 `batch` 中更新所有条目并触发一次全局通知
  - `applyNotification(n)` → 仅当返回 `true` 时触发 `emit(threadId)`；特别注意：`turn/completed` 若之前需要刷新（即使 `Session.apply` 返回 false），在 `applyNotification` 中统一确保返回 `true` 或显式 `emit(threadId)`，避免调用方再做 `if (changed || n.method === "turn/completed")` 的特判
  - `setApproval(owned)` / `clearApproval(permId)` → `emit(threadId)`
  - `setDraft(id, draft)` → `emit(id)`
  - `resetPagination(id)` → `emit(id)`
  - `resetAllRuntimeStates()` → 有变化时 `emit()`
  - `drop(id)` → 删除视图并 `emit(id)`（同时清理该 `threadId` 的 `threadVersions`）
  - `reset()` → 清空并 `emit()`
  - `forgetPushStatuses()` → `emit()`

- **新增显式写方法（收敛全部外部裸写点）**：
  为消除外部直接 `v.syncState = ...`、`v.session.lastError = ...` 等绕过订阅系统的裸写，在 `ThreadStore` 上补充显式写方法（全部自带 `emit(id)`）：
  - `setSyncState(id: string, state: SyncState): void`
  - `setRuntimeState(id: string, state: RuntimeState): void`
  - `setCompacting(id: string, compacting: boolean): void`
  - `setInfo(id: string, info: ThreadInfo | null): void`
  - `setMode(id: string, mode: PermissionMode | null): void`
  - `setReasoningEffort(id: string, effort: string | null): void`
  - `setDelegationWarning(id: string, warning: string | null): void`
  - `setStatus(id: string, status: ThreadStatus): void`
  - `setOlderError(id: string, error: string | null): void`
  - `setSessionError(id: string, msg: string | null): void`（供 `setCurrentError` 使用，自动消除 `useSessionState` / `useSettingsState` 中 5 处 `force()`）
  - `clearConnectionErrors(predicate: (session: Session) => boolean): boolean`（供 `useHandshakeRecovery` 批量清理重连过期红字，在 `batch` 中执行，消除 `useHandshakeRecovery.ts:347` 的 `force()`）
  - `mutateThread(id: string, fn: (view: ThreadView) => boolean | void): void`（复杂组合写入的统一逃生舱；若 `fn` 返回 `false` 则不发通知，否则 `emit(id)`）
  - `mutateSession(id: string, fn: (session: Session) => boolean | void): void`（如 `apply`、`reset`、`clearTurn`、`prependOlder` 等 `Session` 写操作的统一入口）

#### 4.1.2 `SubagentRailStore`（`desktop/src/lib/subagents.ts`）

同步补齐轻量订阅机制，与 `ThreadStore` 保持完全一致的协议：
- 新增 `version`、`threadVersions`、`subscribe(listener)`、`subscribeThread(threadId, listener)`、`getVersion()`、`getThreadVersion(threadId)`。
- `set(threadId, children)`、`drop(threadId)` 自动递增版本并通知订阅者。
- 由此自动消除 `useSessionState.ts:287` 与 `useNotificationRouter.ts:348` 两处针对 `railStore` 的 `force()`。

#### 4.1.3 React 19 桥接 Hooks（`desktop/src/hooks/useThreadStore.ts`）

新增 `desktop/src/hooks/useThreadStore.ts`，封装 `useSyncExternalStore`：
- `useThreadStoreVersion(store: ThreadStore): number` — 订阅全局版本（供顶层或侧栏状态聚合使用）。
- `useThreadVersion(store: ThreadStore, threadId: string | null): number` — 订阅单个会话版本（仅当该 `threadId` 变化时重渲染）。
- `useSubagentRailVersion(railStore: SubagentRailStore, threadId: string | null): number` — 订阅指定会话的子 agent rail 变化，返回当前 `SubagentRow[]` 或版本号。

#### 4.1.4 清除剩余无意义的 `force()`

- `useProcessState.ts:107`：`setProcesses(r.processes)` 本身已是 `useState` setter，其后的 `force()` 纯属冗余，直接删除并移除 `force` 参数。
- `useNotificationRouter.ts:434, 447, 460, 483`：`sess.setPinned(...)`、`setTagOverrides(...)` 均已是 `useState` setter，其后的 `force()` 纯属冗余，直接删除。
- `useSessionState.ts`、`useSettingsState.ts`、`useHandshakeRecovery.ts`、`useNotificationRouter.ts`、`useProcessState.ts` 全部从入参接口中移除 `force`。

---

### 4.2 Layer 2：双稳定引用 Context

所有 Context 严格遵循「**只放稳定引用（函数/store/registry），不放高频变化数据**」原则，避免 Context 值变更引发整树级联重渲染。在 `App.tsx` 中通过「最新引用 ref + `useMemo(..., [])` 稳定包装」或 `useCallback` 构造稳定的 Context value。

#### 4.2.1 `AppServicesContext`（`desktop/src/contexts/AppServicesContext.tsx`）

提供全部 RPC 代理、宿主能力及核心外部 store 引用：

```ts
export interface AppServices {
  store: ThreadStore;
  railStore: SubagentRailStore;
  registry: ClientRegistry<Client>;
  rpc: () => Client | null;
  localRpc: () => Client | null;
  remoteCall: RemoteCall;
  hostInvoke: RemoteInvoke;
  modelCall: ModelCall;
  skillsCall: SkillsCall;
  mcpCall: McpCall;
  websearchCall: WebSearchCall;
  runtimeSettingsCall: RuntimeSettingsCall;
  runtimeSettingsSubscribe: RuntimeSettingsSubscribe;
  kanbanSettingsCall: KanbanSettingsCall;
  flagsCall: FlagsCall;
  imageCall: ImageCall;
  loadFullToolItem: (threadId: string, callId: string) => Promise<TranscriptItem | null>;
}
```

- 导出 `AppServicesProvider`、`useAppServices()`（必需时抛错）、`useOptionalAppServices()`（供独立渲染且未包 Provider 的组件单测使用）。
- **`SettingsDialog` 迁移**：`remoteCall`、`hostInvoke`、`modelCall`、`skillsCall`、`mcpCall`、`websearchCall`、`runtimeSettingsCall`、`runtimeSettingsSubscribe`、`flagsCall`、`kanbanSettingsCall` 共 10 个服务 props 在组件内改为 `prop ?? services?.xxx`。`App.tsx` 渲染 `<SettingsDialog>` 时不再传递这 10 个 props（由 `AppServicesProvider` 统一提供），而既有 `SettingsDialog.test.tsx` 仍可按需直传 mock props。

#### 4.2.2 `WorkspaceActionsContext`（`desktop/src/contexts/WorkspaceActionsContext.tsx`）

收拢面向侧栏及工作区 UI 的全部动作回调：

```ts
export interface WorkspaceActions {
  onSelect: (id: string) => void;
  onRename: (id: string, title: string) => Promise<void> | void;
  onDelete: (id: string) => Promise<void> | void;
  onFork: (id: string) => Promise<void> | void;
  onTogglePin: (id: string) => Promise<void> | void;
  onReorderPinned: (orderedIds: string[]) => Promise<void> | void;
  onSetTag: (id: string, tag: ThreadTag | null) => Promise<void> | void;
  onSetLeadAvatar: (id: string, avatar: LeadAvatar | null) => Promise<void> | void;
  onBatchDelete: (ids: string[]) => Promise<void> | void;
  onBatchTogglePin: (ids: string[], pin: boolean) => Promise<void> | void;
  onBatchSetTag: (ids: string[], tag: ThreadTag | null) => Promise<void> | void;
  onBatchFork: (ids: string[]) => Promise<void> | void;
  onCreateGroup: (name: string) => Promise<void> | void;
  onUpdateGroup: (id: string, patch: GroupPatch) => Promise<void> | void;
  onSetGroupMembers: (id: string, threadIds: string[]) => Promise<void> | void;
  onDeleteGroup: (id: string) => Promise<void> | void;
  onError: (msg: string) => void;
  onNew: (cwd: string) => Promise<void> | void;
  onRemoveWorkspace: (cwd: string) => Promise<void> | void;
  onBrowse: () => Promise<void> | void;
  onOpenKanban: (cwd: string) => void;
  onAddKanban: (cwd: string) => Promise<void> | void;
  onRemoveKanban: (cwd: string) => Promise<void> | void;
  onOpenSettings: () => void;
  onLinkFolder: (parentCwd: string) => Promise<void> | void;
  onUnlinkFolder: (parentCwd: string, folder: string) => Promise<void> | void;
}
```

- 导出 `WorkspaceActionsProvider`、`useWorkspaceActions()`、`useOptionalWorkspaceActions()`。
- **`ThreadSidebar` 迁移**：所有上述动作 props 全部改为可选，组件内通过 `prop ?? actions?.xxx` 解析。`App.tsx` 渲染 `<ThreadSidebar>` 时仅传递 **≤ 18 个纯数据/局部 UI props**（`groups`, `workspaces`, `currentId`, `pinned`, `statuses`, `unread`, `tagNames`, `kanbanAdded`, `activeKanbanProject`, `isMobile`, `statusStale`, `runningSubagents`, `leadAgentEnabled`, `revealRequest`, `environmentSwitcher` 等），既有 `ThreadSidebar.test.tsx` 零破坏。

---

### 4.3 Layer 3：抽离 3 个领域编排 Hooks 与清理转发 Ref

每个新 hook 均放在 `desktop/src/hooks/` 下，接收显式依赖对象（Deps），返回清晰的动作函数与状态句柄，内部零 `force()` 调用。

#### 4.3.1 `useThreadSelection`（`desktop/src/hooks/useThreadSelection.ts`）

从 `App.tsx` 抽离会话切换、历史分页加载与运行时冷启激活编排（原 `L2041-2940` 附近约 900 行）：
- **接管的函数**：
  - `selectThread(id, opts?)`（含热缓存命中、并发去重 `inFlightResume`、世代防竞态 `selectionRevision`、watchdog 超时兜底 `syncWatchdogs`、tail 同步与分页游标恢复）
  - `loadOlderItems(threadId)`（分页前插与错误状态写回 `ThreadStore`）
  - `readTailIntoView(threadId, ...)`
  - `ensureRuntimeActive(threadId)`（冷会话激活与模式/effort 同步）
- **接管的 Refs**：`warm`、`inFlightResume`、`pendingResumes`、`selectionRevision`、`syncWatchdogs`（以及 `selectThreadRef` 等内部辅助）。
- **清理的转发 Ref**：`ensureRuntimeActiveRef` 不再需要在 `App.tsx` 顶层提前占位。

#### 4.3.2 `useComposerActions`（`desktop/src/hooks/useComposerActions.ts`）

从 `App.tsx` 抽离输入区发送、斜杠命令、手动压缩与附件选择编排（原 `L3909-4680` 附近约 750 行）：
- **接管的函数**：
  - `send(text, attachments?)`（含 `turn/start` vs `turn/interject` 分流、附件校验与上传、乐观状态更新、失败回滚）
  - `onSlashCommand(cmd)`（`/compact`、`/clear`、`/model`、`/mode` 等命令分发）
  - `runCompact(threadId)` & `handleRetryCompact()`
  - `pickIntoSession()` & `pickImagesOnRemote()`
  - `installSuperpowers()`
  - `stopTurn()` / 中断当前回合相关编排
- **数据写入**：所有会话状态写操作统一走 `store.batch(...)` 与 `ThreadStore` 显式写方法。

#### 4.3.3 `useThreadMutations`（`desktop/src/hooks/useThreadMutations.ts`）

从 `App.tsx` 抽离会话 CRUD、元数据变更、批量操作与工作区管理（原 `L2943-3560` 附近约 620 行）：
- **接管的函数**：
  - `newThread(cwd)`
  - `deleteThreadInternal(id, opts)` & `deleteThread(id)`
  - `renameThread(id, title)` & `forkThread(id)`
  - `onTogglePin(id)`、`onReorderPinned(orderedIds)`、`onSetTag(id, tag)`、`handleSetLeadAvatar(id, avatar)`、`saveTagName(tag, name)`
  - `batchDeleteThreads(ids)`、`batchTogglePin(ids, pin)`、`batchSetTag(ids, tag)`、`batchForkThreads(ids)`、`runBatchWrites(...)`
  - `setThreadMode(id, mode)`、`changeModel(...)`、`changeReasoningEffort(...)`
  - 工作区操作：`addWorkspace` / `removeWorkspace` / `browseWorkspace` / `linkFolder` / `unlinkFolder`
- 直接输出大部分供 `WorkspaceActionsProvider` 消费的回调，彻底切断 `App.tsx` 中的胶水转发链。

#### 4.3.4 转发 Ref 清理清单

通过调整 hook 组装顺序（底层 store → `useSessionState` / `useSettingsState` / `useProcessState` → `useThreadSelection` → `useThreadMutations` → `useComposerActions` → 主连接 effect），删除 `App.tsx` 中仅用于破循环的转发 refs（`ensureRuntimeActiveRef`、`changeDraftRef`、`changeDetailTabRef` 等；保留确实需要被异步通知闭包读取最新值的极少数 ref，如 `currentId` / `status` 等，并加注明确理由）。

---

## 5. 迁移与分步实施策略

整个重构严格按「先底座、再拔 `force`、再建 Context、再拆编排 Hooks、最后收口验收」的顺序推进，每一步均保持 `npm test` 与 `npm run build` 全绿：

1. **阶段 A（Store 响应式底座）**：
   - 给 `ThreadStore` 加订阅、版本、`batch`、显式写方法 + 单测。
   - 给 `SubagentRailStore` 加订阅、版本 + 单测。
   - 新增 `useThreadStore.ts` 桥接 hooks + 单测。
2. **阶段 B（消灭全部 117 处 `force()`）**：
   - 逐个迁移 5 个既有 hooks（`useProcessState` → `useSettingsState` → `useSessionState` → `useHandshakeRecovery` → `useNotificationRouter`），移除 `force` 参数。
   - 迁移 `App.tsx` 中所有直接裸写 `ThreadView` / `Session` 的点为 `ThreadStore` 显式写方法或 `mutateThread` / `mutateSession`，在 `App.tsx` 中挂载 `useThreadStoreVersion(store)` 与 `useSubagentRailVersion(railStore, currentId)`，彻底删除 `const [, force] = useState(0)` 及全部 `force()` 调用。
3. **阶段 C（双 Context 治理 Prop Drilling）**：
   - 新建 `AppServicesContext.tsx` + 单测；接入 `App.tsx` 与 `SettingsDialog.tsx`。
   - 新建 `WorkspaceActionsContext.tsx` + 单测；接入 `App.tsx` 与 `ThreadSidebar.tsx`。
4. **阶段 D（抽离 3 个领域编排 Hooks 与瘦身 `App.tsx`）**：
   - 依次抽离 `useThreadSelection`、`useThreadMutations`、`useComposerActions`，每个 hook 配独立单测。
   - 清理转发 refs，收敛 `App.tsx` 体积。
5. **阶段 E（全量验证与文档同步）**：
   - 跑全套验证门禁，确认全部定量指标达标。

---

## 6. 验收标准（可机器验证）

| 验收项 | 目标 | 验证命令 |
|---|---|---|
| 前端全量单测（含 12,398 行 `App.test.tsx`） | 全部通过 | `cd desktop && npm test` |
| TypeScript 编译与前端打包 | 0 error | `cd desktop && npm run build` |
| 非测试代码 `force(` 残留数 | **0** | `rg 'force\(' desktop/src --glob '!*.test.*' --glob '!*.spec.*'` 无匹配 |
| 既有 5 个 hooks 无 `force` 参数 | 0 处 | `rg '\bforce\b' desktop/src/hooks/use{Session,Settings,NotificationRouter,HandshakeRecovery,Process}State.ts desktop/src/hooks/useNotificationRouter.ts desktop/src/hooks/useHandshakeRecovery.ts` 无匹配 |
| `App.tsx` 体积收敛 | < 3,000 行 | `wc -l desktop/src/App.tsx` |
| `App.tsx` 传给 `ThreadSidebar` 的 props 数 | ≤ 18 个 | 检查 `App.tsx` 中 `<ThreadSidebar ... />` 调用点 |
| 新增模块单测覆盖 | 全部新增且通过 | `threadStore.test.ts`、`subagents.test.ts`、`useThreadStore.test.ts`、`AppServicesContext.test.tsx`、`WorkspaceActionsContext.test.tsx`、`useThreadSelection.test.ts`、`useThreadMutations.test.ts`、`useComposerActions.test.ts` |
| 无新增运行时依赖 | `desktop/package.json` `dependencies` 无变化 | `git diff desktop/package.json` 为空 |
