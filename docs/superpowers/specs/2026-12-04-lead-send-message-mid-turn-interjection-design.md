# `lead_send_message` 运行中并入当前轮（Mid-Turn Interjection）与热路径宣告设计

**日期**：2026-12-04  
**分支**：`feat/lead-mid-turn-interjection`  
**状态**：待评审

---

## 1. 背景与问题

项目组长通过 `lead_send_message` 向本项目的普通会话发送 `[来自项目组长] {message}` 时，当前存在两层叠加的后端缺陷：

1. **热路径静默投递**：当目标会话已在内存中时，`ServeLauncher::deliver_prompt_to_thread`（`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs:588-621`）直接对 `session.prompt_tx.try_send(...)`，不走 `prepare_turn_core` 占 `active_turn_id`，也不发 `turn/started`、`thread/status/updated(Running)` 或 `item/started(userMessage)`。
2. **Driver 消费队列时不补帧**：`run_thread_driver` 在 `prompt_rx.recv()` 取出排队消息后只写 `.partial.json` checkpoint，不发任何开启帧或 Running 状态。

叠加结果：
- **目标正在运行中**：组长消息静默躺在 `prompt_tx` 队列里等待本轮结束；本轮期间界面零提示、不并入当前轮；即便切到下一轮也不发任何帧，用户只能切走再切回触发 `thread/readItems` 才能看到迟到的气泡。
- **目标热空闲**：同样不发开启气泡与 Running 状态，且因未占 `active_turn_id`，运行期间桌面端 `turn/interrupt` 返回 `alreadyIdle`（Stop 失效）、并发保护失真、空闲 runtime 回收误判。

相比之下，用户手动在运行中发消息会立刻渲染本地乐观气泡，并通过 `turn/interject` 并入当前轮在下一个模型轮次边界吸收。本次设计让 `lead_send_message` 对齐这套体验。

---

## 2. 目标与范围

### 2.1 目标
- `lead_send_message` 投递到**正在运行中的普通会话**时：
  1. 复用现有插话机制（`interject_tx` → `Agent::inbox`）**并入当前轮**，在下一个模型轮次边界被吸收，不等待整轮结束。
  2. 投递成功的**瞬间**广播即时回显通知，桌面界面立刻显示 `[来自项目组长] ...` 用户气泡，且不破坏正在流式输出的工具卡/正文顺序。
  3. 若在并发竞态下未能被当前轮吸收（本轮刚好结束、被取消、或超出 `max_turns`），服务端**自动降级为新开一轮**，确保组长已获知“送达成功”的消息绝不静默丢失，且不触发用户草稿框的 `turn/interjectionsReturned`。
- `lead_send_message` 投递到**热空闲普通会话**时：
  - 统一走 `prepare_turn_core` 占位 + 广播 `turn/started`、`thread/status/updated(Running)`、`item/started(userMessage)` + `prompt_tx.try_send`，与冷唤醒和 `lead_create_thread` 首轮保持完全一致。

### 2.2 非目标（保持不变）
- **`ask_lead`（普通会话 → 组长，`is_lead_target == true`）**：维持现有热路径排队与冷路径无帧契约，不改组长侧语义与测试。
- **用户手动 `turn/interject`**：`fallback_to_new_turn = false`，未消费时照常通过 `turn/interjectionsReturned` 退回前端草稿框。
- **熔断计数（`lead_exchange_guard`）**：保持「先校验 → 再投递 → 成功才递增」的不变量。

---

## 3. 架构与数据流

### 3.1 投递分流（`launcher.rs::deliver_prompt_to_thread`）

当 `!is_lead_target` 且目标会话已在 `self.threads` 中（热路径）时，按 `session.active_turn_id` 分流：

| 目标会话状态 | 投递路径 | 占位与状态 | 广播帧 |
|---|---|---|---|
| **热 + 运行中**（`active_turn_id == Some(turn_id)`） | 检查背压计数后 `interject_tx.try_send(InterjectionRequest { turn_id, interjection_id, text, fallback_to_new_turn: true })` | 复用当前 `active_turn_id`；`mark_input(thread_id)` | 立即发 `Notification::InterjectionQueued`；模型吸收时由 core + translator 发 `ItemStarted/ItemCompleted(UserInterjection)` |
| **热 + 空闲**（`active_turn_id == None`） | `prepare_turn_core` → `prompt_tx.try_send` | 占新 `active_turn_id`；`mark_input(thread_id)` | `TurnStarted` → `ThreadStatusUpdated(Running)` → `emit_item(opening_user_item)` |
| **冷会话**（不在 `self.threads`） | 既有冷启动路径（不变） | `prepare_turn_core` 占新 `active_turn_id`；`mark_input` | `TurnStarted` → `ThreadStatusUpdated(Running)` → `emit_item(opening_user_item)` |
| **组长目标**（`is_lead_target == true`） | 既有路径（不变） | 既有语义 | 既有无帧契约 |

注：热空闲分支若在宣告 `TurnStarted` 后 `emit_item` 或 `try_send` 失败，复用 `fail_announced_turn` 补发 `TurnCompleted(Failed)` 并按身份回滚 `active_turn_id` 与 `Idle` 状态；若 `TurnStarted` 自身发送失败则调 `rollback_turn`。

### 3.2 即时回显协议：`Notification::InterjectionQueued`

在 `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` 新增通知变体：

```rust
#[serde(rename = "turn/interjectionQueued")]
InterjectionQueued {
    thread_id: String,
    turn_id: String,
    interjection_id: String,
    text: String,
},
```

- `thread_key()` 返回 `Some(thread_id)`。
- `delivery()` 返回 `Delivery::Content`（与 `ItemStarted` / `TurnStarted` 一致，按订阅过滤）。
- 通过 `just bindings-check` 导出 TS 类型到 `desktop/src/lib/generated/`。

**桌面端处理（`desktop/src/lib/session.ts`）**：

在 `Session::apply` 新增分支：

```ts
case "turn/interjectionQueued": {
  const { text } = notification.params;
  const alreadyLocal = this.items.some(
    (i) => Session.isLocalId(i.id) && i.type === "userMessage" && i.text === text,
  );
  if (!alreadyLocal) {
    this.addUserMessage(text);
    visible = true;
  }
  break;
}
```

**顺序与去重保证**：
1. `addUserMessage` 铸造 `local-*` id，**不推进 `lastServerItemId`**。因此本轮尚未结束的工具卡与 `item/delta` 经 `insertAfterLastServerItem` 仍锚定在最后一个服务端项之后、位于这条本地气泡之前，不会错序。
2. 当模型吸收插话，服务端发出 `ItemStarted(UserInterjection)`（前端归一化为 `userMessage`）时，`session.ts:915-925` 的既有认领逻辑按 `isLocalId && type === "userMessage" && text === item.text` 将其**就地替换**为服务端项，零重复。
3. 若发生竞态降级为新一轮，服务端发出新轮的 `ItemStarted(UserMessage)`（同 `text`），同一套认领逻辑同样将其就地替换，零重复。

### 3.3 Driver 兜底降级与并发竞态收口

扩展内部类型：
- `InterjectionRequest`（`session.rs`）新增字段：`pub fallback_to_new_turn: bool`（用户 RPC `turn/interject` 设为 `false`，`lead_send_message` 设为 `true`）。
- `TurnEvent`（`server.rs`）新增变体：`FallbackPrompt { thread_id: String, text: String }`。

三个竞态点的完整收口：

1. **竞态点 A：空闲间隙到达**  
   主循环在看到 `active_turn_id.is_some()` 后 `try_send` 到 `interject_tx`，但在 driver 读到之前本轮已收尾、driver 回到外层空闲 `select!`。
   - 外层空闲 `select!`（`turn_driver.rs:141`）新增 `Some(request) = interject_rx.recv()` 分支：
     - 递减 `in_flight_interjections`。
     - 若 `request.fallback_to_new_turn` 为 `true`：发送 `TurnEvent::FallbackPrompt { thread_id, text: request.text }` 给主循环，由主循环走正常热空闲路径开新轮。
     - 若为 `false`（用户手动插话迟到）：照旧通过 translator 广播 `turn/interjectionsReturned` 还回前端草稿。

2. **竞态点 B：运行中未命中当前轮**  
   内层 `select!`（`turn_driver.rs:898`）收到 `InterjectionRequest`，但 `request.turn_id != turn_id` 或 `inbox.interject(...)` 失败。
   - 递减 `in_flight_interjections`。
   - 若 `request.fallback_to_new_turn` 为 `true`：不发 `turn/interjectionsReturned`，将 `request.text` 推入本轮局部列表 `fallback_prompts: Vec<String>`。
   - 若为 `false`：保持原有逻辑发 `turn/interjectionsReturned`。

3. **竞态点 C：已入 `inbox` 但本轮提前结束 / 取消 / 报错**  
   当 `request.fallback_to_new_turn == true` 且成功 `inbox.interject(...)` 时，将其 `interjection_id` 记入本轮 `fallback_interjection_ids: HashSet<String>`。
   - 收到 `AgentEvent::InterjectionAccepted { tag, .. }`：递减 `in_flight_interjections`，并从 `fallback_interjection_ids` 移除对应 `tag`。
   - 收到 `AgentEvent::InterjectionsReturned { items }`：
     - 对每条 `item` 递减 `in_flight_interjections`。
     - 若其 `tag` 在 `fallback_interjection_ids` 中（组长插话）：移除 `tag`、将 `item.text` 推入 `fallback_prompts`，**不转发**给 translator（不产生 `turn/interjectionsReturned`）。
     - 其余（用户手动插话）：照旧交由 translator 发 `turn/interjectionsReturned`。
   - 本轮结束时，在 `persist_and_finish_turn` 发出 `TurnEvent::Finished` **之后**（以及 `stream` 异常中止发 `finished_event` 之后），按顺序对 `fallback_prompts` 中的每条文本发送 `TurnEvent::FallbackPrompt { thread_id, text }`。

**主循环处理 `TurnEvent::FallbackPrompt`（`server/transport/mod.rs`）**：
- 因 `turn_tx` 是 FIFO channel，主循环必然先处理 `TurnEvent::Finished`（清掉旧 `active_turn_id` 并恢复 `Idle`），再处理 `TurnEvent::FallbackPrompt`。
- 收到 `FallbackPrompt { thread_id, text }` 时，若该会话仍在 `threads` 中，调用 `ServeLauncher::deliver_prompt_to_thread(..., is_lead_target=false, text)`：
  - 第 1 条遇到 `active_turn_id == None` → 走热空闲路径：占新 `active_turn_id`、广播 `TurnStarted` + `Running` + `opening_user_item`、入 `prompt_tx`。
  - 若同一轮退回多条 `fallback_prompts`，第 2 条起遇到 `active_turn_id == Some(new_turn_id)` → 自动并入这个刚开启的新轮。
- 熔断计数不重复增加（投递入口已记过一次）。
- 投递失败时记日志，不崩溃主循环。

### 3.4 背压与「队列已满」语义

`Agent` 的 `Inbox::CAPACITY` 为 `16`（`yi-agent-core/src/agent.rs:520`），`interject_tx` 通道容量同样为 `16`（`turn/start.rs:157`）。因为运行中 driver 会及时把 `interject_tx` 里的消息抽进 `inbox`，仅靠 `interject_tx.try_send` 无法在主循环同步感知 `inbox` 已满。

- 在 `ThreadSession` 增加 `pub(crate) in_flight_interjections: Arc<AtomicUsize>`，与 `interject_rx` 一同传入 `run_thread_driver`。
- `deliver_prompt_to_thread` 热运行路径在 `try_send` 前用 CAS 循环检查并预占名额（上限 `MAX_IN_FLIGHT_INTERJECTIONS = 16`）：
  - 若已达上限，立即返回 `Err("目标会话消息队列已满，投递失败，请稍后重试。")`（非阻塞，不增熔断计数）。
  - 若 `try_send` 失败（`Full` 或 `Closed`），立即回滚递减 1 并返回对应错误。
- Driver 在每条带计数语义的请求终结时（`InterjectionAccepted`、`InterjectionsReturned`、未命中退回/降级、空闲分支接收）递减 1（`saturating_sub` 防下溢）。
- 注：仅 `lead_send_message` 的热运行路径受该计数器门控并增减计数；用户手动 `turn/interject` 维持原有路径与错误码，互不干扰。可以在 `InterjectionRequest` 上用 `fallback_to_new_turn` 同时标识是否由计数器追踪（或在独立 bool 字段 `counted: bool` 显式区分，避免语义耦合——推荐两者同由 `lead_delivery: bool` 或显式 `counted: bool` 表达，这里推荐独立字段 `fallback_to_new_turn: bool` 与 `counted: bool` 保持清晰）。

---

## 4. 错误处理与边界条件

| 场景 | 预期行为 |
|---|---|
| 目标会话已删除 / 驱动器已退出（`TrySendError::Closed`） | 返回 `目标会话的驱动器已退出，投递失败。`，不增熔断计数，不发 `InterjectionQueued` |
| 运行中连发超过 16 条（`in_flight_interjections >= 16` 或 channel `Full`） | 立即返回 `目标会话消息队列已满，投递失败，请稍后重试。`，不增熔断计数 |
| `TurnEvent::FallbackPrompt` 到达主循环时目标会话已被用户删除 | `threads.get(&thread_id)` 为 `None`，静默忽略，不报错不崩溃 |
| 首轮在 `run_tracked_blocks` 失败或被取消 | 已入 `inbox` 的组长插话经 `flush_unconsumed` 收集进 `fallback_prompts`，在 `Finished` 后自动新开一轮 |
| 桌面端未订阅该会话（在看其他会话） | `InterjectionQueued` 按 `Delivery::Content` 不推给未订阅连接；用户切回该会话后：若已吸收则通过 `thread/readItems` 读出 `UserInterjection`（含 `.partial.json`），若仍在 `inbox` 则吸收瞬间由订阅流补齐 |
| `lead_send_message` 工具返回格式与描述 | 返回仍为 `{"thread_id": ..., "delivered": true}`；工具描述更新说明“若目标正在运行则并入当前轮，若刚好结束则自动开启新一轮” |

---

## 5. 测试计划

### 5.1 后端测试（`yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`）

1. `lead_send_message_interjects_into_running_thread_and_announces_queued`
   - 目标会话首轮卡在 gated provider 中；调用 `lead_send_message`。
   - 断言**立即**收到 `turn/interjectionQueued`（`thread_id`、`turn_id` 匹配首轮，`text` 为 `[来自项目组长] ...`）。
   - 释放首轮，断言同一轮内模型收到该插话并广播 `item/started`（`type == "userInterjection"`），**没有**第二个 `turn/started`，最终落盘包含该消息。
2. `lead_send_message_hot_idle_announces_turn_and_sets_active_turn`
   - 目标会话已 `thread/start` 驻留内存但空闲；调用 `lead_send_message`。
   - 断言收到 `turn/started`、`thread/status/updated(running)`、`item/started(userMessage)`；且运行期间调用 `turn/interrupt` 返回 `alreadyIdle: false`（验证 `active_turn_id` 正确占位）。
3. `lead_send_message_running_interjection_falls_back_to_new_turn_on_cancel`
   - 目标会话首轮卡在 provider；调用 `lead_send_message` 投递成功（收到 `turn/interjectionQueued`）；随即发 `turn/interrupt` 取消首轮。
   - 断言**不**发出 `turn/interjectionsReturned`，随后自动启动新一轮（收到新的 `turn/started` + `item/started(userMessage)`）并完成落盘。
4. `lead_send_message_returns_error_when_queue_full`（更新既有测试）
   - 目标会话首轮卡在 provider；连续投递 16 条成功，第 17 条返回含「队列已满」的错误，且不增熔断计数。

### 5.2 前端测试（`desktop/src/lib/session.test.ts`）

1. 收到 `turn/interjectionQueued` 立即渲染 `userMessage`（`local-*`），不推进 `lastServerItemId`；后续到达的 `item/delta` 锚定在它之前。
2. 随后到达 `item/started(userInterjection)` 或降级新轮的 `item/started(userMessage)` 时就地替换该本地气泡，不出现重复气泡。

### 5.3 门禁与文档同步

- `just bindings-check` 确认 TS bindings 与 Rust 协议同步。
- 同步更新 `docs/superpowers/specs/2026-12-03-lead-orchestration-and-avatar-design.md` §4.1 热路径说明与 `docs/project-management/yi-agent-app-server.md`。
- 合入前在 worktree 跑完整 `just ci` 与 `desktop` 前端测试。
