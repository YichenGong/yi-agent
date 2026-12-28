# Tauri 桥接层 stdout 帧批处理、异步 RPC 写入与灵动岛收敛实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 消除 `desktop/src-tauri/` 中每条 stdout JSON 帧逐次触发 WKWebView `evaluateJavaScript`、同步 `rpc`/`rpc_respond` 命令持锁阻塞写 pipe、灵动岛无防抖窗口重排与隐藏态 1Hz 定时器，以及拖动窗口时高频 spawn 短命 task 的开销。

**Architecture:** 在 `bridge.rs` 中抽取纯状态机 `StdoutBatcher` 按 16ms 窗口/64 帧/256KiB 上限合并高频流式通知（响应、反向请求与边界通知立即排空并直发，严格保序），在 `tauriTransport.ts` 中透明解包数组批次；将 `rpc`/`rpc_respond` 改为 `async fn` + `spawn_blocking`；在 `island.tsx` 暂停隐藏态定时器并用 rAF 合并 `ResizeObserver` 尺寸上报，在 `island.rs` 为屏幕几何查询增加 2s TTL 缓存；在 `window.rs` 将多 task 防抖收敛为单后台 task。

**Tech Stack:** Rust (`tauri`, `tokio`, `serde_json`), TypeScript (`tauriTransport.ts`, `island.tsx`), `cargo test`, Vitest.

**Spec:** `docs/superpowers/specs/2026-12-28-tauri-ipc-batching-and-async-rpc-design.md`

---

## Global Constraints

- 本卡依赖待合并卡片 `2026-12-28-sidecar-backpressure-and-interrupt-visibility` 合并进 `main` 后再执行；必须保留其在 `bridge.rs` 中引入的限频 `emit` 错误日志。
- 所有工作在独立 git worktree 中进行，严禁在 `main` 上直接修改。
- 严禁修改 `desktop/bridge-events.json` 的事件名契约；不改变 `app-server://status/<slot>` 的 payload 形状（兼容 `RemoteSettings.tsx:265`）。
- 完成后需运行 `cd desktop/src-tauri && cargo test` 与 `cd desktop && npm run typecheck && npm test` 全绿。

---

## Task 1: `bridge.rs` `StdoutBatcher` + `tauriTransport.ts` 数组批次解包

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs`
- Modify: `desktop/src/tauriTransport.ts`
- Modify: `desktop/src/tauriTransport.test.ts`

- [ ] **Step 1: 在 `bridge.rs` 写失败单测（验证 `StdoutBatcher` 合并、保序排空、上限 flush）**
  在 `bridge.rs` 的 `mod tests` 新增：
  - `stdout_batcher_coalesces_deltas_and_flushes_before_response`：依次 push 3 条 `item/delta`（返回 `Buffered`）→ push 1 条 `Frame::Response`（返回先 flush 前 3 条 delta 再直发该 Response）。
  - `stdout_batcher_flushes_before_turn_completed_and_reverse_request`：验证非流式通知（`turn/completed`）与 `Frame::ReverseRequest` 均先排空缓冲再立即发送。
  - `stdout_batcher_flushes_when_frame_or_byte_cap_reached`：验证达到 64 帧或 256KiB 上限时立即返回 `FlushBatch`。

- [ ] **Step 2: 实现 `StdoutBatcher` 并接入监督循环 `spawn`（`bridge.rs:583`）**
  1. 定义常量：`BATCH_WINDOW = Duration::from_millis(16)`、`BATCH_MAX_FRAMES = 64`、`BATCH_MAX_BYTES = 256 * 1024`。
  2. 定义 `fn is_coalescible_notification(value: &Value) -> bool`：检查 `value.get("method").and_then(Value::as_str)` 是否为 `"item/delta"` / `"thread/reasoningDelta"` / `"item/updated"`。
  3. 实现 `StdoutBatcher`（无 Tauri 依赖，纯状态机）：维护 `buf: Vec<Value>`、`bytes: usize`。
  4. 新增 `emit_message_batch(app, slot, frames: Vec<Value>)`：
     - `frames.len() == 1` 时直接发单对象 `&frames[0]`；
     - `frames.len() >= 2` 时发 `&Value::Array(frames)`；
     - 统一使用前置卡的限频错误日志记录 `app.emit` 失败。
  5. 在 `bridge.rs:583` 的 `while let Some(event)` 循环改为 `tokio::select!`：
     - 仅当 `!batcher.is_empty()` 时武装 `tokio::time::sleep_until(deadline)`（空闲时 `pending()`，零定时唤醒）。
     - 收到 `CommandEvent::Stdout(bytes)` 时先按 `\n` 拆分逐行解析（兼容单行与多行 chunk），交由 `batcher` 决策。
     - 收到 `CommandEvent::Terminated` 或 `rx.recv()` 返回 `None` 时，先 flush 剩余缓冲再处理终止事件。

- [ ] **Step 3: 更新 `desktop/src/tauriTransport.ts` 与 `tauriTransport.test.ts`**
  1. 在 `tauriTransport.ts` 的 `onMessage` 回调中包装解包逻辑：
     ```ts
     onMessage: (cb) =>
       track(
         subscribe<unknown>(eventName("message", slot), (payload) => {
           if (Array.isArray(payload)) {
             for (const item of payload) cb(item);
           } else {
             cb(payload);
           }
         }),
       ),
     ```
  2. 在 `tauriTransport.test.ts` 新增测试 `dispatches both single message payloads and batched array payloads in order`。

- [ ] **Step 4: 运行 Rust 与前端单测验证**
  Run: `cd desktop/src-tauri && cargo test bridge::tests && cd .. && npx vitest run src/tauriTransport.test.ts src/lib/slots.test.ts`
  Expected: PASS。

- [ ] **Step 5: Commit Task 1**
  ```bash
  git add desktop/src-tauri/src/bridge.rs desktop/src/tauriTransport.ts desktop/src/tauriTransport.test.ts
  git commit -m "perf(tauri): batch streaming stdout notifications in 16ms frames with FIFO flush"
  ```

---

## Task 2: `rpc` / `rpc_respond` 异步化（移出主线程阻塞写）

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs`

- [ ] **Step 1: 新增异步写入辅助 `write_line_async` 与单测**
  1. 在 `Sidecar` 上抽取 `fn slot_cell(&self, slot: &ProfileKey) -> Result<Arc<Mutex<Option<CommandChild>>>, String>`（仅在极短的外层表锁内 clone 槽位 `Arc`）。
  2. 新增 `async fn write_line_async(state: &Sidecar, slot: &ProfileKey, value: &Value) -> Result<(), String>`：
     - 先序列化 `serde_json::to_vec(value)` 并追加 `b'\n'`；
     - 取出 `cell = state.slot_cell(slot)?`；
     - `tokio::task::spawn_blocking(move || { let mut guard = cell.lock()...; child.write(&buf)... }).await`。
  3. 将 `#[tauri::command] pub fn rpc(...)` 与 `pub fn rpc_respond(...)` 改为 `pub async fn`，内部调用 `write_line_async(...).await`。
  4. 在 `bridge.rs` 的 `mod tests` 新增 `#[tokio::test]` 验证未知槽位返回错误、正常写入不阻塞异步执行器。

- [ ] **Step 2: 运行 Rust 单测验证**
  Run: `cd desktop/src-tauri && cargo test bridge::tests`
  Expected: PASS。

- [ ] **Step 3: Commit Task 2**
  ```bash
  git add desktop/src-tauri/src/bridge.rs
  git commit -m "perf(tauri): make rpc and rpc_respond async via spawn_blocking"
  ```

---

## Task 3: 灵动岛隐藏态停表、rAF 合并 resize 与屏幕几何 TTL 缓存

**Files:**
- Modify: `desktop/src/island.tsx`
- Modify: `desktop/src-tauri/src/island.rs`

- [ ] **Step 1: 前端 `island.tsx` 暂停隐藏态 1Hz 定时器并 rAF 合并 `ResizeObserver`**
  1. 将 `island.tsx:158-166` 的 `setInterval` 改为依赖 `[phase]`：当 `phase === "hidden"` 时直接 `return` 不启动定时器；进入可见态时立即执行一次 `setNow(Date.now()); reconcileAppearance(setLanguage);` 再启动 1000ms `setInterval`。
  2. 在 `island.tsx:282-297` 的 `ResizeObserver` 回调中通过 `requestAnimationFrame` 合并同一帧内多次尺寸回调（cleanup 时 `cancelAnimationFrame`），阶段切换的 `useLayoutEffect` 仍直调 `reportSize`。

- [ ] **Step 2: Rust `island.rs` 为 `IslandScreenSnapshot` 增加 2s TTL 缓存**
  1. 在 `IslandScreenSnapshot`（`island.rs:100-125`）增加 `last_queried: Option<Instant>` 与 `const SCREEN_INFO_TTL: Duration = Duration::from_secs(2);`。
  2. 新增 `sync_screen_info_cached(app, window, force: bool) -> ScreenNotchInfo`：
     - 当 `!force` 且缓存存在且距 `last_queried` 不足 2s 时直接返回缓存值，跳过 AppKit `query_primary_notch_info()`。
     - `show_model` 传 `force = true`（确保首次弹出拿到最新屏幕几何），`island_resize` 传 `force = false`。
  3. 在 `island.rs` 的 `mod tests` 新增 `screen_snapshot_cache_reuses_within_ttl` 单测。

- [ ] **Step 3: 运行测试验证**
  Run: `cd desktop/src-tauri && cargo test island::tests && cd .. && npm run typecheck && npm test`
  Expected: PASS。

- [ ] **Step 4: Commit Task 3**
  ```bash
  git add desktop/src/island.tsx desktop/src-tauri/src/island.rs
  git commit -m "perf(tauri): pause hidden island timer, coalesce ResizeObserver, and cache notch geometry"
  ```

---

## Task 4: `window.rs` 状态保存防抖任务收敛为单任务

**Files:**
- Modify: `desktop/src-tauri/src/window.rs`

- [ ] **Step 1: 收敛 `schedule_window_state_save` 为单后台 task**
  在 `desktop/src-tauri/src/window.rs:472-488`：
  1. 用 `SAVE_DEADLINE_MS: AtomicU64`（记录距进程基准 `Instant` 的最新毫秒截止时间）+ `SAVE_TASK_RUNNING: AtomicBool` 替换原每次 `Moved`/`Resized` 都 `spawn` 一个 task 的实现。
  2. 每次 `schedule_window_state_save` 更新 `SAVE_DEADLINE_MS = now_ms + 400`，仅当 `SAVE_TASK_RUNNING.swap(true, AcqRel) == false` 时才 `spawn` 唯一一个后台 task；该 task 循环等待至最新 deadline，结束后清 `SAVE_TASK_RUNNING`（并二次检查 deadline 防竞态）后执行一次 `save_main_window_state_now`。
  3. 补充单测验证高频连续触发仅启动 1 个任务且只落盘 1 次。

- [ ] **Step 2: 运行全量桌面壳 + 前端测试**
  Run: `cd desktop/src-tauri && cargo fmt --all && cargo test && cd .. && npm run typecheck && npm test`
  Expected: 全绿，零告警。

- [ ] **Step 3: Commit Task 4**
  ```bash
  git add desktop/src-tauri/src/window.rs
  git commit -m "perf(tauri): coalesce window state save debounce into a single background task"
  ```
