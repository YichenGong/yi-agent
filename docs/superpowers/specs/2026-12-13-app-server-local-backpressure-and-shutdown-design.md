# App-server 本地必达帧有界背压与优雅退出防卡死设计

Date: 2026-12-13
Baseline: 07fb1a5e
Supersedes (partially): `docs/superpowers/specs/2026-11-11-app-server-reliability-design.md` Invariant 5

## 背景与根因

2026-12-13 22:18 CST 发生一次 macOS 桌面端全部活跃会话同时中断、且约 69 秒后 sidecar 才重启的线上事故。取证确认由两条独立缺陷串联触发：

1. **瞬时满队列误杀本地 `local` stdio 连接**：
   - 桌面端 `ClientId::local()` 默认为 `Feed::All`（接收所有会话的高频逐字 delta 与 bash 输出），共享一个容量 `CLIENT_QUEUE = 256` 的 mpsc 出站队列（`yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:15`）。
   - `write_notification`（`yi-agent-rs/crates/yi-agent-app-server/src/server/rpc_io.rs:197-206`）将 6 类必达内容帧（`ItemStarted` / `ItemCompleted` / `ItemsCompleted` / `TurnStarted` / `InterjectionsReturned` / `TurnRetry`）路由到 `hub.broadcast_required(key, frame)`。
   - `broadcast_required`（`broadcast.rs:296-311`）采用同步非阻塞 `try_send`，无视 `client.reliable == true`。多会话并发输出瞬间打满 256 格队列时，`try_send` 立即返回 `Full`，直接摘除 `local`（日志：`final material not admitted; disconnecting for recovery | client="local"`）。
   - 主循环 `local_health` 每 200ms 轮询 `hub.is_connected(&ClientId::local())`（`server/transport/mod.rs:491-503`），发现断连后返回致命错误，终止整个 `app-server` 进程，内存中所有活跃会话同时中断。

2. **`app-server` 退出时被 `tokio::runtime::Runtime::drop` 无限阻塞**：
   - `run_app_server`（`yi-agent-rs/crates/yi-agent/src/main.rs:396-445`）在 `rt.block_on(...)` 返回后直接走 `Runtime::drop`。
   - `tokio::io::stdin()` 内部依赖 `spawn_blocking` 线程阻塞在 `read(0)` 上；当桌面端此时没有新输入写入 stdin，`Runtime::drop` 会一直等待该阻塞线程退出（本次耗时 69 秒，直到桌面端下一次 stdin 活动或超时才真正退出并被 `desktop/src-tauri/src/bridge.rs` 监督循环重启）。
   - 同理，`scoped.rs:482` 在退出收尾时无界 `let _ = pump.await;`，若 stdout 管道本身阻塞导致 `pump_stdout` 无法排空，也会卡住 `block_on` 返回。

## 目标与非目标

### 目标

1. 消除多会话高并发输出导致 256 格出站队列瞬时满载时误杀 `local` 连接（及全部会话中断）的问题。
2. 保留“必达内容帧不能在假装连接健康的情况下静默丢失”的可靠性不变量：若消费端在有界预算内确实停滞或通道已关闭，仍显式断开该客户端触发重连恢复。
3. 保证 `app-server` 在 `serve()` 返回（正常 EOF 或错误退出）后总能在有界时间内退出进程，不被 `tokio::io::stdin()` 阻塞线程或卡死的 stdout 出口泵拖住。

### 非目标

- 不改变 `CLIENT_QUEUE = 256` 的队列容量。
- 不拆分为“必达帧 / delta”双出站队列（避免同一会话内 `ItemDelta` 与 `ItemCompleted` 跨通道乱序）。
- 不改变高频 delta（`broadcast_for`）的非阻塞投递策略，不改变订阅过滤（`Feed`）与线协议格式。
- 不修改正在运行的桌面 App 二进制或触发部署重启。

## 设计方案

### 1. 修订 `2026-11-11` 不变量 5：`broadcast_required` 改为异步有界背压

原 `2026-11-11-app-server-reliability-design.md` 不变量 5 要求必达帧采用零等待 `try_send` 并在满队列时立刻断开（"no new driver wait is added"）。该假设在单会话低频场景成立，但在多会话并发流式输出（桌面端 `Feed::All`）下会把几毫秒可排空的瞬时拥塞误判为连接死亡。

**新契约**：
- `Broadcaster` 新增内部可配超时辅助方法 `broadcast_required_with_timeout(&self, key: Option<&str>, frame: Value, timeout: Duration)`（`pub(crate)` 或 `pub` 供测试注入短超时），公开方法 `pub async fn broadcast_required(&self, key: Option<&str>, frame: Value)` 默认使用 `REQUIRED_SEND_TIMEOUT = Duration::from_secs(10)`（与现有 `WS_SEND_TIMEOUT = 10s` 对齐）。
- 投递流程与 `broadcast_await` 同构：
  1. 在注册表锁内快照所有 `client.feed.accepts(key)` 命中的 `(ClientId, mpsc::Sender<Value>)`（不区分 `reliable`，均走有界等待，防止对端真假死时永久卡死 `turn_driver`）。
  2. 释放注册表锁，用 `futures::future::join_all` 并发对每个目标执行 `tokio::time::timeout(timeout, tx.send(frame.clone())).await`。
  3. 重新加锁处理未送达（超时或 `Closed`）的目标：仅当 `guard.get(&id).is_some_and(|c| c.tx.same_channel(&tx))` 时才 `guard.remove(&id)`，避免误删等待期间同 id 重新注册的连接；并记录 `WARN`（含 `client = id.as_str()`、区分 `reason = "timeout"` / `"closed"` 与 `timeout_ms`）。
- `write_notification`（`yi-agent-rs/crates/yi-agent-app-server/src/server/rpc_io.rs:206`）已经是 `async fn`，直接改为 `hub.broadcast_required(key, frame).await;`。
- 订阅过滤语义保持不变：未命中 `Feed` 的客户端即使队列已满也不会被等待或驱逐。
- `broadcast_for`（delta 流）保持同步非阻塞不变；`broadcast_await`（List/Global 负载帧与历史回放）与 `reply`（定向响应）保持既有语义不变。

### 2. 有界 `pump_stdout` 收尾等待（`scoped.rs`）

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs:481-482`：
- 定义常量 `const STDOUT_PUMP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);`（并提取可测辅助函数 `drain_stdout_pump(pump: JoinHandle<()>, timeout: Duration)`）。
- `hub.unregister(&local)` 关闭出站 channel 后，等待 `tokio::time::timeout(STDOUT_PUMP_DRAIN_TIMEOUT, &mut pump).await`：
  - 若在 2 秒内正常排空并退出，保持原有“EOF 前最后响应写完才退出”的语义。
  - 若超时仍未退出（说明 stdout 管道已被对端卡死），记录 `WARN` 并 `pump.abort()`，确保 `serve_stdio*` 一定能返回，不拖死进程退出。

### 3. `run_app_server` 有界关闭 Tokio Runtime（`main.rs`）

在 `yi-agent-rs/crates/yi-agent/src/main.rs:390-446`：
- 定义常量 `const APP_SERVER_RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);`（提取纯辅助函数 `shutdown_app_server_runtime(rt: tokio::runtime::Runtime, timeout: Duration)` 便于单元测试）。
- `run_app_server` 中所有 `AppServerMode`（`Stdio` / `Ws` / `PureRelay` / `StdioWithRelay`）在 `let res = rt.block_on(...);` 返回后，显式调用 `rt.shutdown_timeout(APP_SERVER_RUNTIME_SHUTDOWN_TIMEOUT);`，再返回 `res`。
- 这样即使 `tokio::io::stdin()` 的 `spawn_blocking` 线程仍卡在 `read(0)`，进程最多等待 2 秒即可退出，立刻把控制权交还 `desktop/src-tauri/src/bridge.rs` 的监督循环（200ms 起步退避重启），将恢复时间从 69+ 秒降到 2 秒以内。

## 边界情况与错误处理

1. **瞬时满队列（正常高负载）**：`local` 队列 256 格被 delta 填满时，`broadcast_required` 等待 `pump_stdout` 消费；通常毫秒级内腾出空位，必达帧按顺序入队，不丢帧、不断连。
2. **消费端真实假死（超时）**：`rx` 持续超过 10 秒不被消费（管道阻塞或桌面端冻结），`broadcast_required` 超时后仅摘除该客户端（`same_channel` 校验防误删重连实例）并打印带原因的 `WARN`。若被摘除的是 `local`，主循环 200ms 内触发断连退出；`scoped.rs` 最多等 2 秒排空 stdout、`main.rs` 最多等 2 秒关闭 runtime，总退出时间 <= 4.2 秒，随后由宿主拉起新 sidecar 并通过历史回放恢复终态。
3. **出口通道已关闭（`Closed`）**：`tx.send().await` 立即返回 `Err`（零超时等待），立刻摘除并打印 `reason = "closed"`。
4. **多客户端独立性**：一个慢 WS 客户端超时阻塞不会阻挡 `local` 或其他健康 WS 客户端（`join_all` 并发等待）；未订阅该 `thread_id` 的满队列客户端不受影响。
5. **优雅 EOF 排空**：正常桌面端关闭 stdin（EOF）时，`stdout` 可写，2 秒内完全排空最后响应帧后正常退出，不丢末尾响应。

## 验收与测试策略

所有测试均不依赖真实 LLM API，遵循 TDD（先红后绿）：

1. **`broadcast.rs` 单元测试**：
   - `broadcast_required_waits_for_backpressure_and_delivers_when_drained`：灌满 `CLIENT_QUEUE`（256 帧），并发调用 `broadcast_required_with_timeout(..., 2s)`，100ms 后开始排空 `rx`，断言必达帧成功送达且 `hub.is_connected(&local)` 保持 `true`（同时覆盖 `reliable = true` 与 `false`）。
   - `broadcast_required_disconnects_on_timeout_when_stalled`：灌满 `CLIENT_QUEUE` 且不消费 `rx`，使用短超时（如 50ms）调用 `broadcast_required_with_timeout`，断言超时后客户端被摘除（`!hub.is_connected(&id)`），不永久挂死，且不误删未订阅的满队列客户端。
   - `broadcast_required_disconnects_immediately_when_receiver_closed`：关闭 `rx` 后调用 `broadcast_required`，断言无需等到 10s 即刻返回并摘除客户端。
   - `broadcast_required_does_not_evict_reconnected_same_id`：等待超时期间同 `ClientId` 重新注册新 channel，断言超时收尾不会误删新连接。
   - 更新既有测试 `broadcast.rs:790-824`（`final_material_is_delivered_or_disconnects_on_full_queue`）与 `required_content_preserves_subscription_filtering`，适配 `async` 接口并避免在单测中白等 10 秒。
2. **`scoped.rs` 单元测试**：
   - `drain_stdout_pump_completes_within_timeout`：可正常排空的 pump 任务在超时前顺利完成。
   - `drain_stdout_pump_aborts_stalled_pump_after_timeout`：模拟永不返回的 pump 任务，用短超时（50ms）调用 `drain_stdout_pump`，断言在超时边界内返回且任务被 abort。
3. **`main.rs` 单元测试**：
   - `shutdown_app_server_runtime_returns_within_timeout_with_stuck_blocking_task`：在独立 `Runtime` 里 `spawn_blocking` 一个睡眠 30 秒的任务（模拟阻塞在 `read(0)` 的 stdin 线程），调用 `shutdown_app_server_runtime(rt, Duration::from_millis(100))`，断言在 1 秒内返回，不被阻塞任务无限卡住。
4. **集成与门禁验证**：
   - `cd yi-agent-rs && just test-crate yi-agent-app-server`
   - `cd yi-agent-rs && just test-crate yi-agent`
   - `cd yi-agent-rs && cargo fmt --all && just ci`
   - 同步更新 `docs/project-management/yi-agent-app-server.md` 与 `docs/project-management/README.md`。
