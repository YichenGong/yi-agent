# 手机端连接与加载优化第三阶段 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 实现手机前台切回先轻量探活（存活免重连、超时/断连兜底重建），并将电脑端 `initialize` 对账轻量化异步化与 `thread/listAll` 按文件 mtime+size 增量缓存落地。

**Architecture:** 后端在 `yi-agent-app-server` 新增零开销 `"ping"` RPC、将 `ThreadStore::contains_item_id` 改为流式轻扫仅提取 item id、将 `initialize` 的 `resumeHints` 对账改为只读 meta + `meta.last_item_id` 快路径 + `spawn_blocking`、并在 `thread/listAll` 引入进程级按目录 `mtime + len` 校验的 `ThreadMetaCache`。前端在 `connectionLifecycle.ts` 为 `onForegroundWake` 增加 1.5s 超时的 `"ping"` 探活（兼容老电脑端 `-32601`），存活时走静默列表+尾部刷新，失败/超时才走原重连逻辑。

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `serde_json`, `std::io::BufReader`), TypeScript / React (`desktop/src/`, `vitest`).

## Global Constraints

- 双向向后兼容：老电脑端收到 `"ping"` 返回 `-32601`（method not found）时，前端明确判为「连接存活」，不重建连接。
- `onForegroundWake` 对半开连接（1500ms 无响应）、传输错误或 `-32010`（未初始化）必须立即兜底重连，不得退化回卡死。
- `ThreadStore::contains_item_id` 与 `initialize` 对账必须保持与旧实现等价的正确性（含无 meta 的老会话、损坏行跳过、未提交 `.partial.json` 兜底）。
- `thread/listAll` 返回结构、排序与分组规则保持逐字一致；文件无 `mtime` 时 fail-safe 回退直接读盘。
- 严禁在受 git 跟踪的文件里写入真实中继域名、IP 或 session ID。
- 后端每次修改后跑 `cargo fmt --all` 与对应测试，收尾跑 `just ci`；前端跑 `npm test` 与 `npm run build`。

---

## File Structure Map

- **Modify `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`**: 新增 `"ping"` RPC 分支；将 `"initialize"` 的 `resumeHints` 对账改为只读 meta + `meta.last_item_id` 快路径 + `spawn_blocking`。
- **Modify `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`**: 新增 `plan_sync_lazy`（epoch 不一致时跳过锚点读盘）。
- **Modify `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`**: 轻量化 `contains_item_id`（`BufReader` 逐行子串预筛 + 仅反序列化 `id` 字段 + `.partial.json` 检查），新增 `log_exists(&self, id: &str) -> bool`。
- **Create `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs`** + **Modify `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`** & **`mod.rs`**: 进程级 `ThreadMetaCache`（按 `mtime + len` 增量缓存 `.meta.json`）并接入 `scan_workspace_metas`。
- **Test `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`** & inline tests: 覆盖 `"ping"`、`contains_item_id` 轻量扫描、`initialize` 对账、`ThreadMetaCache`。
- **Modify `desktop/src/hooks/connectionLifecycle.ts`** + **Test `desktop/src/hooks/connectionLifecycle.test.ts`**: `onForegroundWake` 增加 1.5s `"ping"` 探活、防重入、`-32601` 兼容、单/多槽位分流。
- **Modify `desktop/src/App.tsx`** + **Test `desktop/src/App.test.tsx`**: 为 `createConnectionLifecycle` 注入 `onSlotAlive` 回调，存活时静默刷新 `thread/listAll` 与当前会话尾部 `thread/readItems({ afterItemId })`。

---

### Task 1: 后端新增轻量 `"ping"` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:985-1117`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`

**Interfaces:**
- Produces RPC `"ping"`:
  - Request: `{ "method": "ping", "params": {} }` (requires prior `initialize`)
  - Response: `{ "ok": true }`
  - Before `initialize`: returns existing `-32010` (`RpcError::not_initialized()`).

- [ ] **Step 1: 在 `server/tests/transport.rs` 写失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs` 添加两个测试：

```rust
#[tokio::test]
async fn ping_requires_initialize_and_returns_ok_after_handshake() {
    let mut h = TestHarness::new().await;
    let before = rpc(&mut h, 1, "ping", json!({})).await;
    assert_eq!(before["error"]["code"], -32010);

    let init = rpc(&mut h, 2, "initialize", json!({})).await;
    assert!(init.get("result").is_some(), "{init}");

    let after = rpc(&mut h, 3, "ping", json!({})).await;
    assert_eq!(after["result"], json!({ "ok": true }));
}
```

（对齐 `transport.rs` 中已有 `TestHarness` / `rpc` 辅助函数签名。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib ping_requires_initialize`
Expected: FAIL（`after` 返回 `-32601 method not found`）

- [ ] **Step 3: 在 `server/transport/mod.rs` 添加 `"ping"` 分支**

在 `match method.as_str()`（`"initialize"` 分支相邻处）添加：

```rust
                    "ping" => {
                        write_response(&hub, &client, ok_response(id, json!({ "ok": true })))
                            .await?;
                    }
```

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib ping_requires_initialize`
Expected: PASS

- [ ] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs
git commit -m "feat(app-server): add lightweight ping RPC for foreground liveness probe"
```

---

### Task 2: `ThreadStore::contains_item_id` 轻量流式扫描与 `initialize` 对账异步化

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:1278-1295`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs:459-486`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:1030-1112`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` & `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`

**Interfaces:**
- Produces on `ThreadStore`:
  - `pub fn log_exists(&self, id: &str) -> bool`
  - `pub fn contains_item_id(&self, id: &str, item_id: &str) -> io::Result<bool>`（改为 `BufReader` 逐行子串预筛 + `IdOnlyTurnLine` 精确校验 + 未提交 `.partial.json` 兜底）
- Produces in `server/thread_index.rs`:
  - `pub(crate) fn plan_sync_lazy(hints: &[SyncHint], server_epoch: &dyn Fn(&str) -> Option<u64>, has_anchor: &dyn Fn(&str, &str) -> bool) -> Vec<(String, SyncAction, &'static str, u64)>`
  - `plan_sync` 保留（可直接委托给 `plan_sync_lazy` 或保持不变，兼容现有测试）。

- [ ] **Step 1: 在 `thread_store.rs` 编写 `contains_item_id` 边界测试**

在 `thread_store.rs` 的测试模块添加：
1. `contains_item_id_does_not_false_positive_on_body_text`: 写入一条用户消息，其 `id` 是 `"msg-1"`、`text` 是 `"mentioning item-999 in text"`，断言 `contains_item_id(tid, "msg-1") == Ok(true)` 且 `contains_item_id(tid, "item-999") == Ok(false)`。
2. `contains_item_id_skips_corrupt_lines_and_finds_partial`: 在 `.jsonl` 混入一条非法 JSON 行和有效行，并写一个未提交的 `.partial.json`，断言两者中的真实 item id 都能命中。

在 `server/thread_index.rs` 测试模块添加：
3. `plan_sync_lazy_skips_anchor_lookup_when_epoch_differs`: 用 `AtomicUsize` 计数 `has_anchor` 调用次数，验证 `epoch` 不一致时调用次数为 `0`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib "contains_item_id_does_not_false_positive|plan_sync_lazy_skips_anchor"`
Expected: FAIL（`plan_sync_lazy` 尚未定义）

- [ ] **Step 3: 实现 `contains_item_id` 轻量流式扫描、`log_exists`、`plan_sync_lazy` 与 `initialize` 的 `spawn_blocking` 对账**

1. 在 `thread_store.rs`：
   ```rust
   #[derive(serde::Deserialize)]
   struct IdOnlyItem {
       id: Option<String>,
   }

   #[derive(serde::Deserialize)]
   #[serde(tag = "type", rename_all = "snake_case")]
   enum IdOnlyTurnLine {
       Turn {
           #[serde(default)]
           items: Vec<IdOnlyItem>,
       },
   }
   ```
   - `pub fn log_exists(&self, id: &str) -> bool { valid_id(id) && self.log_path(id).exists() }`
   - 重写 `contains_item_id`:
     - 若 `File::open(self.log_path(id))` 返回 `Ok(file)`，用 `BufReader::new(file).lines()` 逐行读取：
       - 若 `!line.contains(item_id)` 则 `continue`；
       - 否则 `serde_json::from_str::<IdOnlyTurnLine>(&line)`，若命中 `items.iter().any(|it| it.id.as_deref() == Some(item_id))` 立即 `return Ok(true)`。
     - 扫描完主日志未命中时，检查 `self.read_partial(id)`：若存在且包含 `item_id` 则返回 `Ok(true)`。
     - 其余返回 `Ok(false)`。

2. 在 `server/thread_index.rs`：实现 `plan_sync_lazy`：
   ```rust
   pub(crate) fn plan_sync_lazy(
       hints: &[SyncHint],
       server_epoch: &dyn Fn(&str) -> Option<u64>,
       has_anchor: &dyn Fn(&str, &str) -> bool,
   ) -> Vec<(String, SyncAction, &'static str, u64)> {
       let mut out = Vec::with_capacity(hints.len());
       for h in hints {
           let (action, reason, epoch) = match server_epoch(&h.thread_id) {
               None => (SyncAction::Drop, "deleted", 0),
               Some(epoch) if epoch != h.content_epoch => {
                   (SyncAction::Full, "epoch_changed", epoch)
               }
               Some(epoch) => match h.last_item_id.as_deref() {
                   Some(anchor) if !has_anchor(&h.thread_id, anchor) => {
                       (SyncAction::Full, "anchor_missing", epoch)
                   }
                   _ => (SyncAction::None, "match", epoch),
               },
           };
           out.push((h.thread_id.clone(), action, reason, epoch));
       }
       out
   }
   ```

3. 在 `server/transport/mod.rs` 的 `"initialize"` 分支：
   - 若 `hints.is_empty()`，直接得到空 `sync_plan`（零额外 task 开销）。
   - 否则提前为每个 hint 查好 `store = store_lookup(&threads, &workspaces, &cfg, &h.thread_id)`，将 `(hints, stores_by_id)` 移入 `tokio::task::spawn_blocking(move || ...).await`：
     - 对每条 `id` 只调用一次 `store.read_meta(id)`（缓存到本轮 `HashMap<String, Option<ThreadMeta>>` 避免重复读）；
     - `server_epoch(id)`：有 meta 返回 `Some(meta.content_epoch)`；无 meta 但 `store.log_exists(id)` 返回 `Some(0)`；否则 `None`；
     - `has_anchor(id, anchor)`：若 `meta.as_ref().and_then(|m| m.last_item_id.as_deref()) == Some(anchor)` 直接返回 `true`（零 `.jsonl` IO），否则调用 `store.contains_item_id(id, anchor).unwrap_or(true)`。

- [ ] **Step 4: 运行相关单测验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib "contains_item_id|plan_sync|initialize_"`
Expected: PASS

- [ ] **Step 5: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs
git commit -m "perf(app-server): make initialize syncPlan meta-first, streaming, and off-loop"
```

---

### Task 3: 电脑端 `thread/listAll` 按文件 `mtime + len` 增量缓存

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`

**Interfaces:**
- Produces in `meta_cache.rs`:
  - `pub(crate) struct ThreadMetaCache`
  - `pub(crate) fn global_meta_cache() -> &'static ThreadMetaCache`
  - `impl ThreadMetaCache { pub(crate) fn list_dir(&self, threads_dir: &Path) -> io::Result<Vec<ThreadMeta>> }`
  - `ThreadStore::threads_dir(&self) -> &Path`（或直接由 `Path::new(dir).join(".yi-agent").join("threads")`——以 `ThreadStore::new(path)` 的实际目录规则为准，最好在 `ThreadStore` 暴露 `pub(crate) fn root_dir(&self) -> &Path` 确保路径同源、永不漂移）。

- [ ] **Step 1: 创建 `meta_cache.rs` 并先写单测**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs` 实现 `ThreadMetaCache` 及 `#[cfg(test)] mod tests`，测试覆盖：
1. 首次 `list_dir` 读盘并返回按 `(updated_at desc, thread_id asc)` 排序的 `Vec<ThreadMeta>`；
2. 第二次 `list_dir` 在文件未改时命中缓存（暴露 `#[cfg(test)] pub(crate) fn disk_reads(&self) -> usize` 断言读盘计数不增长）；
3. 修改一个 `.meta.json`（更新标题/长度或 `mtime`）后再次 `list_dir`，只重读该变更文件且返回新内容；
4. 删除一个 `.meta.json` 后再次 `list_dir`，已删条目从结果与缓存中移除；
5. 目录不存在时返回 `Ok(vec![])` 并清理旧缓存。

- [ ] **Step 2: 在 `content/mod.rs` 声明 `mod meta_cache;` 并接入 `list_all.rs`**

1. 在 `thread_store.rs` 给 `ThreadStore` 增加 `pub(crate) fn root_dir(&self) -> &Path { &self.root }`。
2. 在 `list_all.rs` 的 `scan_workspace_metas` 中，将 `ThreadStore::new(path).list()` 替换为 `super::meta_cache::global_meta_cache().list_dir(store.root_dir())`（`seed_lead` 之后的重读同样走 `list_dir`，新落的组长文件因不在缓存里会被自动读入并缓存）。

- [ ] **Step 3: 运行缓存与 `thread/listAll` 测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib "meta_cache|list_all"`
Expected: PASS

- [ ] **Step 4: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/meta_cache.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs
git commit -m "perf(app-server): cache parsed thread metadata by mtime and size in thread/listAll"
```

---

### Task 4: 前端前台切回轻量探活与静默刷新（`connectionLifecycle.ts` & `App.tsx`）

**Files:**
- Modify: `desktop/src/hooks/connectionLifecycle.ts`
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/hooks/connectionLifecycle.test.ts`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Produces in `desktop/src/hooks/connectionLifecycle.ts`:
  - `export const FOREGROUND_PROBE_TIMEOUT_MS = 1500;`
  - `ConnectionLifecycleDeps` 新增可选字段：
    - `probeTimeoutMs?: number;`（默认 `FOREGROUND_PROBE_TIMEOUT_MS`，方便单测注入短超时或配合 fake timers）
    - `onSlotAlive?: (slot: Slot, client: RpcClient) => void;`（探活确认该槽位存活时调用）
  - 辅助函数 `isProbeAliveError(err: unknown): boolean`：判断错误是否为 `-32601`（`method not found`，老版电脑端仍活着）。

- [ ] **Step 1: 在 `connectionLifecycle.test.ts` 编写前台探活失败测试**

在 `desktop/src/hooks/connectionLifecycle.test.ts` 新增 6 个测试：
1. `onForegroundWake` 发出 `"ping"` 且成功 → 不重建 client、不调用 `handshake`，调用 `onSlotAlive(slot, client)`；
2. `"ping"` 返回 `{ code: -32601 }`（老服务端 method not found）→ 视为存活，不重建 client，调用 `onSlotAlive(slot, client)`；
3. `"ping"` 超时（推进 fake timers `FOREGROUND_PROBE_TIMEOUT_MS`）→ 触发重建 client + `handshake`；
4. `"ping"` 返回连接错误或 `{ code: -32010 }` → 触发重建 client + `handshake`；
5. 探活在途时重复触发 `onForegroundWake` → 防重入，不并发发第二次 `"ping"`；
6. 多槽位时一个存活、一个超时 → 存活槽位调 `onSlotAlive`、超时槽位单独 `reconnectSlot`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/connectionLifecycle.test.ts`
Expected: FAIL（当前 `onForegroundWake` 直接重建连接、不发 `"ping"`）

- [ ] **Step 3: 在 `connectionLifecycle.ts` 实现探活与分流逻辑**

1. 导出 `FOREGROUND_PROBE_TIMEOUT_MS = 1500`。
2. 定义 `isMethodNotFoundError(err: unknown): boolean`：检查 `(err as { code?: unknown })?.code === -32601`（兼容 `RpcError` 与纯对象）。
3. 在 `createConnectionLifecycle` 内维护 `const probingSlots = new Set<Slot>();`。
4. 实现 `probeSlot(slot: Slot, singleSlot: boolean)`：
   - 若 `probingSlots.has(slot)` 直接返回。
   - 取 `const existing = registryRef.current.get(slot);`；若不存在，直接走 `singleSlot ? reconnectNow() : reconnectSlot(slot)`。
   - 登记 `probingSlots.add(slot)`，在 `try/finally` 内清理：
     - 发 `existing.request("ping", {})` 与 `setTimeout(timeoutMs)` 做 `Promise.race`。
     - 若返回成功或 `isMethodNotFoundError(err)`：
       - 校验 `!disposed() && registryRef.current.get(slot) === existing` 后调用 `onSlotAlive?.(slot, existing)`。
     - 否则（超时或其它错误）：
       - 校验 `!disposed() && registryRef.current.get(slot) === existing` 后走 `singleSlot ? reconnectNow() : reconnectSlot(slot)`。
5. 修改 `onForegroundWake`：
   - 若 `document.visibilityState !== "visible" || disposed()` 返回；
   - `attempt.current = 0;`
   - `const slots = registryRef.current.keys();`
   - 若 `slots.length === 0` 走 `reconnectNow()`；
   - 若 `slots.length === 1` 调 `void probeSlot(slots[0], true)`；
   - 否则 `for (const slot of slots) void probeSlot(slot, false)`。

- [ ] **Step 4: 在 `App.tsx` 注入 `onSlotAlive` 静默刷新，并在 `App.test.tsx` 补充集成测试**

1. 在 `App.tsx` 调用 `createConnectionLifecycle` 时传入 `onSlotAlive: (slot, client) => { ... }`：
   - 仅当 `slot === activeSlotRef.current && client === clientRef.current` 时执行静默刷新：
     - 调用现有列表刷新路径拉一次 `thread/listAll`（失败静默吞掉，不重置 `listSynced` 为 `false`，不闪烁 UI）；
     - 若当前有选中会话 `curId`、该会话不在 `syncing` 态且有 `lastServerItemId`，静默发一次 `thread/readItems({ threadId: curId, afterItemId })` 并将返回条目 `upsertItems`、更新 `usage`/`totals` 后 `force(n => n + 1)`。
2. 检查 `App.test.tsx` 中现有依赖 `visibilitychange` 触发重连的用例：
   - 若 mock transport 对 `"ping"` 不响应或抛连接错，它们会自然走到超时/重连；若有测试假设 `visibilitychange` 立刻同步重建连接，按新语义更新 mock 或断言。
3. 在 `App.test.tsx` 新增测试验证：远端前台切回探活 `"ping"` 成功时，**不新建 client**、不发 `initialize`，且静默发出 `thread/listAll` 和当前会话尾部 `thread/readItems`。

- [ ] **Step 5: 运行前端测试与构建**

Run: `cd desktop && npm test && npm run build`
Expected: PASS

- [ ] **Step 6: 提交**

```bash
git add desktop/src/hooks/connectionLifecycle.ts desktop/src/hooks/connectionLifecycle.test.ts desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): probe connection with ping on foreground wake before reconnecting"
```

---

### Task 5: 端到端回归与最终门禁

- [ ] **Step 1: 跑后端完整门禁**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: PASS（23 道门禁全绿）

- [ ] **Step 2: 跑前端完整测试与构建**

Run: `cd desktop && npm test && npm run build`
Expected: PASS
