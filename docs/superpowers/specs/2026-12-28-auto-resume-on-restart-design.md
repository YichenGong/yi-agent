# App-Server 重启自动续跑运行中会话（Auto-Resume on Restart）设计规格

- 日期：2026-12-28
- 状态：Approved（待实现）
- 影响范围：`yi-agent-flags`、`yi-agent-app-server`

---

## 1. 背景与目标

### 1.1 问题现状

当 `yi-agent` 桌面端或 `app-server` 因系统重启、进程崩溃、强制关闭（`SIGKILL` / Tauri 退出调用 `kill_all_slots`）或断电而意外终止时：

- 虽然 `ThreadStore` 每 500ms 通过 `<thread_id>.partial.json` 落盘了进行中 turn 的增量 checkpoint，且 `yi-agent-core` 的 `repair_unpaired_tool_uses` 能在重开时自动修复未配对的工具调用；
- 但 `app-server` 内存中的热会话表 `threads` 与运行态会随进程消失，重启后 `thread/listAll` 将所有冷会话统一报告为 `Idle`（最多带 `has_interrupted_turn` 提示）；
- 用户必须手动逐个打开被中断的会话并重新输入指令，正在运行的普通会话、组长（Lead）会话与看板实现卡均无法在重启后自动接续执行。

### 1.2 目标

实现 **App-Server 重启自动续跑** 特性：当 `app-server` 意外关闭后重新启动时，能够识别关闭前正在运行的会话，自动完成冷装配并投递续跑 turn，使其恢复为 `Running` 状态并继续完成原任务。

### 1.3 范围与非目标

**本次范围（In Scope）**：
1. **宿主范围**：仅 `yi-agent-app-server`（自动覆盖 Desktop GUI、Web、移动端与 Remote SSH 客户端）。
2. **恢复对象**：普通会话、组长（Lead）会话、看板实现卡（Kanban implementation cards）。
3. **发布门控**：作为 `yi-agent-flags` 中的 dev-only 实验开关 `auto_resume_on_restart`（默认 `false`），开关关闭时零写盘、零恢复、零副作用。
4. **安全护栏**：内置 Crash-Loop 防护（同一中断链路连续自动续跑达到上限后熔断）与 Stale TTL（超过 24 小时不再自动续跑）。

**明确非目标（Out of Scope）**：
1. 不包含 CLI / TUI（`yi-agent` 二进制交互终端）的自动续跑。
2. **不自动续跑处于 `AwaitingApproval`（等待权限审批）状态的会话**——等待人类决策的动作必须在重启后保持静默，由用户手动审视处理。
3. 不自动重建 `ProcessManager` 托管的后台子进程（如 dev server）；被中断的会话在续跑时可按需自行重启所需进程。
4. 不修改桌面端前端协议或 `ThreadStatus` 枚举，不新增独立前端设置页组件（由现有 `SettingsFlagsTab` 自动渲染实验开关）。

---

## 2. 总体架构

采用 **「实时运行态账本（ActiveSessionLedger）+ 启动自动续跑调度器（Boot Auto-Resume）」** 架构，不依赖脆弱的 `SIGTERM` 退出钩子（因为 `SIGKILL`、崩溃、断电和 Tauri `kill_all_slots` 均不会触发优雅退出）：

```
运行期（每次 turn 状态变化）
  Turn Start (Running)          ──▶ ActiveSessionLedger::record_running()   ──▶ 原子写 active-sessions.json
  PermissionRequest             ──▶ ActiveSessionLedger::update_status(AwaitingApproval)
  Permission Decision           ──▶ ActiveSessionLedger::update_status(Running)
  thread/setPersistentMode      ──▶ ActiveSessionLedger::update_persistent_mode()
  Turn Finish / Interrupt / Err ──▶ ActiveSessionLedger::remove()
  崩溃 / SIGKILL / 强退         ──▶ 不清理账本，条目保留在磁盘

重启期（app-server serve() 初始化完成、首次 driver_tick 之前）
  auto_resume_gate() == false?  ──▶ 跳过，不触碰账本
  auto_resume_gate() == true?   ──▶ 读取 active-sessions.json
                                ──▶ 过滤：仅保留 status == Running、未超 TTL、未触发 Crash-Loop、cwd 有效
                                ──▶ 逐个冷装配：ServeLauncher::restore_driver_thread(thread_id, cwd, env)
                                ──▶ 可选恢复 persistent_mode
                                ──▶ 投递 Recovery Continuation Turn（带 root_turn_id 与 attempt + 1）
                                ──▶ 失败或被过滤条目立即从账本清理（单条失败不阻塞其余会话）
```

---

## 3. 详细设计

### 3.1 实验开关与门控

1. **`yi-agent-flags` 注册**：
   - 在 `crates/yi-agent-flags/src/registry.rs` 新增常量与注册项：
     ```rust
     pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";
     ```
     注册项配置：
     - `name`: `AUTO_RESUME_ON_RESTART_FLAG`
     - `summary`: `"重启自动续跑：app-server 意外关闭并重启时，自动恢复并续跑关闭前仍在运行的普通、组长与看板会话（不含等待审批中的会话）"`
     - `owner`: `"yichen"`
     - `expires_on`: `"2027-06-30"`
     - `default`: `false`
2. **`yi-agent-app-server` 门控模块**：
   - 新增 `crates/yi-agent-app-server/src/auto_resume_gate.rs`，与 `persistent_gate.rs` 完全同构：
     - `pub const AUTO_RESUME_ON_RESTART_FLAG: &str = yi_agent_flags::registry::AUTO_RESUME_ON_RESTART_FLAG;`
     - `pub type AutoResumeGate = Arc<dyn Fn() -> bool + Send + Sync>;`
     - `pub fn resolve_from_store(flags_path: &Path, build_kind: &str) -> bool`
     - `pub fn from_process_environment() -> AutoResumeGate`
     - `pub fn constant(enabled: bool) -> AutoResumeGate`
     - `pub fn is_auto_resume_enabled(gate: Option<&AutoResumeGate>) -> bool`（`None` 时 fail-closed 返回 `false`）
3. **接入 `RuntimeAttachments` 与 `initialize` capabilities**：
   - `RuntimeAttachments` 新增 `pub auto_resume_gate: crate::auto_resume_gate::AutoResumeGate`。
   - 生产构造点（`server/transport/scoped.rs` 两处）注入 `crate::auto_resume_gate::from_process_environment()`；测试夹具（`test_support.rs` 等）默认注入 `crate::auto_resume_gate::constant(false)` 并支持测试覆盖。
   - `serve()` 的 `initialize` 响应 `capabilities` 对象新增 `"auto_resume_on_restart": (auto_resume_gate)()`。

### 3.2 实时运行态账本（`ActiveSessionLedger`）

新增模块 `crates/yi-agent-app-server/src/active_session_ledger.rs`。

#### 3.2.1 存储路径与隔离策略

- **文件路径**：`<resident_dir>/active-sessions.json`（与 `app-server.lock` 位于同一实例主目录，生产环境即 `~/.yi-agent/active-sessions.json` 或 `$YI_AGENT_HOME/active-sessions.json`）。
- **无盘模式**：当 `resident_dir.as_os_str().is_empty()`（裸测试环境）时，账本在内存工作但不写盘，避免污染宿主文件系统。
- **原子写入**：先写同目录临时文件 `active-sessions.json.tmp.<pid>.<seq>`，再 `std::fs::rename` 覆盖目标文件，确保崩溃不会留下半写损坏的 JSON。
- **并发与容错**：内部使用 `std::sync::Mutex<LedgerState>` 保护内存表与写盘串行化；锁中毒时按项目约定恢复内部值；磁盘 JSON 损坏或 schema 版本不兼容时打印警告并回退为空表，绝不阻塞 `app-server` 启动。

#### 3.2.2 数据结构

```rust
pub const LEDGER_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_STALE_TTL_SECS: i64 = 24 * 60 * 60; // 24 hours
pub const MAX_RECOVERY_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerSessionStatus {
    Running,
    AwaitingApproval,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSessionEntry {
    pub thread_id: String,
    pub cwd: String,
    pub turn_id: String,
    /// 同一中断恢复链路的根 turn_id，用于 Crash-Loop 计数。
    pub root_turn_id: String,
    /// 当前链路已自动续跑的次数（0 = 原始 turn，1 = 第 1 次自动续跑，...）。
    pub recovery_attempts: u32,
    pub status: LedgerSessionStatus,
    pub started_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_ref: Option<String>,
    /// 看板实现卡等被驱动会话的运行时环境变量（如看板句柄）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_session_env: Vec<(String, String)>,
    #[serde(default)]
    pub persistent_mode: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActiveSessionLedgerFile {
    pub version: u32,
    pub sessions: Vec<ActiveSessionEntry>,
}
```

#### 3.2.3 写入时机与门控

- **门控原则**：所有写入操作均先检查 `(auto_resume_gate)()`。开关关闭时，`record_running` / `update_status` / `update_persistent_mode` 直接 no-op，**不创建、不修改** `active-sessions.json`。
- **`remove(&thread_id)` 例外**：如果内存或磁盘存在该 `thread_id` 条目，即使开关在运行中被关闭，turn 结束时仍移除该条目，防止残留过期记录。
- **各生命周期钩子**：
  1. **Turn 启动**：在 `server/driver/turn_driver.rs` 中 turn 首次落盘 `.partial.json` 之后（约 698 行），调用 `ledger.record_running(ActiveSessionEntry { ... })`：
     - `driver_project` / `driver_ref` 从 `store.read_meta(thread_id)` 获取（若不可用则 `None`）；
     - `extra_session_env` 由装配该会话的 `SessionDriverCtx` 持有（在 `start_thread_core` / `restore_driver_thread` 时传入，普通会话为空 `Vec::new()`，看板实现卡保留其 `env`）；
     - `persistent_mode` 从 `ThreadSession` / driver 共享的 `PersistentModeController::is_enabled()` 读取；
     - `root_turn_id` 与 `recovery_attempts`：若本轮 `TurnPrompt.recovery` 为 `Some(RecoveryContext { root_turn_id, attempt })`，则写入 `(root_turn_id, attempt)`；否则写入 `(turn_id, 0)`。
  2. **等待权限审批**：在 `turn_driver.rs` 切换 `ThreadStatus::AwaitingApproval`（约 1130 行）时，同步调用 `ledger.update_status(thread_id, LedgerSessionStatus::AwaitingApproval)`。
  3. **审批返回恢复运行**：在 `turn_driver.rs` 恢复 `ThreadStatus::Running`（约 1164 行）时，同步调用 `ledger.update_status(thread_id, LedgerSessionStatus::Running)`。
  4. **持久模式切换**：在 `thread/setPersistentMode` RPC 成功切换后，调用 `ledger.update_persistent_mode(thread_id, enabled)`。
  5. **Turn 收尾（正常完成 / 手动中断 / 错误 / 客户端断连）**：
     - 在 `server/turn/persist.rs` 的 `persist_and_finish_turn` 将状态置回 `ThreadStatus::Idle`（约 237 行）且 `turn_id.is_some()` 时，调用 `ledger.remove(thread_id)`；
     - 在 `turn_driver.rs` 客户端断连直接清 checkpoint 退出路径（约 1124 行）同样调用 `ledger.remove(thread_id)`；
     - `clear` / `compact` / `SetPreserveThinking`（`turn_id.is_none()`）不触发 `record_running`，不影响账本。

### 3.3 启动自动续跑调度器（Boot Auto-Resume）

新增模块 `crates/yi-agent-app-server/src/server/auto_resume.rs`。

#### 3.3.1 执行时机

在 `server/transport/mod.rs` 的 `serve()` 中：
- 所有共享状态（`workspaces`、`runtimes`、`threads`、`hub`、`turn_tx`、`pending`、`perm_seq`、`live_parents`、`live_sessions`、`lead_inbox`、`lead_action_inbox`、`peer_inbox`、`active_ledger`）初始化完成后；
- **进入 `select!` 主循环与首次 `driver_tick` 之前**，调用 `run_boot_auto_resume(...)`。

选择在首次 `driver_tick` 之前执行有两个关键收益：
1. 看板实现卡在 `driver_tick` 观测之前就已经进入 `threads` 并处于 `Running` 状态，看板驱动不会把刚刚重启恢复的卡片误判为 `stale`；
2. 桌面端或远端客户端重连后首次调用 `thread/listAll`，能直接拿到这些会话的 `status: "running"`。

#### 3.3.2 过滤规则与安全护栏

`select_resumable_entries(entries, now_epoch_secs, ttl_secs)` 为纯函数（便于单测覆盖），返回 `(resumable, dropped_with_reason)`：

| 判定条件 | 处理 | 原因标识 |
|---|---|---|
| `entry.status != LedgerSessionStatus::Running` | 丢弃并从账本删除 | `awaiting_approval` |
| `now_epoch_secs.saturating_sub(entry.updated_at) > ttl_secs` | 丢弃并从账本删除 | `stale_ttl_exceeded` |
| `entry.recovery_attempts >= MAX_RECOVERY_ATTEMPTS`（`3`） | 丢弃并从账本删除 | `crash_loop_limit_reached` |
| `cwd` 路径不存在或不是目录 | 丢弃并从账本删除 | `workdir_missing` |
| `thread_id` 非法或已在 `threads` 热表中 | 跳过（若非法则删除） | `invalid_or_already_hot` |

TTL 解析顺序：环境变量 `YI_AGENT_AUTO_RESUME_TTL_SECS`（解析为非负 `i64`）→ 默认 `DEFAULT_STALE_TTL_SECS`（`86_400` 秒 / 24 小时）。

#### 3.3.3 单会话恢复流程与错误隔离

对每一条通过过滤的 `entry` 顺序执行（单条失败不中断其余条目的恢复）：

1. 构造 `ServeLauncher`（复用 `serve()` 主循环同款参数，与 `driver_tick` / `peer` 路径一致）。
2. 调用 `launcher.restore_driver_thread(&entry.thread_id, &entry.cwd, entry.extra_session_env.clone()).await`：
   - 内部自动获取 `ThreadWriterLock`（若已被其他进程持有则报错跳过，避免双写冲突）；
   - 调用 `ThreadStore::restore_for_driver` 严格读历史并自动将 `.partial.json` 升格进历史记录；
   - 重建 Agent、工具集、沙箱与 delegation（若 `extra_session_env` 非空且 delegation 失败则报 `RestoreFailed`，绝不丢弃看板 env）。
3. 若 `entry.persistent_mode && (persistent_gate)()`，在已登记的 `ThreadSession` 上调用 `session.persistent_mode.set_enabled(true)`。
4. 构造续跑提示词 `build_recovery_prompt(&entry)`：
   - **普通会话 / 组长会话**：
     > `[系统自动恢复] 上一轮执行因进程意外重启而中断。请先查看当前对话历史与工作区文件状态，核对中断前已完成的步骤（避免重复已生效的修改或副作用），然后直接继续完成未完成的任务。`
   - **看板实现卡**（`entry.driver_project.is_some() || entry.driver_ref.is_some()`）：
     > `[系统自动恢复] 上一轮看板卡片执行因进程意外重启而中断。请先查看对话历史、当前 git/工作区状态以及原任务要求，核对中断前已完成的步骤，继续完成实现与验证，并按原看板契约汇报最终结果。`
5. 通过统一的 turn 投递路径将 `TurnPrompt` 送入该会话的 `prompt_tx`，并携带：
   ```rust
   pub struct RecoveryContext {
       pub root_turn_id: String,
       pub attempt: u32, // entry.recovery_attempts + 1
   }
   ```
   同时将 `session.active_turn_id` 设为新 `turn_id`、将 `session.status` 置为 `ThreadStatus::Running` 并广播 `thread/status/updated`。
6. **错误收尾**：
   - 若冷装配或投递失败，打印 `[app-server] auto-resume skipped for <thread_id>: <err>` 日志，并调用 `active_ledger.remove(&entry.thread_id)` 清理该条目，避免下次启动死循环重试。
   - 若所有过滤后被丢弃的条目（`awaiting_approval` / `stale` / `crash_loop` / `workdir_missing`）也在扫描结束时一并从账本清理。

---

## 4. 关键边界与风险控制

1. **Crash-Loop 熔断**：
   - 场景：某会话的提示词或工具触发了确定性进程崩溃（例如 OOM 或原生 FFI 崩溃）。
   - 机制：原始 turn 记 `recovery_attempts = 0`；第 1 次自动续跑记 `1`，第 2 次记 `2`，第 3 次记 `3`。如果第 3 次自动续跑再次崩溃，第 4 次重启时因 `recovery_attempts >= 3` 被熔断丢弃并清理账本，彻底阻断无限重启循环。
   - 正常恢复后：当续跑 turn 成功结束并落盘，账本条目被删除；之后用户再发起新 turn，重新从 `recovery_attempts = 0` 开始计数。
2. **多进程互斥**：
   - 即使两个 `app-server` 实例意外读到同一账本，`restore_driver_thread` 中的 `ThreadWriterLock`（文件锁 `flock`）会阻止第二个进程接管已被锁定的 thread。
3. **未配对工具调用修复**：
   - 进程崩溃时 `.partial.json` 可能记录了刚发出 `tool_use` 但尚未收到 `tool_result` 的消息。`restore_for_driver` 升格 `.partial.json` 后，续跑 turn 进入 `yi-agent-core` 的 `run_loop` 时，现有的 `repair_unpaired_tool_uses` 会自动补齐错误 `ToolResult`，保证发往 LLM provider 的消息序列合法。
4. **开关关闭的严格零影响**：
   - 当 `auto_resume_on_restart` 为 `false`（默认，或 release 构建硬闸关闭）：
     - 运行期不写 `active-sessions.json`；
     - 启动期不读、不恢复任何会话；
     - 所有现有单测和集成测试行为逐字节不变。
5. **看板实现卡协同**：
   - 看板实现卡在 `ServeLauncher::launch` 装配会话时，将 `env` 透传进 `SessionDriverCtx`（和 `extra_session_env`），因此重启恢复时能完整带回卡片 worktree 与看板工具所需的环境变量。
   - 若某卡片因 worktree 已被删除等原因恢复失败，条目被移除，看板原有 `driver_tick` 会自然接管并将其标记为 `NeedsYou`。

---

## 5. 测试与验收计划

### 5.1 单元测试
- `yi-agent-flags`：注册表测试（默认关闭、未过期、名称唯一）。
- `auto_resume_gate.rs`：闭包实时翻转、`None` fail-closed、`resolve_from_store` 与构建类型硬闸。
- `active_session_ledger.rs`：
  - 原子写与重新加载 round-trip；
  - `Running` → `AwaitingApproval` → `Running` → `remove` 状态机；
  - `update_persistent_mode` 同步；
  - 损坏 JSON 容错回退；
  - `resident_dir` 为空时不写盘；
  - `select_resumable_entries` 覆盖：`Running` 通过、`AwaitingApproval` 排除、TTL 超时排除、`recovery_attempts >= 3` 排除、缺失 `cwd` 排除。

### 5.2 集成 / E2E 测试（`yi-agent-app-server`）
1. **普通会话崩溃重启自动续跑**：模拟运行中写入 `.partial.json` 与 `active-sessions.json` → 开启 `auto_resume_gate` 启动 `serve()` → 验证会话自动进入 `threads`、状态变为 `Running`、收到续跑 prompt 且最终正常落盘并清空账本条目。
2. **看板实现卡崩溃重启自动续跑**：账本条目带 `driver_project`/`driver_ref`/`extra_session_env` → 启动 `serve()` → 验证冷装配成功、续跑 prompt 包含看板续跑指示、正常完成后账本清空。
3. **等待审批会话不自动续跑**：账本条目 `status: AwaitingApproval` → 启动 `serve()` → 验证不被恢复、账本条目被清理。
4. **Crash-Loop 防护**：账本条目 `recovery_attempts: 3` → 启动 `serve()` → 验证不被恢复、账本条目被清理；`recovery_attempts: 2` 时允许最后一次续跑且写回账本为 `3`。
5. **开关关闭零副作用**：`auto_resume_gate = constant(false)` → 运行 turn 不生成 `active-sessions.json`；即使磁盘预先存在 `active-sessions.json`，启动也不触发恢复。
6. **Persistent Mode 恢复**：账本条目 `persistent_mode: true` 且 `persistent_gate = true` → 重启后验证 `session.persistent_mode.is_enabled() == true`。

---

## 6. 进度维护

实现完成后，在对应 commit 中同步更新 `docs/project-management/` 相关模块进度与 `docs/project-management/README.md`。
