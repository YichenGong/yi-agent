# Subagent Token 用量刷新一致性与实时性设计

**日期**：2026-12-13
**状态**：Draft
**涉及范围**：`yi-agent-app-server`（watcher 生命周期、Translator 快照、只读与恢复路径）、`desktop`（`Session` / `App.tsx` / `protocol.ts`）

---

## 1. 背景与问题陈述

在 Desktop App 会话页顶部状态栏及展开的「Token 用量」面板中，主 agent 与其所有子 agent、孙 agent 的 token 用量共同构成会话总用量。经过全链路代码排查，底层记账与聚合本身口径正确（孙 agent 通过 `thread_id` 继承与子 agent 一并平铺在 `ListTaskSummaries` 中，无漏算、无重复计算），但在 App-Server 推送链路与前端恢复路径上存在 **4 处实锤缺陷** 与 **1 处固定延迟**：

1. **`thread/resume` 重建 driver 时未替换旧 `children_watches`（高危断联）**
   - `resume.rs:382-383` 为新 `ThreadSession` 和新 `turn_driver` 创建全新的 `(subagent_tx, subagent_rx)`。
   - `resume.rs:487-489` 显式移除了旧 `process_watches` 再重建，但 `resume.rs:513-520` 对 `children_watches` 仅调用幂等的 `ensure_children_watch`（`watchers.rs:40-42` 命中 `watches.contains_key(thread_id)` 直接 `return`）。
   - 结果：旧 `watch_children` 任务继续向已废弃的旧 `subagent_tx` 写入；右侧栏 `agent/children/updated` 正常刷新，但新 `turn_driver` 永远收不到 `subagent_rx.changed()`，会话页 subagent token 用量彻底停滞。

2. **`agent/children/list` 首建 watcher 传非空 `initial` 导致首帧静默跳过（高危丢数）**
   - `rpc/agent.rs:58-65` 将当前查到的 `children` 作为 `initial` 传入 `ensure_children_watch`。
   - `watch_children`（`watchers.rs:106, 143, 152`）设 `let mut last = initial;` 且只在 `current != last` 时才调用 `subagent_tx.send_replace(...)`。
   - 结果：若该会话的子/孙 agent 在建 watcher 时已结束（或短期内状态无变化），`current == last`，`subagent_tx` 一次都不会写入；而前端不从 `agent/children/list` 推算 `subagentTotals`，导致 subagent 用量长期卡 0。

3. **空闲态 / 恢复后推送 `subagentTotals` 会用空快照覆写前端 `session.usage`（连带损坏）**
   - `turn_driver.rs:112-118` 初始化 `Translator::new(thread_id, baseline)` 时仅注入了累计值 `loaded.totals`，未保留持久化的上一轮快照 `loaded.usage`。
   - 当会话空闲或刚 resume 尚未跑新 turn 时，`watch_children` 触发 `translator.set_subagent_totals(totals)`（`translate.rs:221-227`），发出的 `Notification::TokenUsage` 携带 `model: ""`、`input_tokens: 0`、`prompt_total_tokens: 0`，把前端已正确恢复的 `session.usage`（含 `model` 和 `promptTotal`）直接冲零，导致成本估算消失与上下文占比归零。

4. **只读打开（`thread/readItems`）与 `thread/resume` 首屏缺失或闪 0**
   - `thread/readItems`（运行中会话切换查看、远端会话冷开）响应只返回 `usage` 与 `totals`，未携带 `subagentTotals`（`rpc/thread/content/mod.rs:137-148`，`desktop/src/App.tsx:1956-1957, 2307-2309, 2510-2511`）。
   - `thread/resume` 回放路径（`resume.rs:696-698`）将 `subagent_*` 硬编码为 `0`，且 `watch_children` 循环是先 `sleep(500ms)` 再拉取，导致恢复后至少有 500ms 的「先 0 后跳」窗口。

---

## 2. 目标与非目标

### 目标
1. 任何 `thread/resume` 之后，新 `turn_driver` 必然绑定到指向其自身 `subagent_tx` 的有效 `watch_children` 任务，绝不发生断联。
2. `watch_children` 启动时立即同步初始 `subagent_totals(&initial)`（非零时即刻触发 `subagent_tx`），且循环改为**更短的活跃刷新延迟（200ms）+ 首轮无需空等 500ms**，消除「已完结子任务卡 0」和「resume 后至少晚 500ms 才补数」的体感滞后。
3. `Translator` 在尚未产生本轮新 provider 用量前，发出 `TokenUsage` 通知（如仅更新 `subagentTotals`）时必须保留持久化 `last_usage` 的展示字段，且**绝不将其重复累加进 `committed` / `turn_totals()`**。
4. `thread/readItems` 响应尽力而为附带可选字段 `subagentTotals`（仅在当前存在已 attach 的 runtime 且查询成功时返回，不可达时省略以保持向后兼容），前端新增 `Session.adoptPersistedSubagentTotals` 垫底，不覆盖已有 live 值。

### 非目标
- 不改变底层 Store Daemon / SQLite 的 `WatchdogUsage` 记账口径（`cache_creation_tokens` 仍不计入 subagent 口径）。
- 不修改 LLM provider 层的流式 usage 上报粒度（provider 自身仍按请求收尾回报 usage）。
- 不在前端从 `agent/children/updated` 本地二次汇总 `subagentTotals`——服务端 `thread/tokenUsage/updated`（实时）与 `thread/readItems`（只读垫底）保持唯一权威口径，避免与 `/clear` 基线扣除逻辑分叉。

---

## 3. 详细设计

### 3.1 `children_watches` 在 `thread/resume` 时必须替换重建

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs` 中新增替换式入口 `replace_children_watch`（或在 `resume.rs` 中显式停掉旧 watcher 再调 `ensure_children_watch`）：

```rust
pub(crate) async fn replace_children_watch(
    hub: &Arc<crate::broadcast::Broadcaster>,
    runtimes: &crate::server::ProjectRuntimes,
    threads: &std::collections::HashMap<String, crate::server::ThreadSession>,
    thread_id: &str,
    initial: Vec<crate::protocol::AgentChild>,
    watches: &mut std::collections::HashMap<String, crate::server::ChildrenWatch>,
) {
    if let Some(previous) = watches.remove(thread_id) {
        previous.stop().await;
    }
    ensure_children_watch(hub, runtimes, threads, thread_id, initial, watches);
}
```

- `rpc/thread/lifecycle/resume.rs:513-520` 将 `ensure_children_watch(...)` 替换为 `replace_children_watch(...).await`。
- 行为与同文件第 487-499 行 `process_watches` 的先停后建完全对称。
- `rpc/agent.rs`（`agent/children/list`）与 `thread/start` 仍调用幂等的 `ensure_children_watch`，不打断已正常运行的 watcher。

### 3.2 `watch_children` 首帧同步与轮询节奏优化

修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/watchers.rs` 中的 `watch_children`：

1. **启动即同步非零初始用量**：
   进入循环前，先计算 `let initial_totals = subagent_totals(&last);`。只要 `initial_totals != SubagentTotals::default()`，立刻调用 `subagent_tx.send_replace(initial_totals);`。
   - 这样即使由 `agent/children/list` 传入非空 `initial` 且后续 `current == last`（不重复广播 `agent/children/updated`），`turn_driver` 仍会第一时间收到 `subagent_rx.changed()` 并推送 `thread/tokenUsage/updated`。
2. **区分首轮是否跳过等待，并将轮询周期从 500ms 降至 200ms**：
   - 定义常量 `CHILDREN_POLL_INTERVAL = Duration::from_millis(200)`。
   - 当 `initial.is_empty()`（如 `thread/resume` / `thread/start` 传入 `Vec::new()`，尚未查过 daemon）时，**首轮不 sleep 直接拉取一次**，让恢复会话后在毫秒级内拿到真实 `subagentTotals` 与右侧栏列表；之后每轮 `sleep(CHILDREN_POLL_INTERVAL)`。
   - 当 `initial` 非空（调用方刚同步查过一次，例如 `agent/children/list`）时，首轮先 `sleep(CHILDREN_POLL_INTERVAL)` 再查，避免紧接着发出背靠背的重复 IPC。

### 3.3 `Translator` 保留持久化 `last_usage` 展示快照（防冲零且防双算）

在 `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs` 中：

- 在 `Translator` 结构体新增字段：
  `persisted_usage: Option<crate::thread_store::TurnUsage>`
  专门保存「本次 driver 启动前已落盘的最后一轮展示快照」。
- **严禁把 `loaded.usage` 写进 `self.usage`**：`self.usage` 代表「本轮尚未结算进 `committed` 的活跃调用」，如果写入 `self.usage`，会在 `totals()` 和 `set_turn()` 时被重复累加。
- 新增构造/配置方法 `pub fn with_persisted_usage(mut self, usage: Option<crate::thread_store::TurnUsage>) -> Self`。
- 在 `usage_notification(&self)` 中：
  - 若 `!self.usage.is_empty()`，按现有逻辑从 `self.usage` 组装单轮快照字段。
  - 若 `self.usage.is_empty()` 且 `let Some(u) = &self.persisted_usage`，则用 `u` 的 `model / input_tokens / output_tokens / cache_creation_input_tokens / cache_read_input_tokens / prompt_total_tokens.unwrap_or(u.input_tokens)` 填充单轮快照字段；`total_*` 仍取 `self.totals()`（即 `committed`），`subagent_*` 取 `self.subagent`。
- 在 `reset_totals(&mut self)`（`/clear`）中同步置 `self.persisted_usage = None;`，确保清空会话后不残留旧模型/旧快照。
- 在 `on_event` 收到新 `AgentEvent::Usage` 写入 `self.usage` 后，同步置 `self.persisted_usage = None;`（此后永远以本进程产生的实时快照为准）。
- 在 `turn_driver.rs:112-118` 读取 `store.load(&thread_id)` 时，同时取出 `loaded.totals` 与 `loaded.usage`，构造 `Translator::new(thread_id.clone(), baseline).with_persisted_usage(persisted_usage)`。

### 3.4 `thread/readItems` 附带可选 `subagentTotals` 与前端垫底

1. **服务端（`rpc/thread/content/mod.rs`）**：
   - 在 `thread/readItems` 组装响应前，尽力而为读取当前已 attach runtime 的子任务汇总：
     若 `list_task_summaries(state.runtimes, state.threads, &thread_id)` 返回 `Some(tasks)`，计算 `subagent_totals(&children_for_thread(&tasks, &thread_id))`；否则为 `None`。
   - `read_items_result(page, subagent_totals)` 在 `Some(st)` 且至少一项非零时（或始终在 `Some(st)` 时）写入 JSON 字段：
     ```json
     "subagentTotals": {
       "input_tokens": st.input,
       "output_tokens": st.output,
       "cache_read_tokens": st.cache_read
     }
     ```
     为 `None` 时省略该键，保持老客户端与无 daemon 场景兼容。
   - 为避免阻塞事件主循环，对 daemon 的 IPC 读取放在 `spawn_blocking` 中（或复用 `read_items_page` 之后的独立 `spawn_blocking`）；daemon 不可达时静默返回 `None`，绝不让 `thread/readItems` 失败。
2. **前端（`desktop/src/lib/protocol.ts`、`desktop/src/lib/session.ts`、`desktop/src/App.tsx`）**：
   - `protocol.ts` 新增 `WireSubagentTotals` 类型与转换函数 `wireSubagentTotalsToTotals(w?: WireSubagentTotals | null): SubagentTotals | null`。
   - `Session` 新增 `private hasLiveSubagentTotals = false;` 标记：
     - 收到 `thread/tokenUsage/updated` 且携带数字型 `subagent_input_tokens` 时，写入 `this.subagentTotals` 并置 `this.hasLiveSubagentTotals = true;`。
     - 新增 `adoptPersistedSubagentTotals(s: SubagentTotals | null): void`：仅在 `s !== null && !this.hasLiveSubagentTotals` 且当前 `this.subagentTotals` 全零时写入，保证永不覆盖 live 推送值。
   - `App.tsx` 中全部 3 处消费 `thread/readItems` 响应的位置（`1956-1957`、`2307-2309`、`2510-2511`）补充调用 `v.session.adoptPersistedSubagentTotals(wireSubagentTotalsToTotals(r.subagentTotals))`。

---

## 4. 全局约束（Global Constraints）

- **分支与 worktree**：所有代码修改必须在独立 git worktree 分支中进行，严禁在 `main` 上直接修改。
- **格式与门禁**：Rust 侧提交前必须运行 `cargo fmt --all` 与相关 crate 测试（`yi-agent-app-server`），最终合入前需通过 `just ci`；前端侧需运行 `cd desktop && npm test` 与 `npm run build` 验证类型与单测全绿。
- **向后兼容**：`thread/readItems` 的 `subagentTotals` 必须为可选字段；缺失时前端回退全零，老服务端与老客户端均不得报错或产生 `NaN`。
- **不破坏 `/clear` 语义**：`/clear` 后 `persisted_usage`、`committed`、`turn`、`subagent` 全部归零，且 `subagent_baseline` 扣减机制继续有效。
- **不引入阻塞主循环的同步 IPC**：`thread/readItems` 读 daemon 汇总必须跑在阻塞线程池中，daemon 不可达时降级为 `None` 而非返回 RPC 错误。

---

## 5. 测试与验收标准

1. **Watcher 替换回归测试（Rust）**：对同一 `thread_id` 先建立 `children_watch`（绑定 `tx1`），再调用 `replace_children_watch`（绑定 `tx2`）；断言旧 watcher 被停止，且新 daemon 汇总写入 `tx2` 而非 `tx1`。
2. **`watch_children` 非空 `initial` 与首轮零等待测试（Rust）**：
   - 传入非空 `initial`（含非零 usage），即便 daemon 返回与 `initial` 相同的列表，`subagent_rx` 仍立刻收到 `subagent_totals(&initial)`。
   - 传入空 `initial` 且 daemon 有任务时，在 `< 150ms` 内（远小于 500ms）即收到首帧 `subagent_rx` 与 `AgentChildrenUpdated`。
3. **`Translator` 持久化快照保留与防双算测试（Rust）**：
   - 构造带 `baseline` 与 `persisted_usage` 的 `Translator`，在未收到新 `AgentEvent::Usage` 前调用 `set_subagent_totals`，断言通知保留 `persisted_usage.model` / `input_tokens` / `prompt_total_tokens`，且 `total_input_tokens == baseline.input_tokens`（未被双算）。
   - 随后调用 `set_turn` 并跑一次新 `AgentEvent::Usage`，断言 `total_input_tokens == baseline + new_usage`（`persisted_usage` 未被误结算）。
   - 调用 `reset_totals()` 后，再调用 `set_subagent_totals`，断言 `model == ""` 且快照归零。
4. **`thread/readItems` 协议与前端垫底测试（Rust + Vitest）**：
   - Rust 单测验证 `read_items_result` 在 `Some(st)` 时输出 `subagentTotals`、`None` 时省略该键。
   - 前端 `Session` 单测验证 `adoptPersistedSubagentTotals` 在冷开时垫底、在已有 live `thread/tokenUsage/updated` 后不覆盖 live 值。
