# 第三批重构（卡 4）：桌面主界面编排解耦与超大函数拆分实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `selectThread`（~710 行）拆到 <= 200 行、将 `sendInner`（~405 行）拆到 <= 180 行并补齐纯辅助函数独立单测；按领域引入 `ConnectionContext`、`SelectionLedger`、`ContentCacheLedger` 消除 `App.tsx` / 5 个编排模块 / `MainLayoutModel` 三层手抄依赖大包，同时严守 `sess.pinned` 渲染快照语义且零触碰 `window.rs`。

**Architecture:** 先以纯函数抽取降低两个超大函数的认知与测试复杂度（`threadSelectionHelpers.ts`、`adoptReadItems.ts` 扩展、`composerSendHelpers.ts`），再通过 `appLedgers.ts` 建立按领域切分的稳定账本对象，重构 5 个编排模块的 deps 签名与 `MainLayoutModel` 透传，避免任何单一全局 “ref bag”。

**Spec:** `docs/superpowers/specs/2026-12-29-batch3-desktop-orchestration-decoupling-design.md`

---

### 文件清单

- Create: `desktop/src/lib/threadSelectionHelpers.ts`
- Create: `desktop/src/lib/threadSelectionHelpers.test.ts`
- Create: `desktop/src/lib/composerSendHelpers.ts`
- Create: `desktop/src/lib/composerSendHelpers.test.ts`
- Create: `desktop/src/hooks/appLedgers.ts`
- Modify: `desktop/src/lib/adoptReadItems.ts`（及对应测试）
- Modify: `desktop/src/hooks/useThreadSelection.ts`
- Modify: `desktop/src/hooks/useComposerActions.ts`
- Modify: `desktop/src/hooks/useThreadMutations.ts`
- Modify: `desktop/src/hooks/handshakeRecovery.ts`（按 `batch1-cleanup-desktop` 改名后的实际文件名）
- Modify: `desktop/src/hooks/notificationRouter.ts`（按 `batch1-cleanup-desktop` 改名后的实际文件名）
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`

---

### Task 1: 基线核验与 `selectThread` 纯辅助函数拆分

**Files:**
- Create: `desktop/src/lib/threadSelectionHelpers.ts`
- Create: `desktop/src/lib/threadSelectionHelpers.test.ts`
- Modify: `desktop/src/lib/adoptReadItems.ts`
- Modify: `desktop/src/hooks/useThreadSelection.ts`
- Modify: `desktop/src/App.tsx`（仅 `onSlotAlive` 响应落地收敛）

- [ ] **Step 1: 运行桌面端基线检查**
  ```bash
  cd desktop && npx tsc --noEmit && npm test
  ```
- [ ] **Step 2: 编写 `threadSelectionHelpers.test.ts`（TDD 红灯）**
  - 覆盖 `resolveRemoteSyncPlan` 的全部 5 个决策分支（`drop` / `none` / `full` / `warm` / `readonly_tail`）。
  - 覆盖 `shouldSkipPreResumeSubagentRefresh`、`resolveCachedPagination`、`shouldReusePrefetchedTail`。
  - 覆盖 `createSelectionAttemptGuard` 的 client/store/session/slot/token 过期早退判定。
- [ ] **Step 3: 实现 `desktop/src/lib/threadSelectionHelpers.ts` 并扩展 `adoptReadItems.ts`**
  - 实现上述纯函数与 attempt 守卫工厂。
  - 在 `desktop/src/lib/adoptReadItems.ts` 扩展统一响应落地 helper，涵盖 usage/totals/timings/pagination 的应用逻辑（配单测）。
- [ ] **Step 4: 用新辅助函数重构 `useThreadSelection.ts::selectThread` 与 `App.tsx::onSlotAlive`**
  - 将 `selectThread` 本体压缩至 <= 200 行，清晰呈现本地切换、缓存对账、运行中保护、远端只读尾部、全量 resume 与清理阶段。
  - 严格保留 `store.batch` 边界、`drop` 递归 `selectThread(firstThread)`、7 处早退返回值、token/watchdog 竞态保护与 `finally` 按 token 清理。
  - `silentTopUp`、远端只读快照、桌面运行中快照、`readTailIntoView` 及 `App.tsx::onSlotAlive` 统一改调 `adoptReadItems.ts` helper。
- [ ] **Step 5: 运行 TypeScript 检查与相关测试**
  ```bash
  cd desktop && npx tsc --noEmit && npx vitest run src/lib/threadSelectionHelpers.test.ts src/lib/adoptReadItems.test.ts src/hooks/useThreadSelection.test.tsx src/App.test.tsx
  ```
- [ ] **Step 6: 提交阶段 1**
  ```bash
  git add desktop/src/lib/ desktop/src/hooks/useThreadSelection.ts desktop/src/App.tsx
  git commit -m "refactor(desktop): split selectThread helpers and unify read item adoption"
  ```

---

### Task 2: `sendInner` 纯辅助函数拆分

**Files:**
- Create: `desktop/src/lib/composerSendHelpers.ts`
- Create: `desktop/src/lib/composerSendHelpers.test.ts`
- Modify: `desktop/src/hooks/useComposerActions.ts`

- [ ] **Step 1: 编写 `composerSendHelpers.test.ts`（TDD 红灯）**
  - 覆盖 `reconcileDraftModelAndEffort`（模型存在/缺失/推理强度校正）。
  - 覆盖 `validateSendGates`（离线、连接中、远端 `listSyncedRef`、同步状态、附件与运行中冲突）。
  - 覆盖 `buildSendInputParams`（图片/文档/纯附件/inline links 转 wire 参数）。
  - 覆盖 `selectSendMethod`（带附件绝不切 `turn/interject`）与 `buildContextAnchor`。
  - 覆盖 `createOptimisticSendState` / `rollbackOptimisticSend`（回滚时不覆盖用户后续新输入）。
  - 覆盖 `waitForPendingActivation`（注入假 timer，验证 `PREPARING_NOTICE_DELAY_MS = 400` 与 `SYNC_IDLE_TIMEOUT_MS` 行为）。
- [ ] **Step 2: 实现 `desktop/src/lib/composerSendHelpers.ts`**
- [ ] **Step 3: 重构 `useComposerActions.ts::sendInner`**
  - 将 `sendInner` 本体压缩至 <= 180 行，真实副作用（`newThread`、`turn/start`/`turn/interject`、`ensureRuntimeActive`、`selectThread`）留在 `useComposerActions.ts`。
  - 严格保留：草稿失败恢复草稿与附件、`stale_context` 不自动重发（作废 epoch + 清 warm/inFlight + 回滚 + 强制 `selectThread(..., { forceResume: true })`）、桌面与远端列表同步闸门差异。
- [ ] **Step 4: 运行 TypeScript 检查与相关测试**
  ```bash
  cd desktop && npx tsc --noEmit && npx vitest run src/lib/composerSendHelpers.test.ts src/hooks/useComposerActions.test.tsx src/App.test.tsx
  ```
- [ ] **Step 5: 提交阶段 2**
  ```bash
  git add desktop/src/lib/composerSendHelpers.ts desktop/src/lib/composerSendHelpers.test.ts desktop/src/hooks/useComposerActions.ts
  git commit -m "refactor(desktop): extract pure send helpers from useComposerActions"
  ```

---

### Task 3: 按领域收敛共享账本，消除三层手抄 deps 与 `MainLayoutModel` 冗余透传

**Files:**
- Create: `desktop/src/hooks/appLedgers.ts`
- Modify: `desktop/src/hooks/useThreadSelection.ts`
- Modify: `desktop/src/hooks/useComposerActions.ts`
- Modify: `desktop/src/hooks/useThreadMutations.ts`
- Modify: `desktop/src/hooks/handshakeRecovery.ts`
- Modify: `desktop/src/hooks/notificationRouter.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`

- [ ] **Step 1: 定义 `desktop/src/hooks/appLedgers.ts`**
  - 定义三个职责正交的领域账本类型与构造辅助：
    - `ConnectionContext`（`store`、`clientRef`、`registryRef`、`activeSlotRef`、`subWindow`、`listSyncedRef`、`tr`、`trace` 等稳定引用）
    - `SelectionLedger`（`warm`、`inFlightResume`、`pendingResumes`、`selectionRevision`、`syncWatchdogs`、`toppedUp` + `resetSelectionState`）
    - `ContentCacheLedger`（`getContentStore`、`cacheMetaRef`、`cachedAt`、`persistedFp`、`confirmedHistory`、`evictedTranscripts`、`syncPlanRef`、`residencyRef`、`persistTimers`、`syncMetaIndex`、`flushContent`、`prefillFromCache`、`markThreadRead`、`deleteCachedContent`）
  - 严禁将渲染快照（尤其是 `sess.pinned`）塞进 ref 账本。
- [ ] **Step 2: 改造 5 个编排模块的 deps 签名**
  - `useThreadSelection`、`useComposerActions`、`useThreadMutations`、`handshakeRecovery`、`notificationRouter` 的 deps 改为按需组合 `Pick<ConnectionContext, ...>` / `Pick<SelectionLedger, ...>` / `Pick<ContentCacheLedger, ...>` + 显式渲染快照参数（如 `sess.pinned`）。
  - 消除 `useThreadSelection`“接收 App 传入的 ref 再原样透出回 App”的循环桥接：`SelectionLedger` 在 `App.tsx` 构造一次，直接供连接生命周期、重连重置与 `useThreadSelection` 共享。
  - 更新各 hook 对应测试文件中的 deps 夹具（保留所有业务断言不变）。
- [ ] **Step 3: 收缩 `App.tsx -> MainLayoutModel` 冗余透传**
  - 清理可通过现有 `AppServicesContext` / `WorkspaceActionsContext` 或领域账本透传的冗余叶子字段与 `{ current }` ref 透传，缩减 `App.tsx` 尾部 `layoutModel` 字面量。
  - 不修改 `batch1-cleanup-desktop` 已建立的 `seams` 命名，不把 `MainLayout.tsx` 改造成状态容器。
- [ ] **Step 4: 验证函数行数与 `window.rs` 零触碰**
  - 核查 `selectThread` <= 200 行、`sendInner` <= 180 行。
  - 核查 `git status --short desktop/src-tauri/` 为空（零 Rust 改动）。
- [ ] **Step 5: 提交阶段 3**
  ```bash
  git add desktop/src/
  git commit -m "refactor(desktop): introduce domain ledgers to decouple App and orchestration hooks"
  ```

---

### Task 4: 桌面端全量验证

- [ ] **Step 1: 运行 TypeScript、全量测试与生产构建**
  ```bash
  cd desktop && npx tsc --noEmit && npm test && npm run build
  ```
- [ ] **Step 2: 确认未引入 UI 行为或 CSS 变更，未修改任何 Rust 文件**
  ```bash
  git diff --stat main...HEAD
  ```
