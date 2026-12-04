# `lead_send_message` 运行中改为插话并入当前轮（含竞态自动降级）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让项目组长调用 `lead_send_message` 给正在运行中的普通会话补发消息时，像用户 mid-turn 插话一样立刻在前端可见并并入当前轮；若遇并发竞态（轮次刚结束/被取消/未消耗）则由服务端自动降级为新开一轮，绝不丢消息也不退回输入框；同时根治热空闲普通会话绕过 `prepare_turn_core` 不发开场帧的既有缺口。

**Architecture:**
- **协议与前端**：新增 `Notification::InterjectionQueued`（`turn/interjectionQueued`，`Delivery::Content`）及对应 TS binding；桌面端 `Session.apply()` 复用 `addUserMessage(text)` 立刻渲染本地乐观气泡（不推进 `lastServerItemId`），服务端 `UserInterjection` 或降级新轮 `UserMessage` 到达时按现有 `session.ts:915-925` 就地替换去重。
- **背压与投递分流**：`ThreadSession` 新增 `in_flight_interjections: Arc<AtomicUsize>` 对齐 `yi_agent_core::Inbox::CAPACITY`（16）；`deliver_prompt_to_thread` 对 `!is_lead_target` 区分热运行中（插话 + 广播 `InterjectionQueued`）与热空闲（统一走 `prepare_turn_core` + 宣告开场帧），`is_lead_target == true` 维持既有排队与无帧契约。
- **竞态兜底**：`InterjectionRequest` 新增 `fallback_to_new_turn: bool` 与 `counted: bool`；`TurnEvent` 新增 `FallbackPrompt { thread_id, text }`；`run_thread_driver` 在空闲到达、运行中未命中或 `AgentEvent::InterjectionsReturned` 时对 `fallback_to_new_turn == true` 的请求抑制 `turn/interjectionsReturned`，改为在 `Finished` 后发送 `TurnEvent::FallbackPrompt`，主循环收到后复用 `ServeLauncher::deliver_prompt_to_thread(is_lead_target=false)` 自动新开一轮。

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio`, `ts-rs`), TypeScript (`desktop`, `vitest`), `just` (`just bindings-check`, `just ci`).

**Design Spec:** `docs/superpowers/specs/2026-12-04-lead-send-message-mid-turn-interjection-design.md`

---

### 文件清单（预先对齐）

**后端 Rust（`yi-agent-rs/crates/yi-agent-app-server/`）：**
- Modify: `src/protocol.rs` — 新增 `Notification::InterjectionQueued` 及其 `thread_key()` 臂。
- Modify: `src/session.rs` — 扩展 `InterjectionRequest`（`fallback_to_new_turn`, `counted`）与 `ThreadSession`（`in_flight_interjections: Arc<AtomicUsize>` + `INTERJECTION_IN_FLIGHT_CAP` + `decrement_in_flight` 辅助方法）。
- Modify: `src/server.rs` — 扩展 `TurnEvent::FallbackPrompt { thread_id, text }`。
- Modify: `src/rpc/turn.rs` — 补齐 `InterjectionRequest` 构造字段（`fallback_to_new_turn: false, counted: false`）。
- Modify: `src/server/turn/start.rs`, `src/server/driver_resume.rs`, `src/rpc/thread/lifecycle/resume.rs` — 补齐生产 `ThreadSession` 构造字段并把 `Arc<AtomicUsize>` 传给 `run_thread_driver`。
- Modify: `src/power_busy.rs`, `src/server/watchers.rs`, `src/server/evict_idle_tests.rs`, `src/server/tests/mod.rs`, `src/server/tests/thread_lifecycle.rs`, `src/server/turn/failure_tests.rs` — 补齐测试 `ThreadSession` 构造字段。
- Modify: `src/server/driver/launcher.rs` — `deliver_prompt_to_thread` 热路径分流（热运行中插话 + 背压 + `InterjectionQueued`；热空闲走 `prepare_turn_core` + 开场三件套；`is_lead_target` 不变）。
- Modify: `src/server/driver/turn_driver.rs` — 接收 `in_flight_interjections: Arc<AtomicUsize>`；跟踪 `fallback_tags: HashSet<String>`；空闲 `select!` 接 `interject_rx`；运行中处理未命中与 `InterjectionAccepted` / `InterjectionsReturned`；收尾按序发 `FallbackPrompt`。
- Modify: `src/server/transport/mod.rs` — `turn_rx.recv()` 处理 `TurnEvent::FallbackPrompt`。
- Modify: `src/lead.rs` — 更新 `lead_send_message` 工具描述与注释。
- Modify: `src/server/tests/transport.rs`, `src/server/tests/turn.rs`, `src/server/tests/model_settings.rs` — 适配 `run_thread_driver` 新参数。
- Modify: `src/server/tests/lead.rs` — 更新 `lead_send_message_returns_error_when_queue_full`（8 → 16），新增全部集成与回归测试。

**前端与生成的类型（`desktop/`）：**
- Modify (auto-generated via `just bindings-check` / `ts-rs`): `desktop/src/lib/generated/Notification.ts`
- Modify: `desktop/src/lib/session.ts` — `apply()` 处理 `turn/interjectionQueued`。
- Modify: `desktop/src/lib/session.test.ts` — 新增 `turn/interjectionQueued` 相关单测。

**文档：**
- Modify: `docs/superpowers/specs/2026-12-03-lead-orchestration-and-avatar-design.md` — 同步更新 §4.1 `lead_send_message` 语义说明。
- Modify: `docs/project-management/yi-agent-app-server.md` — 登记本次改动的可验证完成判据。

---

### Task 1: 协议新增 `Notification::InterjectionQueued` 并同步 TS bindings

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Regenerate: `desktop/src/lib/generated/Notification.ts`

- [ ] **Step 1: 在 `protocol.rs` 写序列化与投递层级单测（先红）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 的 `#[cfg(test)] mod tests` 末尾新增测试：

```rust
#[test]
fn interjection_queued_serializes_with_method_and_is_content_delivery() {
    let n = Notification::InterjectionQueued {
        thread_id: "thread-1".into(),
        turn_id: "turn-1".into(),
        interjection_id: "interject-turn-1-1".into(),
        text: "[来自项目组长] 补充一条约束".into(),
    };
    let v = serde_json::to_value(&n).expect("serialize");
    assert_eq!(v["method"], "turn/interjectionQueued");
    assert_eq!(v["params"]["thread_id"], "thread-1");
    assert_eq!(v["params"]["turn_id"], "turn-1");
    assert_eq!(v["params"]["interjection_id"], "interject-turn-1-1");
    assert_eq!(v["params"]["text"], "[来自项目组长] 补充一条约束");
    assert_eq!(n.thread_key(), Some("thread-1"));
    assert_eq!(n.delivery(), Delivery::Content);
}
```

- [ ] **Step 2: 运行单测确认编译失败（红灯）**

```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib interjection_queued_serializes_with_method_and_is_content_delivery
```
Expected: FAIL (`no variant or associated item named InterjectionQueued found for enum Notification`).

- [ ] **Step 3: 在 `protocol.rs` 添加 `Notification::InterjectionQueued` 与 `thread_key()` 臂**

1. 在 `Notification::InterjectionsReturned`（约 L575）紧下方添加：

```rust
    /// Mid-turn message injected by a server-side caller (such as `lead_send_message`)
    /// rather than typed in the local composer. Clients that render optimistic bubbles
    /// on submit use this frame to display the queued message immediately; it will be
    /// claimed and replaced when `item/started` / `item/completed` arrives.
    #[serde(rename = "turn/interjectionQueued")]
    InterjectionQueued {
        thread_id: String,
        turn_id: String,
        interjection_id: String,
        text: String,
    },
```

2. 在 `Notification::thread_key()`（约 L738 `Notification::InterjectionsReturned` 旁）添加：

```rust
            | Notification::InterjectionQueued { thread_id, .. }
```

（`delivery()` 默认 `_ => Delivery::Content`，无需改动。）

- [ ] **Step 4: 重新生成 TS bindings 并验证单测与 `just bindings-check`**

```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib interjection_queued_serializes_with_method_and_is_content_delivery && cargo test -p yi-agent-app-server --lib export_bindings && just bindings-check
```
Expected: 测试全部通过，`desktop/src/lib/generated/Notification.ts` 包含 `"turn/interjectionQueued"`，且 `just bindings-check` 退出 0。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs desktop/src/lib/generated/
git commit -m "feat(protocol): add turn/interjectionQueued notification and TS binding"
```

---

### Task 2: 扩展 `InterjectionRequest`、`ThreadSession` 背压计数与 `TurnEvent::FallbackPrompt`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/evict_idle_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/failure_tests.rs`

- [ ] **Step 1: 在 `session.rs` 添加背压计数器的原子辅助方法与单元测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/session.rs`：

1. 顶部引入 `std::sync::atomic::{AtomicUsize, Ordering}`，并定义常量（与 `yi_agent_core::Inbox::CAPACITY` 对齐为 16）：

```rust
/// 服务端发出的带背压插话（如 `lead_send_message`）在途上限，对齐
/// `yi_agent_core::Inbox::CAPACITY`。
pub(crate) const INTERJECTION_IN_FLIGHT_CAP: usize = 16;

/// 尝试为一条受背压约束的插话预占一个槽位；若已达 `cap` 则返回 `false` 不自增。
pub(crate) fn try_reserve_in_flight(counter: &AtomicUsize, cap: usize) -> bool {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            (cur < cap).then_some(cur + 1)
        })
        .is_ok()
}

/// 归还一个已占用的插话槽位（饱和减法，防止异常路径下溢）。
pub(crate) fn release_in_flight(counter: &AtomicUsize) {
    let _ = counter.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        Some(cur.saturating_sub(1))
    });
}
```

2. 扩展 `InterjectionRequest`（L49-55）：

```rust
#[derive(Debug)]
pub struct InterjectionRequest {
    /// 这条消息要并入的 turn。driver 只接受与当前 turn 匹配的请求。
    pub turn_id: String,
    /// 协议层 item id,在 RPC 入口或服务端投递入口铸好,便于客户端精确对账。
    pub interjection_id: String,
    pub text: String,
    /// 为 `true` 时，若未能并入当前轮（空闲到达 / turn_id 不匹配 / inbox 满 / 本轮
    /// 结束或被取消前未被消耗），不发 `turn/interjectionsReturned`，而是通过
    /// `TurnEvent::FallbackPrompt` 交给主循环自动新开一轮。
    pub fallback_to_new_turn: bool,
    /// 为 `true` 时，调用方在投递前已对 `ThreadSession.in_flight_interjections` 执行
    /// `+1`，driver 在任何终结路径（被消耗 / 未命中 / 退回 / 空闲收到）必须归还 `-1`。
    pub counted: bool,
}
```

3. 在 `ThreadSession`（L168-229）新增字段与构造辅助：

```rust
    /// `lead_send_message` 等服务端受背压插话的在途计数（含 `interject_tx` 缓冲与
    /// `core::Inbox` 未消费项）。达到 `INTERJECTION_IN_FLIGHT_CAP` 时同步拒绝新投递。
    pub in_flight_interjections: Arc<AtomicUsize>,
```

4. 在 `session.rs` 末尾 `#[cfg(test)] mod tests` 写单元测试覆盖 `try_reserve_in_flight` 与 `release_in_flight` 的满载拒绝与下溢保护：

```rust
#[test]
fn in_flight_counter_caps_at_limit_and_saturates_at_zero() {
    let c = AtomicUsize::new(0);
    for _ in 0..INTERJECTION_IN_FLIGHT_CAP {
        assert!(try_reserve_in_flight(&c, INTERJECTION_IN_FLIGHT_CAP));
    }
    assert!(!try_reserve_in_flight(&c, INTERJECTION_IN_FLIGHT_CAP));
    assert_eq!(c.load(Ordering::Acquire), INTERJECTION_IN_FLIGHT_CAP);

    for _ in 0..(INTERJECTION_IN_FLIGHT_CAP + 3) {
        release_in_flight(&c);
    }
    assert_eq!(c.load(Ordering::Acquire), 0);
}
```

- [ ] **Step 2: 扩展 `TurnEvent`（`server.rs`）并补齐全部 `InterjectionRequest` 与 `ThreadSession` 构造点**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`（约 L212）将 `TurnEvent` 扩展为：

```rust
pub enum TurnEvent {
    Finished { thread_id: String, turn_id: String },
    /// 一条带 `fallback_to_new_turn` 的插话未能在原轮次被消费（竞态到达空闲、
    /// turn 已切换、inbox 满、或原轮次结束/取消前未被消费）。driver 在本轮
    /// `Finished` 发出之后补发本事件，由主循环按普通热路径新开一轮。
    FallbackPrompt { thread_id: String, text: String },
}
```

2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`（约 L183）补齐 `InterjectionRequest`：

```rust
    let request = InterjectionRequest {
        turn_id: active_turn_id.clone(),
        interjection_id: interjection_id.clone(),
        text,
        fallback_to_new_turn: false,
        counted: false,
    };
```

3. 在以下 9 处 `ThreadSession { ... }` 构造点补齐 `in_flight_interjections: Arc::new(AtomicUsize::new(0))`（生产 3 处先建局部变量 `let in_flight_interjections = Arc::new(AtomicUsize::new(0));`，为 Task 4 传入 `run_thread_driver` 做好准备）：
   - 生产：`src/server/turn/start.rs:287`、`src/server/driver_resume.rs:369`、`src/rpc/thread/lifecycle/resume.rs:455`
   - 测试：`src/power_busy.rs:494`、`src/server/watchers.rs:363`、`src/server/evict_idle_tests.rs:66`、`src/server/tests/mod.rs:2352`、`src/server/tests/thread_lifecycle.rs:720`、`src/server/turn/failure_tests.rs:38`

- [ ] **Step 3: 跑 crate 检查与 `session` 单测确认编过且全绿**

```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib in_flight_counter_caps_at_limit_and_saturates_at_zero && cargo check -p yi-agent-app-server --all-targets --all-features
```
Expected: PASS，无编译错误或警告。

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(app-server): add in-flight interjection counter and TurnEvent::FallbackPrompt"
```

---

### Task 3: 重构 `launcher.rs::deliver_prompt_to_thread` 热路径（运行中插话 + 热空闲开场帧）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

- [ ] **Step 1: 在 `lead.rs` 先写/更新针对热路径的失败测试**

1. 更新现有测试 `lead_send_message_returns_error_when_queue_full`（约 L2154）：将填满队列的次数从 `8`（原 `prompt_tx` 容量）调整为 `16`（`INTERJECTION_IN_FLIGHT_CAP`），并验证目标会话正在运行中（`active_turn_id.is_some()`）时第 17 条同步返回 `"目标会话消息队列已满，投递失败，请稍后重试。"` 且不增加熔断计数。
2. 新增测试 `lead_send_message_hot_idle_announces_turn_and_opening_user_item`：
   - 目标普通会话已在内存中且空闲（第一轮已结束，`active_turn_id == None`）；
   - 调用 `lead_send_message`；
   - 断言服务端立刻广播 `turn/started`、`thread/status/updated(Running)`、`item/started(UserMessage)`、`item/completed(UserMessage)`，内容带 `[来自项目组长]` 前缀；
   - 断言目标会话的 `active_turn_id` 已被占位，之后进入下一轮完成并落盘。
3. 新增测试 `lead_send_message_hot_running_interjects_and_broadcasts_queued`：
   - 目标普通会话正在运行中（用一个门控假 provider 卡住第一轮的工具循环，使 `active_turn_id.is_some()`）；
   - 组长调用 `lead_send_message`；
   - 断言在第一轮尚未结束前，订阅者**立刻**收到 `Notification::InterjectionQueued { thread_id, turn_id, interjection_id, text }`（`turn_id` 等于正在运行的第一轮 id，`text` 带 `[来自项目组长]` 前缀）；
   - 断言不发新的 `turn/started`；
   - 放行第一轮进入下一个模型步骤后，断言假 provider 在同一轮内收到了注入的 `[来自项目组长]` 消息，且广播了 `item/completed(UserInterjection)`。

- [ ] **Step 2: 跑新增测试确认当前失败（红灯）**

```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lead_send_message_hot_
```
Expected: FAIL（当前热路径只 `prompt_tx.try_send`，既不发 `InterjectionQueued`，也不发热空闲的 `turn/started` / `UserMessage`）。

- [ ] **Step 3: 实现 `deliver_prompt_to_thread` 的四象限分流**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`（L588-622）：

```rust
        // 热路径：目标会话的 driver 已在内存中。
        if self.threads.contains_key(thread_id) {
            if is_lead_target {
                // `ask_lead`（普通会话 → 组长）：维持既有排队与无帧契约。
                let session = self.threads.get(thread_id).expect("checked above");
                let turn_id = format!("turn-{}", uuid::Uuid::new_v4());
                let activate = self.pending_activation.get(thread_id).cloned().flatten();
                return match session.prompt_tx.try_send(TurnPrompt {
                    turn_id,
                    prompt: text.clone(),
                    activate,
                    attachments: Vec::new(),
                    image_blocks: Vec::new(),
                    image_refs: Vec::new(),
                    display_text: text,
                }) {
                    Ok(()) => {
                        if let Err(e) = session.store.mark_input(thread_id) {
                            eprintln!(
                                "[app-server] failed to record last_input_at for {thread_id}: {e}"
                            );
                        }
                        Ok(thread_id.to_string())
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => Err(anyhow::anyhow!(
                        "目标会话消息队列已满，投递失败，请稍后重试。"
                    )),
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        Err(anyhow::anyhow!("lead driver is gone"))
                    }
                };
            }

            // 普通会话热运行中：`lead_send_message` 走 mid-turn 插话，并入当前轮。
            let active_turn_id = self
                .threads
                .get(thread_id)
                .and_then(|s| s.active_turn_id.clone());
            if let Some(turn_id) = active_turn_id {
                let (interject_tx, counter, store) = {
                    let session = self.threads.get(thread_id).expect("checked above");
                    (
                        session.interject_tx.clone(),
                        Arc::clone(&session.in_flight_interjections),
                        Arc::clone(&session.store),
                    )
                };
                if !crate::session::try_reserve_in_flight(
                    &counter,
                    crate::session::INTERJECTION_IN_FLIGHT_CAP,
                ) {
                    return Err(anyhow::anyhow!(
                        "目标会话消息队列已满，投递失败，请稍后重试。"
                    ));
                }
                let interjection_id =
                    format!("interject-{turn_id}-{}", uuid::Uuid::new_v4());
                let req = crate::session::InterjectionRequest {
                    turn_id: turn_id.clone(),
                    interjection_id: interjection_id.clone(),
                    text: text.clone(),
                    fallback_to_new_turn: true,
                    counted: true,
                };
                return match interject_tx.try_send(req) {
                    Ok(()) => {
                        let _ = write_notification(
                            self.hub,
                            &Notification::InterjectionQueued {
                                thread_id: thread_id.to_string(),
                                turn_id,
                                interjection_id,
                                text,
                            },
                        )
                        .await;
                        if let Err(e) = store.mark_input(thread_id) {
                            eprintln!(
                                "[app-server] failed to record last_input_at for {thread_id}: {e}"
                            );
                        }
                        Ok(thread_id.to_string())
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        crate::session::release_in_flight(&counter);
                        Err(anyhow::anyhow!(
                            "目标会话消息队列已满，投递失败，请稍后重试。"
                        ))
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        crate::session::release_in_flight(&counter);
                        Err(anyhow::anyhow!("目标会话的驱动器已退出，投递失败。"))
                    }
                };
            }

            // 普通会话热空闲：统一走 `prepare_turn_core` + 宣告开场三件套，与冷启动对齐。
            return self.dispatch_normal_new_turn(thread_id, text).await;
        }
```

抽取辅助方法 `ServeLauncher::dispatch_normal_new_turn(&mut self, thread_id: &str, text: String) -> anyhow::Result<String>`（复用于热空闲与冷启动普通会话分支，或直接把冷启动 L745-850 的 prepare + announce + try_send + rollback + mark_input 抽成一个 `dispatch_prepared_turn(&mut self, thread_id: &str, is_lead_target: bool, text: String)` 私有方法），确保热空闲同样执行：
1. `prepare_turn_core`（置 `active_turn_id = Some(turn_id)`）
2. 广播 `Notification::TurnStarted` + `update_status(Running)` + `emit_item(opening_user_item)`
3. `prompt_tx.try_send(prompt)`；若失败走 `fail_announced_turn` 清理占位并广播错误/回 Idle
4. `session.store.mark_input(thread_id)`。

- [ ] **Step 4: 跑测试确认热空闲通过（注：热运行中的注入与计数归还将在 Task 4 补齐）**

```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lead_send_message_hot_idle_announces_turn_and_opening_user_item
```
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs
git commit -m "feat(launcher): route hot lead_send_message through interjection or announced new turn"
```

---

### Task 4: `run_thread_driver` 与主循环实现竞态兜底降级与计数器精确归还

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

- [ ] **Step 1: 在 `lead.rs` 新增竞态降级集成测试（先红）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs` 新增 2 个测试：
1. `lead_send_message_interjection_falls_back_to_new_turn_on_cancel`：
   - 目标普通会话第一轮正在运行（卡在可取消的阻塞点）；
   - 组长调用 `lead_send_message`，收到 `InterjectionQueued`；
   - 立即对目标会话发起 `turn/interrupt` 取消第一轮（消息尚未被模型消费）；
   - 断言：
     - **不**广播 `turn/interjectionsReturned`；
     - 第一轮结束后，主循环收到 `TurnEvent::FallbackPrompt` 并自动新开第二轮（广播新 `turn/started` 与 `item/completed(UserMessage)`，文本含 `[来自项目组长]`）；
     - 第二轮正常跑完落盘，且 `in_flight_interjections` 归零。
2. `lead_send_message_interjection_falls_back_when_arriving_at_idle_boundary`：
   - 直接向一个空闲会话的 `interject_tx` 投递 `InterjectionRequest { turn_id: "stale-turn", fallback_to_new_turn: true, counted: true, .. }`（模拟投递瞬间原轮刚好结束进入空闲 `select!` 的 TOCTOU 竞态）；
   - 断言 driver 不发 `turn/interjectionsReturned`，`in_flight_interjections` 归零，且主循环收到 `TurnEvent::FallbackPrompt` 自动新开一轮并跑完。

- [ ] **Step 2: 修改 `run_thread_driver` 签名并适配全部 14 处调用点**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`（L37-60）给 `run_thread_driver` 增加参数：

```rust
    in_flight_interjections: Arc<std::sync::atomic::AtomicUsize>,
```

2. 更新 3 处生产调用点（`start.rs:345`、`driver_resume.rs:413`、`resume.rs:523`），传入对应 `ThreadSession` 的 `Arc::clone(&in_flight_interjections)`。
3. 更新 11 处测试调用点（`tests/transport.rs:219,299`、`tests/turn.rs:588,1264,1540,1647,2405,4295`、`tests/model_settings.rs:625,2459,2679`），传入 `Arc::new(std::sync::atomic::AtomicUsize::new(0))`。

- [ ] **Step 3: 实现 `run_thread_driver` 的空闲接收、标签追踪、事件分流与收尾兜底**

在 `turn_driver.rs` 实现以下 5 个要点：

1. **空闲 `select!`（约 L141-198）新增 `interject_rx.recv()` 分支**：
```rust
            Some(request) = interject_rx.recv() => {
                if request.counted {
                    crate::session::release_in_flight(&in_flight_interjections);
                }
                if request.fallback_to_new_turn {
                    let _ = turn_tx.send(TurnEvent::FallbackPrompt {
                        thread_id: thread_id.clone(),
                        text: request.text,
                    });
                } else {
                    for n in translator.on_event(
                        yi_agent_core::AgentEvent::InterjectionsReturned {
                            items: vec![yi_agent_core::Interjection {
                                seq: 0,
                                text: request.text,
                                tag: Some(request.interjection_id),
                            }],
                        },
                    ) {
                        let _ = write_notification(&hub, &n).await;
                    }
                }
                continue;
            }
```

2. **每轮开始时初始化本轮追踪集合**（在进入内层 `select!` 前）：
```rust
        // 记录本轮已进入 `inbox` 且要求降级新开的插话 tag，以及计入在途计数的 tag。
        let mut fallback_tags: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut counted_tags: std::collections::HashSet<String> = std::collections::HashSet::new();
        // 本轮未能消费的降级插话文本，待 `persist_and_finish_turn` 发完 `Finished` 后
        // 统一通过 `TurnEvent::FallbackPrompt` 交回主循环。
        let mut pending_fallbacks: Vec<String> = Vec::new();
```

3. **内层 `select!` 的 `interject_rx.recv()` 分支（L898-925）**：
```rust
                Some(request) = interject_rx.recv() => {
                    let matches_turn = request.turn_id == turn_id;
                    let accepted = matches_turn
                        && inbox
                            .as_ref()
                            .is_some_and(|handle| {
                                handle
                                    .interject(request.text.clone(), Some(request.interjection_id.clone()))
                                    .is_ok()
                            });
                    if accepted {
                        if request.fallback_to_new_turn {
                            fallback_tags.insert(request.interjection_id.clone());
                        }
                        if request.counted {
                            counted_tags.insert(request.interjection_id);
                        }
                    } else {
                        if request.counted {
                            crate::session::release_in_flight(&in_flight_interjections);
                        }
                        if request.fallback_to_new_turn {
                            pending_fallbacks.push(request.text);
                        } else {
                            for n in translator.on_event(
                                yi_agent_core::AgentEvent::InterjectionsReturned {
                                    items: vec![yi_agent_core::Interjection {
                                        seq: 0,
                                        text: request.text,
                                        tag: Some(request.interjection_id),
                                    }],
                                },
                            ) {
                                let _ = write_notification(&hub, &n).await;
                            }
                        }
                    }
                }
```

4. **内层 `select!` 消费 `stream.next()` 的 `Some(e)` 分支（L726 前）**：
在交给 `translator.on_event(e)` 之前，拦截两类事件：
- `AgentEvent::InterjectionAccepted { ref tag, .. }`：
  - 若 `let Some(t) = tag`：`fallback_tags.remove(t);` 若 `counted_tags.remove(t)` 为 `true`，调用 `release_in_flight(&in_flight_interjections)`。
  - 原样传给 `translator.on_event(e)`。
- `AgentEvent::InterjectionsReturned { items }`：
  - 把 `items` 拆分为 `user_returned` 和需要降级的项：对每个 `item`，若 `item.tag` 在 `counted_tags` 中命中则 `release_in_flight`；若在 `fallback_tags` 中命中则 `pending_fallbacks.push(item.text)`，否则保留到 `user_returned`。
  - 只有 `!user_returned.is_empty()` 时，才把 `AgentEvent::InterjectionsReturned { items: user_returned }` 交给 `translator.on_event(...)`。

5. **本轮收尾（`persist_and_finish_turn` 之后，L991）**：
- 若 `counted_tags` 仍有残留（极端情况下流异常中断未发 `InterjectionsReturned`），逐个 `release_in_flight(&in_flight_interjections)` 并清空，防止计数器永久泄漏。
- 依次发送 `pending_fallbacks`：
```rust
        for _ in counted_tags.drain() {
            crate::session::release_in_flight(&in_flight_interjections);
        }
        for text in pending_fallbacks.drain(..) {
            let _ = turn_tx.send(TurnEvent::FallbackPrompt {
                thread_id: thread_id.clone(),
                text,
            });
        }
```
注意顺序：`persist_and_finish_turn` 内部已同步 `turn_tx.send(TurnEvent::Finished { .. })`，`turn_tx` 是有序 FIFO 通道，因此主循环必然先处理 `Finished`（清 `active_turn_id` 置 Idle），再处理 `FallbackPrompt`（热空闲自动新开一轮）。

- [ ] **Step 4: 主循环 `transport/mod.rs` 处理 `TurnEvent::FallbackPrompt`**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`（L905-912）：

```rust
            ev = turn_rx.recv() => {
                match ev {
                    Some(TurnEvent::Finished { thread_id, turn_id }) => {
                        complete_session_turn_async(&mut threads, &hub, &thread_id, &turn_id).await;
                    }
                    Some(TurnEvent::FallbackPrompt { thread_id, text }) => {
                        let mut launcher = ServeLauncher {
                            threads: &mut threads,
                            pending_activation: &mut pending_activation,
                            process_watches: &mut process_watches,
                            children_watches: &mut children_watches,
                            uploads: &mut uploads,
                            runtimes: &runtimes,
                            thread_roots: &thread_roots,
                            models_path: &models_path,
                            live_settings: live_settings.as_ref(),
                            lead_gate: &lead_gate,
                            cfg: &cfg,
                            hub: &hub,
                            turn_tx: &turn_tx,
                            pending: &pending,
                            permission_timeout,
                            perm_seq: &perm_seq,
                            theme: &theme,
                            git_diff: &git_diff_handle,
                            workspaces: &workspaces,
                            live_side_parents: Some(&live_parents),
                            live_sessions: Some(&live_sessions),
                            build_agent: &build_agent,
                            lead_inbox: &lead_inbox,
                            lead_action_inbox: &lead_action_inbox,
                            lead_target: None,
                            driver_gate: None,
                            #[cfg(test)]
                            before_prompt_send: None,
                        };
                        if let Err(error) = launcher
                            .deliver_prompt_to_thread(&thread_id, false, text)
                            .await
                        {
                            eprintln!(
                                "[app-server] fallback prompt delivery failed for {thread_id}: {error}"
                            );
                        }
                    }
                    None => {}
                }
            }
```

- [ ] **Step 5: 跑 `lead.rs` 与 `turn.rs` 全部测试验证通过**

```bash
cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lead_send_message && cargo test -p yi-agent-app-server --lib interject
```
Expected: 全部 PASS（包括新增的热运行中插话、取消降级新轮、空闲边界降级、队列满 16 条拒绝，以及既有用户插话测试）。

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "feat(driver): fallback unconsumed lead interjections to a new turn"
```

---

### Task 5: 前端 `Session.apply()` 处理 `turn/interjectionQueued` 并补齐单测

**Files:**
- Modify: `desktop/src/lib/session.ts`
- Modify: `desktop/src/lib/session.test.ts`

- [ ] **Step 1: 在 `desktop/src/lib/session.test.ts` 写 3 个失败测试（先红）**

在 `turn/interjectionsReturned` 测试（约 L534）后添加：

```typescript
  it("renders an optimistic user bubble on turn/interjectionQueued without advancing lastServerItemId", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        item: { type: "userMessage", id: "u1-user", text: "first" },
      },
    });
    s.apply({
      method: "turn/interjectionQueued",
      params: {
        thread_id: "t",
        turn_id: "u1",
        interjection_id: "interject-u1-1",
        text: "[来自项目组长] 补充约束",
      },
    });

    expect(s.items).toHaveLength(2);
    expect(s.items[1].type).toBe("userMessage");
    expect((s.items[1] as { text: string }).text).toBe("[来自项目组长] 补充约束");

    // 随后到来的当前轮 agent 正文仍锚定在上一条服务端项之后，不会越过乐观气泡错序
    s.apply({
      method: "item/started",
      params: {
        thread_id: "t",
        turn_id: "u1",
        item: { type: "agentMessage", id: "a1", text: "replying" },
      },
    });
    expect(s.items.map((i) => i.type)).toEqual(["userMessage", "agentMessage", "userMessage"]);
  });

  it("claims the optimistic bubble when UserInterjection arrives without duplication", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "turn/interjectionQueued",
      params: {
        thread_id: "t",
        turn_id: "u1",
        interjection_id: "interject-u1-1",
        text: "[来自项目组长] 补充约束",
      },
    });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        turn_id: "u1",
        item: {
          type: "userInterjection",
          id: "interject-u1-1",
          text: "[来自项目组长] 补充约束",
        },
      },
    });

    expect(s.items).toHaveLength(1);
    expect(s.items[0].id).toBe("interject-u1-1");
    expect(s.items[0].type).toBe("userMessage");
  });

  it("claims the optimistic bubble when fallback starts a new turn with UserMessage", () => {
    const s = new Session();
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u1" } });
    s.apply({
      method: "turn/interjectionQueued",
      params: {
        thread_id: "t",
        turn_id: "u1",
        interjection_id: "interject-u1-1",
        text: "[来自项目组长] 补充约束",
      },
    });
    s.apply({
      method: "turn/completed",
      params: { thread_id: "t", turn_id: "u1", status: "cancelled" },
    });
    s.apply({ method: "turn/started", params: { thread_id: "t", turn_id: "u2" } });
    s.apply({
      method: "item/completed",
      params: {
        thread_id: "t",
        turn_id: "u2",
        item: {
          type: "userMessage",
          id: "u2-user",
          text: "[来自项目组长] 补充约束",
        },
      },
    });

    expect(s.items).toHaveLength(1);
    expect(s.items[0].id).toBe("u2-user");
  });
```

- [ ] **Step 2: 跑 vitest 确认失败（红灯）**

```bash
cd desktop && npx vitest run src/lib/session.test.ts
```
Expected: 3 个新测试 FAIL（当前 `apply()` 没有处理 `turn/interjectionQueued`）。

- [ ] **Step 3: 在 `desktop/src/lib/session.ts` 处理 `turn/interjectionQueued`**

在 `desktop/src/lib/session.ts` 的 `case "turn/interjectionsReturned":`（约 L1044）旁添加：

```typescript
      case "turn/interjectionQueued": {
        // 服务端主动投递的 mid-turn 插话（如项目组长补发）：立即追加一条本地乐观气泡，
        // 不推进 `lastServerItemId`；后续 `userInterjection` 或降级新轮的 `userMessage`
        // 到达时会按既有本地认领路径就地替换去重。
        this.addUserMessage(notification.params.text);
        visible = true;
        break;
      }
```

- [ ] **Step 4: 跑前端单测与类型检查确认全绿**

```bash
cd desktop && npx vitest run src/lib/session.test.ts && npm run build
```
Expected: 全部测试 PASS，TypeScript 编译与构建 PASS。

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/session.ts desktop/src/lib/session.test.ts
git commit -m "feat(desktop): render optimistic bubble on turn/interjectionQueued"
```

---

### Task 6: 更新工具描述、设计文档、项目进度并跑完 `just ci`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`
- Modify: `docs/superpowers/specs/2026-12-03-lead-orchestration-and-avatar-design.md`
- Modify: `docs/project-management/yi-agent-app-server.md`

- [ ] **Step 1: 同步更新 `lead_send_message` 工具描述与相关文档**

1. `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs`（L744-769）：将 `description()` 更新为：
```rust
    fn description(&self) -> &str {
        "向本项目的一个普通会话发送一条消息，不等待完成。目标会话空闲时会立即开启新的一轮；若正在运行中，会像用户插话一样并入当前轮（若原轮恰好结束或取消则自动降级为新开一轮）。消息会带「[来自项目组长]」前缀。"
    }
```
2. `docs/superpowers/specs/2026-12-03-lead-orchestration-and-avatar-design.md` §4.1：补充说明 `lead_send_message` 在目标会话运行中改为 mid-turn 插话并入当前轮、未消耗时自动降级新开一轮，而 `ask_lead` 保持排队语义。
3. `docs/project-management/yi-agent-app-server.md`：记录本需求完成项与精确代码位置（`protocol.rs`、`launcher.rs`、`turn_driver.rs`、`transport/mod.rs`、`desktop/src/lib/session.ts`）。

- [ ] **Step 2: 格式化并跑全量验证（`cargo fmt --all` + `just ci` + `desktop` 单测）**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npx vitest run
```
Expected: `just ci` 全 24 道门禁全绿，前端 `vitest` 全绿。

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/lead.rs docs/superpowers/specs/2026-12-03-lead-orchestration-and-avatar-design.md docs/project-management/yi-agent-app-server.md
git commit -m "docs(lead): update lead_send_message description and project status"
```
