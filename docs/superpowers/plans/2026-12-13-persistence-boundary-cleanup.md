# Persistence Boundary Alignment & Storage Module Split Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Align persistence crate boundaries and documentation (`yi-agent-store` vs `yi-agent-app-server::thread_store`), split the monolithic `yi-agent-store/src/runtime.rs` and `yi-agent-app-server/src/thread_store.rs` into domain submodules, eliminate reverse dependencies from `thread_store`/`thread_db` onto `crate::server`, and clean up the dead `yi-agent-web -> yi-agent-store` dependency and `repository` test helper visibility.

**Architecture:** Keep the two orthogonal SQLite domains in place (`runtime.db` in `yi-agent-store`, `threads.db` in `yi-agent-app-server::thread_store`). Convert `runtime.rs` into `src/runtime/{mod,session,fork,spawn,worker,control,maintenance,shutdown,tests}.rs` and `thread_store.rs` into `src/thread_store/{mod,meta,policy,turns,fork,lock,test_support,tests}.rs`, with `mod.rs` re-exporting every existing public symbol verbatim so downstream crates require zero edits. Move `item_id` into `protocol.rs` (re-exported in `server/thread_index.rs` for compatibility) and inline `u32::try_from(...).unwrap_or(u32::MAX)` inside `thread_store/fork.rs`.

**Tech Stack:** Rust workspace (`yi-agent-rs`), Cargo, `cargo nextest`, `just ci`.

## Global Constraints

- **Zero disk format changes:** Do not touch `runtime.db` (schema v21) or `threads.db` tables, indexes, migrations, or file paths.
- **Zero wire protocol changes:** Do not modify any IPC or JSON-RPC field, method name, or error code.
- **Zero public API breaks:** Every `pub` / `pub(crate)` type, constant, function, and method on `yi_agent_store::runtime::*` and `yi_agent_app_server::thread_store::*` must remain accessible at its exact original path.
- **No concurrent `cargo` invocations:** Never run two `cargo` commands simultaneously in the same worktree (they contend on `.cargo-lock`).
- **Test conservation gate:** Compare only the final function name segment (`sed 's/.*:://'`) before and after splitting, because moving inline tests into a child `tests` module adds `::tests::` to their path prefix.
- **Final verification:** Run `cargo fmt --all` and `just ci` (all 24 gates green) in `yi-agent-rs/` before finishing.
- **Spec reference:** `docs/superpowers/specs/2026-12-13-persistence-boundary-cleanup-design.md`.

---

### Task 1: Peripheral Boundary Cleanup (`yi-agent-store` docs, `yi-agent-web` dead dep, `repository` test helper visibility)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/lib.rs:1-16`
- Modify: `yi-agent-rs/crates/yi-agent-web/Cargo.toml:15-22`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs:666-689`

**Interfaces:**
- Consumes: Existing `yi-agent-store` module layout and `yi-agent-web` crate dependencies.
- Produces: Accurate `yi-agent-store` crate doc header; `yi-agent-web` without `yi-agent-store` dependency; `RuntimeRepository::execute_test_scalar` and `execute_test_scalar_text` narrowed to `#[cfg(test)] pub(crate) fn`.

- [ ] **Step 1: Update `yi-agent-store/src/lib.rs` crate doc header**

Replace lines 1–6 of `yi-agent-rs/crates/yi-agent-store/src/lib.rs` with:

```rust
//! yi-agent-store: daemon & subagent runtime state store (`runtime.db`).
//!
//! 负责 daemon / subagent 运行时任务状态持久化（SQLite `runtime.db`，schema v21）、
//! `RuntimeCoordinator` 任务编排与本地 Unix socket IPC。
//!
//! 对话/线程历史持久化（`threads.db`、`<id>.meta.json`、`<id>.partial.json`、`<id>.lock`）
//! 属于正交业务域，位于 `yi-agent-app-server::thread_store`。
```

- [ ] **Step 2: Remove dead `yi-agent-store` dependency from `yi-agent-web/Cargo.toml`**

Remove the `yi-agent-store = { workspace = true }` line from `[dependencies]` in `yi-agent-rs/crates/yi-agent-web/Cargo.toml`.

- [ ] **Step 3: Narrow `execute_test_scalar` and `execute_test_scalar_text` visibility**

In `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`:
- Change line 667 `pub fn execute_test_scalar(` to `pub(crate) fn execute_test_scalar(`.
- Change line 679 `pub fn execute_test_scalar_text(` to `pub(crate) fn execute_test_scalar_text(`.
Both keep their existing `#[cfg(test)]` attributes (matching `connection_for_test` at line 702).

- [ ] **Step 4: Verify compilation and tests**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-web && cargo test --all-features -p yi-agent-store --lib repository
```
Expected: Both test commands pass with 0 errors and 0 warnings. Also verify `grep -n "yi-agent-store" crates/yi-agent-web/Cargo.toml` returns 0 matches.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-store/src/lib.rs yi-agent-rs/crates/yi-agent-web/Cargo.toml yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs
git commit -m "chore: align yi-agent-store boundary docs and remove dead web dep"
```

---

### Task 2: Split `yi-agent-store/src/runtime.rs` into `src/runtime/`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/session.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/fork.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/spawn.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/worker.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/control.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/maintenance.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/shutdown.rs`
- Create: `yi-agent-rs/crates/yi-agent-store/src/runtime/tests.rs`

**Interfaces:**
- Consumes: Original `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` (5,550 lines, 89 methods on `impl RuntimeCoordinator`, plus top-level types/helpers and 5 `#[cfg(test)]` modules).
- Produces: `yi_agent_store::runtime::*` directory module exporting every original `pub` / `pub(crate)` item:
  - Constants: `FORK_UPLOAD_TTL`, `CODING_REQUIRES_GIT_PREFIX`
  - Types: `AutonomousSession`, `RuntimeCoordinatorError`, `CodingRequiresGitReason`, `RuntimeStopOptions`, `RuntimeStopSummary`, `AttachedApplicationRoot`, `RuntimeCoordinator`
  - Functions: `pub(crate) fn lock_unpoisoned`
  - All 65 `pub` + 24 private methods on `RuntimeCoordinator` distributed across 8 domain files.

- [ ] **Step 1: Snapshot baseline test list before splitting**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-store -- --list | awk '/: test$/{print $1}' | sed 's/:$//' | sed 's/.*:://' | sort > /tmp/store_tests_before.txt && wc -l /tmp/store_tests_before.txt
```
Expected: Non-zero count written to `/tmp/store_tests_before.txt`.

- [ ] **Step 2: Create `src/runtime/` directory and move domain methods verbatim**

Create `yi-agent-rs/crates/yi-agent-store/src/runtime/` with the following exact layout (all child modules `use super::*;` and define `impl RuntimeCoordinator { ... }`):

1. `runtime/mod.rs`:
   - Module declarations:
     ```rust
     mod control;
     mod fork;
     mod maintenance;
     mod session;
     mod shutdown;
     mod spawn;
     mod worker;
     #[cfg(test)]
     mod tests;
     ```
   - All shared imports, constants (`MAX_REMEMBERED_STOPS`, `STOP_CONFIRMATION_GRACE`, `DEFAULT_FORK_MAX_BYTES`, `FORK_MAX_BYTES_ENV`, `FORK_UPLOAD_TTL`, `CODING_REQUIRES_GIT_PREFIX`, `INTERRUPTED_CHILD_MESSAGE`), public/internal structs & enums (`AutonomousSession`, `RuntimeCoordinatorError`, `CodingRequiresGitReason`, `RuntimeStopOptions`, `RuntimeStopSummary`, `AttachedApplicationRoot`, `ForkUpload`, `RuntimeCoordinator`, `PendingStop`, `WorkspaceAssignedFactory`, `RoleAssignedFactory`, `ProviderTurnAdmissions`, `QueuedProviderTurn`, `ProviderTurnLeaseHandle`, `RuntimeProviderTurnGate`, `ProviderTurnWaitCleanup`, `RecoveryContext`), and module-level helper functions (`trace_fact_kind`, `lock_unpoisoned`, `legacy_application_root_capability`, `new_application_root_capability`, `digest_hex`, `in_place_workspace_at`, `recorded_workspace`, `resolve_extra_roots`, `worker_failure_terminal_json`, `truncate_utf8`, `text_completion_terminal_json`, `budget_exhausted_terminal_json`, `hydrate_completion_report`, `hydrate_delivered_child`, `sync_foreground_root_running`, `hydrated_application_root_state`, `coding_git_precondition`, `git_capture`, `truncate_diff`).
   - **Important:** Do not forget the production code at the tail of `runtime.rs` (lines 5476–5550: `RecoveryContext`, `coding_git_precondition`, `git_capture`, `truncate_diff`) that appears *after* the `#[cfg(test)]` blocks.
   - `impl RuntimeCoordinator` (16 methods): `open`, `with_fork_max_bytes`, `fork_max_bytes`, `max_direct_children`, `resident_capacity`, `resident_admission_cursor`, `root_task_id`, `ensure_admitting`, `supervisor`, `persist_resident_cursor`, `release_resident_lease`, `persist_cascaded_tasks`, `live_admission_wakeup`, `current_admission_limits`, `refresh_live_admission`, `wake_queued_residents`.
2. `runtime/session.rs` (10 methods):
   `create_session`, `create_session_with_objective`, `create_session_with_objective_and_mode`, `create_session_root`, `create_autonomous_session`, `attach_application_root`, `ensure_application_root_supervisor`, `authorize_application_root`, `activate_application_root`, `detach_application_root`.
3. `runtime/fork.rs` (5 methods):
   `begin_fork_upload`, `append_fork_chunk`, `abort_fork_upload`, `take_fork_messages`, `prune_expired_fork_uploads`.
4. `runtime/spawn.rs` (15 methods):
   `spawn_application_child`, `spawn_child`, `spawn_child_with_objective`, `spawn_child_and_admit`, `resolve_parent_workdir`, `set_task_model`, `task_model`, `task_subagent_role`, `set_task_subagent_role`, `workspace_service_for`, `supervisor_workdir_for`, `nearest_ancestor_workspace`, `prepare_task_workspace`, `remember_task_position`, `remembered_task_position`.
5. `runtime/worker.rs` (10 methods):
   `start_worker`, `retry_task`, `auto_recover_interrupted_children`, `ensure_attached_supervisor`, `fail_interrupted_child`, `reconcile_worker_events`, `persist_worker_trace_facts`, `worker_cancellation`, `task_state`, `prune_terminal_traces`.
6. `runtime/control.rs` (19 methods):
   `cancel_task`, `active_thread_children`, `cancel_thread_tasks`, `pause_task`, `resume_task`, `request_permission`, `resolve_permission`, `delivery_diff`, `send_application_message`, `send_message`, `send_user_override`, `wait_for_children`, `authorize_child_access`, `inspect_child_authorized`, `cancel_child_authorized`, `wait_for_children_authorized`, `direct_children`, `child_completion_snapshot`, `mailbox_snapshot`.
7. `runtime/maintenance.rs` (3 methods):
   `record_watchdog_terminal`, `evaluate_watchdogs`, `evaluate_schedules`.
8. `runtime/shutdown.rs` (11 methods):
   `begin_draining`, `request_safe_checkpoints`, `interrupt_unacknowledged_workers`, `graceful_stop`, `active_worker_task_ids`, `execution_stopped`, `unconfirmed_stops`, `unproven_lease_tasks`, `await_confirmed_stops`, `remember_pending_stop`, `release_confirmed_stops`.
9. `runtime/tests.rs`:
   Move all 5 `#[cfg(test)]` modules from `runtime.rs` verbatim (`lock_unpoisoned_tests` L192–222, `provider_turn_admission_tests` L4633–5123, `child_snapshot_contention_tests` L5125–5354, `admission_race_tests` L5356–5452, `extra_roots_resolution_tests` L5454–5473) with `use super::*;`.

Then delete `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`.

- [ ] **Step 3: Run `yi-agent-store` tests and verify test conservation**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-store
```
Then verify zero lost tests:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-store -- --list | awk '/: test$/{print $1}' | sed 's/:$//' | sed 's/.*:://' | sort > /tmp/store_tests_after.txt && diff -u /tmp/store_tests_before.txt /tmp/store_tests_after.txt
```
Expected: All `yi-agent-store` tests pass; `diff -u` prints nothing (exit 0); `test ! -e crates/yi-agent-store/src/runtime.rs` exits 0.

- [ ] **Step 4: Verify downstream compilation**

Run:
```bash
cd yi-agent-rs && cargo check --all-targets --all-features -p yi-agent-subagent -p yi-agent-app-server -p yi-agent
```
Expected: Exit 0 with zero errors.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-store/src/runtime yi-agent-rs/crates/yi-agent-store/src/runtime.rs
git commit -m "refactor(store): split runtime.rs into domain submodules"
```

---

### Task 3: Break Reverse Dependency from `thread_db` / `thread_store` onto `crate::server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs:842-851`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs:14`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs` (all `crate::server::item_id` and `crate::server::saturate_u32` calls)

**Interfaces:**
- Consumes: `crate::protocol::Item` in `yi-agent-app-server`.
- Produces: `pub(crate) fn item_id(item: &Item) -> Option<&str>` in `crate::protocol`; compatibility re-export `pub(crate) use crate::protocol::item_id;` in `server/thread_index.rs`; `thread_db.rs` and `thread_store.rs` with zero references to `crate::server`.

- [ ] **Step 1: Move `item_id` into `protocol.rs` and re-export in `server/thread_index.rs`**

Add to `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` (before `#[cfg(test)] mod tests`):

```rust
/// 一条 `Item` 的稳定 id（用于 `thread/readItems` 的 `afterItemId` 切片与前端去重）。
pub(crate) fn item_id(item: &Item) -> Option<&str> {
    match item {
        Item::UserMessage { id, .. }
        | Item::AgentMessage { id, .. }
        | Item::ToolCall { id, .. }
        | Item::UserInterjection { id, .. }
        | Item::Thinking { id, .. } => Some(id),
    }
}
```

In `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs:842-851`, replace the function body with:

```rust
pub(crate) use crate::protocol::item_id;
```

- [ ] **Step 2: Replace `crate::server::item_id` and `crate::server::saturate_u32` in `thread_db.rs` and `thread_store.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs:14`:
   Change `use crate::server::item_id;` to `use crate::protocol::item_id;`.
2. In `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`:
   - Replace every `crate::server::item_id` (both production lines and test lines) with `crate::protocol::item_id`.
   - At lines 829–834 (inside `fork_thread`), replace the four `crate::server::saturate_u32(totals.*)` calls with:
     ```rust
     let sat = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
     ```
     and `input_tokens: sat(totals.input_tokens)`, `output_tokens: sat(totals.output_tokens)`, `cache_creation_input_tokens: sat(totals.cache_creation_input_tokens)`, `cache_read_input_tokens: sat(totals.cache_read_input_tokens)`.
   - Keep `pub fn saturate_u32` in `server/thread_index.rs` and `pub use thread_index::saturate_u32;` in `server.rs` untouched (consumed cross-crate by `yi-agent/src/turn_log.rs`).

- [ ] **Step 3: Verify zero `crate::server` references and run tests**

Run:
```bash
! grep -rn "crate::server" yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs
cd yi-agent-rs && cargo test --all-features -p yi-agent-app-server --lib thread_db && cargo test --all-features -p yi-agent-app-server --lib thread_store
```
Expected: `grep` finds 0 matches (so `! grep` exits 0); both `thread_db` and `thread_store` unit tests pass.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs
git commit -m "refactor(app-server): decouple thread_store and thread_db from crate::server"
```

---

### Task 4: Split `yi-agent-app-server/src/thread_store.rs` into `src/thread_store/`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/meta.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/policy.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/turns.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/fork.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/lock.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/test_support.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/tests.rs`

**Interfaces:**
- Consumes: Task 3's `crate::protocol::item_id` and `thread_store.rs` with zero `crate::server` references.
- Produces: `yi_agent_app_server::thread_store::*` directory module re-exporting every original `pub` / `pub(crate)` item:
  - `pub` constants: `LEAD_ROLE`, `TAG_IDS`, `AVATAR_MAX_BYTES`, `AVATAR_MAX_SCALARS`
  - `pub(crate)` constants: `DEFAULT_BEFORE_PAGE_LIMIT`, `MAX_READ_ITEMS_LIMIT`
  - `pub` types: `ThreadMode`, `ThreadMeta`, `TurnUsage`, `UsageTotals`, `TurnLine`, `PartialTurn`, `LoadedThread`, `ReadItemsQuery`, `ReadItemsPage`, `ReadItemLookup`, `ThreadStore`, `ThreadBusy`, `ThreadLockError`, `ThreadWriterLock`
  - `pub` functions: `is_valid_tag`, `normalize_avatar`, `is_lead_meta`, `now_millis`, `thread_lock_path`, `acquire_thread_lock`
  - `pub(crate)` functions: `read_optional_text`, `canonical_or_self`, `io_err`, `is_valid_thread_id`, `valid_id`, `assign_pin_seqs`, `write_atomic`, `title_from`
  - All 67 methods on `impl ThreadStore` (including the 4 `test-support`-gated `*_for_test` methods and `#[cfg(test)] set_last_read_at_for_test`).

- [ ] **Step 1: Snapshot baseline test list before splitting**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-app-server -- --list | awk '/: test$/{print $1}' | sed 's/:$//' | sed 's/.*:://' | sort > /tmp/app_server_tests_before.txt && wc -l /tmp/app_server_tests_before.txt
```
Expected: Non-zero count written to `/tmp/app_server_tests_before.txt`.

- [ ] **Step 2: Create `src/thread_store/` submodules and re-exports**

Create `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/` with the exact module split from Spec §3.4:

1. `thread_store/mod.rs`:
   - Submodule declarations and re-exports:
     ```rust
     mod fork;
     mod lock;
     mod meta;
     mod policy;
     #[cfg(any(test, feature = "test-support"))]
     mod test_support;
     mod turns;
     #[cfg(test)]
     mod tests;

     pub use lock::{
         acquire_thread_lock, thread_lock_path, ThreadBusy, ThreadLockError, ThreadWriterLock,
     };
     pub use meta::{ThreadMeta, ThreadMode};
     pub use policy::{
         is_lead_meta, is_valid_tag, normalize_avatar, AVATAR_MAX_BYTES, AVATAR_MAX_SCALARS,
         LEAD_ROLE, TAG_IDS,
     };
     pub(crate) use policy::{assign_pin_seqs, title_from};
     pub use turns::{
         LoadedThread, PartialTurn, ReadItemLookup, ReadItemsPage, ReadItemsQuery, TurnLine,
         TurnUsage, UsageTotals,
     };
     pub(crate) use turns::{DEFAULT_BEFORE_PAGE_LIMIT, MAX_READ_ITEMS_LIMIT};
     ```
   - `ThreadStore` struct definition.
   - `impl ThreadStore`: `new`, `root`, `session_identity_directory`, `workdir`, `meta_path`, `log_path`, `migrated_log_path`, `partial_path`, `db`, `ensure_migrated`, `thread_known`, `create`, `exists`, `delete`, `truncate`.
   - Low-level file/ID helpers: `read_optional_text`, `canonical_or_self`, `io_err`, `is_valid_thread_id`, `valid_id`, `invalid_id`, `now_millis`, `write_atomic`.
2. `thread_store/meta.rs`:
   - `ThreadMode`, `ThreadMeta` (keep pure data fields & serde helpers `deserialize_present_baseline`, `default_true`), `MetaPolicy`.
   - `impl ThreadStore`: `read_meta`, `read_meta_strict`, `read_meta_for_activation`, `update_meta`, `update_meta_with`, `list`, `project_key`, `find_lead`, `set_lead_title`, `rename`, `set_title_if_unchanged`, `set_permission_mode`, `set_sandbox_baseline`, `set_pin_seq`, `bump_content_epoch`, `set_last_item_id`, `set_tag`, `set_avatar`, `mark_read`, `mark_turn_completed`, `mark_input`, `set_model_ref`, `set_model`, `set_reasoning_effort`, `set_preserve_thinking`, `touch`.
3. `thread_store/policy.rs`:
   - Product/presentation policy layer explicitly separated from persistence: `LEAD_ROLE`, `TAG_IDS`, `is_valid_tag`, `AVATAR_MAX_BYTES`, `AVATAR_MAX_SCALARS`, `normalize_avatar`, `is_lead_meta`, `impl ThreadMeta { pub fn is_unread, pub fn sort_key }` (and any other display/sorting helpers on `ThreadMeta`), `title_from`, `first_user_text`, `rebuild_meta`, `assign_pin_seqs`.
4. `thread_store/turns.rs`:
   - `DEFAULT_BEFORE_PAGE_LIMIT`, `MAX_READ_ITEMS_LIMIT`, `TurnUsage`, `UsageTotals`, `TurnLine`, `PartialTurn`, `LoadedThread`, `ReadItemsQuery`, `ReadItemsPage`, `ReadItemLookup`, `trim_tail`.
   - `impl ThreadStore`: `append_turn`, `read_log`, `log_contains_item_id`, `partial_is_committed`, `uncommitted_partial`, `restore_for_driver`, `promote_partial_strict`, `read_partial_strict`, `load`, `load_for_activation`, `load_with_meta_policy`, `contains_item_id`, `read_item`, `log_exists`, `write_partial`, `clear_partial`, `promote_partial`, `read_partial`, `read_tail_with_partial`, `read_items_page`.
5. `thread_store/fork.rs`:
   - `copy_attachment_tree`, `rewrite_attachment_paths`, `impl ThreadStore { pub fn fork_thread }`.
6. `thread_store/lock.rs`:
   - `thread_lock_path`, `ThreadBusy`, `ThreadLockError`, `ThreadWriterLock`, `LockTable`, `process_locks`, `classify_flock_error`, `acquire_thread_lock`.
7. `thread_store/test_support.rs`:
   - `impl ThreadStore` containing `#[cfg(test)] pub fn set_last_read_at_for_test` and the 4 `#[cfg(any(test, feature = "test-support"))]` methods: `persisted_item_count_for_test`, `persisted_item_jsons_for_test`, `persisted_full_for_test`, `rename_thread_rows_for_test`.
8. `thread_store/tests.rs`:
   - Move the entire `#[cfg(test)] mod tests` body (original `thread_store.rs:2548-6758`) verbatim with `use super::*;` (and `use super::policy::rebuild_meta;` or `pub(super)` as needed for private helpers tested directly).

Then delete `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs`.

- [ ] **Step 3: Verify zero `crate::server` references, test conservation, and crate tests**

Run:
```bash
! grep -rn "crate::server" yi-agent-rs/crates/yi-agent-app-server/src/thread_store/ yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs
test ! -e yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs
cd yi-agent-rs && cargo test --all-features -p yi-agent-app-server
```
Then verify zero lost tests:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-app-server -- --list | awk '/: test$/{print $1}' | sed 's/:$//' | sed 's/.*:://' | sort > /tmp/app_server_tests_after.txt && diff -u /tmp/app_server_tests_before.txt /tmp/app_server_tests_after.txt
```
Expected: `grep` finds 0 matches; `thread_store.rs` does not exist; all `yi-agent-app-server` tests pass; `diff -u` prints nothing (exit 0).

- [ ] **Step 4: Verify `yi-agent` downstream tests (including `e2e_resume` using `test-support`)**

Run:
```bash
cd yi-agent-rs && cargo check --all-targets --all-features -p yi-agent && cargo test --all-features -p yi-agent --test e2e_resume
```
Expected: Exit 0 with all `e2e_resume` tests passing.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/thread_store yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs
git commit -m "refactor(app-server): split thread_store.rs into domain submodules"
```

---

### Task 5: Sync Project Management Docs & Run Full `just ci` Gate

**Files:**
- Modify: `docs/project-management/yi-agent-store.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Final file layout and verified counts from Tasks 1–4.
- Produces: Synchronized project-management module docs and index counts; full `cargo fmt --all` and `just ci` green pass.

- [ ] **Step 1: Update `docs/project-management/yi-agent-store.md`**

1. Replace the stale `## 模块说明` and `## 范围边界` sections (lines 18–32) to accurately describe `yi-agent-store` as the daemon/subagent runtime state store (`runtime.db`, schema v21), `RuntimeCoordinator`, and local Unix socket IPC, explicitly noting that conversation/thread persistence lives in `yi-agent-app-server::thread_store`.
2. Change line 46 `- [ ] Session 持久化与恢复 — ...` to `- [-] Session 持久化与恢复 — 已明确划归正交域 yi-agent-app-server::thread_store（threads.db），本 crate 专注 daemon/subagent 运行时状态（runtime.db）`.
3. Add a completed feature entry:
   `- [x] 持久化边界对齐与 runtime.rs 拆解 — src/runtime.rs 拆为 src/runtime/{mod,session,fork,spawn,worker,control,maintenance,shutdown,tests}.rs（89 方法全覆盖、pub use 零破坏）；src/lib.rs 修正定位；移除 yi-agent-web 对 yi-agent-store 死依赖；execute_test_scalar* 收窄为 #[cfg(test)] pub(crate) fn。判据：test ! -e yi-agent-rs/crates/yi-agent-store/src/runtime.rs && cargo test --all-features -p yi-agent-store`

- [ ] **Step 2: Update `docs/project-management/yi-agent-app-server.md` and `docs/project-management/README.md`**

1. Add a completed feature entry in `docs/project-management/yi-agent-app-server.md`:
   `- [x] thread_store.rs 按子域拆解与 crate::server 逆向依赖清零 — item_id 迁至 src/protocol.rs（server/thread_index.rs 保留 pub(crate) use）；src/thread_store.rs 拆为 src/thread_store/{mod,meta,policy,turns,fork,lock,test_support,tests}.rs，显式分离产品策略层 policy.rs。判据：! grep -rn "crate::server" yi-agent-rs/crates/yi-agent-app-server/src/thread_store/ yi-agent-rs/crates/yi-agent-app-server/src/thread_db.rs && cargo test --all-features -p yi-agent-app-server`
2. Recount top-level checklist entries for `yi-agent-store` and `yi-agent-app-server` using the exact formula documented in `docs/project-management/README.md:40`:
   ```bash
   for f in docs/project-management/yi-agent-store.md docs/project-management/yi-agent-app-server.md; do
     echo "$f: $(grep -cE '^- \[x\]' "$f") / $(grep -cE '^- \[( |x|-)\]' "$f")"
   done
   ```
   Update both rows in `docs/project-management/README.md` with the exact numbers and append links to the spec and plan.

- [ ] **Step 3: Format and run full `just ci`**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 CI gates pass (exit 0).

- [ ] **Step 4: Commit**

```bash
git add docs/project-management/yi-agent-store.md docs/project-management/yi-agent-app-server.md docs/project-management/README.md
git commit -m "docs: sync persistence boundary and module split progress"
```
