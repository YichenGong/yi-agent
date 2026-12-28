# 第三批重构（卡 4）：桌面主界面编排解耦与超大函数拆分设计

> **状态**：待实施  
> **前置依赖**：`2026-12-28-batch1-cleanup-desktop-design-2026-12-28-batch1-cleanup-desktop`（该卡收敛 `useAppRpcSeams` 别名、收缩 `MainLayoutModel.seams` 并将 `useHandshakeRecovery`/`useNotificationRouter` 改名去掉 `use` 前缀）  
> **关联调研**：全仓 Overdesign 调研 · 第三批候选 #2（含候选 #6 的放弃决策记录）

---

## 1. 背景与问题

桌面前端主链路目前存在两个高维护成本的结构瓶颈：

1. **两个超大单函数承担多阶段混合逻辑**：
   - `desktop/src/hooks/useThreadSelection.ts` 中的 `selectThread` 长达 ~710 行（198–908 行），含 7 处早退路径、本地切换 + 缓存对账 + 运行中保护 + 远端只读尾部 + 全量 resume 6 个阶段；同时 usage/totals/timings/pagination 的响应落地逻辑在 `useThreadSelection` 多处及 `App.tsx` 的 `onSlotAlive` 重复实现（仓库已有 `desktop/src/lib/adoptReadItems.ts` 但未完全收敛）。
   - `desktop/src/hooks/useComposerActions.ts` 中的 `sendInner` 长达 ~405 行（635–1039 行），混杂草稿首条提交、发送闸门、等待激活、请求体组装、乐观回显/回滚、`turn/interject` vs `turn/start` 选择与 `stale_context` 恢复。
2. **三层手抄依赖大包**：
   - `App.tsx`（~3145 行）与 5 个编排 hook/工厂（`ThreadSelectionDeps` ~40、`HandshakeRecoveryDeps` ~35、`ComposerActionsDeps` ~34、`ThreadMutationsDeps` ~30、`NotificationRouterDeps` ~24，合计 ~163 个字段槽位）和 `MainLayoutModel`（~223 行、含 ~14 个 `{ current }` ref 透传）之间反复重抄同一批共享引用。

### 附：候选 #6（桌面窗口持久化外包评估）的正式决策

经代码级核查 `desktop/src-tauri/src/window.rs`（748 生产行 + 24 单测 + `close_hides_window` 集成测试），**正式放弃替换为 `tauri-plugin-window-state`**：
- 持久化契约依赖 `<instance_home>/window-state.json` + `fs_atomic` 原子写 + `physical` 字段历史兼容；
- 多屏工作区 overlap 钳位、Windows 混合 DPI 物理像素保存/恢复（先移动后尺寸、最小化 `(-32000,-32000)` 过滤）与 macOS 关窗隐藏/非 macOS 关窗销毁灵动岛并停 sidecar 均无法由插件覆盖；
- 引入插件只会形成双轨维护，且增加依赖与升级风险。本卡不触碰 `window.rs`。

---

## 2. 目标与 Non-Goals

### 目标（In Scope）

1. **拆分 `selectThread` 为可独立单测的纯决策/守卫辅助函数 + 收敛响应落地**：
   - 提取 `resolveRemoteSyncPlan`、`shouldSkipPreResumeSubagentRefresh`、`resolveCachedPagination`、`shouldReusePrefetchedTail`、`createSelectionAttemptGuard` 等纯函数/小守卫；
   - 将 `useThreadSelection` 中 `silentTopUp`、远端只读快照、桌面运行中快照、`readTailIntoView` 及 `App.tsx::onSlotAlive` 重复的 usage/totals/timings/pagination 落地统一收敛到 `desktop/src/lib/adoptReadItems.ts`（或扩展其 helper）；
   - 将 `selectThread` 本体压缩到清晰的分阶段编排（目标 <= 200 行）。
2. **拆分 `sendInner` 为可独立单测的纯阶段辅助函数**：
   - 提取 `reconcileDraftModelAndEffort`、`validateSendGates`、`buildSendInputParams`、`selectSendMethod`、`buildContextAnchor`、`createOptimisticSendState` / `rollbackOptimisticSend`、可注入 timer/guard 的 `waitForPendingActivation`；
   - 真实副作用（`newThread`、`turn/start` / `turn/interject`、`ensureRuntimeActive`、`selectThread`）留在 `useComposerActions.ts`，将 `sendInner` 本体压缩到 <= 180 行。
3. **按领域收敛共享账本，消除三层重复 deps 声明与 `MainLayoutModel` 冗余透传**：
   - 按领域组织共享账本对象：`ConnectionContext`（`store`/client/registry/slot/`sess` 选择子集/`tr`/`trace`）、`SelectionLedger`（`warm`/`inFlightResume`/`pendingResumes`/`selectionRevision`/`syncWatchdogs` + `resetSelectionState`）、`ContentCacheLedger`（缓存/持久化账本）；
   - 5 个编排 hook/工厂的 deps 改为组合领域账本的窄接口（`Pick<...>`），消除跨文件重复手抄；
   - 收缩 `App.tsx -> MainLayoutModel` 的逐字段与 `{ current }` ref 透传，优先复用现有 `AppServicesContext`（稳定引用）和 `WorkspaceActionsContext`（ref 转发最新回调）模式。

### Non-Goals（明确不做）

1. **不重复第一批 `batch1-cleanup-desktop` 的工作**：不改 `useAppRpcSeams` 别名、不改 `MainLayoutModel.seams` 命名、不改 `handshakeRecovery.ts` / `notificationRouter.ts` 文件名。
2. **不把全部字段塞进单一全局 “ref bag”**：按领域切分，明确区分可变账本与渲染快照。
3. **绝不把渲染快照字段改为 ref**：`useThreadMutations.ts` 明确注释 `sess.pinned` 是渲染快照而非 ref（`newThread` / `onReorderPinned` 依赖该语义），必须保留为显式快照参数。
4. **不把 `MainLayout.tsx` 改造成状态容器**，也不引入新的外部状态管理库。
5. **不触碰 `desktop/src-tauri/src/window.rs`**，不引入 `tauri-plugin-window-state`。
6. **不改变任何用户可见交互、RPC 线格式或 CSS 布局**。

---

## 3. 详细设计

### 3.1 `selectThread` 拆分与 `adoptReadItems` 收敛

新增纯辅助模块（例如 `desktop/src/lib/threadSelectionHelpers.ts`）并扩展 `desktop/src/lib/adoptReadItems.ts`：

- `resolveRemoteSyncPlan(input)`：根据 `syncPlanRef`、`cacheMetaRef` 与会话运行态输出明确分支决策（`drop` / `none` / `full` / `warm` / `readonly_tail`）。
- `shouldSkipPreResumeSubagentRefresh(...)`、`resolveCachedPagination(...)`、`shouldReusePrefetchedTail(...)`：纯布尔/配置计算。
- `createSelectionAttemptGuard(...)`：统一封装 client/store/session/slot/token 过期判定，消除 6 处重复的竞态早退模板。
- `adoptReadItems.ts` 扩展统一落地 helper，收口 `silentTopUp`、远端只读尾部、桌面运行中快照、`readTailIntoView` 与 `App.tsx::onSlotAlive` 的 usage/totals/timings/pagination 应用逻辑。
- **必须保留的不变量**：`store.batch` 边界、`SelectionLedger` 共享引用、`drop` 递归 `selectThread(firstThread)`、7 处早退返回值、token/watchdog 竞态保护、`finally` 按 token 清理。

### 3.2 `sendInner` 拆分

新增纯辅助模块（例如 `desktop/src/lib/composerSendHelpers.ts`）：

- `reconcileDraftModelAndEffort(...)`：根据 `listModels` 结果校正草稿 `modelRef`/`reasoningEffort`。
- `validateSendGates(...)`：统一处理离线/连接中/远端 `listSyncedRef`/同步状态/附件与运行中冲突闸门。
- `buildSendInputParams(...)`：图片/文档/纯附件/inline links 转 wire 参数。
- `selectSendMethod(...)` 与 `buildContextAnchor(...)`：`turn/interject` vs `turn/start` 决策与远端 `contextAnchor` 构造。
- `createOptimisticSendState(...)` / `rollbackOptimisticSend(...)`：封装乐观写入与“不覆盖用户后续新输入”的保护回滚。
- `waitForPendingActivation(...)`：支持注入 timer/guard 的激活等待（保留 `PREPARING_NOTICE_DELAY_MS = 400`、`SYNC_IDLE_TIMEOUT_MS` 语义）。
- **必须保留的不变量**：草稿失败恢复草稿与附件、带附件发送不可切 `turn/interject`、`stale_context` 不自动重发（作废 epoch + 清 warm/inFlight + 回滚 + 强制 `selectThread(..., { forceResume: true })`）、桌面与远端列表同步闸门差异。

### 3.3 领域账本与 `App.tsx` / `MainLayoutModel` 收口

新增类型/账本模块（例如 `desktop/src/hooks/appLedgers.ts`）：

- `ConnectionContext`：连接与槽位核心（`store`、`clientRef`、`registryRef`、`activeSlotRef`、`subWindow`、`listSyncedRef`、`tr`、`trace` 等稳定引用）。
- `SelectionLedger`：在途/选择账本（`warm`、`inFlightResume`、`pendingResumes`、`selectionRevision`、`syncWatchdogs`、`toppedUp` + `resetSelectionState`），由 `App.tsx` 构造一次，供连接生命周期、重连重置与 `useThreadSelection` 共享，消除“传进 hook 再原样透出回 App”的循环桥接。
- `ContentCacheLedger`：内容缓存与持久化账本（`getContentStore`、`cacheMetaRef`、`cachedAt`、`persistedFp`、`confirmedHistory`、`evictedTranscripts`、`syncPlanRef`、`residencyRef`、`persistTimers`、`syncMetaIndex`、`flushContent`、`prefillFromCache`、`markThreadRead`、`deleteCachedContent`）。
- 5 个编排模块的 deps 接口改为按需组合 `Pick<ConnectionContext, ...>`、`Pick<SelectionLedger, ...>`、`Pick<ContentCacheLedger, ...>` + 少量显式渲染快照参数（如 `sess.pinned`）。
- `MainLayoutModel` 清理可通过稳定领域 Context/引用对象透传的冗余叶子字段与 `{ current }` 透传，降低 `App.tsx` 尾部 `layoutModel` 字面量体积。

---

## 4. 验收标准

1. `selectThread` 主函数体 <= 200 行，`sendInner` 主函数体 <= 180 行；抽出的纯辅助模块均有独立单元测试文件覆盖关键分支与边界条件。
2. `useThreadSelection` 中不再出现“把 App 传入的 ref 原样透出回 App”的桥接字段；`sess.pinned` 等渲染快照语义保持不变（由 `useThreadMutations.test.tsx` 验证）。
3. 桌面端完整验证全绿：
   - `cd desktop && npx tsc --noEmit`
   - `cd desktop && npm test`（含 `App.test.tsx`、`useThreadSelection.test.tsx`、`useComposerActions.test.tsx`、`useThreadMutations.test.tsx` 及新增单测）
   - `cd desktop && npm run build`
4. 涉及 Rust 文件为零修改（`window.rs` 未触碰）。
