# 第一批 Overdesign 清理（Desktop 前端与 Tauri 壳：W5 / W6 / W7 / W10）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 清理 Desktop 前端与 Tauri 壳的 4 项 Overdesign 冗余：W5（`fs_atomic.rs` 复用 `yi-agent-paths`）、W6（收敛 `useAppRpcSeams` 9 个同值别名并拆除 `SettingsDialog` 双轨接缝）、W7（删除死配对函数、统一重复类型、`build_kind_agreement.rs` 迁入 `tests/support/`）、W10（2 个伪 Hook 去 `use` 前缀重命名）。

**Architecture:** 纯内部重构与死代码清理，不改变 UI 视觉、RPC 协议或 Tauri IPC 契约。保留 5 个带独立语义的 seam（`flagsCall`、`runtimeSettingsSubscribe`、`kanbanSettingsCall`、`loadFullToolItem`、`hostInvoke`）和 `src-tauri/src/fs_atomic.rs` 独有的锁与原子写封装。

**Tech Stack:** TypeScript / React / Vitest (`desktop/`), Rust / Tauri (`desktop/src-tauri/`), `just`.

---

### Task 1: W5 — `desktop/src-tauri/src/fs_atomic.rs` 复用 `yi-agent-paths`

**Files:**
- Modify: `desktop/src-tauri/src/fs_atomic.rs`
- Modify: `docs/project-management/yi-agent-paths.md`
- Modify: `docs/project-management/desktop.md`

- [ ] **Step 1: 删除重复的 `replace_file_atomic` 及 4 条重复单测**
  - 编辑 `desktop/src-tauri/src/fs_atomic.rs`：
    - 删除本地 `replace_file_atomic`、`BACKOFF_MS`、`is_retryable_rename_error` 以及仅服务于它的 `#[cfg(windows)]` `thread`/`Duration` 导入。
    - 将 `write_file_atomic` 中对本地 `replace_file_atomic(&tmp, path)` 的调用改为 `yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, path)`。
    - 保留 `ExclusiveLock`、`acquire_exclusive_lock`、`unique_temp_path`、`write_file_atomic`。
    - 删除 4 条重复单测（`replace_file_atomic_replaces_existing_destination_and_removes_tmp`、`replace_file_atomic_missing_tmp_returns_not_found`、`is_retryable_rename_error_matches_kinds_and_win32_codes`、`lock_violation_33_is_retryable`），保留 2 条独有单测及 `check_no_temp_files` helper，清理未用导入。

- [ ] **Step 2: 同步项目管理文档描述**
  - 更新 `docs/project-management/yi-agent-paths.md`（约第 67 行）与 `docs/project-management/desktop.md`（约第 860 行），反映 desktop 已直接复用 `yi_agent_paths::fs_atomic::replace_file_atomic`。

- [ ] **Step 3: 运行 Tauri 壳单测验证**
  - Run: `cd desktop/src-tauri && cargo test fs_atomic`
  - Expected: 2 条独有单测通过，无未用导入告警。

- [ ] **Step 4: 提交 Task 1**
  - Run: `git add desktop/src-tauri/src/fs_atomic.rs docs/project-management/yi-agent-paths.md docs/project-management/desktop.md && git commit -m "chore(desktop): deduplicate replace_file_atomic via yi-agent-paths"`

---

### Task 2: W7 — 清理前端死代码/重复类型并迁移 `build_kind_agreement.rs`

**Files:**
- Modify: `desktop/src/pairing.ts`
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/lib/delegationStatus.ts`
- Modify: `desktop/src/lib/remoteConfig.ts`
- Modify: `desktop/src/lib/liveStageGuide.ts`
- Modify: `desktop/src/lib/kanbanGuide.ts`
- Move: `desktop/src-tauri/build_kind_agreement.rs` -> `desktop/src-tauri/tests/support/build_kind_agreement.rs`
- Modify: `desktop/src-tauri/tests/build_kind_agreement.rs`
- Modify: `docs/project-management/ci-cd.md`
- Modify: `docs/project-management/desktop.md`

- [ ] **Step 1: 删除 `redeemPairCodeViaRpc`**
  - 在 `desktop/src/pairing.ts` 删除 `redeemPairCodeViaRpc` 函数定义及其专属注释（保留 `redeemPairCode` 与 `redeemPairCodeViaRelay`）。

- [ ] **Step 2: 统一 `DelegationFailurePayload`**
  - 在 `desktop/src/lib/protocol.ts` 的 generated re-export 区新增 `export type { DelegationFailurePayload } from "./generated/DelegationFailurePayload";`。
  - 在 `desktop/src/lib/delegationStatus.ts` 删除手写 `interface DelegationFailurePayload`，改为 `import type { DelegationFailurePayload } from "./protocol";`。

- [ ] **Step 3: 统一 3 处 `StorageLike`**
  - 在 `desktop/src/lib/remoteConfig.ts` 定义 `export interface ReadWriteStorage { getItem(key: string): string | null; setItem(key: string, value: string): void; }`，并让 `export interface StorageLike extends ReadWriteStorage { removeItem(key: string): void; }`。
  - 在 `desktop/src/lib/liveStageGuide.ts` 与 `desktop/src/lib/kanbanGuide.ts` 删除本地重复的 `StorageLike`，改为使用 `import type { ReadWriteStorage } from "./remoteConfig"`（同步更新对应测试中的类型导入如有需要）。

- [ ] **Step 4: 迁移 `build_kind_agreement.rs` 到 `tests/support/`**
  - 使用 `git mv desktop/src-tauri/build_kind_agreement.rs desktop/src-tauri/tests/support/build_kind_agreement.rs`。
  - 更新 `desktop/src-tauri/tests/build_kind_agreement.rs` 中的 `#[path = "support/build_kind_agreement.rs"]` 及注释。
  - 同步更新 `docs/project-management/ci-cd.md` 与 `docs/project-management/desktop.md` 中的路径引用。

- [ ] **Step 5: 验证前端与 Tauri 测试**
  - Run: `cd desktop && npx tsc --noEmit && npm test -- pairing delegationStatus liveStageGuide kanbanGuide remoteConfig`
  - Run: `cd desktop/src-tauri && cargo test --test build_kind_agreement`
  - Expected: 前端类型检查与单测全绿；`build_kind_agreement` 13 条测试（8 内置 + 5 集成）全部运行通过。

- [ ] **Step 6: 提交 Task 2**
  - Run: `git add -A && git commit -m "chore(desktop): prune dead pairing helper, dedupe types, relocate build_kind_agreement"`

---

### Task 3: W10 — 重命名 2 个伪 Hook 文件

**Files:**
- Move: `desktop/src/hooks/useHandshakeRecovery.ts` -> `desktop/src/hooks/handshakeRecovery.ts`
- Move: `desktop/src/hooks/useHandshakeRecovery.test.ts` -> `desktop/src/hooks/handshakeRecovery.test.ts`
- Move: `desktop/src/hooks/useNotificationRouter.ts` -> `desktop/src/hooks/notificationRouter.ts`
- Move: `desktop/src/hooks/useNotificationRouter.test.ts` -> `desktop/src/hooks/notificationRouter.test.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/hooks/useThreadSelection.ts`
- Modify: `desktop/src/hooks/useSessionState.ts`
- Modify: `desktop/src/hooks/connectionLifecycle.ts`
- Modify: `desktop/src/lib/previewBus.ts`
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/lib/repairCopy.ts`

- [ ] **Step 1: 重命名 4 个文件**
  - Run:
    ```bash
    git mv desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/handshakeRecovery.ts
    git mv desktop/src/hooks/useHandshakeRecovery.test.ts desktop/src/hooks/handshakeRecovery.test.ts
    git mv desktop/src/hooks/useNotificationRouter.ts desktop/src/hooks/notificationRouter.ts
    git mv desktop/src/hooks/useNotificationRouter.test.ts desktop/src/hooks/notificationRouter.test.ts
    ```

- [ ] **Step 2: 同步全部 import 与注释引用**
  - 更新 `App.tsx`、`useThreadSelection.ts`、`handshakeRecovery.test.ts`、`notificationRouter.test.ts` 的导入路径。
  - 更新 `App.tsx`、`useSessionState.ts`、`handshakeRecovery.ts`、`connectionLifecycle.ts`、`previewBus.ts`、`protocol.ts`、`repairCopy.ts` 中提及旧文件名的注释。

- [ ] **Step 3: 确认无旧名残留并跑相关测试**
  - Run: `git grep -n -E 'useHandshakeRecovery|useNotificationRouter' desktop/src/`
  - Run: `cd desktop && npx tsc --noEmit && npm test -- handshakeRecovery notificationRouter connectionLifecycle`
  - Expected: grep 无命中，类型检查与测试全绿。

- [ ] **Step 4: 提交 Task 3**
  - Run: `git add -A && git commit -m "chore(desktop): drop misleading use-prefix on non-hook factories"`

---

### Task 4: W6 — 收敛 `useAppRpcSeams` 9 个别名并拆除 `SettingsDialog` 双轨接缝

**Files:**
- Modify: `desktop/src/hooks/useAppServices.ts`
- Modify: `desktop/src/contexts/AppServicesContext.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/components/KanbanGuideModal.tsx`
- Modify: `desktop/src/hooks/useComposerActions.ts`
- Modify: `desktop/src/hooks/useDynamicIsland.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/contexts/AppServicesContext.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/components/KanbanGuideModal.test.tsx`
- Modify: `desktop/src/hooks/useComposerActions.test.tsx`
- Modify: `desktop/src/hooks/useDynamicIsland.test.tsx`

- [ ] **Step 1: 收敛 `useAppServices.ts` 与 `AppServicesContext.tsx`**
  - `AppRpcSeams` 收敛为 `{ rpcCall: RpcCall; kanbanSettingsCall: KanbanSettingsCall; loadFullToolItem: ... }`。
  - `AppServices` 将 8 个同值 RPC 别名收敛为单一 `rpcCall: RpcCall`，保留 `hostInvoke`、`runtimeSettingsSubscribe`、`kanbanSettingsCall`、`flagsCall`、`loadFullToolItem` 及其他非 RPC 字段。

- [ ] **Step 2: 拆除 `SettingsDialog.tsx` 双轨 seam props**
  - 移除 `SettingsDialogProps` 中所有可选 RPC/服务 seam props（`remoteCall?`、`hostInvoke?`、`modelCall?`、`skillsCall?`、`mcpCall?`、`websearchCall?`、`runtimeSettingsCall?`、`runtimeSettingsSubscribe?`、`kanbanSettingsCall?`、`flagsCall?`）。
  - 移除 `props ?? services.xxx` 回退逻辑，统一从 `useAppServices()` 消费 `rpcCall` 与 5 个独立 seam 并透传给各子面板。

- [ ] **Step 3: 更新 `MainLayout.tsx`、`App.tsx` 及消费组件/Hook**
  - `MainLayoutModel.seams` 收敛为 `{ rpcCall, loadFullToolItem }`，组件内全部改用 `seams.rpcCall`。
  - `KanbanGuideModal`、`useComposerActions`、`useDynamicIsland` 统一接收 `rpcCall`。
  - `App.tsx` 解构 `{ rpcCall, kanbanSettingsCall, loadFullToolItem }` 并更新 `appServices`、本机设置写入回调及各 Hook/`MainLayout` 传参。

- [ ] **Step 4: 更新全部 5 个受影响测试文件**
  - 更新 `AppServicesContext.test.tsx` 的 `makeServices`。
  - 更新 `SettingsDialog.test.tsx`：全量改用 `AppServicesProvider` 注入 `rpcCall` 与独立 seam（使用 `as RpcCall` 或统一 mock helper 避免泛型 TS2322）；移除“显式 prop 优先于 Context”的旧双轨测试。
  - 更新 `KanbanGuideModal.test.tsx`、`useComposerActions.test.tsx`、`useDynamicIsland.test.tsx`。

- [ ] **Step 5: 全量前端类型检查与单测验证**
  - Run: `cd desktop && npx tsc --noEmit && npm test`
  - Expected: `tsc` 零错误，Vitest 全部测试通过。

- [ ] **Step 6: 提交 Task 4**
  - Run: `git add -A && git commit -m "refactor(desktop): collapse 9 rpc seam aliases and remove SettingsDialog dual props"`

---

### Task 5: 整仓格式化与 CI 门禁验证

- [ ] **Step 1: 运行 Tauri 全量单测与 Rust/CI 门禁**
  - Run: `cd desktop/src-tauri && cargo test`
  - Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast && just ci`
  - Expected: 全部通过，工作区干净。
