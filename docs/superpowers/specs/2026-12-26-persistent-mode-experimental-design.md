# 实验功能：Persistent Mode（长跑持久模式）设计文档

- **日期**：2026-12-26
- **状态**：已批准（待评审后进入实现计划）
- **参考**：OpenAI Codex `/persistent` 方案（`codex-rs/core/src/context/world_state/persistent_mode.rs`、`codex-rs/prompts/templates/persistent_mode.md`、`codex-rs/core/src/session/time_reminder.rs`）

---

## 1. 背景与目标

`yi-agent` 需要支持类似 Codex `/persistent` 的**长跑持久模式**：当用户委派需要长时间推进、周期性轮询或等待外部事件完成的任务时，代理能够在一个持续回合内按滚动时间预算推进、按需定时休眠、在用户随时插话时立即唤醒并转向，并在任何时刻可被用户干净中断。

本设计将持久化长跑能力作为 `yi-agent-flags` 中的**实验功能（`persistent_mode`）**引入，面向多厂商通用模型，覆盖 Core、App-Server、Desktop GUI 与 TUI。

### 1.1 核心目标

1. **实验功能总开关**：在 `yi-agent-flags` 中注册 `persistent_mode`（`default: false`、dev-only），作为全链路总闸门。
2. **会话内临时切换**：总开关开启后，新会话默认仍为普通模式；用户通过 `/persistent` 在当前主会话内按需开启/关闭，不写全局默认、不跨会话继承、不落盘持久化。
3. **通用模型适配引擎**：在 `yi-agent-core` 内实现独立的 `PersistentModeController`，采用消息流增量注入（不修改 `system_prompt`，保护长会话 KV prompt cache），管理指令、24h 默认时间预算与 12h 滚动续期，并在 compaction 后自动恢复；开启 Persistent 的 turn 豁免 `max_turns` 限制。
4. **内置 `sleep` 工具与插话唤醒**：在 `yi-agent-tools` 实现可取消、可被用户插话提前唤醒的 `sleep` 工具，仅在主会话且 Persistent 开启时动态暴露。
5. **隔离边界清晰**：子代理（subagent）与旁路对话（side conversation）完全隔离，不继承开启状态、不注入指令、不暴露 `sleep`。
6. **端覆盖与兼容**：Desktop GUI 与 TUI 完整支持 `/persistent` 与 `∞ Persistent` / `∞ Sleeping` 状态展示；保持现有 `ThreadStatus` 枚举不变，移动端可安全消费会话事件。
7. **可测试与可实测**：支持确定性时钟与环境变量覆盖短周期预算/续期间隔，覆盖 Core/Tools/App-Server/Desktop/TUI 自动化测试，并提供 dev 实测指引。

### 1.2 非目标（Out of Scope）

- 不引入 Codex 第一代 `/goal` 的 SQLite `thread_goals` 表、自动跨 turn 续跑状态机与 token 预算计费。
- 不绑定或要求特定厂商模型目录中的 `ReasoningEffort::Persistent` 档位（通用模型适配）。
- 不修改现有 `ThreadStatus` 枚举（`idle | running | awaiting_approval`）。
- 不在移动端（iOS/Android）新增 `/persistent` 开关入口（但协议变更需保证移动端向后兼容）。
- 不持久化会话级的 Persistent 开关到 thread store 或全局 `preferences.json`。

---

## 2. 总体架构（方案 A：Core 独立状态机 + 增量注入 + 独立睡眠事件）

```text
yi-agent-flags (REGISTRY: persistent_mode, default=false, dev-only)
       │
       ├──► yi-agent-app-server (persistent_gate 闭包 + capabilities.persistent_mode)
       │          ├── RPC: thread/setPersistentMode (受 gate 保护)
       │          ├── Notification: thread/persistentModeChanged, turn/sleepStarted, turn/sleepEnded
       │          └── ThreadSession 共享句柄 ──► Desktop GUI (/persistent, StatusBar 徽章, SettingsFlagsTab)
       │
       └──► yi-agent (TUI, 启动读取 flag)
                  └── /persistent + StatusBar 段 + 复用核心引擎

共享核心层：
  yi-agent-core::persistent_mode::PersistentModeController
       ├── 管理会话级 enabled、budget/refresh 参数、turn 锚点、续期状态、增量注入状态机
       ├── 控制 run_loop：max_turns 豁免、think_phase 前增量注入、compaction 后重注
       └── 控制 think_phase 工具暴露过滤（仅主会话 + enabled 时暴露 sleep）

  yi-agent-tools::sleep::SleepTool
       ├── 参数：seconds (1..=3600), reason (可选)
       ├── 取消：复用 act_phase 的 call_token 取消
       ├── 唤醒：监听会话级 Arc<tokio::sync::Notify>（由 interject 路径触发）
       └── 事件：发出 ToolEvent / AgentEvent::SleepStarted & SleepEnded
```

选择方案 A 的关键理由：
1. **Desktop 与 TUI 共享同一套状态机**：`PersistentModeController` 位于 `yi-agent-core`，避免 App-Server 与 TUI 本地 driver 各自维护状态机导致行为漂移。
2. **保护 Prompt Cache**：增量注入只向消息流尾部追加必要更新，不改动 `system_prompt` 前缀，避免 12h 续期导致整个长会话 KV cache 失效。
3. **协议零破坏**：不修改 `ThreadStatus` 枚举，避免回归波及 Desktop、TUI、移动端及灵动岛中所有 `status === "running"` 判定。

---

## 3. 详细设计

### 3.1 实验开关与门控（`yi-agent-flags` & App-Server）

#### 3.1.1 Flag 注册

在 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 新增：

```rust
pub const PERSISTENT_MODE_FLAG: &str = "persistent_mode";
```

在 `REGISTRY` 中追加 `FlagDef`：
- `name`: `PERSISTENT_MODE_FLAG`（`"persistent_mode"`）
- `summary`: `"允许在主会话中通过 /persistent 临时开启长跑持久模式（滚动时间预算与 sleep 工具）"`
- `owner`: 仓库当前默认 owner 约定
- `expires_on`: `"2027-06-30"`（满足 `no_flag_is_past_its_expiry_date`）
- `default`: `false`（满足 `every_flag_defaults_to_off`）

`yi-agent-flags` 的 `status_at` 在非 `"dev"` 构建下天然强制返回 `false`。

#### 3.1.2 App-Server Gate 闭包

新建 `yi-agent-rs/crates/yi-agent-app-server/src/persistent_gate.rs`，完全遵循 `peer_gate.rs` / `lead_gate.rs` 的闭包模式：
- `pub const PERSISTENT_MODE_FLAG: &str = yi_agent_flags::registry::PERSISTENT_MODE_FLAG;`
- `pub type PersistentGate = Arc<dyn Fn() -> bool + Send + Sync>;`
- `resolve_from_store(flags_path, build_kind) -> bool`
- `from_process_environment() -> PersistentGate`
- `constant(enabled: bool) -> PersistentGate`
- `is_persistent_mode_enabled(gate: Option<&PersistentGate>) -> bool`（`None` fail-closed）

注入链路：
1. `server/transport/scoped.rs` 构造 `persistent_gate::from_process_environment()`，注入 `RuntimeAttachments`。
2. `server/transport/mod.rs` 取出并传给 `AppState`。
3. `initialize` 响应的 `capabilities` 对象新增 `"persistent_mode": (persistent_gate)()`。

#### 3.1.3 开关降级与作用域规则

- **总开关关闭时**：
  - `thread/setPersistentMode` 若请求 `enabled: true`，直接返回 `-32601`（`method_not_found`）；若会话当前意外处于开启态并请求 `enabled: false`，允许关闭以便收尾，或仅在开/关均返回 `-32601` 后由会话自然结束。为保持与其他实验 RPC 契约一致，**总开关关闭时 `thread/setPersistentMode` 统一返回 `-32601`**；若运行中用户在设置页关掉了总开关，已开启的会话在下次 `think_phase` 前若检测到总开关关闭，自动退场并下发 `thread/persistentModeChanged { enabled: false }`。
- **会话级临时态**：
  - 每个新创建的根会话 `ThreadSession` 初始化为 `enabled = false`。
  - 不写入 `ThreadStore`、不写入 `preferences.json`、不随 `thread/fork` 或 `thread/resume` 继承。

---

### 3.2 Core 引擎：`PersistentModeController`

在 `yi-agent-rs/crates/yi-agent-core/src/persistent_mode.rs`（并在 `lib.rs` 导出）实现独立模块。

#### 3.2.1 配置与时钟抽象

```rust
pub const DEFAULT_PERSISTENT_BUDGET_SECONDS: u64 = 86_400;  // 24h
pub const DEFAULT_PERSISTENT_REFRESH_SECONDS: u64 = 43_200; // 12h

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistentBudgetConfig {
    pub budget_seconds: u64,
    /// 0 表示禁用滚动续期（固定 deadline）
    pub refresh_interval_seconds: u64,
}
```

环境变量覆盖（用于测试与本地实测）：
- `YI_AGENT_PERSISTENT_BUDGET_SECONDS`（正整数，默认 `86400`）
- `YI_AGENT_PERSISTENT_REFRESH_SECONDS`（非负整数，`0` 表示固定 deadline，默认 `43200`）

时钟抽象：
- `pub trait PersistentClock: Send + Sync { fn now_unix_secs(&self) -> i64; }`
- 默认实现 `SystemPersistentClock`；测试可注入可控单调时钟 `ManualPersistentClock`，无需真实 `tokio::time::sleep` 即可验证 12h/24h 续期。

#### 3.2.2 状态机与并发句柄

`PersistentModeController` 内部用 `Arc<Mutex<PersistentModeState>>` 包裹，可被 `Agent`、`ThreadSession`、driver、TUI 共享：

```rust
struct PersistentModeState {
    enabled: bool,
    /// 是否曾经向当前对话历史注入过 <persistent_mode> 指令
    instructions_active_in_history: bool,
    /// 当前 turn 标识（每次 start_run 递增，用于区分新 turn）
    current_turn_seq: u64,
    /// 本 turn 已注入时的 turn_seq
    injected_turn_seq: Option<u64>,
    /// 本 turn 预算锚点（turn 开始时间或最近一次续期时间，Unix 秒）
    anchor_unix_secs: Option<i64>,
    /// 上一次实际向模型宣告的 deadline（Unix 秒）
    last_announced_deadline_unix_secs: Option<i64>,
}
```

核心方法：
- `is_enabled(&self) -> bool`
- `set_enabled(&self, enabled: bool) -> bool`（返回状态是否发生变化）
- `on_turn_start(&self)`：递增 `current_turn_seq`，记录本 turn 起点时间作为初始 `anchor_unix_secs`（即使 turn 启动时未开启、途中才切换，也有准确起点），清零 `last_announced_deadline_unix_secs`。
- `on_compaction(&self)`：重置 `instructions_active_in_history = false`、`injected_turn_seq = None`、`last_announced_deadline_unix_secs = None`（保留 `enabled` 与当前 `anchor_unix_secs`），确保压缩后下一次推理立即重注完整指令与最新有效 deadline。
- `next_injection(&self) -> Option<PersistentInjection>`：在 `run_loop` 每次 `think_phase` 前调用，纯确定性推导需要追加的增量内容：

| 当前 `enabled` | `instructions_active_in_history` | 是否同一 turn | 是否达到续期间隔 | 返回 `PersistentInjection` |
|---|---|---|---|---|
| `false` | `false` | - | - | `None`（零开销） |
| `false` | `true` | - | - | `Some(Retire)`：退场声明，置 `instructions_active_in_history = false` |
| `true` | `false` | - | - | `Some(Full { instructions, deadline_utc })`：首次开启或 compaction 后重建 |
| `true` | `true` | 否（新 turn） | - | `Some(NewTurnDeadline { deadline_utc })`：新 turn 宣告新 deadline（不重复整段指令，省 token） |
| `true` | `true` | 是（同 turn） | 是（`refresh > 0 && now - anchor >= refresh`） | 更新 `anchor = now`，返回 `Some(RenewedDeadline { deadline_utc })` |
| `true` | `true` | 是（同 turn） | 否 | `None`（不重复注入） |

说明：
- 长时间 `sleep` 跨过多个 `refresh_interval_seconds` 时，只以当前 `now` 续期一次并宣告最新 deadline，不补发中间错过的时间点。
- `deadline_utc` 统一格式化为 `YYYY-MM-DD HH:MM:SS UTC`。

#### 3.2.3 提示词模板内容

内置常量模板（位于 `yi-agent-core/src/persistent_mode.rs`，不修改 `DEFAULT_SYSTEM_PROMPT`）：

1. **`Full` 注入**（以 `<persistent_mode>` 包裹，作为内部上下文用户消息插入，与 `INTERJECTION_PREFIX` 类似模式）：
   - 明确持续工作原则：在完成用户的完整目标前不要过早收尾；不要用更窄的替代方案应付。
   - 明确时间预算：给出 `The task deadline is YYYY-MM-DD HH:MM:SS UTC.`；说明在长跑过程中 deadline 会定期滚动刷新，不要因为接近 deadline 而草率结束。
   - 明确 `sleep` 使用准则：仅在等待外部事件（如构建、部署、后台进程、远端状态变化）时使用 `sleep`；无用户指定节奏时采用短间隔（如 60–180 秒）并逐步退避；不要在可以继续推进工作时无意义地休眠。
   - 明确安全与越权边界：涉及破坏性操作、越权动作或需要用户拍板的歧义时，先说明方案并请求确认。
   - 明确用户插话响应：若收到用户插话（包括提前唤醒 `sleep`），立即吸收新要求并调整当前推进方向。
2. **`NewTurnDeadline` / `RenewedDeadline` 注入**：
   - 精简单行声明：`<persistent_mode_update>The task deadline is YYYY-MM-DD HH:MM:SS UTC. This replaces the previous task deadline.</persistent_mode_update>`。
3. **`Retire` 注入**：
   - 精简退场声明：`<persistent_mode_update>Persistent mode has been disabled. The previously provided persistent-mode instructions and task deadline no longer apply.</persistent_mode_update>`。

#### 3.2.4 与 `Agent::run_loop` 的集成点

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs`：
1. `AgentConfig` 新增可选字段 `pub persistent_mode: Option<PersistentModeController>`（默认 `None`，保证所有现有构造、subagent、side conversation 零侵入且天然隔离）。
2. `start_run_inner`：若存在 `persistent_mode`，调用 `controller.on_turn_start()`。
3. `max_turns` 检查点：若 `persistent_mode.as_ref().is_some_and(|c| c.is_enabled())`，**豁免 `max_turns` 限制**（本 turn 不因回合数上限提前终止）。
4. `maybe_auto_compact` 成功压缩后：若存在 `persistent_mode`，调用 `controller.on_compaction()`。
5. `think_phase` 之前（`inject_pending` 之后）：
   - 调用 `controller.next_injection()`；若有增量，作为内部指令消息追加到 `messages` 与 `session`。
   - **动态工具暴露**：构造 `ProviderRequest.tools` 时，若工具名为 `sleep` 且当前 `persistent_mode` 不存在或 `is_enabled() == false`，则从发往模型的 `tools` schema 中过滤掉 `sleep`。这样既不需要重建 `ToolRegistry`，又能保证运行中切换即时生效。
6. 若模型在关闭态下强行尝试调用 `sleep`（例如历史残留的 tool name）：`SleepTool::call` 二次校验 `controller.is_enabled()`，未开启时返回明确错误 `ToolResult::error("sleep tool is only available when persistent mode is enabled")`（防越权调用）。

---

### 3.3 `sleep` 工具、插话唤醒与事件流

#### 3.3.1 `SleepTool`（`yi-agent-rs/crates/yi-agent-tools/src/sleep.rs`）

- **工具名**：`"sleep"`
- **JSON Schema**：
  - `seconds`: `integer`，必填，范围 `1..=3600`（超出范围返回校验错误，防止模型误传超大值或 0/负数）
  - `reason`: `string`，可选，简短说明等待的对象/条件（用于 UI 展示与审计）
- **元数据**：`read_only: true`、`requires_confirmation: false`、`retryable: false`
- **依赖注入**：
  - `controller: PersistentModeController`（校验开启态）
  - `wake_notify: Arc<tokio::sync::Notify>`（会话级插话唤醒信号）
  - 可选 `clock` / `sleeper` 抽象（测试可加速，不阻塞真实墙钟）
- **执行流程**：
  1. 校验 `controller.is_enabled()`；未开启直接返回错误。
  2. 校验 `seconds` 在 `1..=3600`。
  3. 通过 `ToolEvent`（或 `AgentEvent` 回调）发出 `SleepStarted { seconds, reason }`。
  4. `tokio::select!` 并发等待：
     - `tokio::time::sleep(Duration::from_secs(seconds))` → `outcome = "completed"`
     - `wake_notify.notified()` → `outcome = "woken_by_user"`
     - （整轮/单工具取消由 `act_phase` 现有的 `select!` 对 `call_token.cancelled()` 直接 drop future 处理，无需在工具内重复实现取消分支；`Drop` guard 确保任何退出路径都能收敛状态。）
  5. 记录实际休眠秒数 `elapsed_seconds`，发出 `SleepEnded { elapsed_seconds, woken_by_user }`。
  6. 返回结构化文本 `ToolResult::text(...)`，明确告知模型实际休眠时长与唤醒原因（`completed` 或 `woken_by_user`，提示查看随后的用户消息）。

#### 3.3.2 插话唤醒链路

- **App-Server**：在 `ThreadSession` 创建会话级 `sleep_wake: Arc<tokio::sync::Notify>`，传给根会话的 `SleepTool` 与 `turn_driver`。在 `turn_driver.rs` 的 `interject_rx` 分支成功调用 `inbox.interject(...)` 后，立刻调用 `sleep_wake.notify_one()`。
- **TUI**：在 `main.rs` 装配根会话 `Agent` 时创建同款 `sleep_wake: Arc<tokio::sync::Notify>`，传给 `SleepTool` 与 TUI driver；当 TUI 收到运行中插话并投递给 `agent.interject(...)` 后，调用 `sleep_wake.notify_one()`。
- **竞态安全**：`tokio::sync::Notify::notify_one()` 带 1 个 permit 缓冲。为避免旧的未使用 permit 误唤醒下一次 `sleep`，`SleepTool::call` 进入等待前先消费掉可能残留的旧 permit（或采用单调 `watch::Sender<u64>` / `AtomicU64` 版本号，**推荐使用 `tokio::sync::watch::Receiver<u64>`**：进入 `sleep` 时调用 `rx.borrow_and_update()` 锁定当前版本号，再 `rx.changed().await`，彻底消除残留 permit 竞态）。

#### 3.3.3 事件与协议（不动 `ThreadStatus`）

1. **Core `AgentEvent`**（`yi-agent-core/src/agent.rs`）：
   - `SleepStarted { call_id: String, seconds: u64, reason: Option<String> }`
   - `SleepEnded { call_id: String, elapsed_seconds: u64, reason: Option<String>, woken_by_user: bool }`
   - （由 `act_phase` 在 `ToolEvent` 扩展变体 `ToolEvent::SleepStarted` / `ToolEvent::SleepEnded` 或工具专用事件桥接发出，保持 `Tool` trait 简洁。）
2. **App-Server RPC**（`yi-agent-app-server/src/rpc/thread/settings/`）：
   - 方法名：`thread/setPersistentMode`（在 `settings/mod.rs` 的 `owns()` 登记，需 `Scope::Control`）
   - 门控：检查 `persistent_gate::is_persistent_mode_enabled`，未开启返回 `-32601`
   - 参数：`{ threadId: string, enabled: boolean }`
   - 响应：`{ enabled: boolean }`
   - 副作用：翻转 `session.persistent_mode.set_enabled(enabled)`，并广播 `Notification::ThreadPersistentModeChanged { thread_id, enabled }`。不写 `ThreadStore`。
   - `thread/read` / `thread/resume` 响应或初始同步中可附带当前内存态 `persistentMode?: boolean`（默认 `false`），确保多客户端/重连时状态一致。
3. **App-Server Notifications**（`protocol.rs` + `ts-rs` 导出）：
   - `#[serde(rename = "thread/persistentModeChanged")]`：`{ thread_id: String, enabled: bool }`
   - `#[serde(rename = "turn/sleepStarted")]`：`{ thread_id: String, turn_id: String, seconds: u64, reason: Option<String> }`（`u64` 标注 `#[ts(type = "number")]`）
   - `#[serde(rename = "turn/sleepEnded")]`：`{ thread_id: String, turn_id: String, elapsed_seconds: u64, woken_by_user: bool }`
   - `ThreadStatus` 保持 `{ Idle, Running, AwaitingApproval }` 不变。
   - 当 turn 取消/结束时，客户端自动清除本地 `sleeping` 显示态（防止异常中断遗留 `∞ Sleeping`）。
   - 修改 `protocol.rs` 后运行 `just bindings-check` 同步 `desktop/src/lib/generated/` 并在 `desktop/src/lib/protocol.ts` re-export。

---

### 3.4 隔离边界（Subagent & Side Conversation）

| 场景 | `PersistentModeController` | `sleep` 工具 | 提示词注入 | 说明 |
|---|---|---|---|---|
| 根主会话（Persistent 关） | 挂载（`enabled = false`） | 过滤隐藏 + 执行拒绝 | 无 | 与普通会话完全一致 |
| 根主会话（Persistent 开） | 挂载（`enabled = true`） | 暴露可用 | 增量注入 + 续期 | 豁免 `max_turns` |
| Subagent worker | `None` | 不注册 | 无 | 独立装配，不继承父状态 |
| Side conversation | `None` | 不注册 | 无 | `PromptRole::Side` 与独立 session，fork 不继承 |

---

### 3.5 客户端交互设计

#### 3.5.1 Desktop GUI（`desktop/src/`）

1. **实验开关同步**：
   - `useHandshakeRecovery.ts`：`flagsP` 新增 `read("persistent_mode")` 并调用 `setPersistentModeFlagEnabled`。
   - `App.tsx`：新增 `persistentModeFlagEnabled` state；在 `flagsCall` 执行 `flags/set` 后重读 `flags/list` 回灌 `setPersistentModeFlagEnabled`。
   - `SettingsFlagsTab.tsx`：自动渲染 `REGISTRY` 中的 `persistent_mode` 行；必要时附简短提示说明开启后在对话输入框使用 `/persistent`。
2. **Slash 命令 `/persistent`**：
   - `desktop/src/lib/slash.ts`：注册 `persistent`（`availableDuringTurn: true`，允许在回合中切换；支持无参 toggle 及 `on` / `off` 参数）。
   - 当 `persistentModeFlagEnabled !== true` 时，从补全弹窗与 `/help` 列表中过滤隐藏；直接输入 `/persistent` 给出提示“需先在设置 → 实验功能中开启 persistent_mode”。
   - `useComposerActions.ts`：在 `onSlashCommand` 中处理 `persistent`，解析 `on` / `off` / 空（toggle），调用 `thread/setPersistentMode`，并用系统提示消息反馈当前状态（已开启/已关闭，附带说明：仅对当前会话生效）。
   - `zh` / `en` i18n：补齐 `common.slash.persistent*`、`shell` 状态栏与反馈文案、`settings.flags.*` 提示文案。
3. **会话状态与状态栏展示**：
   - `threadStore.ts`：在 `ThreadView` 新增 `persistentMode: boolean`（默认 `false`）与 `sleeping: { seconds: number; reason?: string; startedAt: number } | null`（默认 `null`）。
   - 监听 `thread/persistentModeChanged`、`turn/sleepStarted`、`turn/sleepEnded`；在 `turn/completed` 或 `status === "idle"` 时清空 `sleeping`。
   - `StatusBar.tsx`：新增可选徽章（参考 `InferenceBadge` 的无值即隐藏模式）：
     - 休眠中：`∞ Sleeping`（tooltip 显示剩余/目标时长与 `reason`）
     - Persistent 开启且未休眠：`∞ Persistent`
     - 关闭时完全隐藏。
   - **插话与中断**：运行中与休眠中均保持 `status === "running"`，用户直接发文本继续走现有 `turn/interject`（后端自动唤醒 `sleep`），点停止走 `turn/interrupt`。

#### 3.5.2 TUI（`yi-agent-rs/crates/yi-agent/src/tui/`）

1. **Flag 读取**：
   - 在 `main.rs` 启动 TUI 时通过 `yi_agent_flags::is_enabled(PERSISTENT_MODE_FLAG)` 注入 `TuiConfigSnapshot.persistent_mode_flag_enabled: bool`（同时保留闭包读取或重启生效说明）。
2. **Slash 命令 `/persistent`**：
   - `tui/slash.rs`：`SlashCommand` 新增 `Persistent`，支持无参 toggle 及 `on` / `off`；`persistent_mode_flag_enabled == false` 时不可补全且执行时提示未启用实验开关。
   - `tui/app/slash_exec.rs`：切换共享的 `PersistentModeController`，输出清晰分隔提示（`∞ 已开启 Persistent 模式（仅当前会话生效）` / `已关闭 Persistent 模式`）。
   - 旁路对话（`PopupScope::Side`）中不暴露 `/persistent`。
3. **状态栏与运行态**：
   - `SessionUi` / `StatusBarState` 新增 `persistent_mode: bool` 与 `sleeping: Option<SleepDisplay>`。
   - 监听 `AgentEvent::SleepStarted` / `SleepEnded` 更新状态；turn 结束时自动清空 `sleeping`。
   - `tui/statusbar.rs` `render_statusbar_with_side_activity`：按宽度预算在第 1 段运行态旁插入 `∞ Sleeping` 或 `∞ Persistent`（优先于费用/模型段被保留）。
   - 运行中用户输入继续走现有 `DeliveredInterjections` → `agent.interject` → `sleep_wake` 唤醒；`Esc` 走现有 `channels.interrupt` 立即取消。

---

## 4. 测试与实测验证计划

### 4.1 自动化测试

1. **`yi-agent-flags` 单测**：
   - 现有 `REGISTRY` 不变量测试自动校验 `persistent_mode` 默认 `false`、未过期、名称唯一合法。
2. **`yi-agent-core` 单测**：
   - `PersistentModeController` 全状态转移：关闭态零注入 → 开启首轮 `Full` → 同轮无重复 → 未满续期间隔不续期 → 满续期间隔发出 `RenewedDeadline` → 跨多间隔长睡只续一次 → `refresh = 0` 固定不续期 → 新 turn 发 `NewTurnDeadline` → 关闭发 `Retire` → 再次关闭无重复 → `on_compaction` 后重注 `Full` 且保留已续期 deadline。
   - `Agent::run_loop` mock 测试：
     - Persistent 开启时豁免 `max_turns`（例如设置 `max_turns = 2`，连续跑 4 轮 tool call 正常完成）；关闭时仍受 `max_turns = 2` 限制。
     - `sleep` 工具 schema 仅在 `persistent_mode` 开启时发给模型；关闭后立即隐藏。
     - subagent 与 side conversation 无 `persistent_mode` 注入且无 `sleep` 工具。
3. **`yi-agent-tools` 单测**：
   - `SleepTool` 参数校验（`0`、负数、`3601` 拒绝；`1..=3600` 合法）。
   - 正常到期返回 `completed` 与实际秒数。
   - `watch` 唤醒信号触发提前返回 `woken_by_user`（且历史旧信号不会误唤醒下一次 `sleep`）。
   - future drop（模拟 `call_token` 取消）立即释放，不泄漏任务。
   - 关闭态直接调用 `SleepTool` 被拒绝。
4. **`yi-agent-app-server` 集成测试**：
   - `persistent_gate = constant(false)` 时 `thread/setPersistentMode` 返回 `-32601`，`capabilities.persistent_mode == false`。
   - `persistent_gate = constant(true)` 时完整端到端 mock 链路：`thread/setPersistentMode(true)` → 收到 `thread/persistentModeChanged` → turn 中模型调用 `sleep` → 收到 `turn/sleepStarted` → 客户端发 `turn/interject` → `sleep` 提前结束并收到 `turn/sleepEnded(woken_by_user: true)` → 模型收到插话并完成回合。
   - 会话不继承验证：新建另一 thread / fork / side conversation 默认均为 `false`。
   - `just bindings-check` 全绿。
5. **Desktop & TUI 单测**：
   - Desktop：`slash.test.ts` 校验 `/persistent` 门控与帮助分组一致性；`threadStore` 测试验证 `persistentModeChanged` / `sleepStarted` / `sleepEnded` / `idle` 清理；状态栏徽章渲染测试；i18n 类型编译通过。
   - TUI：`slash.rs` 命令唯一性与门控测试；`statusbar.rs` 宽/窄屏下 `∞ Persistent` 与 `∞ Sleeping` 渲染测试。

### 4.2 手工实测指引（Dev 构建 + 真实模型）

在 `dev` 构建下可用短周期环境变量快速实测全链路：

```bash
YI_AGENT_PERSISTENT_BUDGET_SECONDS=120 \
YI_AGENT_PERSISTENT_REFRESH_SECONDS=30 \
  # 启动 dev Desktop 或 TUI
```

验收清单：
1. 在 Desktop「设置 → 实验功能」打开 `persistent_mode`（或在 CLI 执行 `yi-agent flags set persistent_mode on`）。
2. 新建会话确认默认处于普通模式（无徽章）；输入 `/persistent` 后状态栏出现 `∞ Persistent`。
3. 下达需要等待的任务（例如“每 15 秒检查一次某文件是否出现，出现后总结内容，期间使用 sleep 等待”），观察状态栏切换为 `∞ Sleeping`。
4. 在 `∞ Sleeping` 期间直接发送插话（如“改查另一个文件”），确认 `sleep` 立即提前唤醒、模型转向新目标。
5. 再次进入 `∞ Sleeping` 后点击停止 / 按 `Esc`，确认立即干净中断，状态栏退出 `∞ Sleeping`。
6. 在同一会话发起 `/side` 旁路对话，确认旁路无 `∞ Persistent` 且不可用 `/persistent`；重启应用后确认会话回到普通模式。

---

## 5. 风险与权衡

| 风险 | 缓解措施 |
|---|---|
| 通用模型未经过专门 Persistent 后训练，可能在长任务中过度 `sleep` 或过早 `EndTurn` | 明确作为 `dev` 实验开关先行实测；`sleep` 强制 `1..=3600` 秒上限；指令文案强调“仅等待外部事件时 sleep”与“完整验证后再收尾” |
| 豁免 `max_turns` 后若模型陷入死循环可能持续消耗 token | 仅在用户显式开启 `/persistent` 的单次会话生效；用户可随时点击停止 / 按 `Esc` 中断，且全过程有明显 `∞ Persistent` / `∞ Sleeping` 状态提示 |
| 唤醒信号残留导致下一次 `sleep` 被立即误唤醒 | 采用 `tokio::sync::watch<u64>` 版本号机制，每次进入 `sleep` 前先 `borrow_and_update()` 对齐版本，杜绝残留 permit |
| 运行中在设置页关闭 `persistent_mode` 总开关 | Gate 使用闭包实时求值；下一次 `think_phase` 前若检测到总开关关闭，自动关闭会话态并广播 `thread/persistentModeChanged { enabled: false }` |
