# Tauri 桥接层 stdout 帧批处理、异步 RPC 写入与灵动岛收敛设计

- **日期**：2026-12-28
- **状态**：Proposed（待实施）
- **范围**：`desktop/src-tauri/src/bridge.rs`、`desktop/src-tauri/src/island.rs`、`desktop/src-tauri/src/window.rs`、`desktop/src/tauriTransport.ts`、`desktop/src/island.tsx`
- **前置依赖**：依赖待合并看板卡片 `2026-12-28-sidecar-backpressure-and-interrupt-visibility`（保留其 `bridge.rs` 限频 `emit` 错误日志，不改动其 `app_nap.rs` 与 `broadcast.rs`）。
- **非目标**：不修改 `desktop/bridge-events.json` 的事件名称契约（`app-server://message/<slot>`、`app-server://request/<slot>`、`app-server://status/<slot>`）；不改变 `RemoteSettings.tsx` 监听的 `status` 事件形状；不修改 `wsTransport.ts`。

---

## 1. 背景与根因

Tauri 原生壳层在长工具输出或高并发交互下存在 4 处明确性能开销：

1. **stdout 逐帧解析 + 逐帧 `app.emit` → WKWebView 主线程逐次 `evaluateJavaScript`**（`bridge.rs:583-592, 1731-1778`）：
   - 每一行 JSON-RPC 帧（例如长 bash 命令每 4 KiB 一帧 `item/delta`）都独立走一遍 `from_utf8_lossy` → `serde_json::from_str` → `app.emit`（内部再 `serde_json::to_string` 拼 JS 代码）→ 主线程 `WKWebView.evaluateJavaScript`。高吞吐输出下主线程被频繁打断。
2. **同步 `#[tauri::command]` `rpc` / `rpc_respond` 在锁内阻塞写 pipe**（`bridge.rs:413-455`）：
   - `rpc` 和 `rpc_respond` 均为同步 `fn`，在 `WKURLSchemeHandler` 调用栈内直接持槽位 `Mutex` 执行同步 `child.write(buf)`。当远端 SSH 管道背压或子进程繁忙时存在阻塞主线程与并发请求串行化风险。
3. **灵动岛 `island_resize` 无 debounce 且每次触发 AppKit 主屏查询 + 多次窗口重排**（`island.rs:426-482`, `island.tsx:158-166, 400-412`）：
   - `island.tsx` 的 `ResizeObserver` 每次观测到新尺寸都立即 `invoke("island_resize")`，Rust 侧逐次执行 `set_size → show → query_primary_notch_info(NSScreen) → set_position`。
   - `island.tsx:158-166` 的 1 Hz `setInterval` 即使在灵动岛隐藏（`phase === "hidden"`）时也持续运行。
4. **`window.rs:480-488` 每次 `Moved`/`Resized` 都 spawn 一个 400ms sleeping task**：
   - 拖动窗口期间产生大量短命异步任务，虽有 `SAVE_SEQ` 去重但仍可改为单定时器/单取消令牌收敛。

---

## 2. 目标与架构设计

### 2.1 `bridge.rs`：stdout 通知帧按 16ms 窗口批处理（零契约破坏）

**协议兼容设计**：
- **保持事件名不变**（严格遵守 `desktop/bridge-events.json` 契约：`app-server://message/<slot>`、`app-server://request/<slot>`、`app-server://status/<slot>`）。
- **批处理范围与边界**：
  - 仅对 `Frame::Notification` 的高频流式方法（`item/delta`、`thread/reasoningDelta`、`item/updated`）进入每槽位批处理缓冲 `Vec<Value>`。
  - **立即直发（先 flush 已有缓冲再发本帧，严格保序）**：
    - 所有 `Frame::Response`（RPC 响应，零额外延迟）；
    - 所有 `Frame::ReverseRequest`（审批等反向请求，零额外延迟）；
    - 所有其他 `Frame::Notification`（如 `turn/started`、`turn/completed`、`item/started`、`item/completed`、`thread/status/updated`）；
    - `Frame::Status` 不参与批处理（兼容 `RemoteSettings.tsx:265` 的直连监听）。
- **flush 触发条件**：
  - 定时器窗口：`BATCH_WINDOW = Duration::from_millis(16)`（约 1 帧）；
  - 缓冲上限：`BATCH_MAX_FRAMES = 64` 或累计字节上限 `BATCH_MAX_BYTES = 256 * 1024`，达到上限立即 flush，防止单次 `evaluateJavaScript` 载荷过大；
  - 遇到任意非合批帧、或 stdout 流结束（`Terminated` / channel 关闭）时，先同步 flush 缓冲再处理后续事件。
- **线格式与前端兼容（`desktop/src/tauriTransport.ts`）**：
  - 当缓冲中只有 1 帧时，直接 `app.emit(event, &single_value)`（单对象，与原行为 100% 一致）；
  - 当缓冲中 ≥ 2 帧时，`app.emit(event, &Value::Array(frames))`（单次 `evaluateJavaScript` 投递整个 JSON 数组）；
  - 保留前置卡 `sidecar-backpressure-and-interrupt-visibility` 要求的限频 `emit` 错误日志；
  - 前端 `tauriTransport.ts` 的 `onMessage` 回调包装一层轻量解包：若 `Array.isArray(payload)` 则依次分发给 `cb(item)`，否则直接 `cb(payload)`。既有单对象测试（如 `tauriTransport.test.ts:83`）与新数组批次全部透明兼容。

**纯逻辑拆分（便于单测）**：
- 抽取纯状态机结构体 `pub(crate) struct StdoutBatcher`（无 Tauri `AppHandle` 依赖）：
  - `push(&mut self, value: Value, frame: Frame, approx_bytes: usize) -> BatchDecision`（返回 `Immediate(Vec<Value>)` / `Buffered`）
  - `flush(&mut self) -> Vec<Value>`
  - `is_empty(&self) -> bool`
- 在 `bridge.rs:583` 的 `while let Some(event)` 监督循环中用 `tokio::select!` 驱动 `rx.recv()` 与可选的 `batch_deadline`（仅在 `!batcher.is_empty()` 时武装，空闲时零定时唤醒）。

### 2.2 `rpc` / `rpc_respond` 异步化（消除主线程阻塞写）

**涉及文件**：`desktop/src-tauri/src/bridge.rs`

**核心设计**：
- 将 `rpc` 和 `rpc_respond` 改为 `pub async fn`：
  ```rust
  #[tauri::command]
  pub async fn rpc(
      state: State<'_, Sidecar>,
      slot: String,
      id: u64,
      method: String,
      params: serde_json::Value,
  ) -> Result<(), String>
  ```
- 内部先完成轻量参数构造与 `serde_json::to_vec`（追加 `\n`），再通过 `tokio::task::spawn_blocking`（克隆槽位 `Arc<Mutex<Option<CommandChild>>>`）在 blocking 线程池内获取该槽位锁并执行 `child.write(&buf)`。
- **不变量**：
  - 槽位内写入顺序：同一槽位仍由其 `Arc<Mutex<Option<CommandChild>>>` 串行保护，不会出现帧字节交错；
  - `kill_sidecar` / `clear_child` 仍共享同一槽位锁，生命周期语义完全不变；
  - 前端 `invoke("rpc", ...)` / `invoke("rpc_respond", ...)` 原本就是 `async` Promise，调用方零改动。

### 2.3 灵动岛 `island_resize` 防抖与隐藏态降耗

**涉及文件**：`desktop/src/island.tsx`、`desktop/src-tauri/src/island.rs`

**核心设计**：
1. **前端 `island.tsx`**：
   - 隐藏态（`phase === "hidden"`）时暂停 1 Hz `setInterval`（仅在 `phase !== "hidden"` 时运行，并在进入可见态时立即 `setNow(Date.now())` 与 `reconcileAppearance`），彻底消除隐藏态的常驻每秒唤醒。
   - `ResizeObserver` 触发的 `reportSize` 用 `requestAnimationFrame` 合并同一渲染帧内的多次尺寸抖动（阶段切换 `useLayoutEffect` 仍保持同步直报以保证展开/收起首帧无延迟）。
2. **Rust 侧 `island.rs`**：
   - `island_resize`（`:426-482`）：增加屏幕几何 TTL 缓存（如 `IslandScreenSnapshot` 记住上次查询时间戳，短窗口如 2s 内重复 `island_resize` 直接复用已缓存的 `ScreenNotchInfo` 计算位置，避免连续 resize 反复调 AppKit `NSScreen` API；窗口首次 `show_model` 或超过 TTL 时照常刷新）。

### 2.4 `window.rs` 状态保存防抖任务收敛

**涉及文件**：`desktop/src-tauri/src/window.rs`

- 替换“每次 `Moved`/`Resized` 都 `spawn` 一个 400ms sleeping task”为单任务/重置 deadline 模式（使用 `AtomicU64` 记录最新截止时间戳 + `AtomicBool` 标记是否已有等待任务在跑；若已有任务在跑仅更新 deadline，单任务循环睡到最新 deadline 后执行一次 `save_main_window_state_now` 并清标志）。拖动窗口无论触发 10 次还是 500 次事件，始终最多只有 **1 个** 后台 task。

---

## 3. 边界条件与不变量

1. **严格 FIFO 顺序**：任何 `Response`、`ReverseRequest` 或非流式 `Notification` 绝不早于它之前到达的 `item/delta` 抵达前端。
2. **空闲零唤醒**：`StdoutBatcher` 为空时不挂 `tokio::time::sleep` 定时器，空载状态下零额外 CPU 唤醒。
3. **契约兼容**：`desktop/bridge-events.json` 与 `bridge_event_constants_match_shared_json_contract` / `slots.test.ts` 保持 100% 不变；单对象和数组批次都能被 `tauriTransport.ts` 正确分发。
4. **日志保留**：批处理后的 `app.emit` 仍走前置卡引入的限频错误日志，不恢复 `let _ = app.emit(...)`。

---

## 4. 验收与测试策略

1. **Rust 单测**（`cd desktop/src-tauri && cargo test`）：
   - `bridge::tests::stdout_batcher_coalesces_deltas_and_flushes_before_response`：验证连续 `item/delta` 缓冲、遇到 `Response` / `turn/completed` / `ReverseRequest` 先有序排空、达到帧数/字节上限立即 flush。
   - `bridge::tests::rpc_async_writes_complete_line_and_errors_on_unknown_slot`：验证异步 `rpc` / `rpc_respond` 正确写入且未知槽位返回错误。
   - `island::tests::screen_snapshot_cache_reuses_within_ttl`：验证短窗口内复用缓存，过期后刷新。
   - `window::tests::schedule_save_coalesces_burst_into_single_task`：验证高频触发仅产生单次落盘。
2. **前端单测**（`cd desktop && npm test`）：
   - `tauriTransport.test.ts`：新增测试验证 `onMessage` 同时支持单对象 payload 与数组 batch payload，并按序逐条回调。
   - `island` 隐藏态不跑 `setInterval`、切可见态立即刷新的单测。
