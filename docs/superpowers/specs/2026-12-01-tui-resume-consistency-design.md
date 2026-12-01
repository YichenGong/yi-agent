# TUI 历史会话 resume 一致性修复设计

**日期**：2026-12-01  
**范围**：`yi-agent`（TUI / CLI resume、fork、threads、TurnLog 落盘与回放）

## 1. 背景与问题

在 TUI 中退出历史会话后，执行 `yi-agent resume <id>` 或 `yi-agent resume --last`（以及 `yi-agent fork`），恢复出来的界面内容与会话状态与上次退出时存在明显不一致。排查全链路后确认由 5 类根因叠加导致：

1. **P0（核心内容截断）：`TurnLog::finish` 用 `Message` 条数净增去裁剪 `Item` 条数**  
   位置：`yi-agent-rs/crates/yi-agent/src/turn_log.rs:116-145`（TUI driver 与 headless `run` 共用）。
   - 代码计算 `net = messages.len().saturating_sub(base_len)`，然后用 `keep = net.max(1).min(self.items.len() + 1)` 对 `self.items` 执行 `take(keep - 1)`。
   - `messages`（发给 LLM 的转录消息）与 `items`（用户可见 UI 条目：`Thinking`、`AgentMessage`、`ToolCall`、`UserInterjection`）单位不同、绝非 1:1：
     - **带思考块的单轮问答**：`messages` 净增 2（`User` + `Assistant`），但 `items` 包含 `Thinking` + `AgentMessage`（加上 `UserMessage` 共 3 条）→ `keep = 2`，`take(1)` 直接把最终 `AgentMessage` 回答裁掉。
     - **单次 Assistant 含多工具调用或文本+工具**：`items` 数量大于 `messages` 净增，尾部工具调用与最终回答被静默截断。
     - **本轮触发 `auto-compact`**：压缩后 `messages.len() <= base_len` → `net == 0` → `take(0)`，整轮回复与工具调用全部丢失，只落盘 1 条 `UserMessage`。
   - 对照：`app-server` 的 `persist_and_finish_turn`（`yi-agent-app-server/src/server/turn/persist.rs:111-121`）直接落盘 `UserMessage + completed_items`，不做 `messages.len()` 裁剪；取消回滚只由 `yi-agent-core::agent::safe_cancel_truncate_len` 裁剪 `session.messages` 末尾未配对的 `tool_use` 以保证 provider API 合法性。

2. **P1：`run_resume` / `run_fork` 漏调 `promote_pending()`**  
   位置：`yi-agent-rs/crates/yi-agent/src/main.rs:1554-1556`、`1602-1604`。
   - `run_headless`（`main.rs:2232`）在 `load_seed()` 之前会调 `store.promote_pending()` 把崩溃残留的 `.partial.json` 升格进 SQLite 主库；TUI 的 `run_resume` 与 `run_fork` 均漏掉该步骤。虽然 `load()` 会临时合流 partial，但如果不先升格，后续写入或新轮次 checkpoint 会覆盖 partial，导致该轮 items 永久丢失。

3. **P1：`pick_last`（`--last`）与 `run_threads` 排序键与 `ThreadStore` 不一致，且 TUI 不写 `last_input_at`**  
   位置：`yi-agent-rs/crates/yi-agent/src/resume.rs:69`、`main.rs:1578`、`main.rs:3706`。
   - `ThreadMeta::sort_key()`（`yi-agent-app-server/src/thread_store.rs:210-216`）定义权威排序键为「优先 `last_input_at > 0`，否则回落 `updated_at`」，避免后台 metadata 刷新（如改标题/改配置）抢占「最近对话」。
   - `resume::pick_last` 与 `run_threads` 仍按裸 `updated_at` 排序，且 TUI 每轮落盘只调 `store.touch(...)` 未调 `store.mark_input()`。

4. **P2：会话级 `/model`、`/effort` 与状态栏 token 用量未落盘或 resume 时未恢复**  
   位置：`main.rs:1702`、`main.rs:3399-3504`、`tui/app.rs:686-694`。
   - 写侧：`DriverControl::SetModel` 与 `DriverControl::SetReasoningEffort` 只更新内存 `live`，未调用 `ThreadStore::set_model` / `ThreadStore::set_reasoning_effort`。
   - 读侧：`run_agent_with_seed` 启动时写死 `resolve_effective(&config, &catalog, None)`，忽略 `seed` 会话的 `meta.model_ref` 与 `meta.reasoning_effort`。
   - UI 侧：`SessionUi::new(model)` 总是以 `current_model_ref: None`、`effort_override: None`、`StatusBarState::default()` 初始化，resume 后状态栏 token 归零、`/model` 与 `/effort` 显示与实际或上次退出前不一致。

5. **P3（回放展示形态不一致）：`tui/replay.rs` 与实时路径有两处偏差**  
   位置：`yi-agent-rs/crates/yi-agent/src/tui/replay.rs:18-20, 41-62`。
   - 实时路径 `tui/history.rs:1154-1157` 将中途追加（`InterjectionAccepted`）渲染为 `HistoryCell::Separator { label: Some(format!("追加: {text}")) }`，而 `replay.rs` 将 `Item::UserInterjection` 渲染为 `HistoryCell::UserMessage`。
   - `replay.rs` 将 `HistoryCell::ToolCall.id` / `HistoryCell::ToolResult.id` 填为 `item.id` 而非 `call_id`，与实时路径（使用 provider `call_id`）不一致。

## 2. 目标与非目标

### 目标

- **完整无截断落盘**：`TurnLog::finish` 直接落盘 `UserMessage + self.items`（与 `app-server` 的 `persist_and_finish_turn` 同口径），不再用 `messages.len() - base_len` 裁剪 `items`。带思考块、多工具调用、触发 `auto-compact` 或中途取消的轮次，resume 后屏幕内容与退出前一致。
- **崩溃残留升格**：TUI `run_resume` 与 `run_fork` 在 `load_seed()` 前调用 `promote_pending()`（失败仅记日志降级，与 `run_headless` 一致）。
- **一致的最近会话排序**：`resume::pick_last` 与 `run_threads` 使用 `ThreadMeta::sort_key()`；TUI 与 headless 每轮落盘时同步更新 `mark_input()`。
- **会话级模型、推理档与状态栏用量恢复**：
  - TUI 中 `/model` 与 `/effort` 切换成功后持久化到 `ThreadMeta`（复用 `ThreadStore::set_model` / `ThreadStore::set_reasoning_effort`）。
  - resume / fork 启动时，在非 CLI 显式覆盖的前提下恢复会话的 `model_ref` 与 `reasoning_effort`，并同步播种到 `SessionUi`（`current_model_ref`、`effort_override`）与 `StatusBarState`（静态 snap 到 `SeedUsage` 的 prompt/output token，不触发从 0 爬升的插值动画）。
- **回放形态对齐实时路径**：`Item::UserInterjection` 回放为 `HistoryCell::Separator { label: Some(format!("追加: {text}")) }`；`Item::ToolCall` 优先使用 `call_id`（非空时，空串回退 `id`）填充 `ToolCall`/`ToolResult` 的 `id`。

### 非目标

- **不修改 `yi-agent-app-server` 的 SQLite schema、`.meta.json` 格式或 RPC 协议**：所有持久化能力（`mark_input`、`set_model`、`set_reasoning_effort`、`promote_partial`、`ThreadMeta::sort_key`）均已存在，直接复用。
- **不恢复 `CostTracker` 的按模型累计费用**：`ThreadStore` 的 `UsageTotals` 不按模型分桶，强行归入当前模型会在跨模型切换的会话里给出错误的美元数；仅恢复 `StatusBarState` 的最近请求 token（`prompt_total_tokens` / `output_tokens`）。
- **不新增任何外部 crate 依赖，不改动 `rust-version`**。
- **不改变 `yi-agent-core::agent::safe_cancel_truncate_len` 或 `forkable_messages` 的消息截断逻辑**：发送给 provider 的 `messages` 合法性契约保持不变。

## 3. 设计方案

### 3.1 `TurnLog::finish` 移除按 `messages.len()` 裁剪（P0）

文件：`yi-agent-rs/crates/yi-agent/src/turn_log.rs`、`yi-agent-rs/crates/yi-agent/src/main.rs`

- 修改 `TurnLog::finish` 签名与实现：
  ```rust
  pub fn finish(
      &self,
      prompt: &str,
      has_store: bool,
  ) -> Option<(Vec<Item>, Option<TurnUsage>, Option<TurnUsage>)>
  ```
- 行为与 `yi-agent-app-server/src/server/turn/persist.rs:111-121` 完全对齐：
  1. `if !has_store { return None; }`
  2. 构造 `items`：首位补 `Item::UserMessage { id: format!("user-{}", uuid::Uuid::new_v4()), text: prompt.to_string(), attachments: Vec::new(), images: Vec::new() }`。
  3. 原样追加 `self.items.iter().cloned()`，不做 `net = messages.len().saturating_sub(base_len)` 裁剪。
  4. 返回 `Some((items, self.usage.clone(), self.usage_total.clone()))`。
- 取消轮次语义：
  - 取消时 `agent.rs` 发出 `AgentEvent::Cancelled`，`Translator::on_event` 会关闭当前打开的思考/文本/工具条目（未完成的工具调用标记为 `ToolStatus::Failed`）并产出 `Notification::ItemCompleted` 写入 `self.items`。
  - `session.messages` 仍由 `agent.rs` 的 `safe_cancel_truncate_len` 裁剪（仅去掉末尾未配对的 `tool_use`），确保下一轮发送给 provider 不 400。
  - UI 转录（`items`）完整保留用户在取消前已经看到的内容，与 `app-server` 行为一致。
- 调用点清理：
  - 移除 `main.rs` 中 headless（`main.rs:2262, 2316`）与 TUI driver（`main.rs:3592, 3701`）不再需要的 `base_len` 采集，改为调用 `turn_log.finish(&prompt_for_log, true)`。
- 测试更新：
  - 替换 `turn_log.rs` 中固化错误假设的旧单测 `finish_trims_to_the_net_growth_when_a_turn_is_rolled_back`，改为覆盖：
    1. 带 `Thinking` + `AgentMessage`（3 items 对应 2 messages）全部保留；
    2. 多工具调用 + 文本（items 数远大于 messages 净增）全部保留；
    3. `auto-compact` 场景（不依赖 `messages.len()`）items 完整保留；
    4. 取消轮次经 `Translator` 产出的已关闭 items 完整保留。

### 3.2 `run_resume` 与 `run_fork` 补齐 `promote_pending()`（P1）

文件：`yi-agent-rs/crates/yi-agent/src/main.rs`、`yi-agent-rs/crates/yi-agent/src/session_store.rs`

- 在 `run_resume`（`main.rs:1554-1556`）打开 `TuiSessionStore::open` 之后、`load_seed()` 之前调用：
  ```rust
  if let Err(e) = session.promote_pending() {
      eprintln!("[yi-agent] 未能升格未收尾的轮次: {e}");
  }
  ```
- 在 `run_fork`（`main.rs:1602-1604`）同样在 `open` 之后、`load_seed()` 之前调用 `promote_pending()`。
- 顺序固定：先升格，再读种子（与 `run_headless` `main.rs:2232` 一致）。升格失败只记诊断不阻断，因为 `load()` 本身会合流 partial。
- 在 `run_resume` / `run_fork` 与 `TuiSessionStore` 侧补充单测：构造含 `.partial.json` 的会话，验证 `promote_pending()` 后主库已包含该轮 items 且 `.partial.json` 已被清理，后续 `load_for_replay()` 与 `load_seed()` 完整可见且 `pending_turn == false`。

### 3.3 统一 `--last` / `threads` 排序键与 TUI 写入 `last_input_at`（P1）

文件：`yi-agent-rs/crates/yi-agent/src/resume.rs`、`yi-agent-rs/crates/yi-agent/src/session_store.rs`、`yi-agent-rs/crates/yi-agent/src/main.rs`

- `resume::pick_last`（`resume.rs:69`）：将 `all.sort_by_key(|m| std::cmp::Reverse(m.updated_at))` 改为 `all.sort_by_key(|m| std::cmp::Reverse(m.sort_key()))`。
- `run_threads`（`main.rs:1578`）：同样改为按 `std::cmp::Reverse(m.sort_key())` 排序，使 `yi-agent threads` 首行与 `yi-agent resume --last` 永远指向同一会话。
- `TuiSessionStore` 新增薄封装：
  ```rust
  pub fn mark_input(&self) -> std::io::Result<()> {
      let _ = self.store.mark_input(&self.thread_id)?;
      Ok(())
  }
  ```
- 调用点：
  - TUI driver（`main.rs:3706` 附近）与 headless（`main.rs:2321` 附近）在 `store.touch(&prompt_for_log)` 旁调用 `store.mark_input()`（失败同样仅记日志不阻断对话）。
  - TUI driver 在收到用户输入提交（或落盘）时调用即可保证 `last_input_at` 单调前进；放在落盘处与 `touch` 同级，确保无存储时不执行且失败不中断对话。

### 3.4 会话级 `/model`、`/effort` 与状态栏 token 持久化与恢复（P2）

#### 3.4.1 `TuiSessionStore` 持久化与元信息读取

文件：`yi-agent-rs/crates/yi-agent/src/session_store.rs`

- 新增三个方法直接委托给 `ThreadStore`：
  - `pub fn set_model(&self, model_ref: Option<&str>, model: &str) -> std::io::Result<()>` → `self.store.set_model(&self.thread_id, model_ref, model)`
  - `pub fn set_reasoning_effort(&self, effort: Option<&str>) -> std::io::Result<()>` → `self.store.set_reasoning_effort(&self.thread_id, effort)`
  - `pub fn load_meta(&self) -> std::io::Result<yi_agent_app_server::thread_store::ThreadMeta>` → 从 `self.store.load(&self.thread_id)` 取 `loaded.meta`（或新增 `load_seed_with_meta` 避免重复 `load` 一次 SQLite）。
- 推荐做法：`ResumeSeed` 增加两个字段：
  ```rust
  pub model_ref: Option<String>,
  pub reasoning_effort: Option<String>,
  ```
  在 `run_resume` / `run_fork` 调用 `session.load_seed_with_meta()`（或 `load_meta()`）一次性取出 `messages`、`usage`、`model_ref`、`reasoning_effort`。

#### 3.4.2 写侧：`/model` 与 `/effort` 切换成功后落盘

文件：`yi-agent-rs/crates/yi-agent/src/main.rs`

- `DriverControl::SetModel(display_name)`（`main.rs:3411-3441`）：
  - 在 `build_provider(&effective)` 成功并完成 `live.apply_selection(...)` 后，若 `session_store_for_driver` 为 `Some(store)`，调用 `store.set_model(display_name.as_deref(), &effective.model)`（失败记 `tracing::warn!` 并继续，不阻断对话）。
- `DriverControl::SetReasoningEffort(effort)`（`main.rs:3473-3490`）：
  - 在 `live.set_effort(effort.clone())` 并 `live.rebuild(...)` 后，若 `session_store_for_driver` 为 `Some(store)`，调用 `store.set_reasoning_effort(effort.as_deref())`（失败记 `tracing::warn!`）。

#### 3.4.3 读侧：resume / fork 启动解析优先级

文件：`yi-agent-rs/crates/yi-agent/src/main.rs`

优先级严格对齐 `yi_agent_runtime::models::resolve_effective` 契约，并尊重用户当次命令行显式传参：

- **模型解析**：
  - 若 `cli.model.is_some()` 或 `config.model_injected` 为真（用户在本次启动显式传了 `--model` 或通过环境变量整包注入模型）：
    - 保持 `session_override = None`（由 `resolve_effective` 走整包注入/CLI 参数），UI 的初始 `current_model_ref = None`。
  - 否则，若 `seed` 存在且 `seed.model_ref` 非空，并且该 `model_ref` 仍在当前 `catalog.models` 中存在：
    - 传 `session_override = seed.model_ref.as_deref()` 给 `resolve_effective(&config, &catalog, session_override)`；
    - UI 的初始 `current_model_ref = seed.model_ref.clone()`。
  - 若 `seed.model_ref` 指向已被删除的清单条目：
    - 不报错阻断打开（TUI 需保持宽容可恢复），回落到 `resolve_effective(&config, &catalog, None)` 并在 stderr/日志记录一条提示，UI 的 `current_model_ref = None`。
- **推理档（`reasoning_effort`）解析**：
  - `resolve_effective` 算出的 `config.reasoning_effort` 是**条目默认**（`entry_effort`），先保存它用于初始化 `LiveRebuild`。
  - 若 `seed` 存在且 `seed.reasoning_effort` 为 `Some(tier)` 且 `tier` 属于 `crate::tui::slash::REASONING_EFFORT_TIERS`：
    - 将该 `tier` 作为**会话覆盖**写入 `LiveRebuild::session_effort_override`（并同步到 `agent_config.gen_params.reasoning_effort = Some(tier)`），同时作为 UI 初始 `effort_override = Some(tier)`。
    - 保持 `LiveRebuild::entry_effort` 仍为条目默认值——这样 resume 之后用户再执行 `/effort default` 会准确回落到条目默认，而不是被误当成「条目默认就是上次的 override」。
  - 若 `seed.reasoning_effort` 为 `None`（或非法值）：沿用 `resolve_effective` 算出的条目默认值，`session_effort_override = None`，`effort_override = None`。
- 注意：新建会话（`seed.is_none()`）时 `TuiSessionStore::create_new` 保持现有行为，若清单存在默认条目也可沿用原逻辑，不改变新会话语义。

#### 3.4.4 UI 侧：`SessionUi` 与 `StatusBarState` 初始状态播种

文件：`yi-agent-rs/crates/yi-agent/src/tui/statusbar.rs`、`yi-agent-rs/crates/yi-agent/src/tui/app.rs`、`yi-agent-rs/crates/yi-agent/src/main.rs`

- 在 `StatusBarState` 新增无动画直接播种方法：
  ```rust
  /// 恢复历史会话时直接将展示值与目标值对齐到上次请求的用量，
  /// 不触发从 0 爬升的插值动画。
  pub fn seed_tokens(&mut self, input: u64, output: u64) {
      self.target_input = input;
      self.display_input = input;
      self.target_output = output;
      self.display_output = output;
      self.last_usage_time = None;
  }
  ```
- 在 `tui/app.rs` 定义小型初始种子结构（避免继续膨胀函数参数列表）：
  ```rust
  #[derive(Debug, Clone, Default)]
  pub struct TuiSessionSeed {
      pub model_ref: Option<String>,
      pub effort_override: Option<String>,
      pub input_tokens: u64,
      pub output_tokens: u64,
  }
  ```
- `SessionUi::with_seed(model: &str, seed: &TuiSessionSeed) -> Self`：
  - `current_model`: `model.to_string()`
  - `current_model_ref`: `seed.model_ref.clone()`
  - `effort_override`: `seed.effort_override.clone()`
  - `statusbar_state`: 若 `seed.input_tokens > 0 || seed.output_tokens > 0` 则调用 `seed_tokens(seed.input_tokens, seed.output_tokens)`。
- `run_tui` 与 `run_loop_with_side` 接收 `session_seed: TuiSessionSeed`（`run_loop` 等测试包装器传 `TuiSessionSeed::default()`，不影响 16+ 处现有测试调用点）。
- `main.rs` 在 `run_tui_agent` 中用 `initial_usage`（`prompt_total` / `output_tokens`）与恢复后的 `initial_model_ref` / `initial_effort_override` 组装 `TuiSessionSeed` 传入 `run_tui`。

### 3.5 `tui/replay.rs` 回放形态对齐实时路径（P3）

文件：`yi-agent-rs/crates/yi-agent/src/tui/replay.rs`

1. `Item::UserInterjection { text, .. }` 改为渲染为：
   ```rust
   HistoryCell::Separator {
       label: Some(format!("追加: {text}")),
   }
   ```
   与实时路径 `tui/history.rs:1154-1157` 逐字一致。
2. `Item::ToolCall { id, call_id, name, input, status, result, .. }`：
   - 定义 `let cell_id = if call_id.is_empty() { id.clone() } else { call_id.clone() };`
   - `HistoryCell::ToolCall { id: cell_id.clone(), ... }` 与 `HistoryCell::ToolResult { id: cell_id, ... }` 均使用 `cell_id`。
3. 更新 `replay.rs` 内 `agent_message_and_interjection_are_distinguished_from_plain_user` 与工具调用单测，断言上述新行为。

## 4. 边界场景与回归验证矩阵

| 场景 | 修复前 | 修复后预期 |
|---|---|---|
| 带思考块的单轮问答（`Thinking` + `AgentMessage`） | `messages` 净增 2 → `take(1)` 裁掉最终回答 | `UserMessage` + `Thinking` + `AgentMessage` 全部落盘并回放 |
| 单轮多工具调用（1次回复发 3 个 `tool_use` + 最终回答） | 尾部工具调用与最终回答被截断 | 所有 `ToolCall` 与最终 `AgentMessage` 全部落盘并回放 |
| 本轮触发 `auto-compact`（`messages.len() <= base_len`） | `net == 0` → `take(0)`，整轮回复与工具调用全丢 | 本轮所有 `items` 完整落盘，压缩后的 `messages` 正常保存 |
| 崩溃残留 `.partial.json` 后执行 TUI `resume` / `fork` | 未升格进 SQLite，下轮写入可能覆盖丢失 | 先 `promote_pending()` 升格再读种子，历史不丢 |
| 某旧会话被改标题/刷新 `updated_at`，但最近真实对话在另一会话 | `--last` 选错到刚刷 `updated_at` 的旧会话 | 按 `sort_key()`（`last_input_at` 优先）选中最近真实输入会话，与 `threads` 首行一致 |
| 会话中执行 `/model B`、`/effort high` 后退出再 `resume` | 回到默认模型与默认 effort，状态栏 token 归 0 | 恢复模型 `B`、effort `high`，状态栏静态显示上次 token（无动画跳动） |
| resume 时会话记录的 `model_ref` 已从 `models.json` 删除 | 未恢复 | 静默回落默认配置并打印提示，不阻断打开 |
| resume 时用户显式传 `--model X` 或 env 注入 | 未恢复 | 显式注入优先，不被历史 `model_ref` 覆盖 |
| 中途追加（interjection）后退出再 `resume` | 回放成普通用户气泡 | 回放为 `Separator("追加: ...")`，与实时路径一致 |
| 工具调用回放后的 `ToolCall`/`ToolResult` id | 使用 `item.id` | 优先使用 `call_id`（空串回退 `item.id`） |

## 5. 实施与验收标准

- 所有修改均在 `yi-agent` crate 内完成（不修改 `yi-agent-app-server` / `yi-agent-core` / `yi-agent-runtime` 存储格式与公共协议）。
- 每个子问题均有对应的单元测试覆盖（`turn_log.rs`、`session_store.rs`、`resume.rs`、`tui/replay.rs`、`tui/statusbar.rs`、`tui/app.rs`、`main.rs`）。
- 在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿。
- 同步更新 `docs/project-management/yi-agent-tui.md`（若条目数有变同步 `docs/project-management/README.md`）。
