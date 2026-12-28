# Sidecar 背压保护、macOS App Nap 抑制与任务中断可见性设计

> 日期：2026-12-28
> 状态：Proposed（待实施）
> 范围：`yi-agent-app-server`（Rust）、`desktop/src-tauri`（Tauri Rust 壳）、`desktop/src`（React/TS 前端）

## 1. 背景与根因调研结论

用户在电脑运行任务期间离开后遇到「电脑进入锁屏，同时部分任务中断没跑完，且桌面端没有任何被中断的提示」。通过实机日志（`~/.yi-agent/trace/session-20261227-125817.jsonl`、`session-20261227-151731.jsonl`、`pmset -g log`）与全链路代码审计，定位到**三条相互耦合的根因**：

### 根因 1（直接致死）：`broadcast_required_with_timeout` 误杀 `local` reliable 客户端，导致 `app-server` 自我退出

- **日志证据（UTC+8）**：
  - `23:17:25.427`（锁屏前的 `23:26:03` 之前 8 分多钟）：
    `WARN yi_agent_app_server::broadcast: final material not admitted; disconnecting for recovery {'client': 'local', 'reason': 'timeout', 'timeout_ms': '10000'}`
  - `23:17:27.461`：
    `WARN yi_agent_app_server::server::transport::scoped: stdout pump did not drain within shutdown budget; aborting {'timeout_ms': '2000'}`
  - 随后旧 `app-server` 退出，所有正在执行的父会话被腰斩；`23:17:31` 桌面壳自动拉起新 `app-server`。解锁后继续会话时连续触发 5 次 `repaired unpaired tool_use blocks in session before provider request`。
- **代码缺陷**：
  - `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:309-351` 中的 `broadcast_required_with_timeout`（被 `rpc_io.rs:198-207` 用于 `ItemStarted` / `ItemCompleted` / `ItemsCompleted` / `TurnStarted` / `InterjectionsReturned` / `TurnRetry`）**没有区分 `c.reliable`**。
  - 同文件的 `broadcast_for`（`:284-297`）与 `broadcast_await`（`:359-400`）均显式保护 `reliable`（`local` stdio）客户端不被摘除；`broadcast.rs:518-522` 的回归测试注释甚至明确指出「摘除 `local` 会导致主循环随后写响应拿到 `Closed`、整个 sidecar 以错误退出」。唯独 `broadcast_required_with_timeout` 漏掉了 `reliable` 分支，队列满超过 10s 即执行 `guard.remove(&id)`，触发 sidecar 自杀。

### 根因 2（上游诱因）：桌面壳无 macOS App Nap 抑制，且 stdout 转发可观测性缺失

- **代码缺陷**：
  - `desktop/src-tauri/` 没有任何 macOS App Nap 抑制代码。`app-server` 侧的 `PowerGuard` 仅持有 `PreventUserIdleSystemSleep`（防系统空闲休眠），但**不阻止** macOS 对后台/被遮挡/灭屏前的桌面壳进程启用 App Nap 节流。
  - 一旦桌面壳或 WebView 被 App Nap 节流，`desktop/src-tauri/src/bridge.rs:583-612` 消费 `CommandEvent::Stdout` 变慢 → OS pipe 缓冲打满 → `app-server` 的 `pump_stdout`（`stdio.rs:73-74`）写 stdout 阻塞 → `CLIENT_QUEUE`（256 槽）顶满 → 触发根因 1。
  - `bridge.rs:1761-1766` 中 `forward_stdout` 对 `app.emit(...)` 执行 `let _ = ...`，静默吞掉事件投递错误，既无日志也无诊断信号。

### 根因 3（体验断点）：崩溃恢复与非主动中断全链路「无可见提示」

- **服务端断点**：
  1. `rpc/thread/lifecycle/resume.rs:698-717`：检测到 `loaded.pending_turn` 时发 `TurnCompleted { turn_id: "crashed", status: TurnStatus::Interrupted, error: None, ... }`，但 `error` 为 `None`，且 `send(..., false)` 走了非阻塞广播路径（队列压力下可能丢帧）。
  2. `rpc/thread/content/list_all.rs` 与 `rpc/thread/content/mod.rs` 构建 `ThreadSummary`（`protocol_responses.rs:64-148`）时仅读内存 `state.threads` 的 `ThreadStatus`（重启后全为 `Idle`），不暴露磁盘上残留的 `.partial.json` 未恢复状态，导致**未被点开的后台会话重启后彻底隐身**。
  3. `server/driver/turn_driver.rs:781-792`：审批请求期间发起客户端断连时，直接发 `TurnEvent::Finished` + `clear_partial` + `return`（走 `rollback_turn` 仅推 `Idle`），不发 `TurnCompleted`，不记录中断原因。
- **桌面端断点**：
  1. `MainLayout.tsx:607-631` 的 `SessionErrorBanner` 仅读 `current?.session.lastError ?? null`。`session.ts:1220-1237` 收到 `status: "interrupted", error: null` 时只设 `lastStatus = "interrupted"`、`lastError = null`，主聊天区完全空白，没有任何可见提示。
  2. `ThreadSidebar.tsx:1718-1723` 的未读圆点对当前选中会话不显示，且崩溃轮未调 `mark_turn_completed` 导致 `last_completed_at` 未推进，未读红点也亮不起来。
  3. `useNotificationRouter.ts:680-713` 监听到 sidecar `state === "exited"` 时，直接清空所有会话的 `running` / `awaiting_approval` 状态并重连，**没有向用户或受影响会话提示「服务重启导致运行中任务被中断」**。

---

## 2. 目标与非目标

### 目标
1. **永不因背压误杀 `local` stdio sidecar**：`broadcast_required_with_timeout` 对 `reliable` 客户端施加背压等待，绝不因 10s 超时从注册表摘除 `local`；非 reliable（WebSocket）客户端仍保持 10s 超时摘除与重同步语义。
2. **macOS 桌面壳持续免受 App Nap 节流**：桌面壳启动后在 macOS 上通过 `NSProcessInfo` 声明 `NSActivityUserInitiatedAllowingIdleSystemSleep` 活动令牌（不越权阻止系统空闲睡眠，系统休眠策略继续由 `app-server` 的 `PowerGuard` 统一管理），并记录 `bridge.rs` stdout `emit` 失败日志。
3. **非主动中断全链路可见**：
   - 崩溃恢复回放的 `crashed` `TurnCompleted` 携带明确非空 `error` 文案并走可靠发送；
   - `ThreadSummary` 新增向后兼容可选字段 `has_interrupted_turn`（仅当存在未恢复 `.partial.json` 时为 `true`），使重启后**未点开的后台会话**在侧边栏有明确可见的中断标记；
   - `turn_driver.rs` 审批阶段客户端断连不再静默回滚，而是显式发送 `TurnCompleted(Interrupted)`；
   - 桌面端主会话在 `lastError` 非空或非主动中断时清晰展示 `SessionErrorBanner`（支持 warning / danger 两种语义色，避免把中断误报成崩溃红错，同时保留可复制与可关闭能力）；
   - sidecar 意外退出重启时，`useNotificationRouter` 记录当时处于 `running` / `awaiting_approval` 的会话集合，重连后向受影响会话注入明确的中断提示。

### 非目标
- 不修改 `app-server` 现有 `PowerGuard`（`PreventUserIdleSystemSleep`）的系统休眠策略，不强行阻止用户手动锁屏或合盖睡眠。
- 不改动 `daemon` 子任务独立运行机制，也不把锁屏本身当作 bug（用户主动锁屏或显示器熄屏是系统正常行为，本设计解决的是锁屏/后台期间 sidecar 误自杀与中断无提示问题）。
- 不重构 `MainLayout`、`SessionErrorBanner` 或 `ThreadSidebar` 的整体布局，最小化与并行任务（如 `stop-button-reliability`）的合并冲突面。

---

## 3. 详细架构与接口设计

### 3.1 模块 A：`broadcast_required_with_timeout` 保护 `reliable` 客户端

**文件**：`yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs`

- **当前行为**：`broadcast_required_with_timeout` 拉取所有 `c.feed.accepts(key)` 的 `(id, tx)`，对全部客户端统一套用 `tokio::time::timeout(timeout, tx.send(frame))`，超时或关闭一律 `guard.remove(&id)`。
- **新行为**：
  1. 在收集目标时同时拷贝 `c.reliable`：`Vec<(ClientId, bool, mpsc::Sender<Value>)>`。
  2. 对 `reliable == true` 的客户端：
     - **绝不摘除**（无论是否超时）。
     - 若在 `timeout` 内未完成入队：打印一条诊断 `tracing::warn!`（`client = id.as_str(), timeout_ms, "reliable client stalled past required_send_timeout; continuing to wait without disconnecting"`），然后继续 `tx.send(frame).await` 直到入队成功或底层通道真正 `Closed`（与 `broadcast_await` 的可靠背压语义完全对齐）。
     - 这样既保留了对桌面壳阻塞的可观测日志，又彻底杜绝摘除 `local` 引发 sidecar 自杀。
  3. 对 `reliable == false` 的客户端（WebSocket 等远端客户端）：
     - 保持既有 10s 超时摘除与重同步语义完全不变，避免慢 WebSocket 客户端拖垮全局广播。

### 3.2 模块 B：macOS App Nap 抑制与 `bridge.rs` stdout 转发可观测性

**文件**：
- `desktop/src-tauri/Cargo.toml`
- `desktop/src-tauri/src/app_nap.rs`（新增）
- `desktop/src-tauri/src/lib.rs`
- `desktop/src-tauri/src/bridge.rs`

1. **App Nap 抑制（`app_nap.rs`）**：
   - `desktop/src-tauri/Cargo.toml` 已依赖 `objc2 = "0.6"` 与 `objc2-foundation = "0.3"`（对齐 `Cargo.lock`，零新增依赖树）。仅为 `objc2-foundation` 增加 `"NSProcessInfo"`、`"NSString"` 两个 feature。
   - 新增 `desktop/src-tauri/src/app_nap.rs`：
     - `#[cfg(target_os = "macos")]`：提供 `pub struct AppNapGuard`（内部持有 `Retained<ProtocolObject<dyn NSObjectProtocol>>` 或 `Option<Retained<NSObject>>`，调用 `NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, ns_string!("yi-agent desktop sidecar IPC"))`）。`Drop` 时调用 `NSProcessInfo::processInfo().endActivity(&activity)`。
     - `#[cfg(not(target_os = "macos"))]`：提供零大小 no-op `AppNapGuard`。
     - 为什么选 `UserInitiatedAllowingIdleSystemSleep`：它关闭 App Nap 与 timer coalescing，保障后台/遮挡期间 Tauri 事件循环与 stdout 管道读取不被系统降频；同时显式 `AllowingIdleSystemSleep`，不与 `app-server` 的 `PowerGuard` 职责冲突。
   - 在 `desktop/src-tauri/src/lib.rs` 的 `run()` 桌面初始化阶段构造 `AppNapGuard` 并通过 `.manage(app_nap::AppNapGuard::acquire())` 绑定到 Tauri App 生命周期，随进程退出自动释放。
2. **`bridge.rs` stdout 转发可观测性**：
   - `forward_stdout`（`bridge.rs:1731-1778`）中将 `let _ = app.emit(...)` 改为记录限流 `eprintln!`（使用 `AtomicU64` 计数/间隔或首次与每 N 次打印），不再静默丢弃错误。

### 3.3 模块 C：服务端中断原因补全与未恢复会话暴露

**文件**：
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs`（或 `thread_store/mod.rs`）
- `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- `desktop/src/lib/generated/ThreadSummary.ts`（`ts-rs` 导出同步）

1. **崩溃恢复回放（`resume.rs:698-717`）**：
   - `TurnCompleted` 的 `error` 从 `None` 改为 `Some("Turn interrupted: app-server restarted before this turn finished".to_string())`（前端也可结合 `turn_id === "crashed"` 或通用文案本地化展示）。
   - `send(..., false)` 改为 `send(..., true)`（走可靠背压路径，杜绝恢复标记被队列满丢弃）。
2. **未点开会话的磁盘残留探测（`ThreadSummary`）**：
   - 在 `thread_store` 新增轻量方法 `pub fn has_pending_turn(&self, thread_id: &str) -> bool`：检查对应 `<thread_id>.partial.json` 是否存在且长度 > 0（不反序列化全文，O(1) `metadata` 系统调用）。
   - 在 `ThreadSummary`（`protocol_responses.rs:64-148`）新增向后兼容字段：
     ```rust
     #[serde(default, skip_serializing_if = "std::ops::Not::not")]
     #[ts(optional)]
     pub has_interrupted_turn: bool,
     ```
     - 仅当存在未恢复 `.partial.json` 且当前内存状态为 `ThreadStatus::Idle` 时置为 `true`（运行中会话的 `.partial.json` 是正常 checkpoint，不能误报为中断）。
     - `skip_serializing_if = "std::ops::Not::not"` 保证正常会话的线上 JSON 与 ETag 字节级零变化，完全向后兼容旧客户端。
   - 在 `list_all.rs` 和 `rpc/thread/content/mod.rs` 构造 `ThreadSummary` 时填充该字段。
   - 同步运行 `ts-rs` 导出测试，更新 `desktop/src/lib/generated/ThreadSummary.ts`。
3. **审批等待时客户端断连（`turn_driver.rs:781-792`）**：
   - 在发送 `TurnEvent::Finished` 和 `clear_partial` 之前，向仍在线的其它订阅者（或桌面端重连后的历史/状态）显式广播一条 `Notification::TurnCompleted { thread_id, turn_id, status: TurnStatus::Interrupted, error: Some("Turn interrupted: client disconnected while awaiting approval".to_string()), completed_at: Some(now_millis()), started_at, duration_ms }`，并调用 `store.mark_turn_completed(&thread_id)`，让未读与中断状态闭环。

### 3.4 模块 D：桌面端中断可见性（Banner + 侧边栏 + Sidecar 退出恢复）

**文件**：
- `desktop/src/components/SessionErrorBanner.tsx`
- `desktop/src/components/MainLayout.tsx`
- `desktop/src/lib/session.ts`
- `desktop/src/lib/threadStore.ts`
- `desktop/src/components/ThreadSidebar.tsx`
- `desktop/src/hooks/useNotificationRouter.ts`
- `desktop/src/lib/i18n/messages/zh/shell.ts`、`desktop/src/lib/i18n/messages/en/shell.ts`

1. **`SessionErrorBanner` 支持 `tone?: "error" | "warning"`**：
   - 默认 `"error"`（完全保持既有视觉与测试兼容）。
   - `"warning"` 使用琥珀色语义（`border-amber-500/35 bg-amber-500/10 text-amber-700 dark:text-amber-300`），用于非主动中断提示，视觉上与致命错误区分开。
2. **主会话中断提示（`session.ts` + `MainLayout.tsx`）**：
   - 在 `SessionState` 中保留既有 `lastStatus` 与 `lastError`；当收到 `turn/completed` 且 `status === "interrupted"` 时：
     - 若 `params.error` 非空，写入 `lastError`；
     - 若 `params.turn_id === "crashed"`（服务端崩溃恢复），由前端映射到本地化文案（i18n key `chat.interrupted.serverRestarted`），避免英文硬编码。
   - 在 `MainLayout.tsx:607-631` 计算 banner props：
     - 当 `current?.session.lastError` 非空时，若 `lastStatus === "interrupted"` 则 `tone = "warning"`，否则 `tone = "error"`；
     - 用户点击关闭（`onDismiss`）后清除 `lastError`（与现有 `clearSessionError` 一致）。
   - **区分用户主动点击「停止」**：用户主动点停止返回的 `turn/completed { status: "interrupted", error: null }` 不产生 `lastError`，因此不会给主动点停止的用户弹冗余横幅；只有带 `error`（如服务端重启、审批断连、sidecar 退出）的非主动中断才会展示横幅。
3. **侧边栏未恢复中断徽标（`threadStore.ts` + `ThreadSidebar.tsx`）**：
   - `ThreadSummary` 新增 `has_interrupted_turn?: boolean`。
   - `ThreadSidebar.tsx` 在会话行状态点处：当线程 `status === "idle"` 且 `has_interrupted_turn === true`（或本会话刚被 sidecar 退出中断且尚未查看）时，渲染一个清晰的琥珀色中断标记（带 `title` / `aria-label` 本地化提示「上次任务意外中断」），**即使该会话是当前选中会话或未读时间戳未更新也能看到**。
   - 用户打开该会话并完成 `thread/resume` 后（服务端 `promote_partial_strict` 会清掉 `.partial.json` 并下发 `crashed` `TurnCompleted`），下次刷新 `thread/listAll` 时侧边栏徽标自动消退，而主聊天区的 `SessionErrorBanner` 接棒提示用户。
4. **Sidecar 退出中断提示（`useNotificationRouter.ts:680-713`）**：
   - 当 `s.state === "exited"` 时，在调用 `forgetPushStatuses` 清理运行态之前，先收集当前处于 `"running"` 或 `"awaiting_approval"` 的 `threadId` 列表。
   - 对这些受影响的 `threadId`，在客户端会话状态中写入本地化的中断提示（`lastStatus = "interrupted"`、`lastError = t("chat.interrupted.sidecarExited")`）并标记侧边栏中断态；这样无论用户当前正盯着这个会话，还是重连后切回该会话，都能立刻看到明确提示。

---

## 4. 验证与测试策略

1. **Rust `yi-agent-app-server` 单元测试**：
   - `broadcast.rs`：新增测试 `broadcast_required_with_timeout_preserves_reliable_client_past_timeout`，模拟 `local`（`reliable: true`）队列满且超过 timeout 后才开始消费，验证 `local` 未被摘除、帧最终完整送达；同时验证非 `reliable` WS 客户端在同样超时下仍被摘除。
   - `resume.rs`：验证存在 `pending_turn` 时回放的 `TurnCompleted` 包含非空 `error` 且 `status == TurnStatus::Interrupted`。
   - `thread_store` & `list_all.rs`：验证存在非空 `.partial.json` 且内存状态为 `Idle` 时 `ThreadSummary.has_interrupted_turn == true`，运行中或已 promote 后为 `false`（且 JSON 中省略该键）。
   - `turn_driver.rs`：验证审批等待客户端断连路径发出 `TurnCompleted(Interrupted)` 且含非空 `error`。
   - `ts-rs` 导出测试验证 `desktop/src/lib/generated/ThreadSummary.ts` 与 Rust 定义一致。
2. **Rust `desktop/src-tauri` 单元测试与编译验证**：
   - `app_nap.rs`：macOS 下测试 `AppNapGuard::acquire()` 获取与 `Drop` 释放不 panic；非 macOS 下测试 no-op 编译通过。
   - `bridge.rs`：`cargo test` 验证既有测试全绿且 `forward_stdout` 改动无回归。
3. **Desktop Vitest 单元测试**：
   - `SessionErrorBanner.test.tsx`：验证 `tone="warning"` 与默认 `tone="error"` 的渲染与关闭行为。
   - `session.test.ts`：验证 `turn_id === "crashed"` 与带 `error` 的 `interrupted` 正确写入提示，用户主动停止（`error: null`）不触发错误横幅。
   - `ThreadSidebar` / `useNotificationRouter` 测试：验证 `has_interrupted_turn` 渲染琥珀色中断标记，以及 sidecar `exited` 时为运行中会话写入中断提示。
   - `i18nCoverage.test.ts`：验证新增中英文 key 完整对称。
4. **门禁**：
   - `yi-agent-rs/` 下 `cargo fmt --all` 与 `just ci-fast` / `just ci` 全绿；
   - `desktop/` 下 `npm test` 与 `npx tsc --noEmit` 全绿；
   - `desktop/src-tauri/` 下 `cargo check --tests` 与 `cargo test` 全绿。
