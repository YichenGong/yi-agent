# yi-agent-store

## 依赖安全维护（2026-11-11）

`Cargo.toml` 与 supervisors 测试依赖同步升级至 `rusqlite 0.41.1` / `libsqlite3-sys 0.39.1`，修复 RUSTSEC-2026-0459。保留 bundled SQLite；显式启用 `fallible_uint`，保持原 `u64/usize` 的受检 SQL 转换，超范围仍报错而非截断。完成判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -p yi-agent-supervisors --profile ci`、`cargo audit`、`just msrv-check`。本次与 MCP/管理通道联合运行 1285 项通过，完整 `just ci` exit 0，MSRV 仍为经实际编译验证的 1.89；未新增审计豁免。

## 协议简化后的移除记录（2026-11-29，简化 subagent 协议 Task 3–6）

三层跨进程不信任机制已从本 crate 删除，不再有生产调用点或写入路径：

- **会话回合栅栏（turn fencing）** — 按回合签发的 secret 相关 wire 请求/响应（`AttachSessionContainer`/`PrepareSessionDelegation`/`BeginSessionTurn`/`EndSessionTurn`/`OpenSessionHostControl` 及其回执）、`runtime/session_delegation.rs`、`repository/session_container.rs` 与 `tests/session_delegation_lifecycle.rs` 已删除；`session_host_executions` 表现在只由 v19 迁移创建、由测试回滚时删除，无生产写路径。判据：`grep -rn "DELETE FROM session_host_executions" yi-agent-rs/crates/yi-agent-store/src --include=*.rs` 零命中。
- **前台驱动与接管仲裁** — `runtime.rs` 的 `bind_foreground_driver`/`set_foreground_activity`/`get_foreground_activity`/`inspect_foreground_recovery`/`freeze_foreground_root`/`verify_foreground_quiescence`/`prepare_foreground_recovery`/`recover_foreground_root`/`foreground_recovery_status`/`ensure_foreground_authority`，以及 6 个 IPC 请求/5 个响应及其 daemon handler 已删除；活动归约（`reduce_activity`/`apply_foreground_activity`）、恢复操作（`expire_uncommitted_recovery_operations`）、`tests/foreground_support/` 一并移除。`foreground_*` 三表保留以兼容存量库（schema 单调，spec §4）。
- **外部 executor 代理层** — `InternalRuntimeAction::Executor` 与其 `managed_runtime` 入口（`take_executor_control`/`run_executor_with_control`/`inherited_descriptor`）已删除；worker 只在进程内的 embedded `Daemon` 中执行。
- **仍然存活**：root 归属/准入状态机（`RuntimeClients`、`bind_root`、`session_containers` 的 role 分流）、`foreground_class`/`RootExecutionClass`/`worker_watchdog_applies`（watchdog 的「主对话不吃预算」判据）、`ForegroundBridge`+`AuthorityTable`（managed attach 的 capability ledger）、release 时的 `StopUnproven` 停止证明（`runtime.rs:4383`/`:4955`）。`foreground-test-support` feature 保留（仍被 49 处 `cfg` 与 `yi-agent-subagent` dev-dependency 使用）。判据：`cargo test -p yi-agent-store` 全绿；`grep -rn "bind_foreground_driver\|recover_foreground_root" yi-agent-rs/crates --include=*.rs` 零命中。

## 模块说明

yi-agent 的会话持久化 crate。目标是保存和恢复 `yi-agent-core::Session`，使会话可跨进程继续。

## 范围边界

**做什么：**
- 本地会话历史的保存与读取
- 基于已恢复 `Session` 重建 agent
- 存储后端与数据格式的封装

**不做什么：**
- 不在本 crate 执行 Agent 循环
- 不将会话上传至远程服务

## Features

- [x] schema v13：`task_trace_events` 表与 `tasks.thread_id` — 轨迹独立成表（不复用审计 `events`），每行是 `(task_id, kind, payload_json)` + 自增 `id` 作游标；`tasks.thread_id`（nullable）标记任务所属对话，与轨迹表同批迁移（v12 -> v13；**不是**加宽 v12——v12 已被继承沙箱占用，已记录 v12 的库不会重跑它，并进 v12 会让这些库永远拿不到轨迹表），`pragma_table_info` 探针保证幂等。代码：`yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`（迁移）、`repository/trace.rs:36`（`PersistedTraceRow`），验证：`cargo test -p yi-agent-store --lib schema_thirteen_adds_the_trace_table_and_thread_id`、`cargo test -p yi-agent-store --lib a_version_twelve_database_gains_the_trace_table_and_thread_id`、`cargo test -p yi-agent-store --lib a_version_eleven_database_gains_both_later_migrations`
- [x] 轨迹写入、读取、裁剪与终态清理 — `append_trace` 在同一事务内把该任务裁到 `TRACE_MAX_ROWS_PER_TASK`（2000）行；`trace_after(task, after_id)` 按游标读、`trace_high_water(task)` 报水位；`trim_trace` 重裁已有轨迹，`prune_terminal_traces(now)` 按 `TRACE_TERMINAL_RETENTION_SECS`（86400）清理终态任务的行，由 daemon 分钟 tick 调用。代码：`yi-agent-rs/crates/yi-agent-store/src/repository/trace.rs:6`（`TRACE_MAX_ROWS_PER_TASK`）、`repository/trace.rs:101`（`TRACE_TERMINAL_RETENTION_SECS`）、`repository/trace.rs:11`（`append_trace`）、`repository/trace.rs:32`（`trace_after`）、`repository/trace.rs:91`（`trim_trace`）、`repository/trace.rs:108`（`prune_terminal_traces`），验证：`cargo test -p yi-agent-store --lib trace`
- [x] 轨迹 IPC：快照读取与带游标订阅 — `IpcRequest::ReadTaskTrace` -> `IpcResponse::TaskTrace { task_id, high_water_id, rows }`；`IpcRequest::SubscribeTrace { task_ids, after_id, kinds }` 首帧回 `TraceSubscription(TraceSnapshot)`、之后逐行 `TraceEvent(IpcTraceRow)`，`task_ids` 为空返回 `Validation`；快照的水位取自**实际返回的最后一行**（0 表示无行），避免"先采样水位"造成的重复推送或永久丢行。客户端 helper `read_task_trace` / `subscribe_trace` 支持 `set_nonblocking` + `try_row`（UI 每帧轮询用）。代码：`yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs:266`（`ReadTaskTrace`）、`ipc/protocol.rs:41`（`IpcRequest`）、`ipc/trace.rs:4`（`read_task_trace`）、`ipc/trace.rs:33`（`subscribe_trace`）、`ipc/subscription.rs`（订阅帧）、`ipc/daemon.rs`（服务端 arm），验证：`cargo test -p yi-agent-store --lib trace_subscription_tests`；集成用例 `cargo test -p yi-agent-store --test runtime_ipc trace` 需要能创建 Unix socket 的环境
- [x] 任务摘要携带父任务与对话标记 — `task_summaries` 的四个分支都多取 `parent_id` 与 `thread_id`，透传到 `IpcTaskSummary`，让"某任务的直接子任务"与"某对话的全部子任务"各自一次查询可得，无需二次请求。代码：`yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs:364`（`PersistedTaskSummary`）、`repository/read.rs`（`task_summaries`）、`yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs:399`（`IpcTaskSummary`），验证：`cargo test -p yi-agent-store --test runtime_ipc daemon_lists_compact_task_summaries`（需能创建 Unix socket 的环境）
- [x] fork 上传协议：调用者上下文经既有 socket 分块送入 daemon — `RuntimeCoordinator::begin_fork_upload`（`src/runtime.rs:1060`）鉴权后按声明的总字节数开一条 `ForkUpload` 并回 `ForkUploadStarted { fork_token }`；`append_fork_chunk`（`src/runtime.rs:1100`）逐块 base64 解码、**seq 必须严格等于下一序号**（跳号 / 重放 / 超声明长度都显式失败）、返回累计字节；`abort_fork_upload` 丢半成品；`take_fork_messages`（`src/runtime.rs:1153`）在长度吻合且 session/caller 匹配时**一次性**取出 `Vec<Message>`（取出即失效，防重放）。上限 `DEFAULT_FORK_MAX_BYTES = 32 * 1024 * 1024`（`src/runtime.rs:51`，经 `YI_AGENT_FORK_MAX_BYTES` 覆盖）：**超限在 begin 直接拒绝（`ForkTooLarge`），绝不按大小截断历史**——唯一裁剪是 core 的协议有效性裁剪。线协议 `IpcRequest::{BeginForkUpload, AppendForkChunk, AbortForkUpload}` + `IpcResponse::{ForkUploadStarted, ForkChunkAccepted, ForkUploadAborted}`；`SpawnChild`/`SpawnApplicationChild` 的 `fork_token` 带 `#[serde(default)]`（老客户端省略即行为不变）。spawn 路径在写子任务行**之前** `take_fork_messages`（`src/runtime.rs:1527`），故未知/不完整/已消费的 token 是**显式拒绝**而非静默 spawn 一个没有上下文的子任务；每 chunk 原始 256 KiB 远小于 `MAX_FRAME_BYTES`（1 MiB）。验证：`cargo test -p yi-agent-store --test subagent_fork_upload`、`cargo test -p yi-agent-store --test subagent_fork_ipc`（后者需能创建 Unix socket 的环境）
- [x] schema v15：`tasks.extra_roots`（会话的关联根集）与 `AttachApplicationRoot.extra_roots` 加法字段 — `extra_roots` 是 `TEXT`（JSON 数组）nullable 列，`LATEST_SCHEMA_VERSION = 15`（`yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs:34`），v14→v15 用 `pragma_table_info` 探针做幂等迁移（`repository/mod.rs` 的 `migrate` 内）；**不是**加宽 v14——已记录 v14 的库不会重跑它）。读写：`task_extra_roots`（`repository/task/field.rs:18`）/ `set_task_extra_roots`（`repository/task/field.rs:45`）；**空集写成 SQL `NULL` 而非 `"[]"`**，且 `NULL`、空串、malformed JSON 一律读回空列表——因此「没有关联根」与 v15 之前的历史行不可区分，语义正是今日的单根行为。线协议 `IpcRequest::AttachApplicationRoot.extra_roots`（`yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs:45`）带 `#[serde(default)]`：老客户端省略即读作空集（`ipc/subscription.rs` 的 `attach_application_root_wire_tests` 钉住），该加法字段**不** bump `protocol_version`（理由见 `ipc/protocol.rs` 中该变体的注释）。验证：`cargo test -p yi-agent-store --lib schema_version_is_fifteen`、`--lib a_version_fourteen_database_gains_the_extra_roots_column`、`--lib extra_roots_round_trip_and_default_to_empty`、`--lib null_blank_and_malformed_extra_roots_all_read_as_empty`、`--lib setting_no_roots_stores_sql_null`、`--lib attach_application_root_defaults_missing_extra_roots_to_empty`、`--lib attach_application_root_carries_extra_roots_over_the_wire`
- [x] 看门狗执行者：daemon 每分钟判定越限 attempt 并终止（逐条隔离失败）— 修复「看门狗从不运行」（全模块审查 P0-1）：`evaluate_watchdogs` 此前在生产代码里**零调用者**，越限 attempt 从不被终止、租约从不被释放，实际兜底全靠人工取消。三处落地：(1) `RuntimeCoordinator::evaluate_watchdogs`（`src/runtime.rs:2250`）改为**逐条隔离**——只有「取快照列表」失败才返回 `Err`，单条快照失败记 `tracing::warn!` 后继续（此前 per-item 的 `?` 让一个未 hydrate 的会话毒死整轮扫描：`record_watchdog_terminal` 经 `supervisor(session)` 对未 hydrate 会话返回 `Err(SessionNotFound)`，而库里确实存在这类未 hydrate 会话的越限 `queued` 快照（真实库副本实测 2 条））。(2) daemon 的分钟分支抽成 `Daemon::run_minute_maintenance(runtime, coordinator, now)`（`src/ipc/daemon.rs:290`，私有），把「分钟维护」变成可直调对象（否则测试只能等墙上时钟走满一分钟，或绕过驱动路径直调各方法——后者正是「测试绿但生产从不走」的成因）。(3) 该分支内接线 `runtime.block_on(coordinator.evaluate_watchdogs(Utc::now()))`（`src/ipc/daemon.rs`，紧随该函数）：`Ok(terminated>0)` 记 `info!`、`Err` 记 `error!`（它决定任务生死，失败不能像 prune 那样静默）。代码：`yi-agent-rs/crates/yi-agent-store/src/runtime.rs:2250`、`src/ipc/daemon.rs:290`（`run_minute_maintenance`）、`src/ipc/daemon.rs`（其内 `evaluate_watchdogs` 接线）、`src/ipc/daemon.rs:1819`（`mod watchdog_tick_tests`），验证：`grep -rn "evaluate_watchdogs" --include=*.rs yi-agent-rs/crates/*/src/` 命中 `runtime.rs`（定义）+ `ipc/daemon.rs`（调用）；`cargo test -p yi-agent-store --test runtime_coordinator an_unhydrated_session_does_not_fail_the_whole_watchdog_sweep`、`--test runtime_coordinator a_hydrated_attempt_is_terminated_even_beside_an_unhydrated_one`（逐条隔离契约，测试在集成 target `tests/runtime_coordinator.rs`，故用 `--test` 而非 `--lib`）、`--lib a_minute_maintenance_tick_terminates_an_over_budget_attempt`（**驱动路径**：走 daemon 每分调用的同一条路径，停掉接线即失败）、`--lib one_unhydrated_session_does_not_stop_the_tick_from_terminating_another`；`cargo test -p yi-agent-store`（314 通过）。真实库副本实测：越限 `queued` 快照 2 条（其会话未 hydrate，属被隔离跳过而非被判定），整轮 sweep 返回 `Ok(0)` 且不写任何看门狗终态——隔离生效；同一副本上另造一个**已 hydrate** 的越限 attempt，则被终止为 `stalled` 且租约释放
- [x] schema v16 与 root 归属/准入状态机（Task 5）— `yi-agent-store/src/lifecycle.rs` 的 `RuntimeClients` 记录 root 的 owner、代际与父链，**不另造 mutex**：它只经 coordinator 的串行入口修改，所以「查租约再 spawn」天然与 release 原子。`bind_root` 拒绝他人 root 被 thread id 抢走、拒绝跨代际隐式继承；`close_client_admission` 幂等、只关该客户端准入并返回其 root（`adoption` 与准入分离：先被准入、后遇 release 的子任务仍可登记归属，否则回收找不到它）；`authorize`/`root_is_open` 供任务入口共用；`execution_stopped` 拒绝旧代际/旧 attempt/重复释放。持久化：v16 `root_owners(root PK, owner, generation, ended_reason, updated_at)`，迁移用 `pragma_table_info`/`CREATE TABLE IF NOT EXISTS` 保证 DDL 落在版本行之前中断后可重跑；`record_root_owner` 在重新绑定时清空旧 `ended_reason`，`mark_root_exited` 用 `COALESCE` 保留**首个**终态原因。接入：`RuntimeCoordinator::attach_application_root` 两个分支都 `bind_root`，且已关闭 owner 的 attach 被 `AdmissionClosed` 拒绝；`spawn_child_with_objective` 在 `ensure_admitting` 后紧接 `ensure_root_open`（按 session 的 root task id 查，不用 RPC 自报 client id）。验证：`cargo test -p yi-agent-store --test runtime_client_ownership`（19 passed，含 release×spawn barrier 竞争 25 轮）、`--lib lifecycle`（7 passed）、`--lib root_owners`/`--lib v16`（迁移可重跑）

- [ ] Session 持久化与恢复 — 当前仅有 `crates/yi-agent-store/src/lib.rs` crate 骨架，尚无存储后端或 save/load API
- [x] daemon 请求路径的延迟修复（复用 runtime/repository + accept 轮询 + 按 arm 借用连接）— 三处都不改协议。(1) `respond()` 原先**每请求**新建 current-thread tokio runtime 并重开 sqlite（`Connection::open` + 两条 PRAGMA + `migrate` 解析），现由每个 daemon 一份的 `RequestContext` 复用（`ipc.rs` 的 `RequestContext::new` / `with_repository` / `reconcile_if_stale`，对账经 `RECONCILE_WINDOW` 合并，`handle_client` 多一个 `context` 参数）。(2) accept 循环的 `set_nonblocking + thread::sleep(10ms)` 盲轮询换成 `poll(2)`（`daemon_accept_wait` + `DAEMON_ACCEPT_POLL`，该常量只决定 `thread_stop` 的检查节奏，不再是每请求延迟下限）——**这是本次 45ms 症状的主因**：1500 连接的 `daemon_handler_thread_leak` 从 21.97s 降到 0.83s。(3) `respond` 只在真正读写 sqlite 的 arm 里按需借连接，绝不跨 `block_on` 持有：每条连接一个 handler 线程、请求是并发的，否则一个 `WaitAgent`（`timeout_ms: None` 时永不返回）会把每个 `Status` 轮询挡在锁后。验证：`cargo test -p yi-agent-store --lib`（73 通过）、`cargo test -p yi-agent-store --test runtime_ipc`（97 通过）；回归测试 `an_arm_that_does_not_use_the_repository_is_not_blocked_by_one_that_does`（旧写法等满 250ms 失败、新写法通过）
- [x] **store 按领域拆模块（重构第一波 A 块）** — `repository.rs` 的单 `impl RuntimeRepository`（3395 行 / 102 个方法）拆成 12 个子模块（`admission` / `application_root` / `event` / `mailbox` / `permission` / `read` / `schedule` / `task/{create,field,transition}` / `trace` / `watchdog`），`ipc.rs` 拆成 7 个子模块（`client` / `daemon` / `error` / `plugin_socket` / `protocol` / `subscription` / `trace`）。**随后补齐壳文件判据**：`impl` 拆走后 `repository/mod.rs` 仍有一大段自由函数（`migrate` 387 行、`append_event` 三兄弟、`insert_attempt`、`validate_recovery_context`、`trim_trace_rows`），它们是跨域共享的辅助函数，搬进 `repository/helpers.rs`（可见性 `pub(super)`，由 `mod.rs` 用普通 `use` 重导出，各域子模块经既有的 `use super::*` 取到），函数体逐字未改。**公共 API 逐字不变**：101 个 `pub fn` 一个不少，`impl RuntimeRepository` 在壳文件里只剩 `open` / `schema_version` / `has_table` 三个方法（36 行），437 处 `yi_agent_store::ipc::X` 跨 crate 引用零改动。验证：`cargo test -p yi-agent-store`（347 通过 / 0 失败）、`grep -rh "^pub fn \|^    pub fn " crates/yi-agent-store/src/repository/ | wc -l`（101）、`cargo test --workspace --all-features`（3989 通过 / 0 失败）。壳文件 `repository/mod.rs` 1731 → **1213 行** — [设计](../superpowers/specs/2026-11-02-refactor-wave1-design.md)、[计划](../superpowers/plans/2026-11-02-refactor-a-store-modules.md)
- [x] 只读 schema 兼容探针 + `migrate` 拒绝未来 schema — 两半都要，缺一半就没有保护：**探针**（`yi-agent-rs/crates/yi-agent-store/src/schema_compat.rs`）用 `SQLITE_OPEN_READ_ONLY` 打开、不发写 PRAGMA、不建 `schema_migrations`，返回 `Ok(None)`（文件不存在）/ `Ok(Some(0))`（有库但还没迁移过）/ `Ok(Some(n))`；非数据库文件是 `Err` 而不是 `None`（当成「没有库」会让 daemon 在坏文件上新建）。`SUPPORTED_SCHEMA_MIN = 0`（aborted first migration 的版本 0 是**可恢复**的，排除它等于拒绝恰好能修的那种库），`SUPPORTED_SCHEMA_MAX` 直接取 `LATEST_SCHEMA_VERSION`——**不硬编码 15**，Task 5 加迁移时自动跟上。**执行点**（`repository/helpers.rs::migrate`）：原判据 `current_version >= LATEST_SCHEMA_VERSION → Ok(())` 把「更新」当成「已是最新」，于是新版本写的库会被旧版本继续写。改为 `>` 返回 `RepositoryError::SchemaIncompatible`（映射到 `IpcErrorCode::InvalidState`，属用户可见状态而非 internal）、`==` 才成功。判据：`cargo test -p yi-agent-store --test schema_compat`（9 passed），其中 `future_schema_is_rejected_without_writing` 逐字节比对库文件、mtime 不变且不产生 `-wal`/`-shm`/`-journal`，`opening_a_future_database_through_the_repository_is_refused` 从 `RuntimeRepository::open` 走真实迁移路径——**把 `migrate` 的判据改回 `>=` 该用例即红（实测 RED）**，证明它不是装饰

- [x] schema 预检进入 daemon 启动路径，且在任何写之前 — `ipc/daemon.rs::start_with_factory` 在取得实例锁之后、`remove_if_exists(socket)`／`RuntimeRepository::open`／`recover_inflight_tasks`／`reclaim_orphaned_tasks`／`RuntimeCoordinator::open` **之前**调用 `schema_compat::require_compatible`，失败转成 `IpcError::SchemaIncompatible`（`IpcErrorCode::InvalidState`，用户可见「升级或停掉另一个构建」而不是 internal）。只读探针先行的意义在这里才成立：`RuntimeRepository::open` 会先发 `PRAGMA journal_mode = WAL` 再 migrate，而恢复与孤儿回收会直接改行——一个更高版本的库会被旧代码写坏。判据：`cargo test -p yi-agent-store --lib schema_preflight` 的 `a_future_schema_database_is_refused_before_any_write`（断言错误是 `SchemaIncompatible`、库文件逐字节未变、**没有留下 socket**）；**变异验证**：注释掉 pre-flight 调用即红（实测 RED，失败点在 `SchemaIncompatible` 断言——即库被直接打开了）；`cargo test -p yi-agent-store --test runtime_ipc`（98 passed）无回归
- [x] 项目级 drain 与"最后客户端"判定（`RuntimeClients::begin_global_drain` / `open_clients`） —
  原先 store 只有一个 coordinator 私有 `draining` 标志，所有权表并不知道这件事，于是
  `authorize` 在项目级 drain 之后仍可能答"可以"。现在 `begin_draining` 同时置位两张表，
  `authorize` 与 `root_is_open` 都在最前面拒绝已 drain 的代际。`open_clients` 从**已绑定 root**
  统计仍开放的 owner（而不是另立名册）：没有绑定任何 root 的客户端在本代际没有工作，不该把
  代际保活。`RuntimeCoordinator::release_client(client)` 关单个客户端的准入并回答"它是不是最后一个"
  —— 这个布尔值就是 client drain 与 project drain 的分界线。判据：
  `cargo test -p yi-agent-store --lib lifecycle`（10 passed，含
  `a_global_drain_refuses_every_client_not_only_the_departing_one`、
  `one_client_leaving_does_not_start_a_global_drain`、`open_clients_counts_only_those_still_admitting`）
- [x] 被拒绝的请求在线路上自我说明原因（`ipc_error_message` 补 `Draining` / `AdmissionClosed`）—
  现场症状：一个会话的委派 root 装不上，用户当时只看到一句固定的拒绝文案
  （「prepare this project and retry opening the conversation」，该门禁已于 2026-11-27 移除，
  会话现在照常打开并单独播报真因，见 `yi-agent-app-server.md`），
  照着重试只会撞上同一个已关闭的代际。真因（`runtime is draining and rejects new admissions`）
  只进了 daemon 自己的日志，因为 `ipc_error_message` 对这两个变体没有任何 arm，落到 `_ => None`，
  线路上是 `Error { code: InvalidState, message: None }`。现在 `Draining` 回它自己的 Display、
  `AdmissionClosed(reason)` 回 daemon 为调用方写好的那句（哪个 root / 哪个 client / 哪个项目）。
  **可外发的边界不变**：`Draining` 无字段，`AdmissionClosed` 的 reason 由 daemon 面向调用方撰写，
  而 `RootAuthorization` 的 `Debug` 是手写的 `<redacted>`，所以 capability 不会随之出行。
  代码：`yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs:163`（`Draining` arm）、`error.rs:174`
  （`AdmissionClosed` arm），验证：`cargo test -p yi-agent-store --lib ipc::error::tests`
  （`draining_names_its_cause_on_the_wire`、`admission_closed_keeps_the_reason_it_was_given`、
  `a_schema_refusal_still_does_not_leak_its_detail`——最后一条守住「其余变体仍然剥离细节」）

- [x] managed daemon 接纳以租约为据的 project attach（`authorize_attach_key`）—
  project attach 的 key 是 `project:<pid>:<path>:<uuid>`，按设计解析不到任何绑定；
  managed daemon 因此只能靠请求携带的 `client_run_id`，并且只在该 client 有
  guardian 担保（root 绑定或 business 租约）时接纳，归属记为
  `AttachOwner::Project(client)`。这条路径**不产生**任何 root：`authorized_root()`
  返回 `None`，daemon 自铸 root id，install/bind/spawn 仍各自要求真 capability——
  所以「client id 出现在请求里」最坏只换来一个 guardian 已为该 client 担保的连接。
  `refresh_attach_authority` 的注释同步说明「authorized」现在含两类来源。判据：
  `cargo test -p yi-agent-store --test managed_attach_authority`（16 passed，含真实
  时序的 `a_managed_daemon_admits_a_project_attach_that_names_an_authorized_client`、
  以及三个反向边界 `a_lease_opens_a_connection_but_authorizes_no_root`、
  `releasing_the_lease_stops_the_project_attach`、
  `a_managed_daemon_refuses_a_project_attach_naming_an_unknown_client`）；
  `cargo nextest run --all-features -p yi-agent-store --test runtime_ipc`（118 passed，
  真实 socket 用例 `a_managed_daemon_admits_a_project_attach_over_the_wire_when_it_names_its_client`
  改用 `ClientLeased` 复现真实帧序）
- [x] `activate_application_root` 按角色分流终态 — `runtime.rs`
  `activate_application_root` / `sync_foreground_root_running`：`SessionContainer` 只拒
  `SessionClosed`，终态返回成功且只更新内存 objective（不写 `tasks.state_json`、
  不追加 attempt）；`Execution` 终态仍报原错误。验证
  `cargo nextest run --all-features -p yi-agent-store -E 'test(session_spawn_always_available)'`
