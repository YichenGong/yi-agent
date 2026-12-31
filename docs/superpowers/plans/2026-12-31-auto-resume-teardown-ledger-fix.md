# Auto-Resume 关停误删账本与并发竞争修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 `app-server` 收到 `SIGTERM`/EOF 退出收尾时误删 `active-sessions.json` 活跃条目、写帧失败误删条目、跨进程并发覆盖账本以及 `Busy` 锁竞争 1.5s 即永久删账本四个缺陷，确保被 `rebuild.sh` 中断的 kanban 与普通会话在重启后可靠续跑。

**Architecture:** 在 `ActiveSessionLedger` 中引入基于 `yi_agent_paths::flock::lock_blocking` 的跨进程文件锁和 `freeze_for_teardown()` 冻结开关；`serve()` 在退出主循环后、`teardown_threads` 之前冻结账本，并移除 `turn_driver` 本地写帧失败处的误删逻辑；`run_boot_auto_resume` 将 `Busy` 超时条目转入 `serve()` 主循环的 2s×6 拍延迟重试队列，绝不提前删除账本。

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-paths`, `tokio`), `cargo nextest`, `just ci-fast` / `just ci`

## Global Constraints

- 不新增任何外部 crate 依赖；文件锁必须复用 `yi_agent_paths::flock::lock_blocking`，禁止直接调用 `libc::flock` 或 `std::fs::File::lock`。
- 不改变 `active-sessions.json` schema version（`1`）；不改变 `auto_resume_on_restart` 的开关门控行为。
- 不放宽 `cold_activation` 的 `require_env_injection` 不变量。
- 所有测试与 CI 命令均在 `yi-agent-rs/` 目录下执行；提交前跑 `cargo fmt --all` 与 `just ci-fast`，最终验收跑 `just ci`。
- 严禁在 `main` 分支直接修改或提交；commit message 用 conventional commits（首行 <= 72 字符），不写 `Co-Authored-By: Claude ...`。

---

### Task 1: `ActiveSessionLedger` 增加跨进程文件锁与 `freeze_for_teardown()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::flock::lock_blocking(&Path) -> std::io::Result<yi_agent_paths::flock::FileLock>`
- Produces:
  - `ActiveSessionLedger::freeze_for_teardown(&self)`
  - `ActiveSessionLedger::is_frozen(&self) -> bool`
  - 跨进程文件锁 `<ledger_dir>/active-sessions.json.lock` 保护所有磁盘读-改-写和 `load_from_disk`

- [ ] **Step 1: 在 `active_session_ledger.rs` 的 `#[cfg(test)] mod tests` 末尾编写失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs` 的 `mod tests` 末尾添加两个单元测试：

```rust
    #[test]
    fn freeze_for_teardown_blocks_remove_and_mutations_while_allowing_reads() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = ActiveSessionLedger::new(dir.path());
        ledger.record_running(sample_entry("thread-keep", 100));
        assert!(!ledger.is_frozen());

        ledger.freeze_for_teardown();
        assert!(ledger.is_frozen());

        // 冻结后所有写/删操作均成为 no-op，不破坏关停快照。
        ledger.remove("thread-keep");
        ledger.remove_many(&["thread-keep".to_string()]);
        ledger.update_status("thread-keep", LedgerSessionStatus::AwaitingApproval, 200);
        ledger.update_persistent_mode("thread-keep", true, 200);
        ledger.record_running(sample_entry("thread-new", 200));

        let on_disk = ledger.load_from_disk();
        assert_eq!(on_disk.len(), 1);
        assert_eq!(on_disk[0].thread_id, "thread-keep");
        assert_eq!(on_disk[0].status, LedgerSessionStatus::Running);
        assert!(!on_disk[0].persistent_mode);
    }

    #[test]
    fn concurrent_ledger_instances_preserve_all_entries_via_file_lock() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let worker_count = 8usize;
        let per_worker = 10usize;

        std::thread::scope(|scope| {
            for worker in 0..worker_count {
                let path = base.clone();
                scope.spawn(move || {
                    // 模拟跨进程：每个线程使用独立的 ActiveSessionLedger 实例（不共享进程内 Mutex）。
                    let ledger = ActiveSessionLedger::new(&path);
                    for idx in 0..per_worker {
                        let id = format!("thread-w{worker}-i{idx}");
                        ledger.record_running(sample_entry(&id, 1000 + idx as i64));
                    }
                });
            }
        });

        let entries = ActiveSessionLedger::new(dir.path()).load_from_disk();
        assert_eq!(
            entries.len(),
            worker_count * per_worker,
            "independent ledger instances must not clobber each other's entries"
        );
        assert!(
            dir.path().join("active-sessions.json.lock").exists(),
            "file lock must be created beside active-sessions.json"
        );
    }
```

- [ ] **Step 2: 运行定向测试确认失败**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(freeze_for_teardown_blocks_remove_and_mutations_while_allowing_reads) | test(concurrent_ledger_instances_preserve_all_entries_via_file_lock)'
```
Expected: 编译失败，报 `no method named 'freeze_for_teardown' found for struct 'ActiveSessionLedger'`。

- [ ] **Step 3: 实现跨进程文件锁与关停冻结**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs`：

1. 在文件顶部 `use std::sync::atomic::...` 引入 `AtomicBool`：
```rust
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
```
2. 在常量区新增锁文件名常量：
```rust
const LEDGER_LOCK_FILE_NAME: &str = "active-sessions.json.lock";
```
3. 在 `ActiveSessionLedger` 结构体新增 `frozen: AtomicBool` 字段，在 `ActiveSessionLedger::new` 中初始化为 `frozen: AtomicBool::new(false)`：
```rust
pub struct ActiveSessionLedger {
    path: Option<PathBuf>,
    sessions: Mutex<Vec<ActiveSessionEntry>>,
    frozen: AtomicBool,
}
```
4. 新增 `freeze_for_teardown`、`is_frozen` 和内部文件锁 helper `acquire_file_lock`：
```rust
    /// 进程进入关停收尾前调用：冻结账本写入与删除，确保 `teardown_threads`
    /// 取消在途 turn 时不会抹除重启待续跑的会话条目。
    pub fn freeze_for_teardown(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }

    /// 账本是否已因进程关停而冻结。
    pub fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::SeqCst)
    }

    fn acquire_file_lock(&self) -> Option<yi_agent_paths::flock::FileLock> {
        let path = self.path.as_ref()?;
        let lock_path = path.with_file_name(LEDGER_LOCK_FILE_NAME);
        match yi_agent_paths::flock::lock_blocking(&lock_path) {
            Ok(lock) => Some(lock),
            Err(error) => {
                eprintln!(
                    "[app-server] failed to lock active-session ledger {}: {error}",
                    lock_path.display()
                );
                None
            }
        }
    }
```
5. 在 `load_from_disk` 中先持 `self.lock()` 与 `let _file_lock = self.acquire_file_lock();` 再读盘；在 `record_running`、`mutate_existing`、`remove`、`remove_many` 入口增加 `if self.is_frozen() { return; }`，并在持有 `let mut guard = self.lock();` 后获取 `let _file_lock = self.acquire_file_lock();` 再执行 `current -> modify -> persist`（注意在获取锁后再复查一次 `if self.is_frozen() { return; }`，避免在等锁期间已被冻结的竞态）。

- [ ] **Step 4: 运行单元测试确认全绿**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(active_session_ledger)'
```
Expected: 全部 `active_session_ledger` 单元测试 PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs
git commit -m "fix(app-server): add file lock and teardown freeze to active session ledger"
```

---

### Task 2: `serve()` 关停前冻结账本 + 移除 `turn_driver` 写帧失败误删

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:1505-1520`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:1425-1445, 1505-1525`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`

**Interfaces:**
- Consumes: `ActiveSessionLedger::freeze_for_teardown(&self)`（来自 Task 1）
- Produces: `serve()` 在 `SIGTERM`/EOF/`local_health` 退出触发 `teardown_threads` 时保留在途会话的 `active-sessions.json` 条目；正常运行时用户主动 `turn/interrupt` 仍照常移除条目。

- [ ] **Step 1: 在 `server/tests/auto_resume.rs` 编写端到端回归测试**

先阅读 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs` 末尾（了解现有 Harness 如何启动 `serve()`、创建会话、触发 `turn/start` 和关闭输入流），然后在文件末尾添加两个测试：

1. `eof_teardown_preserves_running_session_for_restart_resume`：
   - 启动带可控 `AutoResumeProvider`（`hold_first_call: Some(gate)`）的 `serve()`（开启 `auto_resume_on_restart`）；
   - 开启一个会话（或使用 `thread/start` + `turn/start`），等 `active-sessions.json` 出现该 `thread_id` 且处于 `Running`；
   - 关闭客户端输入流触发 `serve()` EOF 退出（走真实 `teardown_threads`，向活跃 turn 发中断并等待 `TurnEvent::Finished`，确保在 2 秒内完成收尾）；
   - 断言 `serve()` 干净退出后，`ActiveSessionLedger::new(resident_dir).load_from_disk()` **仍包含**该 `thread_id`；
   - 用同一 `resident_dir` 启动第二次 `serve()`，断言新 provider 收到包含 `NORMAL_RECOVERY_PROMPT` 的续跑请求，且续跑完成后账本清空。
2. `explicit_turn_interrupt_still_removes_ledger_entry`：
   - 启动 `serve()` 并启动被 `hold_first_call` 阻塞的 turn，确认 `active-sessions.json` 已记录该 `thread_id`；
   - 发送 `turn/interrupt` RPC 主动取消该 turn 并等待 `turn/completed`；
   - 断言 `active-sessions.json` 中该 `thread_id` 已被移除；退出 `serve()` 后账本仍为空。

- [ ] **Step 2: 运行新增测试确认场景 1 失败**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(eof_teardown_preserves_running_session_for_restart_resume) | test(explicit_turn_interrupt_still_removes_ledger_entry)'
```
Expected: `eof_teardown_preserves_running_session_for_restart_resume` FAIL（关停后 `active-sessions.json` 被 `teardown_threads -> persist_and_finish_turn` 删空）；`explicit_turn_interrupt_still_removes_ledger_entry` PASS。

- [ ] **Step 3: 实施 `serve()` 关停冻结与 `turn_driver` 写帧失败保护**

1. 修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`：
   在 `teardown_threads(&mut threads, &mut turn_rx).await;` 之前（紧跟 `settings_lease` 关闭之后、或主循环结束后的收尾最开头）添加：
   ```rust
   // 进程即将退出：在 `teardown_threads` 主动取消在途 turn 之前冻结账本，
   // 避免 `persist_and_finish_turn` 把因关停被打断的运行中会话从
   // `active-sessions.json` 中误删，导致重启后无法自动续跑。
   active_ledger.freeze_for_teardown();
   ```
   > 注意：把 `active_ledger.freeze_for_teardown();` 放在 `let outcome = async { loop { ... } }.await;` 刚结束的那一行（`drop(power_guard);` 之前），可以第一时间封住所有并行 driver task 正在收尾的窗口。

2. 修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`：
   - 在约 L1427-1443 的 `write_notification(hub, &out).await.is_err()` 分支中，删除：
     ```rust
     if let Some(ledger) = active_ledger.as_ref() {
         ledger.remove(thread_id);
     }
     ```
     并更新注释说明：「本地输出通道断开（桌面壳被杀或崩溃）时保留账本条目，供重启后自动续跑」。
   - 在约 L1507-1522 的 `subagent_rx` `write_notification(hub, &notification).await.is_err()` 分支中，同样删除 `ledger.remove(thread_id)` 并补充同款注释。

- [ ] **Step 4: 运行定向测试确认全部通过**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(eof_teardown_preserves_running_session_for_restart_resume) | test(explicit_turn_interrupt_still_removes_ledger_entry) | test(teardown_threads)'
```
Expected: 全部 PASS。

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs
git commit -m "fix(app-server): freeze active ledger on teardown and keep entries on pipe disconnect"
```

---

### Task 3: `auto_resume` 对 `Busy` 延后至主循环重试，绝不提前删账本

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:580-660`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`

**Interfaces:**
- Consumes:
  - `BootAutoResumeCtx`、`is_busy_driver_error`、`build_recovery_prompt`（`server/auto_resume.rs`）
- Produces:
  - `pub(crate) const DEFERRED_RESUME_INTERVAL: Duration = Duration::from_secs(2);`
  - `pub(crate) const DEFERRED_RESUME_MAX_ATTEMPTS: u32 = 6;`
  - `pub(crate) struct DeferredAutoResume { pub(crate) entry: ActiveSessionEntry, pub(crate) attempts: u32 }`
  - `BootAutoResumeReport.deferred: Vec<DeferredAutoResume>`
  - `pub(crate) async fn retry_deferred_auto_resume<F>(ctx: &mut BootAutoResumeCtx<'_, F>, deferred: &mut Vec<DeferredAutoResume>) -> BootAutoResumeReport`

- [ ] **Step 1: 在 `server/tests/auto_resume.rs` 编写两个失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs` 末尾添加：

1. `busy_thread_lock_beyond_boot_backoff_retries_in_main_loop_and_resumes`：
   - 预置一条 kanban `ActiveSessionEntry`（带 `driver_project` / `driver_ref`）与对应 `ThreadStore` 夹具；
   - 在启动 `serve()` 前用 `ThreadStore::new(&workdir).try_lock(&thread_id)` 占住 `thread.lock`；
   - 在后台任务中 sleep 2.2 秒（超过 1.5s 的 `BOOT_LOCK_RETRY_DELAYS_MS`，模拟 `kanban-host` 排空）后释放 `thread.lock`；
   - 断言 `serve()` 未阻塞在启动阶段（可正常响应 `initialize`），且在释放锁后的主循环重试拍中自动续跑该 kanban 会话并收到 `KANBAN_RECOVERY_PROMPT`。
2. `persistently_busy_thread_lock_does_not_delete_ledger_entry`：
   - 预置一条 `ActiveSessionEntry` 并全程持有其 `thread.lock`；
   - 直接在单元测试或 `auto_resume.rs` 单元测试中调用 `retry_deferred_auto_resume` 共 `DEFERRED_RESUME_MAX_ATTEMPTS` 次；
   - 断言最终 `deferred` 被清空且 `ActiveSessionLedger::new(resident_dir).load_from_disk()` 中该条目**仍保留**（不被误删）。

- [ ] **Step 2: 运行测试确认失败**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(busy_thread_lock_beyond_boot_backoff_retries_in_main_loop_and_resumes) | test(persistently_busy_thread_lock_does_not_delete_ledger_entry)'
```
Expected: 编译失败或断言失败（当前代码在 1.5s 后直接删掉账本条目，不存在 `DeferredAutoResume` / `retry_deferred_auto_resume`）。

- [ ] **Step 3: 在 `server/auto_resume.rs` 实现 `DeferredAutoResume` 与 `retry_deferred_auto_resume`**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs`：

1. 新增常量与结构体：
```rust
/// 主循环延迟重试间隔与最大次数：2s × 6 = 12s，覆盖无头 `kanban-host`
/// 最多 1s lifecycle tick + 10s `DRAIN_BUDGET` 的让位排空窗口。
pub(crate) const DEFERRED_RESUME_INTERVAL: Duration = Duration::from_secs(2);
pub(crate) const DEFERRED_RESUME_MAX_ATTEMPTS: u32 = 6;

/// 因 `thread.lock` 瞬时占用而延后到主循环重试的账本条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeferredAutoResume {
    pub(crate) entry: ActiveSessionEntry,
    pub(crate) attempts: u32,
}
```
2. 更新 `BootAutoResumeReport`（移除 `Copy` derive，保留 `Debug, Default, Clone, PartialEq, Eq`）：
```rust
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct BootAutoResumeReport {
    pub(crate) resumed: usize,
    pub(crate) skipped: usize,
    pub(crate) failed: usize,
    pub(crate) deferred: Vec<DeferredAutoResume>,
}
```
3. 抽取单条恢复辅助逻辑 `deliver_restored_entry`（复用于启动阶段与主循环重试阶段，避免重复代码）：
```rust
async fn restore_and_deliver_once<F>(
    ctx: &mut BootAutoResumeCtx<'_, F>,
    entry: &ActiveSessionEntry,
    retry_delays_ms: &[u64],
) -> anyhow::Result<()>
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    let persistent_gate = ctx.persistent_gate;
    let mut launcher = ctx.launcher();
    let mut attempt_idx = 0usize;
    let restore_res = loop {
        match launcher
            .restore_driver_thread(&entry.thread_id, &entry.cwd, entry.extra_session_env.clone())
            .await
        {
            Ok(()) => break Ok(()),
            Err(error) if is_busy_driver_error(&error) && attempt_idx < retry_delays_ms.len() => {
                let delay_ms = retry_delays_ms[attempt_idx];
                attempt_idx += 1;
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            Err(error) => break Err(error),
        }
    };
    restore_res?;
    if entry.persistent_mode
        && (persistent_gate)()
        && let Some(session) = launcher.threads.get(&entry.thread_id)
    {
        session.persistent_mode.set_enabled(true);
    }
    let prompt = build_recovery_prompt(entry);
    let recovery = RecoveryContext {
        root_turn_id: entry.root_turn_id.clone(),
        attempt: entry.recovery_attempts.saturating_add(1),
    };
    launcher
        .prepare_and_deliver_with_recovery(&entry.thread_id, &prompt, Some(recovery))
        .await
        .map(|_| ())
}
```
4. 在 `run_boot_auto_resume` 中调用 `restore_and_deliver_once(&mut ctx, &entry, BOOT_LOCK_RETRY_DELAYS_MS).await`：
   - `Ok(())` -> `report.resumed += 1`
   - `Err(error) if is_busy_driver_error(&error)` -> 打印 stderr 提示，**不加入 `to_remove`**，`report.deferred.push(DeferredAutoResume { entry, attempts: 0 })`
   - 其余 `Err(error)` -> 打印 stderr 提示，`to_remove.push(entry.thread_id)`，`report.failed += 1`
5. 实现 `retry_deferred_auto_resume`：
```rust
pub(crate) async fn retry_deferred_auto_resume<F>(
    ctx: &mut BootAutoResumeCtx<'_, F>,
    deferred: &mut Vec<DeferredAutoResume>,
) -> BootAutoResumeReport
where
    F: Fn(
        Option<yi_agent_core::Session>,
        &Path,
        crate::thread_store::ThreadMode,
        &SessionAssembleContext,
    ) -> anyhow::Result<BuiltAgent>,
{
    if deferred.is_empty() {
        return BootAutoResumeReport::default();
    }
    let mut report = BootAutoResumeReport::default();
    let mut remaining = Vec::new();
    let mut to_remove = Vec::new();

    for mut item in std::mem::take(deferred) {
        if ctx.threads.contains_key(&item.entry.thread_id) {
            report.skipped += 1;
            continue;
        }
        match restore_and_deliver_once(ctx, &item.entry, &[]).await {
            Ok(()) => {
                report.resumed += 1;
            }
            Err(error) if is_busy_driver_error(&error) => {
                item.attempts = item.attempts.saturating_add(1);
                if item.attempts < DEFERRED_RESUME_MAX_ATTEMPTS {
                    remaining.push(item);
                } else {
                    eprintln!(
                        "[app-server] auto-resume gave up waiting for busy thread {} after {} retries (ledger entry preserved)",
                        item.entry.thread_id, item.attempts
                    );
                    report.failed += 1;
                }
            }
            Err(error) => {
                eprintln!(
                    "[app-server] auto-resume skipped for {}: {error}",
                    item.entry.thread_id
                );
                to_remove.push(item.entry.thread_id);
                report.failed += 1;
            }
        }
    }

    ctx.active_ledger.remove_many(&to_remove);
    *deferred = remaining;
    report
}
```

- [ ] **Step 4: 在 `server/transport/mod.rs` 接入主循环延迟重试定时器**

修改 `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`：

1. 在 `run_boot_auto_resume` 返回后取出 `let mut deferred_resumes = boot_report.deferred;`，更新启动日志：
```rust
    if boot_report.resumed > 0 || boot_report.failed > 0 || !boot_report.deferred.is_empty() {
        eprintln!(
            "[app-server] auto-resume on restart: resumed={}, skipped={}, failed={}, deferred={}",
            boot_report.resumed,
            boot_report.skipped,
            boot_report.failed,
            boot_report.deferred.len()
        );
    }
    let mut deferred_resumes = boot_report.deferred;
    let mut deferred_resume_ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + crate::server::auto_resume::DEFERRED_RESUME_INTERVAL,
        crate::server::auto_resume::DEFERRED_RESUME_INTERVAL,
    );
    deferred_resume_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
```
2. 在主循环 `tokio::select!` 增加分支：
```rust
            _ = deferred_resume_ticker.tick(), if !deferred_resumes.is_empty() => {
                let mut resume_ctx = crate::server::auto_resume::BootAutoResumeCtx {
                    threads: &mut threads,
                    pending_activation: &mut pending_activation,
                    process_watches: &mut process_watches,
                    children_watches: &mut children_watches,
                    uploads: &mut uploads,
                    runtimes: &runtimes,
                    thread_roots: &thread_roots,
                    models_path: &models_path,
                    live_settings: live_settings.as_ref(),
                    cfg: &cfg,
                    hub: &hub,
                    turn_tx: &turn_tx,
                    pending: &pending,
                    permission_timeout,
                    perm_seq: &perm_seq,
                    theme: &theme,
                    workspaces: &workspaces,
                    live_side_parents: Some(&live_side_parents),
                    live_sessions: Some(&live_sessions),
                    build_agent: &build_agent,
                    lead_inbox: &lead_inbox,
                    lead_action_inbox: &lead_action_inbox,
                    lead_gate: &lead_gate,
                    peer_inbox: &peer_inbox,
                    peer_gate: &peer_gate,
                    persistent_gate: &persistent_gate,
                    active_ledger: &active_ledger,
                    auto_resume_gate: &auto_resume_gate,
                };
                let retry_report = crate::server::auto_resume::retry_deferred_auto_resume(
                    &mut resume_ctx,
                    &mut deferred_resumes,
                )
                .await;
                if retry_report.resumed > 0 || retry_report.failed > 0 {
                    eprintln!(
                        "[app-server] deferred auto-resume tick: resumed={}, skipped={}, failed={}, remaining={}",
                        retry_report.resumed,
                        retry_report.skipped,
                        retry_report.failed,
                        deferred_resumes.len()
                    );
                }
            }
```

- [ ] **Step 5: 运行全部 `auto_resume` 测试确认通过**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(auto_resume)'
```
Expected: 全部 `auto_resume` 单元测试与集成测试 PASS。

- [ ] **Step 6: 格式化与门禁检查 + Commit**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: 全绿无 warning。

Commit:
```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs
git commit -m "fix(app-server): defer busy auto-resume entries to main loop without deleting ledger"
```

---

### Task 4: 全量验收与收尾

**Files:**
- Verify only（如有进度文档需更新则同步）

- [ ] **Step 1: 运行完整本地 CI 门禁**

Run (in `yi-agent-rs/`):
```bash
just ci
```
Expected: 全绿通过。

- [ ] **Step 2: 核对 git 状态并回报看板**

确认无未提交改动，若在看板卡片会话内，按看板契约汇报 `yi-agent kanban state --self awaiting_merge`。
