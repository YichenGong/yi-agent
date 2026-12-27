# 高频 RPC 响应强类型化与 `desktop/src/App.tsx` 瘦身 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 5 组高频 RPC 响应迁入 `yi-agent-app-server/src/protocol_responses.rs` 并接入 `ts-rs` 自动生成至 `desktop/src/lib/generated/`、替换前端手写镜像类型；同时从 `desktop/src/App.tsx` 抽离 3 个高内聚 hook（`useContentCache`、`useDraftThreadLifecycle`、`useInThreadSearch`）并补齐独立单测。

**Architecture:** 后端先以“线格式等价单元测试”锁定每一组新增响应结构体的 JSON 形状，再跑 `just bindings-check` 生成 TS 绑定并逐处替换前端手写类型；前端再以一 hook 一提交、每步跑 `App.test.tsx`（460 用例）的节奏完成 `App.tsx` 瘦身，完全避开高回归风险的连接生命周期 effect。

**Tech Stack:** Rust (`yi-agent-app-server`, `ts-rs`, `serde_json`), TypeScript / React / Vitest (`desktop/`), `just bindings-check`, `just ci-fast` / `just ci`.

**Global Constraints:**
- 严禁在 `main` 分支直接修改，所有改动必须在独立 git worktree 中执行。
- 零线格式破坏：所有 JSON 字段名、可空性与 `skip_serializing_if` 必须与原 `json!` 完全等价。
- 严禁手改 `desktop/src/lib/generated/` 下文件，必须由 `just bindings-check` 生成。

**Spec:** `docs/superpowers/specs/2026-12-28-rpc-typed-responses-and-app-slimming-design.md`

---

### Task 1: 强类型化 `thread/readItems`、`thread/readItem`、`thread/list`、`thread/subscribe` 响应

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`（L137-169, L213, L400, L544）
- Modify: `desktop/src/lib/protocol.ts`（L28-93, L169-174）
- Modify: `desktop/src/lib/remoteHistory.ts`（L37-65）
- Generated: `desktop/src/lib/generated/*.ts`

**Interfaces:**
- Produces: `WireTurnTiming`, `ThreadReadItemsResult`, `ThreadReadItemResult`, `ThreadListResult`, `ThreadSubscribeResult`。

- [ ] **Step 1: Write wire-equivalence tests in `protocol_responses.rs`**

在 `protocol_responses.rs` 的 `mod tests` 中为 `WireTurnTiming`、`ThreadReadItemsResult`（含 `anchorMissing`/`subagentTotals`/`turnTimings` 为 `None` 时省略、为 `Some` 时精确键名）、`ThreadReadItemResult`、`ThreadListResult`、`ThreadSubscribeResult` 编写序列化断言测试。

- [ ] **Step 2: Define structs with `#[derive(Serialize, TS)]` and migrate handlers in `rpc/thread/content/mod.rs`**

在 `protocol_responses.rs` 添加 5 个带 `#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]` 的结构体（数值字段标 `#[ts(type = "number")]`）。
在 `rpc/thread/content/mod.rs` 中将 `read_items_result`（L137-169）、`thread/list`（L213）、`thread/subscribe`（L400）、`thread/readItem`（L544）改为构造强类型结构体后 `serde_json::to_value(...)`。

- [ ] **Step 3: Regenerate TS bindings and replace hand-written frontend types**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server export_bindings
```
在 `desktop/src/lib/protocol.ts` 中 re-export 生成的 `WireTurnTiming`、`ThreadReadItemsResult`、`ThreadReadItemResult`、`ThreadListResult`、`ThreadSubscribeResult`，删去第 169-174 行手写 `WireTurnTiming`。
在 `desktop/src/lib/remoteHistory.ts` 中将手写 `ReadItemsResponse` 改为基于 `ThreadReadItemsResult` 的类型别名。

- [ ] **Step 4: Verify backend bindings & frontend tsc/tests, then commit**

Run:
```bash
cd yi-agent-rs && just bindings-check && just test-crate yi-agent-app-server
cd ../desktop && npx tsc --noEmit && npx vitest run src/lib/remoteHistory.test.ts src/lib/protocol.test.ts
```
Expected: ALL PASS.

```bash
git add yi-agent-rs/crates/yi-agent-app-server/ desktop/src/lib/generated/ desktop/src/lib/protocol.ts desktop/src/lib/remoteHistory.ts
git commit -m "refactor(protocol): strongly type thread content RPC responses via ts-rs"
```

---

### Task 2: 强类型化 `thread/start`、`thread/resume`、`turn/start`、`model/list`、`kanban/board`、`kanban/installed`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`（L281-292）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`（L589-605）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`（L226-230）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs`（L35-46）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`（L30-34, L356-454）
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/lib/models.ts`（L16-174）
- Modify: `desktop/src/hooks/useKanbanBoard.ts`（L35-41）
- Modify: `desktop/src/hooks/useThreadMutations.ts`（L248）
- Modify: `desktop/src/hooks/useThreadSelection.ts`（L790, L1062）
- Generated: `desktop/src/lib/generated/*.ts`

**Interfaces:**
- Produces: `ThreadStartResult`, `ThreadResumeResult`, `TurnStartResult`, `ModelListResult`（及对应模型子视图类型）, `KanbanInstalledResult`, `KanbanBoardResult`。

- [ ] **Step 1: Add wire-equivalence tests and typed response structs in `protocol_responses.rs`**

在 `protocol_responses.rs` 为以下 6 个响应结构体添加定义与线格式序列化断言：
- `ThreadStartResult` / `ThreadResumeResult`（完全对齐 `lifecycle/mod.rs:281-292` 与 `resume.rs:589-605` 字段）
- `TurnStartResult`（完全对齐 `rpc/turn.rs:226-230`）
- `ModelListResult`（对齐 `rpc/model/ops.rs:35-46` 与 `desktop/src/lib/models.ts:16-174`）
- `KanbanInstalledResult` / `KanbanBoardResult`（`#[serde(tag = "state")]`，对齐 `rpc/kanban/mod.rs:30-34, 381-454` 与 `ops::unavailable_payload`）

- [ ] **Step 2: Migrate all 6 RPC handlers from `json!` to typed structs**

逐一替换 `lifecycle/mod.rs`、`resume.rs`、`rpc/turn.rs`、`rpc/model/ops.rs`、`rpc/kanban/mod.rs` 中的手写 `json!`。

- [ ] **Step 3: Regenerate TS bindings and replace hand-written frontend types**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server export_bindings
```
更新前端消费方：
- `desktop/src/lib/protocol.ts` re-export 新增生成类型；
- `desktop/src/lib/models.ts` 从 `./generated/` 导入并 re-export `ModelListResult` 及子视图类型，删除重复手写定义；
- `desktop/src/hooks/useKanbanBoard.ts` 使用生成的 `KanbanBoardResult` 替代手写 `KanbanBoardPayload`；
- `desktop/src/hooks/useThreadMutations.ts`、`useThreadSelection.ts` 消费 `ThreadStartResult` / `ThreadResumeResult`。

- [ ] **Step 4: Verify bindings, backend tests, frontend typecheck & tests, then commit**

Run:
```bash
cd yi-agent-rs && just bindings-check && just test-crate yi-agent-app-server
cd ../desktop && npx tsc --noEmit && npx vitest run src/lib/models.test.ts src/hooks/useKanbanBoard.test.tsx src/hooks/useThreadSelection.test.tsx src/hooks/useThreadMutations.test.tsx
```
Expected: ALL PASS.

```bash
git add yi-agent-rs/crates/yi-agent-app-server/ desktop/src/lib/ desktop/src/hooks/
git commit -m "refactor(protocol): strongly type thread lifecycle, model/list, and kanban RPC responses"
```

---

### Task 3: 从 `App.tsx` 抽离 `useContentCache` Hook（L715-1008）

**Files:**
- Create: `desktop/src/hooks/useContentCache.ts`
- Create: `desktop/src/hooks/useContentCache.test.tsx`
- Modify: `desktop/src/App.tsx`（L715-1008）

**Interfaces:**
- Produces: `useContentCache(deps)` 返回 `{ contentStoreRef, getContentStore, canCacheContent, cacheLocal, persistTimers, cachedAt, initialContentMeta, cacheMetaRef, syncMetaIndex, confirmedHistory, evictedTranscripts, persistedFp, syncPlanRef, prefillFromCache, buildResumeHints, markThreadRead, schedulePersist, flushContent, deleteCachedContent }`。

- [ ] **Step 1: Write unit tests in `desktop/src/hooks/useContentCache.test.tsx`**

编写独立 hook 测试覆盖：
1. `prefillFromCache` 从缓存填充正文并记录 `cachedAt` 与 `persistedFp`；
2. `schedulePersist` 按指纹去重并在去抖后落盘；
3. `flushContent` 立即刷盘并清理 timer；
4. `deleteCachedContent` 删除缓存并同步 meta index；
5. `buildResumeHints` 按缓存状态生成正确的 resume hints。

- [ ] **Step 2: Run new hook test to verify it fails**

Run (in `desktop/`):
```bash
npx vitest run src/hooks/useContentCache.test.tsx
```
Expected: FAIL（`useContentCache.ts` 尚未创建）。

- [ ] **Step 3: Implement `useContentCache.ts` and wire into `App.tsx`**

将 `App.tsx:715-1008` 完整迁入 `desktop/src/hooks/useContentCache.ts`（显式传入依赖 refs/callbacks，保持所有 `useCallback` 稳定引用），并在 `App.tsx` 中替换为单次 `useContentCache(...)` 调用。

- [ ] **Step 4: Run hook test + full `App.test.tsx` and commit**

Run (in `desktop/`):
```bash
npx tsc --noEmit
npx vitest run src/hooks/useContentCache.test.tsx src/App.test.tsx
```
Expected: ALL PASS（460 条 `App.test.tsx` 用例全绿）。

```bash
git add desktop/src/hooks/useContentCache.ts desktop/src/hooks/useContentCache.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): extract useContentCache hook from App.tsx"
```

---

### Task 4: 从 `App.tsx` 抽离 `useDraftThreadLifecycle` Hook（L1797-1926）

**Files:**
- Create: `desktop/src/hooks/useDraftThreadLifecycle.ts`
- Create: `desktop/src/hooks/useDraftThreadLifecycle.test.tsx`
- Modify: `desktop/src/App.tsx`（原 L1797-1926）

**Interfaces:**
- Produces: `useDraftThreadLifecycle(deps)` 返回 `{ clearDraftState, enterDraftThread, dismissDraftError, updateDraft, changeDraftWorkspace, changeDraftMode, changeDraftModel, changeDraftEffort, browseDraftWorkspace, selectDraftWorkspace, persistNewThreadDefaults, setKanbanProjectSafe }`。

- [ ] **Step 1: Write unit tests in `desktop/src/hooks/useDraftThreadLifecycle.test.tsx`**

覆盖：进入草稿态初始化默认 workspace/mode/model/effort、字段更新触发 `persistNewThreadDefaults`、`dismissDraftError` 清空错误、`clearDraftState` 重置草稿状态、`setKanbanProjectSafe` 边界处理。

- [ ] **Step 2: Run new test to verify it fails**

Run (in `desktop/`):
```bash
npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx
```
Expected: FAIL。

- [ ] **Step 3: Implement `useDraftThreadLifecycle.ts` and wire into `App.tsx`**

迁移原 L1797-1926 至 `desktop/src/hooks/useDraftThreadLifecycle.ts` 并在 `App.tsx` 接线。

- [ ] **Step 4: Run hook test + `App.test.tsx` and commit**

Run (in `desktop/`):
```bash
npx tsc --noEmit
npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx src/App.test.tsx
```
Expected: ALL PASS.

```bash
git add desktop/src/hooks/useDraftThreadLifecycle.ts desktop/src/hooks/useDraftThreadLifecycle.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): extract useDraftThreadLifecycle hook from App.tsx"
```

---

### Task 5: 从 `App.tsx` 抽离 `useInThreadSearch` Hook（L1928-2025）并完成全量门禁验证

**Files:**
- Create: `desktop/src/hooks/useInThreadSearch.ts`
- Create: `desktop/src/hooks/useInThreadSearch.test.tsx`
- Modify: `desktop/src/App.tsx`（原 L1928-2025）

**Interfaces:**
- Produces: `useInThreadSearch(deps)` 返回 `{ searchOpen, setSearchOpen, searchInput, setSearchInput, searchQuery, transcriptRef, captureTranscriptRef, searchBook, transcriptWindowRef, search, closeSearch }`。

- [ ] **Step 1: Write unit tests in `desktop/src/hooks/useInThreadSearch.test.tsx`**

覆盖：打开/关闭搜索栏、输入防抖更新 `searchQuery`、`Cmd/Ctrl+F` 触发打开（且受 `canSearch` 门控）、`Escape` 关闭并清空状态。

- [ ] **Step 2: Run new test to verify it fails**

Run (in `desktop/`):
```bash
npx vitest run src/hooks/useInThreadSearch.test.tsx
```
Expected: FAIL。

- [ ] **Step 3: Implement `useInThreadSearch.ts` and wire into `App.tsx`**

迁移原 L1928-2025 至 `desktop/src/hooks/useInThreadSearch.ts` 并在 `App.tsx` 接线。

- [ ] **Step 4: Run full frontend & backend verification and commit**

Run:
```bash
cd desktop && npx tsc --noEmit && npm test && npm run build
cd ../yi-agent-rs && cargo fmt --all && just ci-fast
```
Expected: ALL PASS（且 `desktop/src/App.tsx` 行数较基线 3,560 行净减少 450+ 行）。

```bash
git add desktop/src/hooks/useInThreadSearch.ts desktop/src/hooks/useInThreadSearch.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): extract useInThreadSearch hook from App.tsx"
```

合并回 `main` 前在 worktree 内运行最终完整门禁：
```bash
cd yi-agent-rs && just ci
cd ../desktop && npx tsc --noEmit && npm test && npm run build
```
Expected: ALL PASS.
