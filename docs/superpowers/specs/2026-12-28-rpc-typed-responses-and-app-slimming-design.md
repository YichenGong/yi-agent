# 高频 RPC 响应强类型化与 `desktop/src/App.tsx` 瘦身设计

- 日期：2026-12-28
- 范围：`yi-agent-app-server`（`protocol_responses.rs` + 5 组高频 RPC handler）与 `desktop/`（`src/lib/generated/`、`src/lib/protocol.ts`、`src/lib/models.ts`、`src/lib/remoteHistory.ts`、`src/hooks/useKanbanBoard.ts`、`src/App.tsx` 及新增 3 个高内聚 hook）
- 前置边界：零线格式破坏（所有 JSON 字段名、可空性与省略规则与现有实现 100% 等价）；不重写 `App.tsx` 连接生命周期 effect（2410-2759 行，回归面过高，留待独立评估）；不修改全仓所有 131 处 `json!`，聚焦前后端双维护最痛的 5 组高频 RPC。

---

## 1. 背景与目标

当前前后端协议边界与桌面端主组件存在两类持续产生维护摩擦的问题：

1. **后端 `ts-rs` 绑定只覆盖薄层，高频 RPC 响应仍用 `json!` 手拼、前端手写镜像类型**：
   - `desktop/src/lib/generated/` 已有 71 个生成的 TS 类型文件与 `just bindings-check` 门禁，但 `yi-agent-app-server/src/rpc/` 生产代码里仍有 131 处手写 `json!`，导致高频主路径响应在前端仍被迫手写类型：
     - `thread/readItems` → 前端手写 `ReadItemsResponse`（`desktop/src/lib/remoteHistory.ts:37-65`）与 `WireTurnTiming`（`desktop/src/lib/protocol.ts:169-174`）
     - `thread/start` / `thread/resume` / `turn/start` / `thread/list` / `thread/readItem` → 后端全手写 `json!`
     - `model/list` → 前端手写 `ModelList`、`ModelEntryView`、`ModelLimits`、`ChannelCapability`、`ReasoningCapabilities`、`EffectiveModel`（`desktop/src/lib/models.ts:16-174`）
     - `kanban/board` / `kanban/installed` → 前端手写 `KanbanBoardPayload`（`desktop/src/hooks/useKanbanBoard.ts:35-41`）
2. **`desktop/src/App.tsx` 仍是 3,560 行高频热点（最近 300 非 merge 提交修改 15 次，全仓第一）**：
   - 尽管已抽离 `useComposerActions`、`useThreadSelection`、`useThreadMutations`、`useHandshakeRecovery` 等 hook，组件内仍残留 34 个 `useState`、60 个 `useRef`、21 个 `useEffect`、23 个 `useCallback`，其中 3 个职责区块边界清晰、高内聚、低回归风险，最适合本轮继续抽离（预计净削减 500+ 行）。

**目标**：
- 将 5 组高频 RPC 的响应体迁入 `protocol_responses.rs` 并接入 `#[derive(TS)]` 自动生成到 `desktop/src/lib/generated/`，替换前端对应手写类型，通过 `just bindings-check` 与 JSON 线格式等价测试保证零破坏；
- 从 `desktop/src/App.tsx` 抽离 3 个高内聚 hook（`useContentCache`、`useDraftThreadLifecycle`、`useInThreadSearch`），各自配备独立单元测试，并保证 `App.test.tsx`（460 用例）全绿。

---

## 2. 分项设计

### 2.1 后端 5 组高频 RPC 响应强类型化与 `ts-rs` 同步

**位置**：`yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`（沿用文件头约定：`#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]`、数值字段显式 `#[ts(type = "number")]`）。

#### 组 1：`thread/readItems`、`thread/readItem`、`thread/list`、`thread/subscribe`
- 新增导出类型：
  - `WireTurnTiming`（对齐 `protocol.ts:169-174` 与 `rpc/thread/content/mod.rs:164-167`）
  - `ThreadReadItemsResult`（字段：`items: Vec<Item>`、`usage: Option<WireUsage>`、`totals: Option<WireTotals>`、`has_older: bool` (`rename = "hasOlder"`)、`oldest_item_id: Option<String>` (`rename = "oldestItemId"`)、`total_count: usize` (`rename = "totalCount"`, `#[ts(type = "number")]`)、`anchor_missing: Option<bool>` (`rename = "anchorMissing"`, `skip_serializing_if = "Option::is_none"`)、`subagent_totals: Option<WireSubagentTotals>` (`rename = "subagentTotals"`, `skip_serializing_if = "Option::is_none"`)、`turn_timings: Option<Vec<WireTurnTiming>>` (`rename = "turnTimings"`, `skip_serializing_if = "Option::is_none"`)）
  - `ThreadReadItemResult { item: Item }`
  - `ThreadListResult { threads: Vec<ThreadSummary> }`
  - `ThreadSubscribeResult { subscribed: Vec<String> }`
- Handler 迁移：`rpc/thread/content/mod.rs` 的 `read_items_result`（137-169）、`thread/list`（213）、`thread/subscribe`（400）、`thread/readItem`（544）全部构造强类型结构体并 `serde_json::to_value(...)`。
- 前端替换：
  - `desktop/src/lib/protocol.ts` 改为直接 re-export 生成的 `WireTurnTiming`、`ThreadReadItemsResult` 等，删去手写 `WireTurnTiming`；
  - `desktop/src/lib/remoteHistory.ts` 将手写 `ReadItemsResponse` 改为 `export type ReadItemsResponse = ThreadReadItemsResult`（或直接引用生成类型），保持字段兼容。

#### 组 2：`thread/start`、`thread/resume`、`turn/start`
- 新增导出类型：
  - `ThreadSessionResult`（或拆 `ThreadStartResult` 与 `ThreadResumeResult`）：
    - `ThreadStartResult`：`thread_id`, `cwd`, `model`, `model_ref`, `permission_mode`, `reasoning_effort`, `preserve_thinking`
    - `ThreadResumeResult`：包含上述字段 + `#[serde(rename = "turnTimings", skip_serializing_if = "Option::is_none")] turn_timings: Option<Vec<WireTurnTiming>>`
  - `TurnStartResult`：`turn_id: String`, `#[serde(skip_serializing_if = "Option::is_none")] interjection_id: Option<u64>`（按 `rpc/turn.rs:226-230` 精确字段类型对齐）
- Handler 迁移：`rpc/thread/lifecycle/mod.rs:281-292`、`rpc/thread/lifecycle/resume.rs:589-605`、`rpc/turn.rs:226-230`。
- 前端替换：`useThreadMutations.ts:248`、`useThreadSelection.ts:790, 1062` 消费生成类型。

#### 组 3：`model/list`
- 新增导出类型（精确对齐 `rpc/model/ops.rs:35-46` 与 `desktop/src/lib/models.ts:16-174` 的真实 JSON 形状）：
  - `ModelListResult`（`models`, `default_model`, `subagent_model`, `subagent_role_models`, `effective`）及其子类型（`ModelEntryView`, `ModelLimits`, `ChannelCapability`, `ReasoningCapabilities`, `EffectiveModel` 等，直接复用/包装后端已有视图结构体并派生 `TS`）。
- Handler 迁移：`rpc/model/ops.rs:35-46` 返回强类型 `ModelListResult`。
- 前端替换：`desktop/src/lib/models.ts` 从 `./generated/` 导入并 re-export 生成类型，移除手写重复定义（保留前端独有的纯辅助函数）。

#### 组 4：`kanban/board`、`kanban/installed`
- 新增导出类型：
  - `KanbanInstalledResult { installed: bool }`
  - `KanbanBoardResult`（`#[serde(tag = "state")]`）：
    - `#[serde(rename = "ok")] Ok { board: serde_json::Value }`（保留 `board: unknown` 等价形状，避免把 `kanban-core` 内部大结构强绑进 `app-server`）
    - `#[serde(rename = "unavailable")] Unavailable { #[serde(skip_serializing_if = "Option::is_none")] reason: Option<String>, detail: String }`（精确核对 `rpc/kanban/ops.rs::unavailable_payload` 的全部字段）
- Handler 迁移：`rpc/kanban/mod.rs:30-34`、`rpc/kanban/mod.rs:356-454`。
- 前端替换：`desktop/src/hooks/useKanbanBoard.ts:35-41` 直接基于生成的 `KanbanBoardResult` 定义或消费，消除手写 `KanbanBoardPayload`。

#### 线格式等价性护栏
- 在 `protocol_responses.rs` 单元测试中，为每一组新增类型编写序列化快照断言，验证字段名（camelCase / snake_case）、`Option::None` 省略行为与原 `json!` 逐字节一致。
- 运行 `just bindings-check` 生成全部新 `.ts` 文件并确认无漂移。

---

### 2.2 `desktop/src/App.tsx` 抽离 3 个高内聚 Hook

所有新 hook 放于 `desktop/src/hooks/`，遵循既有 `useSessionState` / `useSettingsState` / `useAppShortcuts` 的显式依赖注入风格（纯参数传入 refs/callbacks，无隐式全局状态）。

#### Hook 1：`desktop/src/hooks/useContentCache.ts`（抽离 `App.tsx:715-1008`，~294 行）
- **职责**：正文内容本地缓存读写、元数据索引同步、去抖落盘、flush、删除与 resume hints 构建。
- **迁入状态与方法**：
  - refs / helpers：`contentStoreRef`, `getContentStore`, `canCacheContent`, `cacheLocal`, `persistTimers`, `cachedAt`, `initialContentMeta`, `cacheMetaRef`, `syncMetaIndex`, `confirmedHistory`, `evictedTranscripts`, `persistedFp`, `syncPlanRef`
  - 操作函数：`prefillFromCache`, `buildResumeHints`, `markThreadRead`, `schedulePersist`, `flushContent`, `deleteCachedContent`
- **单元测试**：`desktop/src/hooks/useContentCache.test.tsx`（覆盖 prefill、fingerprint 去重、debounce persist、flush、delete、buildResumeHints）。

#### Hook 2：`desktop/src/hooks/useDraftThreadLifecycle.ts`（抽离 `App.tsx:1797-1926`，~130 行）
- **职责**：新建会话草稿进入/清空、草稿字段修改（workspace/mode/model/effort）、目录浏览选择、默认新建参数持久化与看板项目安全切换。
- **迁入方法**：
  - `clearDraftState`, `enterDraftThread`, `dismissDraftError`, `updateDraft`, `changeDraftWorkspace`, `changeDraftMode`, `changeDraftModel`, `changeDraftEffort`, `browseDraftWorkspace`, `selectDraftWorkspace`, `persistNewThreadDefaults`, `setKanbanProjectSafe`
- **单元测试**：`desktop/src/hooks/useDraftThreadLifecycle.test.tsx`（覆盖草稿初始化、字段变更、错误关闭、清空状态）。

#### Hook 3：`desktop/src/hooks/useInThreadSearch.ts`（抽离 `App.tsx:1928-2025`，~98 行）
- **职责**：会话内搜索栏开关、输入防抖、`useTranscriptSearch` 接线、rAF 滚动定位、`Cmd/Ctrl+F` 与 `Escape` 快捷键编排。
- **迁入状态与方法**：
  - `searchOpen`, `setSearchOpen`, `searchInput`, `setSearchInput`, `searchQuery`, `transcriptRef`, `captureTranscriptRef`, `searchBook`, `transcriptWindowRef`, `search`（`useTranscriptSearch` 结果）, `closeSearch`
- **单元测试**：`desktop/src/hooks/useInThreadSearch.test.tsx`（覆盖打开/关闭、防抖查询、`Cmd/Ctrl+F` 触发与 `Escape` 退出）。

---

## 3. 风险与回退策略

- **风险 1：`ts-rs` 导出字段的可选性或 `null` vs `undefined` 与前端现有消费代码不匹配**：
  - 在 `protocol_responses.rs` 严格按照原 `json!` 的 `skip_serializing_if` 与 `#[ts(optional)]` / `Option<T>` 对齐；运行 `cd desktop && npx tsc --noEmit` 静态校验全部 57+ 个前端引用文件，避免运行时类型偏差。
- **风险 2：`App.tsx` 抽离 hook 导致 `useEffect` 依赖数组或 ref 稳定引用变化**：
  - 新 hook 返回的所有函数均保持 `useCallback` 稳定引用、ref 对象在 hook 生命周期内不变；
  - 每抽完一个 hook 立即运行 `npx vitest run src/App.test.tsx`（全部 460 条用例），发现任何时序/引用回归当步修复。

---

## 4. 验收标准

1. 5 组高频 RPC（`thread/readItems`, `thread/readItem`, `thread/list`, `thread/subscribe`, `thread/start`, `thread/resume`, `turn/start`, `model/list`, `kanban/board`, `kanban/installed`）全部改为强类型结构体返回并导出至 `desktop/src/lib/generated/`。
2. 前端 `protocol.ts`、`remoteHistory.ts`、`models.ts`、`useKanbanBoard.ts` 移除对应手写镜像类型，改为消费生成类型。
3. `desktop/src/hooks/` 新增 `useContentCache.ts`、`useDraftThreadLifecycle.ts`、`useInThreadSearch.ts` 及其独立单测，`desktop/src/App.tsx` 行数净减少 450+ 行。
4. 后端（`yi-agent-rs/`）：`cargo fmt --all`、`just bindings-check`、`just test-crate yi-agent-app-server`、`just ci` 全绿。
5. 前端（`desktop/`）：`npx tsc --noEmit`、`npx vitest run src/App.test.tsx`、`npm test`、`npm run build` 全绿。
