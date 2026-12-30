# Auto-Resume Reliability & Cold-Activation Simplification Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix all verified root causes that still trigger `"本轮任务因服务重启而意外中断，未全部完成。"` (and stale `sidecar_exited` banners) when `auto_resume_on_restart` is enabled, while simplifying the cold-activation and ledger architecture along the same path.

**Architecture:** Guarantee first-frame `.partial.json` always contains the current turn's `User` message, split validation from partial promotion in `ThreadStore::restore_for_driver` so failures never mutate disk, remove the write-side gate from `ActiveSessionLedger` (keeping gating solely at boot auto-resume), add bounded backoff retry on transient `Busy` flock contention during boot auto-resume, extract a single shared cold-activation kernel (`server/cold_activation.rs`) used by both `driver_resume.rs` and `rpc/thread/lifecycle/resume.rs`, and converge stale restart interruption state on the frontend whenever the server reports an active status.

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-core`, `tokio`, `cargo nextest`, `just ci-fast` / `just ci`), TypeScript / React (`desktop`, Vitest, `npm test`, `npm run build`).

## Global Constraints

- Follow `CLAUDE.md`: work in a dedicated git worktree (`git worktree add .worktrees/<branch> -b fix/<name>`), never commit directly on `main`.
- Do not add new external crate dependencies and do not change `rust-version`.
- Keep all JSON-RPC method names, notification names, `active-sessions.json` schema version (`1`), and `.partial.json` format backwards compatible.
- `restore_for_driver` must leave disk bytes untouched on any validation error; non-resumable turns (`AwaitingApproval`, `CrashLoopLimitReached`, `StaleTtlExceeded`, `RestoreFailed`) must keep `.partial.json` intact.
- Before committing Rust changes run `cargo fmt --all` and `just ci-fast` (under `yi-agent-rs/`); before merging to `main` run `just ci` full green; for `desktop/` changes run `cd desktop && npm test && npm run build`.

---

## File Map

| File | Responsibility |
|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` | Include current turn `Message { role: Role::User, content: blocks.clone() }` in initial turn-start checkpoint. |
| `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs` | Defer `promote_partial_strict` in `restore_for_driver` until after all read-only validations pass. |
| `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs` | Remove `AutoResumeGate` from write methods (`record_running`, `update_status`, `update_persistent_mode`) and constructor. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` | Update `ActiveSessionLedger::new(&resident_dir)` call site. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs` | Update `ActiveSessionLedger::new(&config.instance_home)` call site. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs` | Retry `restore_driver_thread` on `DriverErrorCode::Busy` with bounded backoff `BOOT_LOCK_RETRY_DELAYS_MS`. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/cold_activation.rs` | New shared cold-activation kernel `assemble_cold_agent` (`Session` + usage + sandbox baseline + `build_agent` + `attach_delegation_async` + `attach_persistent_mode`). |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/mod.rs` | Declare `pub(crate) mod cold_activation;`. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs` | Replace duplicated cold assembly block with `assemble_cold_agent`. |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs` | Replace duplicated cold assembly block with `assemble_cold_agent`. |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs` | Integration tests for first-turn early crash recovery, mid-turn flag enablement, and `Busy` lock retry. |
| `desktop/src/lib/session.ts` | Clear stale `sidecar_exited` / `crashed` interruption state in `syncTurnActiveFromStatus` when status becomes `running` or `awaiting_approval`. |
| `desktop/src/lib/threadStore.ts` | Clear `clientInterruptedIds` in `seed` and `thread/status/updated` when status becomes `running` or `awaiting_approval`. |
| `desktop/src/lib/session.test.ts` & `desktop/src/lib/threadStore.test.ts` | Unit tests verifying stale interruption banner and sidebar indicator clear on auto-resumed active status. |

---

### Task 1: Include Current Turn User Message in Initial Checkpoint

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:700-725`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`

**Interfaces:**
- Consumes: `yi_agent_core::Message`, `yi_agent_core::Role::User`, `blocks: Vec<yi_agent_core::ContentBlock>` already built at `turn_driver.rs:687-698`.
- Produces: Every `<thread_id>.partial.json` written at turn start has non-empty `messages` ending with the current turn's `User` message, making first-turn and post-`/clear` early crashes restorable by `ThreadStore::restore_for_driver`.

- [ ] **Step 1: Write the failing test in `server/tests/auto_resume.rs`**

Add a test that starts a **first turn** on a brand-new thread (empty prior history), blocks before the mock model emits any `ItemCompleted` (so only the initial turn-start `.partial.json` exists on disk), drops the first server to simulate crash, boots a second server with `auto_resume_on_restart = true`, and asserts `boot_report` / recovery turn succeeds with the original user message preserved in `messages`.

```rust
#[tokio::test]
async fn boot_auto_resume_recovers_first_turn_before_first_item_completes() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let resident_dir = tempfile::tempdir().unwrap();

    // 1. Start a server with a turn that hangs right after turn-start checkpoint
    //    (before any assistant/tool ItemCompleted is produced).
    // 2. Verify `<thread_id>.partial.json` exists on disk and contains the user message.
    // 3. Abort/drop the first server without completing the turn.
    // 4. Start a second server with `auto_resume_gate = constant(true)` sharing `resident_dir`.
    // 5. Verify the recovery turn starts and completes without `turn_id: "crashed"`.
    let store = crate::thread_store::ThreadStore::new(&project);
    // Use the existing Harness / mock provider pattern in `server/tests/auto_resume.rs`:
    // check `store.restore_for_driver` succeeds on the captured initial `.partial.json`
    // and that the booted second server delivers the recovery turn.
    // (Follow the exact helper setup in `boot_auto_resume_resumes_interrupted_manual_session`
    //  in `server/tests/auto_resume.rs`, using a blocking provider on turn 1 so no
    //  `ItemCompleted` occurs before server 1 is dropped.)
}
```

Inspect `boot_auto_resume_resumes_interrupted_manual_session` in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs` and mirror its exact harness construction, substituting a provider that blocks on the first `stream()` call until dropped after `.partial.json` appears on disk.

- [ ] **Step 2: Run the test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(boot_auto_resume_recovers_first_turn_before_first_item_completes)'
```
Expected: FAIL because `restore_for_driver` rejects the initial `.partial.json` with `"has items but no restorable messages"`.

- [ ] **Step 3: Update turn-start checkpoint in `turn_driver.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` around lines 701-721, replace `agent.session().messages().to_vec()` with `initial_messages` containing the current turn's `User` message:

```rust
        // turn 开始就把提问（含本轮 user message）落进 checkpoint：即使这一轮在
        // 首个 ItemCompleted 之前立刻崩溃（尤其是首轮或 /clear 后首轮），恢复路径
        // 仍能拿到非空 messages 而不触发 InvalidData。
        let mut initial_messages = agent.session().messages().to_vec();
        initial_messages.push(yi_agent_core::Message {
            role: yi_agent_core::Role::User,
            content: blocks.clone(),
        });
        checkpoint(
            store,
            thread_id,
            build_partial(
                PartialTurnInput {
                    turn_id: &turn_id,
                    user_prompt: &user_prompt,
                    user_attachments: &user_attachments,
                    user_image_refs: &user_image_refs,
                    user_links: &user_links,
                    user_quotes: &user_quotes,
                    started_at: turn_started_at,
                },
                &[],
                initial_messages,
                None,
                None,
            ),
        );
```

- [ ] **Step 4: Run the test and existing auto_resume suite**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(auto_resume)'
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs
git commit -m "fix(app-server): include user message in initial turn checkpoint"
```

---

### Task 2: Defer Partial Promotion Until After All Validations in `restore_for_driver`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs:504-576`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs` (or `thread_store/tests.rs` where `restore_for_driver` tests live)

**Interfaces:**
- Consumes: `ThreadStore::promote_partial_strict(&self, id: &str, committed: bool) -> io::Result<()>`.
- Produces: `ThreadStore::restore_for_driver(&self, id: &str, expected_cwd: &Path) -> io::Result<Option<LoadedThread>>` that strictly upholds "zero disk mutation on error".

- [ ] **Step 1: Write the failing unit test**

Locate the existing `restore_for_driver` unit tests (`rg -n "fn restore_for_driver" yi-agent-rs/crates/yi-agent-app-server/src/thread_store/`) and add a test that writes a valid `meta.json` plus a `.partial.json` with non-empty `items` and empty `messages` (and no SQLite history), snapshots the exact bytes of `.partial.json` before calling `restore_for_driver`, asserts `restore_for_driver` returns `Err(InvalidData)`, and asserts `.partial.json` still exists with byte-for-byte identical contents and SQLite has no rows for that thread:

```rust
#[test]
fn restore_for_driver_does_not_mutate_disk_when_partial_has_items_without_messages() {
    let dir = tempfile::tempdir().unwrap();
    let store = ThreadStore::new(dir.path());
    let id = "t-empty-msgs";
    store.create(id, "test-model", ThreadMode::Normal).unwrap();

    let partial = PartialTurn {
        turn_id: "turn-1".to_string(),
        items: vec![Item::UserMessage {
            id: "user-turn-1".to_string(),
            text: "hello".to_string(),
            attachments: vec![],
            images: vec![],
            links: vec![],
            quotes: vec![],
        }],
        messages: vec![],
        usage: None,
        usage_total: None,
        started_at: Some(1_000),
    };
    store.write_partial(id, &partial).unwrap();
    let partial_path = store.partial_path(id);
    let before = std::fs::read(&partial_path).unwrap();

    let err = store
        .restore_for_driver(id, dir.path())
        .expect_err("items without messages must fail strict restore");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        std::fs::read(&partial_path).expect("partial must remain untouched on error"),
        before
    );
    assert!(
        !store.db().has_thread_data(id).unwrap(),
        "failed restore must not promote partial into sqlite"
    );
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(restore_for_driver_does_not_mutate_disk_when_partial_has_items_without_messages)'
```
Expected: FAIL because line 537 promoted and deleted `.partial.json` before line 560 returned `InvalidData`.

- [ ] **Step 3: Move `promote_partial_strict` after all validation checks**

In `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs` lines 504-576:

```rust
        // partial：先在内存中严格解析与合流，不写盘；等所有合法性校验全部通过
        // 后再执行 `promote_partial_strict`，兑现“失败时不改写任何文件”契约。
        let mut pending_turn = false;
        let mut pending_timing: Option<TurnTimingRecord> = None;
        let mut pending_promote: Option<bool> = None;
        if let Some(text) = &partial_text {
            let partial: PartialTurn = serde_json::from_str(text).map_err(io_err)?;
            if !partial.items.is_empty() {
                let committed = Self::partial_is_committed(&partial, &items);
                if !committed {
                    pending_timing =
                        TurnTimingRecord::in_progress(&partial.turn_id, partial.started_at);
                    for item in partial.items {
                        if !items.iter().any(|it| {
                            crate::protocol::item_id(it) == crate::protocol::item_id(&item)
                        }) {
                            items.push(item);
                        }
                    }
                    if !partial.messages.is_empty() {
                        messages = partial.messages;
                    }
                    if let Some(total) = &partial.usage_total {
                        totals.add_turn_usage(total);
                    } else if let Some(last) = &partial.usage {
                        totals.add_turn_usage(last);
                    }
                    if partial.usage.is_some() {
                        usage = partial.usage;
                    }
                    pending_turn = true;
                }
                pending_promote = Some(committed);
            }
        }

        if let Some(rec) = pending_timing
            && !turn_timings.iter().any(|t| t.turn_id == rec.turn_id)
        {
            turn_timings.push(rec);
        }

        // meta-only（没有 log、没有可采纳的 partial）拒绝：`/clear` 后的冷会话
        // 正属此列，失忆续跑比让用户人工处理更危险。
        if !has_log && items.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("thread {id} has only meta and no restorable history"),
            ));
        }
        // 有内容却没有任何可恢复的 messages：旧记录丢了上下文。空 log（合法空会话）
        // 不受影响，因为那时 items 本来就是空的。
        if !items.is_empty() && messages.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("thread {id} has items but no restorable messages"),
            ));
        }

        // 全部只读校验通过后才改盘：升格未提交 partial 并清理文件。
        if let Some(committed) = pending_promote {
            self.promote_partial_strict(id, committed)?;
        }
```

- [ ] **Step 4: Run `thread_store` tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(restore_for_driver)'
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs
git commit -m "fix(app-server): validate before promoting partial in restore_for_driver"
```

---

### Task 3: Remove Write-Side Gate from `ActiveSessionLedger`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:208-212`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs:179-185`
- Modify: any test call sites of `ActiveSessionLedger::new` / `ActiveSessionLedger::in_memory` (`rg -n "ActiveSessionLedger::" yi-agent-rs/crates/yi-agent-app-server/src`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs` & `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`

**Interfaces:**
- Produces:
  - `ActiveSessionLedger::new(resident_dir: &Path) -> Self`
  - `ActiveSessionLedger::in_memory() -> Self`
  - Write methods (`record_running`, `update_status`, `update_persistent_mode`) always persist unconditionally; gating happens solely in `run_boot_auto_resume` via `ctx.auto_resume_gate`.

- [ ] **Step 1: Write/update the failing test**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`, add an integration test `boot_auto_resume_recovers_session_started_before_flag_was_enabled`:
1. Start server 1 with `auto_resume_gate = constant(false)`.
2. Start a turn and interrupt/drop server 1 mid-turn (simulating crash after user turns on the flag while the turn is running).
3. Start server 2 with `auto_resume_gate = constant(true)` sharing the same `resident_dir`.
4. Assert server 2 finds the entry in `active-sessions.json` and automatically resumes the turn.

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(boot_auto_resume_recovers_session_started_before_flag_was_enabled)'
```
Expected: FAIL because server 1 did not write `active-sessions.json` while `auto_resume_gate` was `false`.

- [ ] **Step 3: Remove `gate` field and checks from `ActiveSessionLedger` and update all call sites**

In `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs`:
1. Remove `gate: AutoResumeGate` from `ActiveSessionLedger` struct.
2. Change `pub fn new(resident_dir: &Path) -> Self` and `pub fn in_memory() -> Self` (no `gate` parameter).
3. Remove `if !(self.gate)() { return; }` from `record_running`, `update_status`, `update_persistent_mode`.
4. Update the module doc comment to explain that `active-sessions.json` is an always-on lightweight runtime index while `auto_resume_gate` solely governs boot-time auto-resume execution.
5. Update unit tests in `active_session_ledger.rs` (replacing the old "write is no-op when gate is false" test with a test asserting `record_running` writes unconditionally and `remove` cleans up).
6. Update all call sites found by `rg -n "ActiveSessionLedger::" yi-agent-rs/crates/yi-agent-app-server/src` (`server/transport/mod.rs`, `server/driver/single_project.rs`, `server/tests/*`).

- [ ] **Step 4: Run tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(active_session_ledger) | test(auto_resume)'
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/
git commit -m "fix(app-server): always record active session ledger without write gate"
```

---

### Task 4: Add Bounded Backoff Retry on `Busy` Lock Contention in `run_boot_auto_resume`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs:190-245`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`

**Interfaces:**
- Consumes: `crate::session_driver::{DriverActionFailure, DriverErrorCode::Busy}` returned by `ServeLauncher::restore_driver_thread`.
- Produces: `BOOT_LOCK_RETRY_DELAYS_MS: &[u64] = &[100, 200, 400, 800]` retry loop around `restore_driver_thread` in `run_boot_auto_resume`.

- [ ] **Step 1: Write the failing test in `server/tests/auto_resume.rs`**

Add `boot_auto_resume_retries_transient_busy_thread_lock`:
1. Prepare a crashed session on disk (meta + SQLite + `.partial.json` + `active-sessions.json` entry).
2. Acquire `crate::thread_store::acquire_thread_lock(store.root(), &thread_id)` on the test side and spawn a task that holds the lock for `250ms` before dropping it (simulating the previous sidecar exiting slightly after the new sidecar boots).
3. Start the new server with `auto_resume_gate = constant(true)`.
4. Assert the session is resumed (`status == "running"` or recovery turn completes) rather than skipped/failed.

- [ ] **Step 2: Run the test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(boot_auto_resume_retries_transient_busy_thread_lock)'
```
Expected: FAIL because `restore_driver_thread` immediately returns `Busy` and `run_boot_auto_resume` skips the entry and removes it from the ledger.

- [ ] **Step 3: Implement bounded `Busy` retry helper in `server/auto_resume.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs`:

```rust
/// 启动续跑遇到跨进程 `thread.lock` 瞬时竞争（例如旧 sidecar 尚未完全退出）时的
/// 有界退避重试序列：最多重试 4 次、总等待上限 1.5s，避免正常启动被长时间阻塞。
const BOOT_LOCK_RETRY_DELAYS_MS: &[u64] = &[100, 200, 400, 800];

fn is_busy_driver_error(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::session_driver::DriverActionFailure>()
        .is_some_and(|f| f.code == crate::session_driver::DriverErrorCode::Busy)
}
```

Inside the `for entry in selection.resumable` loop, wrap `launcher.restore_driver_thread(...)`:

```rust
        let outcome: anyhow::Result<()> = {
            let mut launcher = ctx.launcher();
            let mut attempt_idx = 0usize;
            let restore_res = loop {
                match launcher
                    .restore_driver_thread(
                        &entry.thread_id,
                        &entry.cwd,
                        entry.extra_session_env.clone(),
                    )
                    .await
                {
                    Ok(()) => break Ok(()),
                    Err(error)
                        if is_busy_driver_error(&error)
                            && attempt_idx < BOOT_LOCK_RETRY_DELAYS_MS.len() =>
                    {
                        let delay_ms = BOOT_LOCK_RETRY_DELAYS_MS[attempt_idx];
                        attempt_idx += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    }
                    Err(error) => break Err(error),
                }
            };
            match restore_res {
                Ok(()) => {
                    if entry.persistent_mode
                        && (persistent_gate)()
                        && let Some(session) = launcher.threads.get(&entry.thread_id)
                    {
                        session.persistent_mode.set_enabled(true);
                    }
                    let prompt = build_recovery_prompt(&entry);
                    let recovery = RecoveryContext {
                        root_turn_id: entry.root_turn_id.clone(),
                        attempt: entry.recovery_attempts.saturating_add(1),
                    };
                    launcher
                        .prepare_and_deliver_with_recovery(
                            &entry.thread_id,
                            &prompt,
                            Some(recovery),
                        )
                        .await
                        .map(|_| ())
                }
                Err(error) => Err(error),
            }
        };
```

- [ ] **Step 4: Run tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(auto_resume)'
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs
git commit -m "fix(app-server): retry transient busy thread lock during boot auto-resume"
```

---

### Task 5: Extract Shared Cold-Activation Kernel (`server/cold_activation.rs`)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/cold_activation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`

**Interfaces:**
- Produces:
  - `pub(crate) struct ColdActivationInput<'a, F: ?Sized>`
  - `pub(crate) struct ColdActivationOutput`
  - `pub(crate) enum ColdActivationError { BuildAgent(anyhow::Error), AttachDelegation(anyhow::Error), EnvInjectionUnavailable(String) }`
  - `pub(crate) async fn assemble_cold_agent<F: ?Sized>(input: ColdActivationInput<'_, F>) -> Result<ColdActivationOutput, ColdActivationError>`
- Consumes: `yi_agent_core::Session`, `crate::session_sandbox::resolve_activation_baseline_for_role`, `crate::server::{attach_delegation_async, attach_persistent_mode, SessionAssembleContext, BuiltAgent}`.

- [ ] **Step 1: Create `server/cold_activation.rs` and declare it in `server/mod.rs`**

Implement `assemble_cold_agent` encapsulating the exact shared sequence currently duplicated in `driver_resume.rs:192-313` and `rpc/thread/lifecycle/resume.rs:173-355`:
1. `has_history = !input.messages.is_empty()`
2. Create `Session`, restore `last_input_tokens` / `last_output_tokens` from `input.usage`, `replace_messages(input.messages)`
3. Build `SessionAssembleContext` (`model_ref`, `extra_roots`, `reasoning_effort`, `preserve_thinking`, `is_lead`, `defer_tool_setup = input.live_settings.is_some() && input.env.is_empty()`)
4. Call `(input.build_agent)(Some(session), Path::new(input.cwd), input.meta.permission_mode, &ctx)`
5. Resolve `sandbox_baseline` via `resolve_activation_baseline_for_role` and persist if `should_persist()`
6. Call `attach_delegation_async(...)`
7. If `input.require_env_injection && !input.env.is_empty()` and `activation.tooling_error.is_some()`, return `Err(ColdActivationError::EnvInjectionUnavailable(reason))`
8. Call `attach_persistent_mode(activation.built, input.persistent_gate)` and return `ColdActivationOutput`.

Add unit tests in `server/cold_activation.rs` covering:
- `Session` usage and messages restoration;
- `require_env_injection = true` with non-empty `env` and delegation error returns `ColdActivationError::EnvInjectionUnavailable`.

- [ ] **Step 2: Refactor `driver_resume.rs` and `rpc/thread/lifecycle/resume.rs` to call `assemble_cold_agent`**

1. In `driver_resume.rs::restore_driver_thread`: replace lines ~192-313 with `assemble_cold_agent(...)`, mapping `ColdActivationError` into `DriverActionFailure(DriverErrorCode::RestoreFailed, ...)`.
2. In `rpc/thread/lifecycle/resume.rs::handle`: replace the duplicated session/agent/sandbox/delegation/persistent_mode assembly block with `assemble_cold_agent(...)` (`env: Vec::new()`, `require_env_injection: false`), preserving `historyFirst` early replay before calling `assemble_cold_agent`.

- [ ] **Step 3: Run targeted regression tests**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(cold_activation) | test(resume) | test(auto_resume) | test(sandbox)'
```
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/cold_activation.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs
git commit -m "refactor(app-server): unify cold agent activation across driver and rpc resume"
```

---

### Task 6: Converge Stale Restart Interruption State on Desktop Frontend

**Files:**
- Modify: `desktop/src/lib/session.ts:494-504`
- Modify: `desktop/src/lib/threadStore.ts:604-628` and `684-715` (`thread/status/updated` handler)
- Test: `desktop/src/lib/session.test.ts` and `desktop/src/lib/threadStore.test.ts`

**Interfaces:**
- Produces:
  - `Session.syncTurnActiveFromStatus(status: ThreadStatus)`: when `status === "running" || status === "awaiting_approval"`, clears stale `lastInterruptedReason` (`"sidecar_exited"` | `"crashed"`) and corresponding `lastStatus === "interrupted"`.
  - `ThreadStore.seed(threads)` and `thread/status/updated` handler: clear `clientInterruptedIds` for threads whose authoritative status is `"running"` or `"awaiting_approval"`.

- [ ] **Step 1: Write failing Vitest unit tests**

In `desktop/src/lib/session.test.ts`, add:
```ts
it("clears stale sidecar_exited and crashed interruption state when status becomes running", () => {
  const s = new Session();
  s.lastStatus = "interrupted";
  s.lastInterruptedReason = "sidecar_exited";
  s.syncTurnActiveFromStatus("running");
  expect(s.turnActive).toBe(true);
  expect(s.lastInterruptedReason).toBeNull();
  expect(s.lastStatus).toBeNull();

  s.lastStatus = "interrupted";
  s.lastInterruptedReason = "crashed";
  s.syncTurnActiveFromStatus("awaiting_approval");
  expect(s.lastInterruptedReason).toBeNull();
  expect(s.lastStatus).toBeNull();
});

it("preserves sidecar_exited interruption state when status stays idle", () => {
  const s = new Session();
  s.lastStatus = "interrupted";
  s.lastInterruptedReason = "sidecar_exited";
  s.syncTurnActiveFromStatus("idle");
  expect(s.lastInterruptedReason).toBe("sidecar_exited");
  expect(s.lastStatus).toBe("interrupted");
});
```

In `desktop/src/lib/threadStore.test.ts`, add a test verifying that after `markThreadsInterrupted(["t1", "t2"])` and setting `lastInterruptedReason = "sidecar_exited"`, calling `store.seed([{ thread_id: "t1", status: "running", ... }, { thread_id: "t2", status: "idle", ... }])` clears `t1` from `clientInterruptedIds` and clears `t1`'s `lastInterruptedReason`, while keeping `t2` interrupted.

- [ ] **Step 2: Run Vitest to verify tests fail**

Run (from `desktop/`):
```bash
npx vitest run src/lib/session.test.ts src/lib/threadStore.test.ts
```
Expected: FAIL on the new assertions.

- [ ] **Step 3: Implement the state convergence in `session.ts` and `threadStore.ts`**

In `desktop/src/lib/session.ts`:
```ts
  syncTurnActiveFromStatus(status: ThreadStatus): void {
    if (status === "idle") {
      if (this.turnActive || this.activeTurnId !== null || this.retrying !== null) {
        this.clearTurn();
      }
      return;
    }
    if (!this.turnActive) {
      this.turnActive = true;
    }
    // 服务端权威状态已确认会话处于活跃态（例如重启自动续跑成功）：清除此前
    // 因 sidecar 退出或崩溃残留的旧中断横幅，避免不走 turn/started 时横幅常驻。
    if (
      this.lastInterruptedReason === "sidecar_exited" ||
      this.lastInterruptedReason === "crashed"
    ) {
      this.lastInterruptedReason = null;
      if (this.lastStatus === "interrupted") {
        this.lastStatus = null;
      }
    }
  }
```

In `desktop/src/lib/threadStore.ts` inside `seed()` (right after `v.session.syncTurnActiveFromStatus(v.status)`):
```ts
        if (v.status === "running" || v.status === "awaiting_approval") {
          this.clientInterruptedIds.delete(t.thread_id);
        }
```
And inside the `thread/status/updated` branch (`desktop/src/lib/threadStore.ts:684+`), when the pushed status is `"running"` or `"awaiting_approval"`, ensure `this.clientInterruptedIds.delete(id)` is also called (alongside `v.session.syncTurnActiveFromStatus(status)`).

- [ ] **Step 4: Run desktop tests and build**

Run (from `desktop/`):
```bash
npm test && npm run build
```
Expected: All tests pass and TypeScript/Vite build succeeds.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/session.ts desktop/src/lib/threadStore.ts \
        desktop/src/lib/session.test.ts desktop/src/lib/threadStore.test.ts
git commit -m "fix(desktop): clear stale restart interruption state when thread resumes running"
```

---

### Final Verification Gate

- [ ] Run full Rust fast gate and CI from `yi-agent-rs/`:
  ```bash
  cargo fmt --all
  just ci-fast
  just ci
  ```
- [ ] Run desktop verification from `desktop/`:
  ```bash
  npm test && npm run build
  ```
- [ ] Update project progress in `docs/project-management/` if applicable, and prepare for merge per `CLAUDE.md`.
