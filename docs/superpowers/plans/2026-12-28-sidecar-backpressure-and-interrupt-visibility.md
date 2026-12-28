# Sidecar 背压保护、macOS App Nap 抑制与任务中断可见性 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 彻底消除 `app-server` 因桌面壳背压被 `broadcast_required_with_timeout` 误杀自退的问题，在 macOS 桌面壳中抑制 App Nap 以保持 stdout 管道畅通，并在服务端与桌面端补全所有非主动中断（崩溃恢复、审批断连、sidecar 退出、后台未点开会话）的可见提示。

**Architecture:** 分 4 个低耦合层依次推进：(1) `yi-agent-app-server/src/broadcast.rs` 对 `reliable` 客户端实施无超时摘除的背压等待；(2) `desktop/src-tauri` 复用现有 `objc2-foundation` 依赖新增 macOS `AppNapGuard` 并为 `bridge.rs` 补齐 emit 失败日志；(3) `yi-agent-app-server` 在 `resume.rs`、`turn_driver.rs` 与 `ThreadSummary` 补全中断原因与磁盘 `.partial.json` 探测，并经 `ts-rs` 同步 TS 类型；(4) `desktop/src` 扩展 `SessionErrorBanner` warning 态、侧边栏中断徽标与 sidecar 退出受影响会话提示。

**Tech Stack:** Rust (`tokio`, `serde`, `ts-rs`, `objc2-foundation`), Tauri 2 (`desktop/src-tauri`), TypeScript / React / Vitest (`desktop/src`).

---

## Global Constraints

- **Spec 参考**：`docs/superpowers/specs/2026-12-28-sidecar-backpressure-and-interrupt-visibility-design.md`
- **禁止改动**：不得修改 `app-server` 既有的 `PowerGuard` 休眠策略；不得在 `desktop/src-tauri/Cargo.toml` 引入新的 crate 依赖树（仅开启已有 `objc2-foundation = "0.3"` 的 `"NSProcessInfo"`、`"NSString"` feature）。
- **向后兼容**：`ThreadSummary.has_interrupted_turn` 必须使用 `#[serde(default, skip_serializing_if = "std::ops::Not::not")]` 与 `#[ts(optional)]`，确保正常会话 JSON 与 ETag 零变化。
- **区分主动停止与意外中断**：用户主动点击停止按钮收到的 `turn/completed { status: "interrupted", error: null }` **不得**弹出错误/警告横幅；只有带 `error`、`turn_id === "crashed"` 或 sidecar `exited` 触发的非主动中断才展示提示。
- **分支与 CI**：在独立 worktree 分支完成开发，提交前按 `CLAUDE.md` 运行 `cargo fmt --all`、`just ci-fast` / `just ci`、`desktop` `npm test` & `npx tsc --noEmit`、`desktop/src-tauri` `cargo test`。

---

## File Map

| 文件 | 变更类型 | 职责 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs` | Modify | `broadcast_required_with_timeout` 保护 `reliable` 客户端不被超时摘除 + 回归测试 |
| `desktop/src-tauri/Cargo.toml` | Modify | 为 `objc2-foundation` 开启 `NSProcessInfo`、`NSString` feature |
| `desktop/src-tauri/src/app_nap.rs` | Create | macOS `AppNapGuard`（`UserInitiatedAllowingIdleSystemSleep`）与非 macOS no-op 实现 + 单测 |
| `desktop/src-tauri/src/lib.rs` | Modify | 注册 `mod app_nap` 并在桌面端 `run()` 中 `.manage(app_nap::AppNapGuard::acquire())` |
| `desktop/src-tauri/src/bridge.rs` | Modify | `forward_stdout` 对 `app.emit` 失败打印限流错误日志 |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs` | Modify | `crashed` `TurnCompleted` 补非空 `error` 并改为可靠发送（`blocking = true`） |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | Modify | 审批等待阶段客户端断连时显式广播 `TurnCompleted(Interrupted)` 并 `mark_turn_completed` |
| `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs` | Modify | 新增轻量 `has_pending_turn(&self, thread_id: &str) -> bool` |
| `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs` | Modify | `ThreadSummary` 新增可选 `has_interrupted_turn: bool` |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs` | Modify | 填充 `has_interrupted_turn`（仅 `Idle` 且存在 `.partial.json` 时为 `true`） |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs` | Modify | `thread/list` 同步填充 `has_interrupted_turn` |
| `desktop/src/lib/generated/ThreadSummary.ts` | Modify (generated) | 通过 `ts-rs` 测试同步生成 `has_interrupted_turn?: boolean` |
| `desktop/src/lib/i18n/messages/zh/shell.ts` | Modify | 新增中断提示中文字段 |
| `desktop/src/lib/i18n/messages/en/shell.ts` | Modify | 新增中断提示英文字段 |
| `desktop/src/components/SessionErrorBanner.tsx` | Modify | 新增 `tone?: "error" \| "warning"`（默认 `"error"`） |
| `desktop/src/lib/session.ts` | Modify | `turn_id === "crashed"` / 带 `error` 的 `interrupted` 写入可见错误原因 |
| `desktop/src/components/MainLayout.tsx` | Modify | `lastStatus === "interrupted"` 时以 `tone="warning"` 渲染 `SessionErrorBanner` |
| `desktop/src/lib/threadStore.ts` | Modify | 透传 `has_interrupted_turn` 并支持记录客户端侧 `interruptedNotice` 集合 |
| `desktop/src/components/ThreadSidebar.tsx` | Modify | 为 `has_interrupted_turn` 会话渲染琥珀色中断标记与本地化 tooltip |
| `desktop/src/hooks/useNotificationRouter.ts` | Modify | sidecar `exited` 时收集运行中/等审批会话并写入中断提示 |

---

## Task 1: `broadcast_required_with_timeout` 保护 `reliable` 客户端不被超时摘除

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs`

- [ ] **Step 1: 编写失败的回归测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs` 的 `#[cfg(test)] mod tests` 中，紧跟现有 `broadcast_required_with_timeout` 相关测试之后，添加两个测试：
1. `broadcast_required_with_timeout_preserves_reliable_client_past_timeout`：
   - 注册一个 `reliable: true` 的 `"local"` 客户端和一个 `reliable: false` 的 `"ws-slow"` 客户端；
   - 填满两者的 `CLIENT_QUEUE`（256 槽）；
   - 在后台任务里调用 `hub.broadcast_required_with_timeout(None, json!({"method":"item/completed"}), Duration::from_millis(20))`；
   - 等待 `60ms`（超过 20ms timeout）后，开始从 `"local"` 的 receiver 消费完所有 256 + 1 帧；
   - 断言：
     - 后台 `broadcast_required_with_timeout` 正常完成；
     - `"local"` 仍然 `hub.is_connected(&local_id) == true`，且收到了最后那条 `item/completed` 帧；
     - `"ws-slow"` 因非 reliable 且超时已被摘除（`hub.is_connected(&ws_id) == false`）。
2. `broadcast_required_with_timeout_does_not_hang_when_reliable_receiver_dropped`：
   - 注册 `reliable: true` 的 `"local"` 客户端并立刻 `drop(rx)`；
   - 调用 `hub.broadcast_required_with_timeout(None, json!({"method":"item/completed"}), Duration::from_millis(20))`；
   - 断言调用立即返回（不死等）。

- [ ] **Step 2: 运行测试验证当前实现失败**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(broadcast_required_with_timeout_preserves_reliable)'
```
Expected: FAIL（当前实现在 20ms 超时后会把 `"local"` 从 `clients` 中摘除，导致 `is_connected` 为 `false` 且收不到最后那一帧）。

- [ ] **Step 3: 修改 `broadcast_required_with_timeout` 区分 `reliable`**

编辑 `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:309-351`：
```rust
    pub async fn broadcast_required_with_timeout(
        &self,
        key: Option<&str>,
        frame: Value,
        timeout: std::time::Duration,
    ) {
        let targets: Vec<(ClientId, bool, mpsc::Sender<Value>)> = {
            let guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .iter()
                .filter(|(_, c)| c.feed.accepts(key))
                .map(|(id, c)| (id.clone(), c.reliable, c.tx.clone()))
                .collect()
        };
        let results = futures::future::join_all(targets.into_iter().map(|(id, reliable, tx)| {
            let frame = frame.clone();
            async move {
                if reliable {
                    // reliable（本地 stdio）客户端绝不可因背压超时摘除：
                    // 摘除 local 会导致主循环写响应拿到 Closed，整个 sidecar 异常退出。
                    // 先等待 timeout，若仍未入队则打印诊断日志，随后继续等待直到入队或通道关闭。
                    match tokio::time::timeout(timeout, tx.reserve()).await {
                        Ok(Ok(permit)) => {
                            permit.send(frame);
                            return (id, reliable, tx, None);
                        }
                        Ok(Err(_)) => return (id, reliable, tx, Some("closed")),
                        Err(_) => {
                            tracing::warn!(
                                client = id.as_str(),
                                timeout_ms = timeout.as_millis() as u64,
                                "reliable client stalled past required_send_timeout; continuing to wait without disconnecting"
                            );
                            let failure = match tx.send(frame).await {
                                Ok(()) => None,
                                Err(_) => Some("closed"),
                            };
                            return (id, reliable, tx, failure);
                        }
                    }
                }
                let failure = match tokio::time::timeout(timeout, tx.send(frame)).await {
                    Ok(Ok(())) => None,
                    Ok(Err(_)) => Some("closed"),
                    Err(_) => Some("timeout"),
                };
                (id, reliable, tx, failure)
            }
        }))
        .await;

        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        for (id, reliable, tx, failure) in results {
            let Some(reason) = failure else {
                continue;
            };
            if reliable {
                // reliable 客户端即使底层通道已关闭，也交由主循环自然收尾，不在广播路径主动摘除。
                continue;
            }
            if guard.get(&id).is_some_and(|c| c.tx.same_channel(&tx)) {
                guard.remove(&id);
                tracing::warn!(
                    client = id.as_str(),
                    reason,
                    timeout_ms = timeout.as_millis() as u64,
                    "final material not admitted; disconnecting for recovery"
                );
            }
        }
    }
```

- [ ] **Step 4: 运行 `broadcast` 全部测试验证通过**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(broadcast)'
```
Expected: PASS（新增与既有 `broadcast` 测试全绿）。

- [ ] **Step 5: 提交 Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs
git commit -m "fix(app-server): never disconnect reliable stdio client on broadcast timeout"
```

---

## Task 2: macOS App Nap 抑制（`AppNapGuard`）与 `bridge.rs` stdout 日志可观测性

**Files:**
- Modify: `desktop/src-tauri/Cargo.toml`
- Create: `desktop/src-tauri/src/app_nap.rs`
- Modify: `desktop/src-tauri/src/lib.rs`
- Modify: `desktop/src-tauri/src/bridge.rs`

- [ ] **Step 1: 为 `objc2-foundation` 开启 `NSProcessInfo` 和 `NSString` feature**

编辑 `desktop/src-tauri/Cargo.toml:74`：
```toml
objc2-foundation = { version = "0.3", features = ["NSGeometry", "NSProcessInfo", "NSString", "objc2-core-foundation"] }
```

- [ ] **Step 2: 新增 `desktop/src-tauri/src/app_nap.rs` 并带单元测试**

创建 `desktop/src-tauri/src/app_nap.rs`：
```rust
//! macOS App Nap 抑制守护。
//!
//! 桌面壳在后台或屏幕被遮挡时若被 macOS App Nap 节流，会拖慢 `bridge.rs`
//! 消费 sidecar stdout 管道的速度，进而反压 `app-server` 出口队列。
//! 这里声明 `NSActivityUserInitiatedAllowingIdleSystemSleep`：
//! - 禁止 App Nap 与定时器合并，保证 sidecar stdio 转发实时；
//! - 显式 `AllowingIdleSystemSleep`，不越权阻止系统空闲休眠（系统休眠策略
//!   仍由 `app-server` 侧的 `PowerGuard` 统一管理）。

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::{NSObject, ProtocolObject};
    use objc2_foundation::{ns_string, NSActivityOptions, NSObjectProtocol, NSProcessInfo};

    /// 进程级 App Nap 抑制令牌；随 Tauri App 生命周期存活并在 Drop 时释放。
    pub struct AppNapGuard {
        // `Retained<ProtocolObject<dyn NSObjectProtocol>>` 不是 Send+Sync，
        // 但 macOS 的 `endActivity:` 线程安全且仅在进程退出 Drop 时调用一次。
        activity: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    }

    // SAFETY: `beginActivityWithOptions:reason:` 返回的 opaque activity token
    // 仅保存并在 Drop 时传回 `NSProcessInfo.processInfo.endActivity:`，
    // Apple Foundation 文档保证 `NSProcessInfo` activity API 线程安全。
    unsafe impl Send for AppNapGuard {}
    unsafe impl Sync for AppNapGuard {}

    impl AppNapGuard {
        pub fn acquire() -> Self {
            let info = NSProcessInfo::processInfo();
            let reason = ns_string!("yi-agent desktop sidecar IPC");
            let activity = info.beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                reason,
            );
            Self {
                activity: Some(activity),
            }
        }
    }

    impl Drop for AppNapGuard {
        fn drop(&mut self) {
            if let Some(activity) = self.activity.take() {
                let info = NSProcessInfo::processInfo();
                // SAFETY: `activity` 由同进程的 `beginActivityWithOptions_reason` 返回。
                unsafe {
                    info.endActivity(&activity);
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub struct AppNapGuard;

    impl AppNapGuard {
        pub fn acquire() -> Self {
            Self
        }
    }
}

pub use imp::AppNapGuard;

#[cfg(test)]
mod tests {
    use super::AppNapGuard;

    #[test]
    fn acquire_and_drop_succeeds() {
        let guard = AppNapGuard::acquire();
        drop(guard);
    }
}
```
> 实施时注意：若 `objc2-foundation 0.3` 中 `beginActivityWithOptions_reason` 或 `endActivity` 的精确签名（例如参数是否要求 `&NSObject` 或是否 `unsafe`）略有差异，以 `cargo check --tests` 编译器提示为准微调类型转换，保持语义完全一致。

- [ ] **Step 3: 在 `desktop/src-tauri/src/lib.rs` 接入 `AppNapGuard`**

1. 在 `desktop/src-tauri/src/lib.rs` 顶部模块列表加入：
   ```rust
   #[cfg(desktop)]
   mod app_nap;
   ```
2. 在 `run()` 的 `#[cfg(desktop)]` builder 链中加入 `.manage(app_nap::AppNapGuard::acquire())`。

- [ ] **Step 4: 在 `desktop/src-tauri/src/bridge.rs` 为 `forward_stdout` 补齐 `app.emit` 失败限流日志**

查看 `desktop/src-tauri/src/bridge.rs:1750-1778`，将 `let _ = app.emit(...)` 替换为：
```rust
static EMIT_ERR_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
if let Err(err) = app.emit(event_name, payload) {
    let n = EMIT_ERR_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n == 1 || n % 100 == 0 {
        eprintln!("[sidecar] failed to emit {event_name} (count={n}): {err}");
    }
}
```
（如文件内有多处 `forward_stdout` emit，统一使用该辅助函数 `emit_with_log`。）

- [ ] **Step 5: 运行 `desktop/src-tauri` 测试验证编译与单测**

Run:
```bash
cd desktop/src-tauri && cargo test --lib
```
Expected: PASS（含 `app_nap::tests::acquire_and_drop_succeeds` 与 `bridge` 全部单测）。

- [ ] **Step 6: 提交 Task 2**

```bash
git add desktop/src-tauri/Cargo.toml desktop/src-tauri/src/app_nap.rs desktop/src-tauri/src/lib.rs desktop/src-tauri/src/bridge.rs
git commit -m "fix(desktop): inhibit macOS App Nap and log sidecar emit failures"
```

---

## Task 3: 服务端 `resume.rs` 与 `turn_driver.rs` 补全中断原因与可靠发送

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`

- [ ] **Step 1: 为 `resume.rs` 的 `crashed` `TurnCompleted` 补全测试与实现**

1. 先查看 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs` 或对应测试文件中对 `turn_id == "crashed"` 的断言：
   ```bash
   rg -n '"crashed"' yi-agent-rs/crates/yi-agent-app-server/
   ```
2. 修改 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:698-717`：
   - 将 `error: None` 改为 `error: Some("Turn interrupted: server restarted before completion".to_string())`；
   - 将 `send(..., false)` 改为 `send(..., true)`（确保崩溃恢复标记走可靠通道，不被背压丢弃）。
3. 更新/新增测试，断言 `pending_turn == true` 回放出的 `TurnCompleted` 满足：
   - `turn_id == "crashed"`
   - `status == TurnStatus::Interrupted`
   - `error.as_deref().is_some_and(|e| !e.is_empty())`

- [ ] **Step 2: 修复 `turn_driver.rs:781-792` 审批等待客户端断连静默退出**

查看 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:780-795` 及同文件中如何构造/广播 `Notification::TurnCompleted`（参考附近 `turn/completed` 广播代码，复用 `started_at` 与 `duration_ms` 计算）：
- 在 `if !hub.is_connected(&client)` 分支中，在 `turn_tx.send(finished_event(...))` 之前：
  1. 构造 `Notification::TurnCompleted`：
     - `thread_id: thread_id.clone()`
     - `turn_id: turn_id.clone()`
     - `status: TurnStatus::Interrupted`
     - `error: Some("Turn interrupted: client disconnected while awaiting approval".to_string())`
     - `completed_at: Some(now_millis)`
     - `started_at` / `duration_ms` 按当前 turn 实际值填充
  2. 通过 `hub.broadcast_await(Some(&thread_id), frame).await` 发送给仍在线的其它订阅者；
  3. 调用 `store.mark_turn_completed(&thread_id)`（若失败打 stderr 日志，不阻断清理）。
- 在 `turn_driver` 相关测试中新增/扩展测试，验证审批等待期间发起客户端断连时，同 thread 的其它订阅者会收到 `turn/completed`（`status == "interrupted"`, `error` 非空）。

- [ ] **Step 3: 运行相关测试验证通过**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(resume) | test(turn_driver) | test(crashed)'
```
Expected: PASS。

- [ ] **Step 4: 提交 Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs
git commit -m "fix(app-server): emit explicit error on crashed resume and approval disconnect"
```

---

## Task 4: `ThreadSummary.has_interrupted_turn` 暴露后台未恢复会话并同步 TS 类型

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs`
- Modify: `desktop/src/lib/generated/ThreadSummary.ts`

- [ ] **Step 1: 在 `thread_store/turns.rs` 添加 `has_pending_turn` 并写单测**

1. 查看 `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs` 中 `.partial.json` 路径计算函数（如 `partial_path`）。
2. 添加方法：
   ```rust
   /// 低成本判断磁盘上是否存在未恢复的 partial checkpoint（仅做 `metadata` 检查，不反序列化全文）。
   pub fn has_pending_turn(&self, thread_id: &str) -> bool {
       let path = self.partial_path(thread_id);
       std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false)
   }
   ```
3. 在 `thread_store` 单测中验证：无 partial 返回 `false`；写入 checkpoint 后返回 `true`；`clear_partial` 或 `promote_partial_strict` 后返回 `false`。

- [ ] **Step 2: 在 `ThreadSummary` 新增向后兼容字段并填充到 `list_all` / `thread/list`**

1. 编辑 `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs`：
   - 在 `ThreadSummary` 末尾新增：
     ```rust
     // 仅当会话处于 Idle 且磁盘残留未恢复的 `.partial.json` 时为 true；
     // false 时省略该键，保持正常会话线上 JSON 与 ETag 字节级兼容。
     #[serde(default, skip_serializing_if = "std::ops::Not::not")]
     #[ts(optional)]
     pub has_interrupted_turn: bool,
     ```
   - `ThreadSummary::from_meta` 默认置 `has_interrupted_turn: false`，并新增链式辅助方法：
     ```rust
     pub(crate) fn with_interrupted_turn(mut self, has_interrupted_turn: bool) -> Self {
         self.has_interrupted_turn = has_interrupted_turn;
         self
     }
     ```
2. 编辑 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs` 与 `mod.rs`：
   - 在构造 `ThreadSummary` 处：
     ```rust
     let interrupted = matches!(status, ThreadStatus::Idle) && store.has_pending_turn(&m.thread_id);
     ThreadSummary::from_meta(&m, status).with_interrupted_turn(interrupted)
     ```
3. 新增单元测试：
   - 序列化测试：`has_interrupted_turn == false` 时 JSON 中**不包含** `"has_interrupted_turn"` 键；为 `true` 时包含 `"has_interrupted_turn": true`。
   - `list_all` 测试：存在 `.partial.json` 且内存状态为 `Idle` 时返回 `has_interrupted_turn: true`；状态为 `Running` 时返回 `false`（省略）。

- [ ] **Step 3: 同步 `ts-rs` 生成的 `ThreadSummary.ts` 并跑 crate 测试**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(export_bindings) | test(protocol_responses) | test(list_all) | test(thread_store)'
```
确认 `desktop/src/lib/generated/ThreadSummary.ts` 已自动更新包含 `has_interrupted_turn?: boolean`。

- [ ] **Step 4: 提交 Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs \
        desktop/src/lib/generated/ThreadSummary.ts
git commit -m "feat(app-server): expose has_interrupted_turn on ThreadSummary for unrecovered sessions"
```

---

## Task 5: 桌面端主会话中断提示（`SessionErrorBanner` warning 态 + `session.ts` + `MainLayout.tsx` + i18n）

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/components/SessionErrorBanner.tsx`
- Modify: `desktop/src/components/SessionErrorBanner.test.tsx`
- Modify: `desktop/src/lib/session.ts`
- Modify: `desktop/src/components/MainLayout.tsx`

- [ ] **Step 1: 添加中英文 i18n 文案**

在 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts` 中新增以下对称 key（放在 `chat.error.*` 附近）：
- `zh`:
  - `"chat.interrupted.serverRestarted": "本轮任务因服务重启而意外中断，未全部完成。"`
  - `"chat.interrupted.sidecarExited": "后台服务意外重启，正在进行的任务已中断。"`
  - `"sidebar.thread.interruptedTooltip": "上次任务意外中断"`
- `en`:
  - `"chat.interrupted.serverRestarted": "This turn was interrupted unexpectedly because the server restarted before completion."`
  - `"chat.interrupted.sidecarExited": "The background service restarted unexpectedly and interrupted the running task."`
  - `"sidebar.thread.interruptedTooltip": "Previous task was interrupted unexpectedly"`

- [ ] **Step 2: 扩展 `SessionErrorBanner` 支持 `tone?: "error" | "warning"` 并写单测**

1. 在 `desktop/src/components/SessionErrorBanner.tsx` 的 `SessionErrorBannerProps` 中新增：
   ```ts
   /** 语义色调：默认 error（红色），warning（琥珀色）用于非主动中断提示。 */
   tone?: "error" | "warning";
   ```
   - 当 `tone === "warning"` 时使用琥珀色样式类（`border-amber-500/35 bg-amber-500/10 text-amber-700 dark:text-amber-300`），容器保留 `data-testid="session-error-banner"` 并新增 `data-tone={tone}` 方便测试断言。
2. 在 `desktop/src/components/SessionErrorBanner.test.tsx` 添加测试用例验证：
   - 默认 `data-tone="error"`；
   - 传入 `tone="warning"` 时渲染 `data-tone="warning"` 且可正常触发 `onDismiss`。

- [ ] **Step 3: 更新 `session.ts` 与 `MainLayout.tsx`**

1. 查看 `desktop/src/lib/session.ts:1220-1240` 中 `turn/completed` 处理：
   - 当 `params.status === "interrupted"`：
     - 若 `params.turn_id === "crashed"`，将 `lastError` 设为特殊标识或优先使用 `params.error`（建议：若 `params.turn_id === "crashed"`，设 `lastError = "__crashed_interrupted__"` 并在 `MainLayout` 经 `t("chat.interrupted.serverRestarted")` 渲染，或者直接在 `session.ts` 保留 `lastInterruptedReason: "crashed" | "sidecar_exited" | null`，避免纯状态模块耦合 i18n）。
     - 若 `params.error` 非空，设 `lastError = params.error`；
     - 若 `params.error == null && params.turn_id !== "crashed"`（用户主动点击停止），保持 `lastError = null`，不弹横幅。
2. 在 `desktop/src/components/MainLayout.tsx:607-631`：
   - 计算展示文本与 tone：
     - 若 `current?.session.lastError === "__crashed_interrupted__"`（或 `lastInterruptedReason === "crashed"`），展示 `t("chat.interrupted.serverRestarted")`，`tone="warning"`；
     - 若 `current?.session.lastError === "__sidecar_exited__"`（或 `lastInterruptedReason === "sidecar_exited"`），展示 `t("chat.interrupted.sidecarExited")`，`tone="warning"`；
     - 否则若 `current?.session.lastError` 非空，直接展示 `lastError`，当 `current?.session.lastStatus === "interrupted"` 时 `tone="warning"`，否则 `tone="error"`。
   - `onDismiss` 同时清除 `lastError` 与 `lastInterruptedReason`。
3. 在 `desktop/src/lib/session.test.ts` 添加单元测试覆盖：
   - `turn_id === "crashed"` 触发中断提示；
   - `status === "interrupted"` 且 `error: "client disconnected..."` 写入 `lastError`；
   - `status === "interrupted"` 且 `error: null`（普通 `turn_id`）不触发提示。

- [ ] **Step 4: 运行前端相关测试**

Run:
```bash
cd desktop && npx vitest run src/components/SessionErrorBanner.test.tsx src/lib/session.test.ts src/lib/i18n/i18nCoverage.test.ts
```
Expected: PASS。

- [ ] **Step 5: 提交 Task 5**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts \
        desktop/src/lib/i18n/messages/en/shell.ts \
        desktop/src/components/SessionErrorBanner.tsx \
        desktop/src/components/SessionErrorBanner.test.tsx \
        desktop/src/lib/session.ts \
        desktop/src/lib/session.test.ts \
        desktop/src/components/MainLayout.tsx
git commit -m "feat(desktop): show warning banner for unexpected turn interruptions"
```

---

## Task 6: 侧边栏未恢复中断徽标与 Sidecar 退出受影响会话提示 + 最终全量验证

**Files:**
- Modify: `desktop/src/lib/threadStore.ts`
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`

- [ ] **Step 1: `threadStore.ts` 透传 `has_interrupted_turn` 与客户端侧中断集合**

查看 `desktop/src/lib/threadStore.ts` 中 `ThreadSummary` 合并、状态清理（`forgetPushStatuses`）和选中会话逻辑：
- 新增轻量状态集合 `clientInterruptedIds: Set<string>`（与服务端 `has_interrupted_turn` 取并集），提供两个 action：
  - `markThreadsInterrupted(threadIds: string[])`：sidecar `exited` 时把原本处于 `running` / `awaiting_approval` 的会话记入集合；
  - `clearThreadInterrupted(threadId: string)`：用户点开会话查看或新 turn 启动时清除客户端侧标记。
- 确保 `thread/listAll` 刷新时保留服务端返回的 `has_interrupted_turn` 字段。

- [ ] **Step 2: `ThreadSidebar.tsx` 渲染未恢复中断徽标**

查看 `desktop/src/components/ThreadSidebar.tsx:1710-1735` 状态点渲染逻辑：
- 当会话处于 `idle` 且（`thread.has_interrupted_turn === true` 或在 `clientInterruptedIds` 中）时，渲染一个清晰的琥珀色状态点（如 `bg-amber-500`、`data-testid="thread-interrupted-dot"`、`title={t("sidebar.thread.interruptedTooltip")}`、`aria-label={t("sidebar.thread.interruptedTooltip")}`），**不受「当前选中会话不显示未读点」的过滤限制**。

- [ ] **Step 3: `useNotificationRouter.ts` 在 sidecar `exited` 时为运行中会话写入中断提示**

查看 `desktop/src/hooks/useNotificationRouter.ts:680-715`：
- 在 `s.state === "exited"` 分支中、调用 `forgetPushStatuses` 之前：
  1. 扫描当前 store 中状态为 `"running"` 或 `"awaiting_approval"` 的 `threadId` 列表 `affectedIds`；
  2. 若 `affectedIds.length > 0`：
     - 调用 `markThreadsInterrupted(affectedIds)`；
     - 对 `affectedIds` 中已在客户端 `sessions` map 中打开的会话（特别是当前活跃会话），写入 `lastStatus = "interrupted"` 与 `lastInterruptedReason = "sidecar_exited"`（复用 Task 5 的本地化 warning banner 机制）。

- [ ] **Step 4: 补充单元测试**

在对应测试文件（`desktop/src/lib/threadStore.test.ts`、`desktop/src/components/ThreadSidebar.test.tsx`、`desktop/src/hooks/useNotificationRouter.test.ts` 中已有的测试文件，先用 `glob` 确认文件名）补充断言：
1. `ThreadSummary.has_interrupted_turn === true` 时，即使该会话是当前选中会话，侧边栏仍渲染 `data-testid="thread-interrupted-dot"`；
2. sidecar 状态变为 `"exited"` 时，原本 `"running"` 的会话被记入中断集合并写入中断提示，而原本 `"idle"` 的会话不受影响。

- [ ] **Step 5: 提交 Task 6**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/components/ThreadSidebar.tsx desktop/src/hooks/useNotificationRouter.ts
# 同时 git add 修改/新增的测试文件
git commit -m "feat(desktop): surface unrecovered interrupted threads in sidebar and on sidecar exit"
```

- [ ] **Step 6: 最终全量验证（符合 `CLAUDE.md` 门禁）**

依次运行并确认全部通过：
```bash
# 1. Rust 格式化与工作区 CI
cd yi-agent-rs && cargo fmt --all && just ci-fast

# 2. Tauri 桌面壳测试
cd ../desktop/src-tauri && cargo test --lib

# 3. 前端类型检查与全部 Vitest 测试
cd .. && npx tsc --noEmit && npm test
```
Expected: 全部 0 error / 0 fail。合并到 `main` 前再在 `yi-agent-rs/` 下跑一次 `just ci` 全绿。
