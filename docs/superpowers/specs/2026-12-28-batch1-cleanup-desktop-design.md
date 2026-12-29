# 第一批 Overdesign 清理（Desktop 前端与 Tauri 壳：W5 / W6 / W7 / W10）设计规格

## 1. 背景与目标

基于全仓 Overdesign 调研，Desktop 端（`desktop/src/` 与 `desktop/src-tauri/`）存在四类低风险冗余：

1. **W5（`src-tauri/src/fs_atomic.rs` 重复实现）**：`replace_file_atomic` 及 Windows 重试逻辑与 `yi-agent-paths::fs_atomic` 完全重复，`desktop/src-tauri/Cargo.toml` 已经依赖 `yi-agent-paths`。
2. **W6（`SettingsDialog` 双轨接缝 & `useAppRpcSeams` 别名膨胀）**：`useAppRpcSeams` 导出了 9 个指向同一个 `proxy` 的同名别名（`hostCall`/`modelCall`/`skillsCall` 等），`AppServices` 与 `MainLayout` 逐一透传，且 `SettingsDialog` 同时支持 optional seam props 和 Context 两套注入路径（生产中已完全走 Context）。
3. **W7（前端死代码、重复类型与 `build_kind_agreement.rs` 错位）**：存在 0 引用的 `redeemPairCodeViaRpc`、与 generated 类型重复的手写 `DelegationFailurePayload`、3 份重复的 `StorageLike` 接口，以及放在 `src-tauri/` 根目录但仅被测试 `#[path]` 引入的 `build_kind_agreement.rs`。
4. **W10（伪 Hook 文件命名）**：`desktop/src/hooks/` 下 `useHandshakeRecovery.ts` 与 `useNotificationRouter.ts` 不调用任何 React Hook，却以 `use*` 命名，误导阅读者。

本规格目标是在**不改变任何 UI 行为、RPC 协议或测试覆盖**的前提下，完成上述 4 项清理。

## 2. 非目标（Explicit Non-Goals）

- **不删除** `desktop/src-tauri/src/fs_atomic.rs` 中的 `ExclusiveLock`、`acquire_exclusive_lock`、`unique_temp_path`、`write_file_atomic`（`yi-agent-paths` 未提供这些函数，且被 `bridge.rs`、`remote/config.rs`、`window.rs` 使用）。
- **不合并** `AppServices` 中带独立语义的 5 个 seam：`flagsCall`、`runtimeSettingsSubscribe`、`kanbanSettingsCall`、`loadFullToolItem`、`hostInvoke`。
- **不手动删除** `desktop/src/lib/generated/` 下由 `ts-rs` 自动生成的绑定文件（避免触发 `bindings-diff-check` 失败）。
- **不移动** `handshakeRecovery.ts` / `notificationRouter.ts` / `connectionLifecycle.ts` 到 `lib/` 目录（保留在 `hooks/` 仅去除误导性 `use` 前缀，避免大范围相对路径变更）。

---

## 3. 详细设计

### 3.1 W5：`desktop/src-tauri/src/fs_atomic.rs` 去重

1. **`desktop/src-tauri/src/fs_atomic.rs`**：
   - 删除本地 `replace_file_atomic`、`BACKOFF_MS`、`is_retryable_rename_error` 以及仅服务于它的 `#[cfg(windows)]` `thread`/`Duration` 导入。
   - 在 `write_file_atomic` 中将本地 `replace_file_atomic(&tmp, path)` 替换为 `yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path)`。
   - 保留 `ExclusiveLock`、`acquire_exclusive_lock`、`unique_temp_path`、`write_file_atomic`。
   - 删除与 `yi-agent-paths/src/fs_atomic.rs` 重复的 4 条单测：
     - `replace_file_atomic_replaces_existing_destination_and_removes_tmp`
     - `replace_file_atomic_missing_tmp_returns_not_found`
     - `is_retryable_rename_error_matches_kinds_and_win32_codes`
     - `lock_violation_33_is_retryable`
   - 保留 2 条独有单测（`write_file_atomic_writes_and_leaves_no_temp_file`、`acquire_exclusive_lock_creates_the_lock_file_and_releases_on_drop`）及 `check_no_temp_files` helper，清理未用导入。
2. **文档同步**：
   - 更新 `docs/project-management/yi-agent-paths.md`（约第 67 行）与 `docs/project-management/desktop.md`（约第 860 行），将“两处同算法/重复实现”表述改为“desktop 复用 `yi_agent_paths::fs_atomic::replace_file_atomic`”。

---

### 3.2 W6：收敛 `useAppRpcSeams` 别名并拆除 `SettingsDialog` 双轨接缝

#### 3.2.1 9 个同值别名收敛为单一 `rpcCall: RpcCall`

待收敛的 9 个别名（当前在 `useAppServices.ts` 均直接返回同一个 `proxy`）：
`hostCall`、`modelCall`、`skillsCall`、`mcpCall`、`websearchCall`、`runtimeSettingsCall`、`imageCall`、`remoteCall`、`kanbanCall`。

必须独立保留的 5 个 seam：
- `flagsCall`（本机槽位查询 + `flags/set` 后回灌 state + `remote_ssh` 关闭清理）
- `runtimeSettingsSubscribe`（事件订阅）
- `kanbanSettingsCall`（限定方法名 + `params ?? {}` 适配）
- `loadFullToolItem`（`thread/readItem` + `store.mutateSession`）
- `hostInvoke`（Tauri 宿主 IPC）

#### 3.2.2 生产代码改动范围

1. **`desktop/src/hooks/useAppServices.ts`**：
   - `AppRpcSeams` 精简为 `{ rpcCall: RpcCall; kanbanSettingsCall: KanbanSettingsCall; loadFullToolItem: ... }`。
   - `useAppRpcSeams` 返回 `{ rpcCall: proxy as RpcCall, kanbanSettingsCall, loadFullToolItem }`。
2. **`desktop/src/contexts/AppServicesContext.tsx`**：
   - `AppServices` 将上述 8 个 RPC 字段（`remoteCall`/`modelCall`/`skillsCall`/`mcpCall`/`websearchCall`/`runtimeSettingsCall`/`imageCall` 及可选 `hostCall`）收敛为单一 `rpcCall: RpcCall`。
   - 保留 `hostInvoke`、`runtimeSettingsSubscribe`、`kanbanSettingsCall`、`flagsCall`、`loadFullToolItem` 及其他非 RPC 字段。
3. **`desktop/src/components/SettingsDialog.tsx`**：
   - 彻底拆除双轨接缝：从 `SettingsDialogProps` 移除全部可选 RPC/服务 seam props（`remoteCall?`、`hostInvoke?`、`modelCall?`、`skillsCall?`、`mcpCall?`、`websearchCall?`、`runtimeSettingsCall?`、`runtimeSettingsSubscribe?`、`kanbanSettingsCall?`、`flagsCall?`）。
   - 移除 `props ?? services.xxx` 回退代码块，统一从 `useAppServices()` 读取 `rpcCall`、`hostInvoke`、`runtimeSettingsSubscribe`、`kanbanSettingsCall`、`flagsCall`，透传给各子 Tab 面板（子面板自身 props 签名如 `ModelsCall`/`SkillsCall` 等保持与 `RpcCall` 兼容，无需破坏子面板隔离）。
4. **`desktop/src/components/MainLayout.tsx`**：
   - `MainLayoutModel.seams` 从 `{ modelCall, skillsCall, kanbanCall, imageCall, loadFullToolItem, hostCall }` 收敛为 `{ rpcCall, loadFullToolItem }`。
   - 更新组件内消费点（`imageCall`/`modelCall`/`kanbanCall`/`hostCall`/`skillsCall` 均改为 `seams.rpcCall`）。
5. **`desktop/src/App.tsx`**：
   - 解构 `useAppRpcSeams` 为 `{ rpcCall, kanbanSettingsCall, loadFullToolItem }`。
   - 更新 `appServices` 组装、本机设置写入回调、`useComposerActions`（传 `rpcCall`）、`useDynamicIsland`（传 `rpcCall`）、`MainLayout` `seams` 注入。
6. **消费 Hook 与弹窗**：
   - `desktop/src/components/KanbanGuideModal.tsx`：prop `skillsCall` 改为 `rpcCall`（或在调用侧传 `seams.rpcCall`，若保持组件独立性可按最小改动将 `MainLayout` 传参更新为 `seams.rpcCall`；为彻底消除命名分裂，建议 `KanbanGuideModal`、`useComposerActions`、`useDynamicIsland` 均统一接收 `rpcCall`）。

#### 3.2.3 测试同步

- 统一提供轻量测试 helper（如 `as RpcCall` 包装）解决非泛型 `vi.fn()` 与泛型 `RpcCall` 的 TS2322 冲突。
- 更新 `AppServicesContext.test.tsx`（重写 `makeServices`）。
- 更新 `SettingsDialog.test.tsx`：所有用例通过 `AppServicesProvider` 注入 `rpcCall` / `flagsCall` / `kanbanSettingsCall` / `runtimeSettingsSubscribe`；移除“显式 prop 优先于 Context”的旧双轨断言，保留 Context 注入与各 Tab 功能断言。
- 更新 `KanbanGuideModal.test.tsx`、`useComposerActions.test.tsx`、`useDynamicIsland.test.tsx` 的参数名与 mock。

---

### 3.3 W7：前端死代码、重复类型与 `build_kind_agreement.rs` 归位

1. **删除 `redeemPairCodeViaRpc`**：
   - 在 `desktop/src/pairing.ts` 删除 `redeemPairCodeViaRpc` 函数定义及其专属注释块（保留 `redeemPairCode` 与 `redeemPairCodeViaRelay`）。
2. **统一 `DelegationFailurePayload`**：
   - 在 `desktop/src/lib/protocol.ts` 的 generated re-export 区新增 `export type { DelegationFailurePayload } from "./generated/DelegationFailurePayload";`。
   - 在 `desktop/src/lib/delegationStatus.ts` 删除手写的 `interface DelegationFailurePayload`，改为 `import type { DelegationFailurePayload } from "./protocol";`。
3. **统一 3 处 `StorageLike`**：
   - 在 `desktop/src/lib/remoteConfig.ts` 保留 `export interface StorageLike`（含 `getItem`、`setItem`、`removeItem`），同时导出最小读写父接口 `export interface ReadWriteStorage { getItem(key: string): string | null; setItem(key: string, value: string): void; }`，让 `StorageLike extends ReadWriteStorage`。
   - `desktop/src/lib/liveStageGuide.ts` 与 `desktop/src/lib/kanbanGuide.ts` 删除本地重复定义的 `StorageLike`，改为 `import type { ReadWriteStorage } from "./remoteConfig"`（或在函数签名直接使用 `ReadWriteStorage`），既消除 3 份重复定义，又不强迫两个 guide 及其测试伪造用不到的 `removeItem`。
4. **迁移 `build_kind_agreement.rs` 到 `tests/support/`**：
   - 将 `desktop/src-tauri/build_kind_agreement.rs` 移动至 `desktop/src-tauri/tests/support/build_kind_agreement.rs`。
   - 更新 `desktop/src-tauri/tests/build_kind_agreement.rs` 中的 `#[path = "support/build_kind_agreement.rs"]` 与顶部注释。
   - 确认 8 条内置单测 + 5 条集成测试 = 13 条测试全部运行通过。
   - 同步更新 `docs/project-management/ci-cd.md` 与 `docs/project-management/desktop.md` 中的文件路径引用。

---

### 3.4 W10：重命名 2 个伪 Hook 文件

- 将以下文件留在 `desktop/src/hooks/`，去除误导性 `use` 前缀（`connectionLifecycle.ts` 已无 `use` 前缀，保持不变）：
  - `desktop/src/hooks/useHandshakeRecovery.ts` → `desktop/src/hooks/handshakeRecovery.ts`
  - `desktop/src/hooks/useHandshakeRecovery.test.ts` → `desktop/src/hooks/handshakeRecovery.test.ts`
  - `desktop/src/hooks/useNotificationRouter.ts` → `desktop/src/hooks/notificationRouter.ts`
  - `desktop/src/hooks/useNotificationRouter.test.ts` → `desktop/src/hooks/notificationRouter.test.ts`
- 同步更新全部导入：
  - `desktop/src/App.tsx`
  - `desktop/src/hooks/useThreadSelection.ts`（`PrefetchedTail`）
  - 两份重命名后的 `.test.ts` 文件
- 同步更新注释中的旧文件名引用：`App.tsx`、`useSessionState.ts`、`handshakeRecovery.ts`、`connectionLifecycle.ts`、`previewBus.ts`、`protocol.ts`、`repairCopy.ts`。

---

## 4. 验收标准

1. `cd desktop && npm test` 全绿，`npx tsc --noEmit` 零错误。
2. `cd desktop/src-tauri && cargo test`（含 `build_kind_agreement` 的 13 条测试与 `fs_atomic` 的 2 条独有测试）全绿。
3. 在 `yi-agent-rs/` 下执行 `cargo fmt --all -- --check` 与 `just ci-fast` 全绿；合并前与合并后 `just ci` 全绿。
4. 全仓 `grep` 确认 `redeemPairCodeViaRpc`、`useHandshakeRecovery`、`useNotificationRouter`、`desktop/src-tauri/build_kind_agreement.rs` 已无残留引用。
