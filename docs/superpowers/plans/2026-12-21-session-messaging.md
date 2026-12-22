# Session Messaging Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable ordinary sessions across different projects in `yi-agent-app-server` to discover each other (`list_sessions`) and exchange asynchronous messages (`send_to_session`), gated behind an experimental `session_messaging` feature flag with bidirectional anti-loop protection.

**Architecture:** Register an independent experimental flag `session_messaging` (`default: false`, dev-only) in `yi-agent-flags`, add a standalone `peer_messaging` module in `yi-agent-app-server` (`PeerMessagingGate`, `PeerInbox`, `PeerExchangeGuard`, `ListSessionsTool`, `SendToSessionTool`), wire a non-blocking `select!` branch in the app-server main loop that reuses `ServeLauncher::deliver_prompt_to_thread(..., is_lead_target = false)`, and add tool card summaries in `desktop`.

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, `tokio`, `serde_json`, `async-trait`), TypeScript/React (`desktop` tool summary + i18n).

## Global Constraints

- Experimental flag name is `session_messaging` (`default: false`, `owner: "yichen"`, `expires_on: "2027-06-30"`), dev-only via `yi-agent-flags` build-kind hard gate.
- Only ordinary sessions (neither `lead` nor `is_driver_worktree`) can register or receive `list_sessions` / `send_to_session`.
- Discovery is cross-project via `WorkspaceIndex::picker_list()` and returns metadata only (no message history reading tool).
- Messaging is strictly asynchronous (wait up to 15s for main-loop enqueue/delivery receipt only; never block waiting for target reply).
- Reuse `ServeLauncher::deliver_prompt_to_thread(..., is_lead_target = false)` so hot-running targets get mid-turn interjection + fallback-to-new-turn, hot-idle targets wake immediately with frames, and cold targets restore history before running.
- Bidirectional exchange guard caps consecutive automatic exchanges per unordered session pair at `6` (`PEER_MAX_AUTO_EXCHANGES`), resets all pairs involving a thread when the user starts a turn in that thread or when that thread is deleted.
- Subagent daemon isolation invariant (`two_conversation_roots_do_not_share_children_or_reach_across`) must remain untouched.
- Never commit directly to `main`; work in a dedicated git worktree and run `cargo fmt --all` + `just ci` before finishing.

---

## File Structure

- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` — register `SESSION_MESSAGING_FLAG` (`session_messaging`) + unit test.
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/peer_gate.rs` — `PeerMessagingGate` live closure (`from_process_environment`, `constant`, `is_session_messaging_enabled`).
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs` — `PeerInbox`, `PeerMessageRequest`, `PeerExchangeGuard`, `ListSessionsTool`, `SendToSessionTool`, message formatting helper, unit tests.
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs` — main-loop handler `handle_peer_message` (cross-project lookup, target validation, guard check, `deliver_prompt_to_thread` dispatch, increment on success).
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` — export `peer_gate` and `peer_messaging`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs` — declare `pub(crate) mod peer_actions;`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs` — register `list_sessions` and `send_to_session` for ordinary sessions when `peer_gate` is enabled.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`, `src/server/transport/mod.rs`, `src/server/transport/scoped.rs`, `src/server/turn/start.rs`, `src/server/driver/launcher.rs`, `src/server/driver/lead_actions.rs`, `src/server/driver/tick.rs`, `src/server/driver/single_project.rs`, `src/server/driver_resume.rs`, `src/server/thread_index.rs`, `src/rpc/mod.rs`, `src/rpc/turn.rs`, `src/rpc/thread/lifecycle/mod.rs`, `src/rpc/thread/lifecycle/resume.rs`, `src/rpc/thread/lifecycle/delete.rs`, `src/ws.rs` — thread `peer_inbox`, `peer_gate`, `peer_exchange_guard` cleanly through server wiring, user-turn reset, and delete cleanup.
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs` (and wire in `src/server/tests/mod.rs`) — end-to-end integration tests for cross-project discovery, 3-state delivery, target rejection, live flag flip, and guard reset.
- Modify: `desktop/src/lib/toolSummary.ts`, `desktop/src/lib/toolSummary.test.ts`, `desktop/src/lib/i18n/messages/zh/common.ts`, `desktop/src/lib/i18n/messages/en/common.ts` — one-line collapsed tool summaries for `list_sessions` and `send_to_session`.
- Modify: `docs/project-management/yi-agent-app-server.md`, `docs/project-management/README.md` — record completed feature.

---

### Task 1: Register `session_messaging` Experimental Flag & Live Gate

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/peer_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`

**Interfaces:**
- Produces (`yi_agent_flags::registry`): `pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";`
- Produces (`yi_agent_app_server::peer_gate`):
  - `pub const SESSION_MESSAGING_FLAG: &str = yi_agent_flags::registry::SESSION_MESSAGING_FLAG;`
  - `pub type PeerMessagingGate = Arc<dyn Fn() -> bool + Send + Sync>;`
  - `pub fn from_process_environment() -> PeerMessagingGate`
  - `pub fn constant(enabled: bool) -> PeerMessagingGate`
  - `pub fn is_session_messaging_enabled(gate: Option<&PeerMessagingGate>) -> bool`

- [ ] **Step 1: Write failing test in `yi-agent-flags/src/registry.rs`**

Add a unit test under `#[cfg(test)] mod tests`:

```rust
    #[test]
    fn the_session_messaging_flag_is_registered() {
        let def = find("session_messaging").expect("session_messaging must be in the registry");
        assert!(!def.default, "session_messaging must default to off");
        assert!(!def.summary.is_empty());
        assert!(!def.owner.is_empty());
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-flags -E 'test(the_session_messaging_flag_is_registered)'`
Expected: FAIL with `session_messaging must be in the registry`.

- [ ] **Step 3: Register `SESSION_MESSAGING_FLAG` in `yi-agent-flags/src/registry.rs`**

Add constant and `REGISTRY` entry:

```rust
/// 普通会话跨项目异步互聊的总开关。dev-only，默认关闭。
pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";
```

In `REGISTRY`:

```rust
    FlagDef {
        name: SESSION_MESSAGING_FLAG,
        summary: "会话互聊：允许不同项目的普通会话互相发现并异步发送消息",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

- [ ] **Step 4: Run `yi-agent-flags` tests**

Run (in `yi-agent-rs/`): `just test-crate yi-agent-flags`
Expected: PASS (including `no_flag_is_past_its_expiry_date` and `the_session_messaging_flag_is_registered`).

- [ ] **Step 5: Create `yi-agent-app-server/src/peer_gate.rs` and export in `lib.rs`**

Write `peer_gate.rs` mirroring `lead_gate.rs`:

```rust
//! 普通会话跨项目互聊（`session_messaging`）的实时开关判定。

use std::path::Path;
use std::sync::Arc;

pub const SESSION_MESSAGING_FLAG: &str = yi_agent_flags::registry::SESSION_MESSAGING_FLAG;

pub type PeerMessagingGate = Arc<dyn Fn() -> bool + Send + Sync>;

pub fn resolve_from_store(flags_path: &Path, build_kind: &str) -> bool {
    matches!(
        yi_agent_flags::store::status_at(flags_path, SESSION_MESSAGING_FLAG, build_kind, None),
        (true, _)
    )
}

pub fn from_process_environment() -> PeerMessagingGate {
    Arc::new(|| yi_agent_flags::is_enabled(SESSION_MESSAGING_FLAG))
}

pub fn constant(enabled: bool) -> PeerMessagingGate {
    Arc::new(move || enabled)
}

pub fn is_session_messaging_enabled(gate: Option<&PeerMessagingGate>) -> bool {
    gate.is_some_and(|f| f())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn gate_closure_reflects_live_flips() {
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let gate: PeerMessagingGate = Arc::new(move || flag_clone.load(Ordering::Relaxed));
        assert!(!is_session_messaging_enabled(Some(&gate)));
        flag.store(true, Ordering::Relaxed);
        assert!(is_session_messaging_enabled(Some(&gate)));
        flag.store(false, Ordering::Relaxed);
        assert!(!is_session_messaging_enabled(Some(&gate)));
    }

    #[test]
    fn missing_gate_fails_closed() {
        assert!(!is_session_messaging_enabled(None));
        assert!(is_session_messaging_enabled(Some(&constant(true))));
        assert!(!is_session_messaging_enabled(Some(&constant(false))));
    }

    #[test]
    fn release_build_forces_flag_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flags_path = dir.path().join("flags.json");
        std::fs::write(&flags_path, r#"{"session_messaging": true}"#).expect("write flags");
        assert!(resolve_from_store(&flags_path, "dev"));
        assert!(!resolve_from_store(&flags_path, "release"));
    }
}
```

Add `pub mod peer_gate;` in `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`.

- [ ] **Step 6: Run `peer_gate` unit tests**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_gate)'`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/peer_gate.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(flags): register session_messaging flag and live gate"
```

---

### Task 2: Implement `PeerInbox`, `PeerExchangeGuard`, `ListSessionsTool`, and `SendToSessionTool`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`

**Interfaces:**
- Consumes: `crate::peer_gate::{PeerMessagingGate, is_session_messaging_enabled}`, `crate::workspace_index::WorkspaceIndex`, `crate::thread_store::{ThreadStore, is_lead_meta}`, `crate::driver_worktree::is_driver_worktree`, `crate::live_sessions::LiveSessions`.
- Produces (`crate::peer_messaging`):
  - `pub const PEER_ACTION_TIMEOUT: Duration = Duration::from_secs(15);`
  - `pub const PEER_MAX_AUTO_EXCHANGES: u32 = 6;`
  - `pub struct PeerMessageRequest { pub from_thread_id: String, pub from_cwd: PathBuf, pub to_thread_id: String, pub message: String, pub reply: oneshot::Sender<Result<String, String>> }`
  - `pub struct PeerInbox` with `new()`, `take_receiver()`, `send_and_wait(...)`, `send_and_wait_with_timeout(...)`
  - `pub struct PeerExchangeGuard` with `default()`, `check(a, b, limit) -> Result<(), String>`, `increment(a, b)`, `reset_thread(thread_id)`
  - `pub fn format_peer_message(from_thread_id: &str, from_title: Option<&str>, from_cwd: &Path, message: &str) -> String`
  - `pub struct ListSessionsTool` (tool name `"list_sessions"`)
  - `pub struct SendToSessionTool` (tool name `"send_to_session"`)

- [ ] **Step 1: Create `peer_messaging.rs` with types, tools, and unit tests**

Implement:
1. `PeerMessageRequest` & `PeerInbox` (bounded `mpsc::channel(64)` + `try_send` + `oneshot` timeout `PEER_ACTION_TIMEOUT`).
2. `PeerExchangeGuard`:
   - Key normalized as `(min(a, b), max(a, b))` so `A -> B` and `B -> A` share one counter.
   - `check(from, to, limit)` returns `Err(format!("已达到与会话 {to} 的连续自动交互上限（{limit} 次），为防止循环已暂停自动投递，请等待用户介入。"))` when count >= limit.
   - `increment(from, to)` uses `saturating_add(1)`.
   - `reset_thread(thread_id)` calls `self.counts.retain(|(a, b), _| a != thread_id && b != thread_id)`.
3. `format_peer_message(from_thread_id, from_title, from_cwd, message)`:
   - Extracts `project = from_cwd.file_name().and_then(|s| s.to_str()).unwrap_or("")`.
   - Formats `[来自会话 <id> | <title> @ <project>] <message>` (omitting ` | <title>` if title is empty/None, and omitting ` @ <project>` if project is empty).
4. `ListSessionsTool`:
   - Holds `self_thread_id: String`, `workspaces: Arc<WorkspaceIndex>`, `live_sessions: Option<Arc<LiveSessions>>`, `peer_gate: PeerMessagingGate`.
   - Checks `is_session_messaging_enabled(Some(&self.peer_gate))` at call time; if false returns `ToolResult::error("会话互聊实验功能未开启。")`.
   - Parses optional `project: String` and `limit: usize` (default 30, clamped to `1..=100`).
   - Iterates `self.workspaces.picker_list()`, reads `ThreadStore::new(Path::new(&dir)).list_meta()`, skips `meta.id == self.self_thread_id`, `is_lead_meta(&meta)`, and `is_driver_worktree(Path::new(&meta.cwd))`.
   - Deduplicates by `meta.id`, applies case-insensitive substring match on `meta.cwd` or dir name when `project` is given.
   - Sorts by `updated_at` descending, truncates to `limit`.
   - Queries `live_sessions` (if present; add a small read-only helper `LiveSessions::status_of(&self, thread_id: &str) -> &'static str` or `"cold"`/`"idle"`/`"running"` if not already exposed) to populate `"status"`.
   - Returns JSON `{ "sessions": [...] }`.
5. `SendToSessionTool`:
   - Holds `inbox: PeerInbox`, `from_thread_id: String`, `from_cwd: PathBuf`, `peer_gate: PeerMessagingGate`.
   - Checks `is_session_messaging_enabled(Some(&self.peer_gate))` first.
   - Validates `thread_id` (non-empty) and `message` (non-empty after trim), rejects `thread_id == self.from_thread_id`.
   - Calls `self.inbox.send_and_wait(...)` and maps `Ok(msg)` -> `ToolResult::ok(msg)`, `Err(err)` -> `ToolResult::error(err)`.
6. Unit tests inside `peer_messaging.rs`:
   - `peer_exchange_guard_counts_bidirectionally_and_resets_per_thread`
   - `peer_inbox_round_trip_and_full_and_closed_errors`
   - `format_peer_message_handles_title_and_project`
   - `list_sessions_filters_self_lead_and_kanban_across_projects`
   - `tools_reject_when_gate_flipped_off_at_runtime`

Add `pub mod peer_messaging;` in `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`.

- [ ] **Step 2: Run `peer_messaging` unit tests**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_messaging)'`
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(app-server): add peer messaging inbox, guard, and model tools"
```

---

### Task 3: Wire `PeerInbox`, `PeerMessagingGate`, and `handle_peer_message` into `app-server`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/turn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs` (add `peer_inbox` / `peer_gate` to test harness, default `constant(false)`)

**Interfaces:**
- Consumes: Task 1 (`PeerMessagingGate`), Task 2 (`PeerInbox`, `PeerMessageRequest`, `PeerExchangeGuard`, `ListSessionsTool`, `SendToSessionTool`, `format_peer_message`, `PEER_MAX_AUTO_EXCHANGES`), existing `ServeLauncher::deliver_prompt_to_thread`.
- Produces: Main-loop `peer_rx` branch handling cross-project delivery, `assembly.rs` tool registration, user-turn & delete guard reset hooks.

- [ ] **Step 1: Create `src/server/driver/peer_actions.rs`**

Implement `PeerActionCtx<'a>` and `handle_peer_message(&mut self, req: PeerMessageRequest) -> Result<String, String>`:
1. Check `is_session_messaging_enabled(Some(self.peer_gate))`.
2. Reject empty `req.message.trim()` and `req.from_thread_id == req.to_thread_id`.
3. Resolve target `(target_cwd, is_lead)`:
   - First check `self.threads.get(&req.to_thread_id)`: get `session.cwd` and check `session.store.read_meta(&req.to_thread_id)` for `is_lead_meta`.
   - Else iterate `self.workspaces.picker_list()`, call `ThreadStore::new(Path::new(&dir)).read_meta(&req.to_thread_id)` until found.
   - If not found, return `Err(format!("未找到目标会话 {}。", req.to_thread_id))`.
4. Reject if `is_driver_worktree(&target_cwd)` or `is_lead`.
5. Call `self.peer_exchange_guard.check(&req.from_thread_id, &req.to_thread_id, PEER_MAX_AUTO_EXCHANGES)?`.
6. Resolve sender title via `ThreadStore::new(&req.from_cwd).read_meta(&req.from_thread_id)` and format text with `format_peer_message`.
7. Construct `ServeLauncher` and call `launcher.deliver_prompt_to_thread(self.build_agent, &target_cwd, &req.to_thread_id, false, formatted_text).await`.
8. On `Ok(_)`, call `self.peer_exchange_guard.increment(&req.from_thread_id, &req.to_thread_id)` and return `Ok(format!("消息已异步投递至会话 {}。", req.to_thread_id))`.

Declare `pub(crate) mod peer_actions;` in `src/server/driver/mod.rs`.

- [ ] **Step 2: Register tools in `src/server/assembly.rs`**

Pass `peer_inbox: crate::peer_messaging::PeerInbox`, `peer_gate: Option<&crate::peer_gate::PeerMessagingGate>`, and `live_sessions: Option<Arc<crate::live_sessions::LiveSessions>>` into `build_runtime_tooling`.

Right after the `ask_lead` registration block:

```rust
    let peer_enabled = crate::peer_gate::is_session_messaging_enabled(peer_gate);
    if peer_enabled && !is_lead && !crate::driver_worktree::is_driver_worktree(session_cwd) {
        let live_gate = peer_gate
            .cloned()
            .unwrap_or_else(|| crate::peer_gate::constant(false));
        registry.register(Arc::new(crate::peer_messaging::ListSessionsTool::new(
            thread_id.to_string(),
            Arc::clone(workspaces),
            live_sessions.clone(),
            Arc::clone(&live_gate),
        )));
        registry.register(Arc::new(crate::peer_messaging::SendToSessionTool::new(
            peer_inbox,
            thread_id.to_string(),
            session_cwd.to_path_buf(),
            live_gate,
        )));
    }
```

- [ ] **Step 3: Thread `peer_inbox`, `peer_gate`, `peer_exchange_guard` through server/RPC/driver**

1. Add `peer_inbox: PeerInbox` and `peer_gate: PeerMessagingGate` to `RuntimeAttachments` (`server.rs`), defaulting to `PeerInbox::new()` and `peer_gate::from_process_environment()` in production constructors, and `peer_gate::constant(false)` in test constructors that don't opt in.
2. In `server/transport/mod.rs`:
   - `let mut peer_rx = peer_inbox.take_receiver();`
   - `let mut peer_exchange_guard = crate::peer_messaging::PeerExchangeGuard::default();`
   - Add `Some(req) = async { match peer_rx.as_mut() { Some(rx) => rx.recv().await, None => std::future::pending().await } }` branch calling `PeerActionCtx::handle_peer_message` and sending result through `req.reply`.
3. In `rpc/turn.rs` (where `reset_for_user_turn` is called): also call `state.peer_exchange_guard.reset_thread(&params.thread_id)`.
4. In `rpc/thread/lifecycle/delete.rs` and `server/driver/lead_actions.rs::delete_thread`: also call `peer_exchange_guard.reset_thread(&thread_id)`.
5. Pass `peer_inbox` and `peer_gate` through `start_thread_core`, `ServeLauncher`, `LeadActionCtx`, `driver_resume`, `tick`, `single_project`, `ws`, and test helpers.

- [ ] **Step 4: Compile check & existing test regression**

Run (in `yi-agent-rs/`): `just check-fast && just test-crate yi-agent-app-server`
Expected: PASS with zero regressions.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): wire cross-project peer session messaging into main loop"
```

---

### Task 4: End-to-End Integration Tests for Cross-Project Peer Messaging

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs`

**Interfaces:**
- Consumes: Task 1–3 wiring + `TestHarness` in `server/tests/mod.rs`.

- [ ] **Step 1: Add integration tests in `src/server/tests/peer_messaging.rs`**

Cover all 5 acceptance scenarios from the spec:
1. `peer_tools_registration_respects_flag_and_session_kind`:
   - Flag off -> ordinary session has neither `list_sessions` nor `send_to_session`.
   - Flag on -> ordinary session has both; lead session and kanban worktree session have neither.
2. `list_sessions_discovers_across_two_projects_and_filters`:
   - Two temp project dirs registered in `WorkspaceIndex`; verifies cross-project discovery, self/lead/kanban exclusion, `project` filter, and `limit`.
3. `send_to_session_delivers_across_projects_for_hot_idle_and_cold_targets`:
   - Hot-idle target in Project B wakes up, broadcasts `turn/started` + `thread/status/updated(Running)` + `item/started(userMessage)` containing `[来自会话 ...]`.
   - Cold target in Project B loads prior disk history and wakes up without losing earlier messages.
4. `send_to_session_interjects_hot_running_target_and_rejects_invalid_targets`:
   - Hot-running target receives mid-turn interjection (`turn/interjectionQueued`).
   - Self-send, missing thread, lead target, and kanban worktree target all return explicit errors without triggering turns.
5. `peer_exchange_guard_blocks_after_six_and_resets_on_user_turn`:
   - Alternating A->B and B->A succeeds 6 times, 7th fails with limit message.
   - User turn in either A or B resets the pair counter, allowing subsequent delivery.
   - Flipping `peer_gate` to `false` at runtime causes immediate rejection.

- [ ] **Step 2: Run the new integration tests**

Run (in `yi-agent-rs/`): `cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_messaging)'`
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/tests/
git commit -m "test(app-server): add cross-project peer session messaging integration tests"
```

---

### Task 5: Desktop Tool Summary, Project Docs Update, and Full CI Verification

**Files:**
- Modify: `desktop/src/lib/toolSummary.ts`
- Modify: `desktop/src/lib/toolSummary.test.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/common.ts`
- Modify: `desktop/src/lib/i18n/messages/en/common.ts`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: tool names `"list_sessions"` (optional `project` arg) and `"send_to_session"` (`thread_id`, `message` args).

- [ ] **Step 1: Add failing tests in `desktop/src/lib/toolSummary.test.ts`**

Add tests for `toolCallSummary("list_sessions", ...)` (with and without `project`) and `toolCallSummary("send_to_session", ...)` (with `message` and empty input).

- [ ] **Step 2: Run desktop test to verify failure**

Run: `cd desktop && npx vitest run src/lib/toolSummary.test.ts`
Expected: FAIL.

- [ ] **Step 3: Implement tool summaries & i18n keys**

In `desktop/src/lib/i18n/messages/zh/common.ts`:
```ts
  "common.tool.listSessions": "查看可对话会话",
  "common.tool.listSessionsInProject": "查看会话（{project}）",
  "common.tool.sendToSession": "向会话发消息",
  "common.tool.sendToSessionWithBody": "向会话发消息：{message}",
```

In `desktop/src/lib/i18n/messages/en/common.ts`:
```ts
  "common.tool.listSessions": "List sessions",
  "common.tool.listSessionsInProject": "List sessions ({project})",
  "common.tool.sendToSession": "Message session",
  "common.tool.sendToSessionWithBody": "Message session: {message}",
```

In `desktop/src/lib/toolSummary.ts`: handle `list_sessions` and `send_to_session`.

- [ ] **Step 4: Run desktop tests**

Run: `cd desktop && npx vitest run src/lib/toolSummary.test.ts`
Expected: PASS.

- [ ] **Step 5: Update project management docs and run full CI**

1. Update `docs/project-management/yi-agent-app-server.md` and `docs/project-management/README.md` counts with `[x]` entry referencing `peer_messaging.rs` and `session_messaging` flag.
2. Run formatting and full CI in `yi-agent-rs/`:
   ```bash
   cargo fmt --all
   just ci
   ```
3. Verify `two_conversation_roots_do_not_share_children_or_reach_across` passes.

- [ ] **Step 6: Commit**

```bash
git add desktop/ docs/project-management/
git commit -m "feat(desktop): add tool summaries for session messaging and update docs"
```
