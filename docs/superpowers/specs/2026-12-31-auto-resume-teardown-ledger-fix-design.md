# Auto-Resume 关停误删账本与并发竞争修复 Spec

**日期**: 2026-12-31
**关联 Spec**: [2026-12-28-auto-resume-on-restart-design.md](2026-12-28-auto-resume-on-restart-design.md)
**范围**: `yi-agent-app-server`（`ActiveSessionLedger`、`serve()` 关停收尾、`turn_driver` 写帧失败站点、`auto_resume` 锁竞争重试）

---

## 1. 问题背景与根因

在 `auto_resume_on_restart` 功能上线后，实测发现：当桌面 App 被 `scripts/rebuild.sh` 终止并重启时，部分正在运行的 kanban 卡片会话在重启后**没有**自动续跑。

代码级排查定位到三条互相叠加的根因：

### 根因 A（主因）：`app-server` 关停收尾（`teardown_threads`）与写帧失败把活跃会话从账本里删掉

1. `scripts/rebuild.sh` 对桌面壳和 `yi-agent app-server` 发送 `SIGTERM`（等待 5 秒后才 `SIGKILL`）；同时桌面壳（Tauri）收到 `SIGTERM` 后退出并关闭与 sidecar 的 stdio 管道（EOF）。
2. `serve()`（`server/transport/mod.rs`）捕获 `SIGTERM`/`SIGINT`、`stdio_eof` 或 `local_health` 断连，跳出主循环后统一调用 `teardown_threads(&mut threads, &mut turn_rx)`。
3. `teardown_threads` 向所有 `active_turn_id` 的 `interrupt_tx` 发送取消信号，并在 `ACTIVE_TURN_WAIT_TIMEOUT`（2 秒）内等待 `TurnEvent::Finished`。
4. 在途 turn 收到取消信号后，按正常取消流程调用 `persist_and_finish_turn()`（`server/turn/persist.rs`）；该方法无法区分「用户主动停止 / 正常结束」与「进程关停触发的 teardown 取消」，直接调用 `active_ledger.remove(thread_id)`。
5. 此外，当桌面壳比 sidecar 早一步退出导致 stdio 写端先报错时，`turn_driver`（`server/driver/turn_driver.rs` 中两处 `write_notification(hub, ...).await.is_err()` 分支）甚至会在 `serve()` 跳出主循环前抢先调用 `ledger.remove(thread_id)`。

**后果**：凡是在 2 秒内响应取消并落盘、或因 stdio 管道先断触发写帧失败的会话，在进程退出前就把自己的条目从 `~/.yi-agent/active-sessions.json` 中抹掉了。重启后账本里已经没有该会话，自然不会续跑；只有刚好卡在慢操作里超过 2 秒没收尾（或被 `SIGKILL` 强杀）的会话才会侥幸保留。

### 根因 B：`kanban-host` 让位排空期间 `Busy` 退避过短且超时即永久删账本

- `run_boot_auto_resume`（`server/auto_resume.rs`）遇到跨进程 `thread.lock` 占用（`DriverErrorCode::Busy`）时，仅重试 `[100, 200, 400, 800]ms`（总计 1.5 秒），超时后立即将 `thread_id` 加入 `to_remove` 并调用 `active_ledger.remove_many(&to_remove)` **永久删除账本条目**。
- 当 kanban 卡片由无头 `kanban-host`（`server/driver/single_project.rs`）驱动时，桌面端上线触发 `kanban-host` 让位排空需要最多 `1s`（`LIFECYCLE_TICK`）+ `10s`（`DRAIN_BUDGET`）= `11s`。1.5 秒退避必然耗尽，直接把正在交接的 kanban 会话从账本删掉。

### 根因 C：`ActiveSessionLedger` 跨进程并发读-改-写缺少文件锁

- 桌面 `app-server`（`server/transport/mod.rs`）与无头 `kanban-host`（`server/driver/single_project.rs`）共享同一个 `<instance_home>/active-sessions.json`。
- `ActiveSessionLedger` 内部仅用进程内 `std::sync::Mutex`，双进程交替执行 `read_entries -> modify -> write_atomic` 时，后写入者会覆盖先写入者刚落盘的会话条目。

---

## 2. 目标与非目标

### 目标

1. **关停期保活账本**：当 `app-server` 因 `SIGTERM`/`SIGINT`、`stdio_eof`、`local_health` 断连或管道写帧失败退出时，仍在运行的会话（包括普通会话与 kanban 会话）在退出前**不会**被从 `active-sessions.json` 中删除；同时 `teardown_threads` 仍正常取消并回收子进程/落盘已完成内容，不破坏原有退出清理保证。
2. **用户主动中断/正常完成语义不变**：进程运行期间，turn 正常完成、出错结束、或用户主动发起 `turn/interrupt`（点 Stop）取消时，仍按原语义从 `active-sessions.json` 移除条目。
3. **跨进程安全写账本**：使用 `yi_agent_paths::flock` 为 `active-sessions.json` 的所有磁盘读写增加跨进程排他文件锁，消除 `app-server` 与 `kanban-host` 并发覆盖。
4. **`Busy` 锁竞争不丢账本、覆盖 `kanban-host` 交接窗口**：`run_boot_auto_resume` 在 1.5 秒启动同步退避后若仍遇 `Busy`，不删除账本条目，转入 `serve()` 主循环按 2 秒间隔继续延迟重试最多 6 次（总计覆盖 ≥ 12 秒，大于 `kanban-host` 的 11 秒排空预算）。

### 非目标

- 不改变 `active-sessions.json` 的 JSON schema 版本（仍为 `version = 1`）。
- 不放宽 `cold_activation` 的 `require_env_injection` 不变量（看板会话冷装配必须完整注入 `extra_session_env`，绝不静默退化为无环境变量会话）。
- 不修改 `scripts/rebuild.sh` 的信号发送策略（保留 `SIGTERM` → 5s → `SIGKILL`）。

---

## 3. 详细设计

### 3.1 `ActiveSessionLedger`：跨进程文件锁 + 关停冻结

文件：`yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs`

#### 3.1.1 跨进程文件锁

- 锁文件路径：与账本文件同目录，命名为 `active-sessions.json.lock`（即 `path.with_file_name(format!("{LEDGER_FILE_NAME}.lock"))`）。
- 通过工作区唯一文件锁原语 `yi_agent_paths::flock::lock_blocking(&lock_path)` 获取独占锁；`FileLock` 随作用域 `Drop` 自动释放，永不删除锁文件（满足 `yi_agent_paths::flock` 的四条硬不变量）。
- 在持有进程内 `Mutex` 后、执行磁盘读-改-写之前获取文件锁，覆盖全部磁盘操作：`load_from_disk`、`record_running`、`update_status`、`update_persistent_mode`、`remove`、`remove_many`。
- 无盘模式（`path: None`）不获取文件锁。
- 获取文件锁失败时（例如只读目录或非法路径），打印 stderr 告警并降级执行原逻辑（绝不 panic）。

#### 3.1.2 关停冻结（`freeze_for_teardown`）

- 在 `ActiveSessionLedger` 结构体增加 `frozen: AtomicBool`（初始 `false`）。
- 新增公开方法：
  - `pub fn freeze_for_teardown(&self)`：将 `frozen` 置为 `true`（`Ordering::SeqCst`）。
  - `pub fn is_frozen(&self) -> bool`：读取 `frozen`（`Ordering::SeqCst`）。
- 冻结后语义：
  - `record_running`、`update_status`、`update_persistent_mode`、`remove`、`remove_many` 在进入写路径前检查 `self.is_frozen()`；若为 `true` 直接返回（no-op），**不修改内存镜像也不写盘**。
  - `load_from_disk` 不受冻结影响，仍可只读检查当前落盘快照。
- 原因：进入关停收尾后，进程即将退出，此时磁盘上已落盘的 `Running` 条目即为需要续跑的权威快照；冻结可以原子地阻止 `teardown_threads` 触发的所有异步 turn 收尾（`persist_and_finish_turn`）抹除账本。

### 3.2 `serve()` 关停冻结与 `turn_driver` 写帧失败保护

#### 3.2.1 `serve()` 退出路径冻结账本

文件：`yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

- 在主循环 `async { loop { ... } }.await` 结束之后、`teardown_threads(&mut threads, &mut turn_rx).await` **之前**，立即调用：
  ```rust
  active_ledger.freeze_for_teardown();
  ```
- 覆盖所有 `serve()` 退出触发源：
  - `SIGTERM` / `SIGINT`（`shutdown_signal()`）
  - `stdio_eof`（桌面壳关闭/被杀）
  - `local_health` 断连（本地输出泵关闭）
  - `inbound.recv()` 返回 `None` 或传输错误 `Err`
- 仍正常执行 `teardown_threads`：向在途 turn 发送中断、等待最多 2 秒让工具子进程组随 `ProcessGroupGuard::drop` 回收、落盘已完成 items、关闭 `ProcessManager` 与 `McpManager`。只是期间 `persist_and_finish_turn` 里的 `ledger.remove(thread_id)` 会因账本已冻结而成为 no-op。

#### 3.2.2 `turn_driver` 本地写帧失败不再删除账本

文件：`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`

- 移除两处 `write_notification(hub, ...).await.is_err()` 失败分支里的 `ledger.remove(thread_id)`：
  1. 主事件流通知写帧失败分支（约 L1438）；
  2. `subagent_rx` 用量通知写帧失败分支（约 L1518）。
- 理由：`write_notification` 返回 `Err` 仅发生在本地 stdio 输出通道已断开时（桌面壳被杀或崩溃）；此时 `turn_driver` 可能早于 `serve()` 主循环跳出前几毫秒执行到该分支。该失败是宿主断连信号，不是用户主动取消，绝不应删除账本条目。
- 保留以下合法的 `ledger.remove(thread_id)` 站点不变：
  - `persist_and_finish_turn`（正常运行期间的正常完成、出错、用户点 Stop 取消；关停期由 `freeze_for_teardown()` 拦截）；
  - `turn_driver` 本轮被拒未开跑站点（约 L502）；
  - `turn_driver` 审批反向请求发起客户端断连站点（约 L1199，此时该普通会话处于审批态，本来就非自动续跑目标）。

### 3.3 `auto_resume`：`Busy` 延后至主循环重试，绝不提前删除账本

文件：
- `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`

#### 3.3.1 常量与数据结构

- 保留同步启动阶段短退避：`BOOT_LOCK_RETRY_DELAYS_MS: &[u64] = &[100, 200, 400, 800]`（总计 1.5s，不阻塞桌面启动握手）。
- 新增主循环延迟重试参数：
  - `pub(crate) const DEFERRED_RESUME_INTERVAL: Duration = Duration::from_secs(2);`
  - `pub(crate) const DEFERRED_RESUME_MAX_ATTEMPTS: u32 = 6;`（覆盖 12s > `kanban-host` 的 `1s + 10s` 排空预算）
- `BootAutoResumeReport` 新增字段：
  ```rust
  #[derive(Debug, Default, Clone, PartialEq, Eq)]
  pub(crate) struct BootAutoResumeReport {
      pub(crate) resumed: usize,
      pub(crate) skipped: usize,
      pub(crate) failed: usize,
      pub(crate) deferred: Vec<DeferredAutoResume>,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub(crate) struct DeferredAutoResume {
      pub(crate) entry: ActiveSessionEntry,
      pub(crate) attempts: u32,
  }
  ```

#### 3.3.2 同步启动阶段行为变更

在 `run_boot_auto_resume` 中，对每条 `selection.resumable` 条目：
- 若 `restore_driver_thread` 在耗尽 `BOOT_LOCK_RETRY_DELAYS_MS` 后仍返回 `is_busy_driver_error(&error)`：
  - **不再**将该 `thread_id` 加入 `to_remove`（绝不删除账本条目）；
  - 将 `DeferredAutoResume { entry, attempts: 0 }` 推入 `report.deferred`；
  - 打印 stderr 提示 `[app-server] auto-resume deferred for <thread_id>: thread lock busy, will retry in main loop`。
- 若遇到非 `Busy` 错误（如 `ThreadNotFound`、`WorkdirMissing`、`RestoreFailed`、`DeliveryFailed`）：
  - 保持现有行为：计入 `report.failed` 并加入 `to_remove` 清理账本。

#### 3.3.3 主循环延迟重试（`retry_deferred_auto_resume`）

新增函数：
```rust
pub(crate) async fn retry_deferred_auto_resume<F>(
    ctx: &mut BootAutoResumeCtx<'_, F>,
    deferred: &mut Vec<DeferredAutoResume>,
) -> BootAutoResumeReport
```

每轮 tick 对 `deferred` 中的条目逐一尝试单次 `restore_driver_thread`（不再做阻塞 sleep，避免卡住主循环）+ 投递恢复提示词：
1. 若 `ctx.threads.contains_key(&item.entry.thread_id)`：该会话已被其他路径（例如用户手动 resume）加载，从 `deferred` 移除，计入 `skipped`。
2. 恢复并投递成功：从 `deferred` 移除，计入 `resumed`。
3. 再次返回 `Busy`：
   - `item.attempts += 1`；
   - 若 `item.attempts < DEFERRED_RESUME_MAX_ATTEMPTS`：保留在 `deferred` 中等下一拍；
   - 若 `item.attempts >= DEFERRED_RESUME_MAX_ATTEMPTS`：打印 stderr 告警，从 `deferred` 移除，计入 `failed`，**但仍不从账本中删除**（锁持续被另一进程持有，说明另一个宿主仍在拥有该会话，应由那个宿主负责清理其账本条目）。
4. 返回非 `Busy` 终态错误：从 `deferred` 移除，计入 `failed`，并加入 `to_remove` 通过 `active_ledger.remove_many(&to_remove)` 清理账本。

#### 3.3.4 `serve()` 主循环接线

在 `server/transport/mod.rs`：
- 接收 `boot_report.deferred` 存入 `let mut deferred_resumes = boot_report.deferred;`。
- 若启动报告中 `deferred` 非空，日志一并打印 `deferred={}`。
- 创建 `let mut deferred_resume_ticker = tokio::time::interval_at(tokio::time::Instant::now() + crate::server::auto_resume::DEFERRED_RESUME_INTERVAL, crate::server::auto_resume::DEFERRED_RESUME_INTERVAL);`（并设 `MissedTickBehavior::Delay`）。
- 在 `serve()` 主循环 `tokio::select!` 增加分支：
  ```rust
  _ = deferred_resume_ticker.tick(), if !deferred_resumes.is_empty() => {
      let retry_report = crate::server::auto_resume::retry_deferred_auto_resume(
          ...
          &mut deferred_resumes,
      ).await;
      ...
  }
  ```

---

## 4. 全局约束

- **Rust 工具链与依赖**：不新增任何外部 crate 依赖；文件锁必须复用 `yi_agent_paths::flock::lock_blocking`，禁止直接调用 `libc::flock` 或 `std::fs::File::lock`。
- **兼容与门控**：不改变 `active-sessions.json` schema version（`1`）；不改变 `auto_resume_on_restart` 的开关门控行为。
- **测试规范**：在 `yi-agent-rs/` 下使用 `cargo nextest run --all-features -p yi-agent-app-server` 跑定向测试，提交前跑 `cargo fmt --all` + `just ci-fast`，合并前跑 `just ci` 全绿。
- **工作流约束**：严禁在 `main` 上直接修改或提交；使用独立 worktree 开发并验证。

---

## 5. 验证策略

1. **单元测试（`active_session_ledger.rs`）**：
   - 冻结开关测试：`freeze_for_teardown()` 后 `remove` / `remove_many` / `record_running` / `update_status` 均为 no-op，磁盘账本保持冻结前条目不变；`load_from_disk()` 仍能读出保留的条目。
   - 跨进程/并发锁测试：多线程同时创建独立 `ActiveSessionLedger::new(dir)` 实例并发 `record_running` 不同 `thread_id`，验证最终落盘包含全部 `thread_id`（无覆盖丢失），且生成 `active-sessions.json.lock`。
2. **端到端关停-重启回归测试（`server/tests/auto_resume.rs`）**：
   - 场景 1（核心复现）：启动 `serve()` 运行一个 kanban 会话（含 `driver_project` / `driver_ref` / `extra_session_env`）的活跃 turn（由信号量阻塞在流式执行中）→ 关闭客户端输入通道触发 EOF 退出（走真实 `teardown_threads` 取消并完成 `persist_and_finish_turn` 收尾）→ 断言 `serve()` 退出后 `active-sessions.json` **仍保留**该 kanban 会话条目 → 重启新 `serve()`，断言自动续跑触发并投递 `KANBAN_RECOVERY_PROMPT`。
   - 场景 2（用户主动 Stop 不受影响）：在 `serve()` 正常运行期间发送 `turn/interrupt` 主动停止活跃 turn → 断言 `active-sessions.json` 条目被正常移除，重启后**不**续跑。
3. **锁竞争延迟重试测试（`server/tests/auto_resume.rs`）**：
   - 场景 3：在 `serve()` 启动前用外部 `FileLock` 占住该 kanban 会话的 `thread.lock` 超过 2 秒（大于 1.5s 同步退避），在 `serve()` 进入主循环后释放 `thread.lock` → 断言同步启动阶段不删账本条目、主循环 `deferred_resume_ticker` 触发重试并成功恢复续跑该会话。
   - 场景 4：`thread.lock` 在全部 6 次重试期间持续被占用 → 断言重试耗尽后账本条目仍保留在磁盘上（不被误删）。
