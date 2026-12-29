# Auto-Resume on Restart 可靠性修复与冷恢复架构简化设计

**日期**：2026-12-30
**状态**：Draft
**关联设计**：`docs/superpowers/specs/2026-12-28-auto-resume-on-restart-design.md`

---

## 1. 背景与根因分析

开启实验开关 `auto_resume_on_restart` 后，用户在服务/sidecar 重启时仍频繁在界面看到：

> 「本轮任务因服务重启而意外中断，未全部完成。」

### 1.1 硬不变量（精确触发链）

1. 该中文文案位于 `desktop/src/lib/i18n/messages/zh/shell.ts:392`（`chat.interrupted.serverRestarted`），仅在 `desktop/src/components/MainLayout.tsx:663-664` 当 `current?.session.lastInterruptedReason === "crashed"` 时渲染。
2. 前端唯一写入 `"crashed"` 的入口是 `desktop/src/lib/session.ts:1286-1289`：收到 `turn/completed` 且 `turn_id === "crashed"`。
3. 后端唯一发射 `turn_id: "crashed"` 的入口是 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:743-765`（`replay_history`）：仅当 `loaded.pending_turn == true`（即磁盘上 `<thread_id>.partial.json` 仍未升格进 SQLite），且前端对该会话发起了全量 `thread/resume`。

因此，开启 `auto_resume_on_restart` 后仍看到该文案，必然意味着：**重启后 `run_boot_auto_resume` 未能成功恢复该会话并升格其 `.partial.json`（或根本未将其纳入续跑），导致 `.partial.json` 滞留磁盘，前端冷开触发 `thread/resume` 发射 `turn_id: "crashed"`。**

### 1.2 已查明的 6 项根因

| 编号 | 根因 | 代码证据 | 后果 |
|---|---|---|---|
| **R1** | **首轮（或 `/clear` 后首轮）早期重启必败，且违背“失败不改盘”契约** | `turn_driver.rs:703-721` 写首份 `.partial.json` 时传 `agent.session().messages().to_vec()`，此时本轮用户输入尚未进入 `messages`；`checkpoint_dirty` 直到首个 `ItemCompleted`（`turn_driver.rs:1341`）+ 500ms tick 才刷盘。重启后 `ThreadStore::restore_for_driver`（`thread_store/turns.rs:537, 560-565`）先在 L537 调 `promote_partial_strict` 改盘删 `.partial.json`，紧接着在 L560 因 `!items.is_empty() && messages.is_empty()` 报错 `InvalidData`。 | 首轮早期重启必然续跑失败、被删账本，且已破坏磁盘状态。 |
| **R2** | **账本写盘受 `auto_resume_gate` 门控，运行中开启开关漏记** | `ActiveSessionLedger::record_running` / `update_status` / `update_persistent_mode`（`active_session_ledger.rs:140-185`）在开关关闭时直接 no-op，且 `record_running` 仅在 turn 启动时调用一次（`turn_driver.rs:725`）。 | 任务运行中途打开 `auto_resume_on_restart`，该会话从未入账；重启后 `.partial.json` 留盘，打开必现 `crashed`。 |
| **R3** | **重启瞬时 `thread.lock` 竞争（`Busy`）不重试，直接放弃并删账本** | `bridge.rs:1010-1017` `kill_sidecar` 仅 `child.kill()` 不等待旧进程退出，监督循环默认首次重启间隔仅 `200ms`（`bridge.rs:3036`）。新 sidecar 立刻执行 `run_boot_auto_resume` → `driver_resume.rs:145-149` `acquire_thread_lock` 若遇旧进程尚未释放 flock 返回 `Busy` → `auto_resume.rs:231-238` 直接记失败并永久移除账本条目，`.partial.json` 留盘。 | sidecar 快速重启时高频跳过续跑，前端重连立刻撞上 `crashed`。 |
| **R4** | **单项目无头宿主写账本受门控，与 `serve()` 口径一致化需要同步去门控** | `server/driver/single_project.rs:179-185` 持有 `ActiveSessionLedger::new(&config.instance_home, auto_resume_gate)`，受门控限制且只写不续跑（续跑由 `serve()` 负责，避免单项目宿主误抢其它项目的全局会话）。 | 需随 `ActiveSessionLedger::new` 去门控同步更新，保证无头宿主产生的运行中卡片在 `serve()` 接管或重启后同样可被自动续跑。 |
| **R5** | **自动续跑成功后，前端仍常驻 `sidecar_exited` 中断横幅与侧栏红点** | sidecar 退出时 `notificationRouter.ts:893-911` 写入 `lastInterruptedReason = "sidecar_exited"` 与 `clientInterruptedIds`。重连后 `handshakeRecovery.ts:833` → `store.seed()` → `session.syncTurnActiveFromStatus("running")`（`threadStore.ts:612` / `session.ts:494-504`）仅置 `turnActive = true`，未清除 `lastInterruptedReason` 与 `clientInterruptedIds`；随后 `selectThread` 走 running snapshot（`thread/readItems`），全程无 `turn/started`。 | 即使后端续跑成功，用户仍一直看到中断横幅与红点，误以为任务已断。 |
| **R6** | **两条冷恢复与装配路径分裂且重复** | `driver_resume.rs::restore_driver_thread`（548 行）与 `rpc/thread/lifecycle/resume.rs::handle`（768 行）各自独立实现 Session 构造、usage 恢复、sandbox baseline 解析、`build_agent`、`attach_delegation_async`、`attach_persistent_mode`、driver 启动；且读盘策略分裂为 `restore_for_driver` 与 `load_for_activation`。 | 维护成本高、修复一侧漏另一侧，后续特性极易漂移。 |

> 说明：此外 `auto_resume_on_restart` 当前在 `yi-agent-flags/src/registry.rs` 中注册为实验开关（`stable`/`release` 构建下恒为 `false`）；本设计保持其实验开关定位不变，待可靠性验证稳定后再独立评估毕业。

---

## 2. 顺着技术路径的架构简化原则

本次不仅修点状 bug，而是借此把“崩溃恢复 → 冷装配 → 前端状态收敛”的主干收口为更简单、更不容易分叉的结构：

1. **单一真相源分层：`.partial.json` 管“未完成 turn 事实”，`active-sessions.json` 降级为无门控轻量索引**
   - `<thread_id>.partial.json` 在 turn 启动首帧即包含本轮 `user` `Message`，成为任意时刻可恢复上下文的唯一权威载体。
   - `active-sessions.json` 始终轻量化记录运行中会话的附加恢复元数据（`cwd`、`root_turn_id`、`recovery_attempts`、`extra_session_env`、`persistent_mode`、`status`），**写盘不再受 `auto_resume_gate` 门控**。`auto_resume_gate` 仅在启动阶段（`run_boot_auto_resume`）唯一处决定“是否执行自动续跑”。
   - 好处：彻底消除“中途开开关漏记”与“写侧/读侧双门控漂移”；同时写盘是单次小 JSON 原子替换，对正常 turn 延迟可忽略。
2. **读盘校验与磁盘升格严格分离（两阶段提交语义）**
   - `ThreadStore::restore_for_driver` 必须先完成所有只读解析与合法性校验（meta、cwd、history、partial、非空 messages），**全部通过后**才在最后一步执行 `promote_partial_strict`。
   - 好处：真正兑现“失败时零改盘”契约，避免半升格损坏历史。
3. **抽取统一的冷装配内核 `server/cold_activation.rs`**
   - 将 `driver_resume.rs` 与 `rpc/thread/lifecycle/resume.rs` 重复的「Session 重建 + usage 恢复 + sandbox baseline 解析 + `build_agent` + `attach_delegation_async` + `attach_persistent_mode`」收敛为单一共享函数 `assemble_cold_agent`。
   - 两个入口仅保留各自真实的协议差异（`thread/resume` 负责 RPC 响应与 `historyFirst` 历史回放；`restore_driver_thread` 负责跨进程锁 + `env` 硬约束）。
4. **前端中断态单一收敛规则**
   - 只要服务端权威状态明确该会话处于活跃态（`syncTurnActiveFromStatus("running" | "awaiting_approval")` 或收到 `turn/started`），自动清除陈旧的重启/断连类中断态（`sidecar_exited` / `crashed`）与 `clientInterruptedIds`。不再依赖“碰巧收到 `turn/started`”。

---

## 3. 详细设计

### 3.1 首帧 checkpoint 包含本轮 user message（修复 R1）

**文件**：`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`

在 `turn_driver.rs:703-721` 构造首份 `PartialTurn` 时：
- 此时 `blocks: Vec<yi_agent_core::ContentBlock>` 已构造完成（L687-698），且 `agent.session().messages()` 尚未 push 本轮用户输入。
- 改为构造 `initial_messages`：
  ```rust
  let mut initial_messages = agent.session().messages().to_vec();
  initial_messages.push(yi_agent_core::Message {
      role: yi_agent_core::Role::User,
      content: blocks.clone(),
  });
  ```
- 将 `initial_messages` 传入首帧 `build_partial(..., initial_messages, None, None)`。

**不变量**：
- 任意 turn（含首轮、`/clear` 后首轮）只要落出了 `.partial.json`，其 `partial.messages` 必然非空且末尾正是本轮用户输入。
- 若 turn 正常推进到首个 `ItemCompleted`，后续 `checkpoint_tick` 继续使用 `agent.session().messages().to_vec()`（此时 agent 内部已包含本轮 user message 及工具/助手消息），无重复消息。
- 极端情况下（首轮刚发完 prompt 尚未收到模型任何响应就崩溃），重启后 `restore_for_driver` 升格的 `messages` 恰好是 `[User(blocks)]`，恢复轮追加恢复提示词即可无缝继续原任务。

### 3.2 `ThreadStore::restore_for_driver` 先校验后升格（修复 R1 改盘契约）

**文件**：`yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs`

调整 `restore_for_driver`（L505-575）的执行顺序：
1. 在内存中解析 `partial_text`，合并 `partial.items`、`partial.messages`、`partial.usage`、`partial.usage_total`、`pending_timing`，记录 `pending_promote: Option<bool>`（`Some(committed)` 表示需要升格/清理，`None` 表示无需操作）。**此阶段不写磁盘**。
2. 执行全部只读合法性校验：
   - `!has_log && items.is_empty()` → 返回 `Err(InvalidData)`（此时磁盘字节未动）。
   - `!items.is_empty() && messages.is_empty()` → 返回 `Err(InvalidData)`（此时磁盘字节未动）。
3. 全部校验通过后，若 `let Some(committed) = pending_promote`，再调用 `self.promote_partial_strict(id, committed)?`。

**不变量**：
- 任何校验失败（包括 meta 损坏、cwd 不匹配、log 损坏、partial 损坏、空 history、空 messages）都保证磁盘上 `.meta.json`、`.jsonl`、SQLite、`.partial.json` 零修改。

### 3.3 账本写盘去门控 + `Busy` 锁竞争短退避重试（修复 R2、R3）

#### 3.3.1 `ActiveSessionLedger` 写盘去门控

**文件**：
- `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`

改动：
- `ActiveSessionLedger::new(resident_dir: &Path)` **不再持有 `AutoResumeGate`**（或移除写路径上的 `if !(self.gate)() { return; }` 拦截）。
- `record_running`、`update_status`、`update_persistent_mode`、`remove`、`remove_many` 始终同步维护 `active-sessions.json`。
- `auto_resume_gate` 仍保留在 `run_boot_auto_resume` 入口（`server/auto_resume.rs:153`）与 `initialize` capabilities 上报（`server/transport/mod.rs:964`）。
- 当 `auto_resume_on_restart` 关闭时：
  - `run_boot_auto_resume` 依然直接早退、不读盘、不续跑；
  - 正常结束的 turn 会通过 `ledger.remove(thread_id)` 清理条目，账本不会无限膨胀；
  - 若用户在任务运行中途打开 `auto_resume_on_restart` 并重启，账本里**已经有**该会话条目，重启后立刻自动续跑。

#### 3.3.2 `run_boot_auto_resume` 对 `Busy` 锁竞争执行有界短退避重试

**文件**：
- `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`

背景：sidecar 被 `kill_sidecar` 终止后仅等 `200ms` 即拉起新进程，旧进程释放 OS `flock` 可能存在短暂尾延迟。

改动：
- 新增常量：
  - `BOOT_LOCK_RETRY_DELAYS_MS: &[u64] = &[100, 200, 400, 800]`（最多重试 4 次，总等待上限 `1.5s`，不阻塞正常启动，仅在真正撞到 `DriverErrorCode::Busy` 时触发）。
- 在 `run_boot_auto_resume` 调用 `restore_driver_thread` 时：
  - 若返回错误且可 downcast 为 `DriverActionFailure` 且 `code == DriverErrorCode::Busy`：按 `BOOT_LOCK_RETRY_DELAYS_MS` 依次 `tokio::time::sleep` 后重试 `restore_driver_thread`。
  - 其他错误（`ThreadNotFound`、`RestoreFailed` 等）立即失败不重试。
- 若重试耗尽仍为 `Busy`：说明确有另一个活进程持有该会话写锁（例如双开实例）；此时打印结构化日志并**保留** `.partial.json`，仅从当前账本移除该条目（与现有语义一致）。
- 对于明确不可续跑的条目（`AwaitingApproval`、`StaleTtlExceeded`、`CrashLoopLimitReached`、`WorkdirMissing`）：保持现行策略——从账本移除、保留 `.partial.json` 以便用户打开时诚实看到未完成状态，并在 stderr 日志中明确打印 `DropReason`。

### 3.4 无头单项目宿主账本去门控对齐（R4）

**文件**：`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`

- 随 §3.3.1 将 `ActiveSessionLedger::new(&config.instance_home)` 同步去掉门控参数，使单项目无头宿主运行中的卡片始终登记到全局账本。
- 启动自动续跑仍集中保留在长驻 `serve()` 中（不在 `single_project.rs` 重复调用），避免单项目无头宿主与桌面 `serve()` 并发争抢全局 `active-sessions.json` 或误拉起其它项目的手工会话。

### 3.5 抽取共享冷装配内核 `server/cold_activation.rs`（修复 R6）

**新建文件**：`yi-agent-rs/crates/yi-agent-app-server/src/server/cold_activation.rs`
**修改文件**：
- `yi-agent-rs/crates/yi-agent-app-server/src/server/mod.rs`（声明模块）
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`

抽取统一的共享函数 `assemble_cold_agent`（及配套输入输出结构体 `ColdActivationInput`、`ColdActivationOutput`）：

```rust
pub(crate) struct ColdActivationInput<'a, F: ?Sized> {
    pub(crate) thread_id: &'a str,
    pub(crate) cwd: &'a str,
    pub(crate) meta: &'a crate::thread_store::ThreadMeta,
    pub(crate) messages: Vec<yi_agent_core::Message>,
    pub(crate) usage: Option<&'a crate::thread_store::TurnUsage>,
    pub(crate) extra_roots: Vec<PathBuf>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) require_env_injection: bool,
    pub(crate) store: &'a crate::thread_store::ThreadStore,
    pub(crate) build_agent: &'a F,
    pub(crate) runtimes: &'a crate::server::ProjectRuntimePool,
    pub(crate) thread_roots: &'a crate::server::ThreadRootRegistry,
    pub(crate) models_path: &'a Path,
    pub(crate) cfg: &'a crate::server::ServerConfig,
    pub(crate) theme: &'a crate::server::ThemeHandle,
    pub(crate) lead_inbox: Option<&'a crate::lead_inbox::LeadInbox>,
    pub(crate) lead_action_inbox: Option<&'a crate::lead_action_inbox::LeadActionInbox>,
    pub(crate) lead_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) workspaces: &'a crate::workspaces::SharedWorkspaceIndex,
    pub(crate) live_settings: Option<&'a crate::settings::LiveSettings>,
    pub(crate) peer_inbox: Option<&'a crate::peer_inbox::PeerInbox>,
    pub(crate) peer_gate: &'a crate::feature_gates::FeatureGate,
    pub(crate) live_sessions: Option<&'a crate::live_sessions::LiveSessionRegistry>,
    pub(crate) persistent_gate: &'a crate::feature_gates::FeatureGate,
}

pub(crate) struct ColdActivationOutput {
    pub(crate) built: crate::server::BuiltAgent,
    pub(crate) model: String,
    pub(crate) persistent_mode: crate::persistent_mode::PersistentModeController,
    pub(crate) runtime: crate::server::PendingRuntimeActivation,
    pub(crate) delegation_error: Option<String>,
}
```

职责边界：
- `assemble_cold_agent` 统一执行：
  1. 构造 `yi_agent_core::Session` 并恢复 `last_input_tokens` / `last_output_tokens` 与 `messages`；
  2. 构造 `SessionAssembleContext`（含 `model_ref`、`extra_roots`、`reasoning_effort`、`preserve_thinking`、`is_lead`、`defer_tool_setup`）；
  3. 调用 `build_agent`；
  4. 调用 `resolve_activation_baseline_for_role` 并尽力持久化 `sandbox_baseline`；
  5. 调用 `attach_delegation_async`；若 `require_env_injection && !env.is_empty()` 且 `activation.tooling_error.is_some()` 则返回硬错误；
  6. 调用 `attach_persistent_mode` 并返回 `ColdActivationOutput`。
- `driver_resume.rs` 与 `rpc/thread/lifecycle/resume.rs` 各自删除重复的装配代码，直接调用 `assemble_cold_agent`，消除两处行为漂移。

### 3.6 前端中断态单一收敛规则（修复 R5）

**文件**：
- `desktop/src/lib/session.ts`
- `desktop/src/lib/threadStore.ts`

改动：
1. `Session::syncTurnActiveFromStatus(status: ThreadStatus)`（`desktop/src/lib/session.ts:494-504`）：
   - 当 `status === "running" || status === "awaiting_approval"` 时：
     - 置 `this.turnActive = true`；
     - 若 `this.lastInterruptedReason === "sidecar_exited" || this.lastInterruptedReason === "crashed"`：
       - 置 `this.lastInterruptedReason = null`；
       - 若 `this.lastStatus === "interrupted"`，置 `this.lastStatus = null`。
2. `ThreadStore::seed(threads: ThreadSummary[])`（`desktop/src/lib/threadStore.ts:604-628`）：
   - 当 `v.status === "running" || v.status === "awaiting_approval"` 时，同步执行 `this.clientInterruptedIds.delete(t.thread_id)`（复用已有 `clearThreadInterrupted` 逻辑或直接从集合移除并随 `emit` 通知订阅者）。
3. 核对 `ThreadStore::apply` 收到 `thread/status/updated` 推为 `running` / `awaiting_approval` 时也同样清除 `clientInterruptedIds` 与陈旧重启中断横幅，确保 snapshot 与 push 两条路径口径完全一致。

**不变量**：
- sidecar 退出时，正在跑的会话立刻展示 `sidecar_exited` 横幅与侧栏红点；
- 重连后若服务端 `auto_resume_on_restart` 成功将该会话恢复为 `running`，`thread/listAll` 落地 `store.seed()` 的瞬间横幅与红点自动消失，用户看到无缝续跑态；
- 若服务端未续跑（状态为 `idle`），中断横幅与红点保持不变，用户依然明确感知中断。

---

## 4. 全局约束（Global Constraints）

- **Rust 工具链与 CI**：严格遵守 `CLAUDE.md`，分支内验证跑 `cargo fmt --all` + `just ci-fast`，合并前跑 `just ci`；不新增外部 crate 依赖，不改动 `rust-version`。
- **桌面端验证**：`desktop/` 下的修改须通过 `cd desktop && npm test`（Vitest）及 `npm run build`（TypeScript 类型检查与构建）。
- **无破坏性协议变更**：所有 JSON-RPC 方法名、通知名、`active-sessions.json` schema version（`1`）、`.partial.json` 结构均保持向后兼容。
- **零占位、零静默吞错**：`restore_for_driver` 失败时不得修改磁盘字节；不可续跑会话（如 `AwaitingApproval` / `CrashLoopLimitReached`）不得静默删除 `.partial.json`。

---

## 5. 测试与验收计划

1. **首帧 checkpoint + 首轮早期重启恢复（Rust 单测 + 集成测试）**：
   - 首轮（`messages` 原为空）仅落盘首份 `.partial.json`（尚未产生 `ItemCompleted`）即模拟崩溃重启；
   - 验证 `restore_for_driver` 成功升格且 `messages` 包含本轮 `User` 消息；
   - 验证 `run_boot_auto_resume` 成功续跑且无 `crashed` 回放。
2. **`restore_for_driver` 失败零改盘（Rust 单测）**：
   - 构造历史受损导致 `!items.is_empty() && messages.is_empty()`（例如人为清空 `.partial.json` 的 `messages` 且无主历史）；
   - 验证 `restore_for_driver` 返回 `Err(InvalidData)`，且调用前后 `.partial.json` 与 SQLite 字节完全不变。
3. **账本写盘去门控（Rust 单测 + 集成测试）**：
   - 在 `auto_resume_gate = false` 时启动 turn，验证 `active-sessions.json` 已记录该 `Running` 条目；
   - 在 turn 运行中将 gate 切为 `true` 并模拟崩溃重启，验证重启后成功自动续跑；
   - 在 `auto_resume_gate = false` 时重启，验证 `run_boot_auto_resume` 仍不读盘、不续跑；turn 正常结束时条目被清理。
4. **`Busy` 锁竞争短退避重试（Rust 集成测试）**：
   - 启动 `run_boot_auto_resume` 前在后台任务持有目标会话 `thread.lock` 约 `250ms` 后释放；
   - 验证 `run_boot_auto_resume` 重试成功并完成续跑（`resumed == 1, failed == 0`），不误删账本。
5. **单项目无头宿主账本去门控（Rust 编译与既有测试）**：
   - 验证 `single_project` 宿主同步适配无门控 `ActiveSessionLedger::new` 且既有单测全绿。
6. **共享冷装配内核回归（Rust 既有测试全绿）**：
   - `driver_resume` 与 `rpc/thread/lifecycle/resume` 全部既有单测/集成测试通过，覆盖 `env` 硬约束、sandbox baseline、delegation 降级、`persistent_mode`。
7. **前端中断态收敛（Desktop Vitest 单测）**：
   - `Session.syncTurnActiveFromStatus("running")` 清除 `sidecar_exited` / `crashed` 的 `lastInterruptedReason` 与 `lastStatus`，但保留用户主动中断以外的无关字段；
   - `ThreadStore.seed([{ status: "running", ... }])` 同步清除 `clientInterruptedIds` 与对应会话横幅；`status: "idle"` 时保留横幅与红点。
