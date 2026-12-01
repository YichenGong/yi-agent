# Lead Agent Reshape Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Shrink Lead Agent into a lightweight, non-blocking, read-only-observer project coordinator whose vision covers project threads and kanban card sessions, with live flag gating and per-project sidebar placement.

**Architecture:** Remove the 30s background tick (`lead_loop`), reverse write control (`lead_control`), and blocking reply channels (`LeadReplies` / `pending_lead_replies`) so `app-server` carries only a single one-way `LeadInbox` delivered via non-blocking `try_send` and a live `LeadGate` closure. Extend `lead_index` with `Arc<WorkspaceIndex>` to discover kanban card sessions via `driver_project`, inject a concise lead system prompt and sandbox baseline on creation/resume, and move the desktop sidebar lead row into each project group's first slot while removing client backfill and duplicated worktree predicates.

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-flags`, `yi-agent-runtime`), TypeScript / React / Vitest (`desktop`).

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-02-lead-agent-reshape-design.md`.
- Keep `lead_agent` behind the dev-only feature flag (`default: false`, release build hard-closed); do not graduate it in this plan.
- Do not modify daemon isolation invariants (`two_conversation_roots_do_not_share_children_or_reach_across` and `ending_one_conversation_reclaims_only_its_own_root`).
- Do not touch TUI UI, do not add `created_by`, and do not add `memory.md` auto-compaction.
- Every Rust commit must pass `cargo fmt --all -- --check`; final verification must pass `cd yi-agent-rs && just ci` and `cd desktop && npm test && npm run build`.
- Update `docs/project-management/yi-agent-app-server.md`, `docs/project-management/desktop.md`, and `docs/project-management/README.md` in the final task.

---

### Task 1: Live `LeadGate` Closure and Updated Flag Summary

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs:26-34`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs` (`RuntimeAttachments.lead_agent_enabled` -> `lead_gate`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/groups/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`

**Interfaces:**
- Produces:
  - `pub type LeadGate = Arc<dyn Fn() -> bool + Send + Sync>;` in `crate::lead_gate`
  - `pub fn from_process_environment() -> LeadGate`
  - `pub fn constant(enabled: bool) -> LeadGate`
  - `pub fn is_lead_agent_enabled(gate: Option<&LeadGate>) -> bool`
- Consumed by: `RuntimeAttachments.lead_gate`, `AppState.lead_gate`, `ServeLauncher.lead_gate`, `build_runtime_tooling`, `thread/lead`, `thread/listAll`.

- [ ] **Step 1: Write failing unit tests for live `LeadGate` toggling**

Add to `yi-agent-rs/crates/yi-agent-app-server/src/lead_gate.rs` tests:
```rust
#[test]
fn gate_closure_reflects_live_flips() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let flag = Arc::new(AtomicBool::new(false));
    let flag_clone = Arc::clone(&flag);
    let gate: LeadGate = Arc::new(move || flag_clone.load(Ordering::Relaxed));
    assert!(!is_lead_agent_enabled(Some(&gate)));
    flag.store(true, Ordering::Relaxed);
    assert!(is_lead_agent_enabled(Some(&gate)));
    flag.store(false, Ordering::Relaxed);
    assert!(!is_lead_agent_enabled(Some(&gate)));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lead_gate::tests`
Expected: FAIL (`LeadGate` type not found).

- [ ] **Step 3: Implement `LeadGate` closure and update flag summary**

1. In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, update `LEAD_AGENT_FLAG` entry summary to:
   `"组长（lead agent）：项目级常驻协调会话，可只读查看本项目会话与看板卡片、接收留言并记录决策"`
2. In `yi-agent-rs/crates/yi-agent-app-server/src/lead_gate.rs`, mirror `side_gate.rs`:
   ```rust
   pub type LeadGate = Arc<dyn Fn() -> bool + Send + Sync>;

   pub fn from_process_environment() -> LeadGate {
       Arc::new(|| yi_agent_flags::is_enabled(LEAD_AGENT_FLAG))
   }

   pub fn constant(enabled: bool) -> LeadGate {
       Arc::new(move || enabled)
   }

   pub fn is_lead_agent_enabled(gate: Option<&LeadGate>) -> bool {
       gate.is_some_and(|f| f())
   }
   ```
3. Replace `lead_agent_enabled: bool` with `lead_gate: crate::lead_gate::LeadGate` across `RuntimeAttachments`, `AppState`, `ServeLauncher`, `build_runtime_tooling`, `thread/lead`, `thread/listAll` (evaluate `let seed_lead = (state.lead_gate)();` per request), `ws.rs`, `scoped.rs`, and test harnesses (`lead_gate::constant(true/false)`).

- [ ] **Step 4: Run tests to verify `lead_gate` and `app-server` compile and pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags --lib && cargo test -p yi-agent-app-server --lib lead_gate`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-flags yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor(lead): switch lead_agent flag gate to live per-request closure"
```

---

### Task 2: Remove Background Tick (`lead_loop`), Write Control (`lead_control`), and Blocking Replies

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/lead_loop.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/lead_control.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` (remove `mod lead_loop; mod lead_control;`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` (remove `LeadReplies`, `ASK_LEAD_TIMEOUT`, `blocking`/`timeout_ms`, keep one-way `LeadEnvelope { project_key, from_thread_id, message }` + `LeadInbox` + `AskLeadTool`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead.rs` (delete `lead_tick_once`, `LeadTickDelivery`, `LeadGroup`, `snapshot_of`; keep `LeadTarget`, `project_root_of`, `resolve_lead_target`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs` (shrink `ServeLauncher` to remove `lead_replies`, `lead_target`, `lead_control`, `lead_control_replies`; delete `apply_lead_control`; make `deliver_to_lead` hot path use `try_send` instead of `send().await`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` (remove `lead_ticker` arm, `lead_control_rx` arm, `lead_digest_latch`, `pending_lead_replies`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/replay.rs` (remove `settle_pending_lead_replies`, `lead_reply_text`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` & `session.rs` (remove `TurnPrompt.lead_request_id` and extra channel params)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs` (remove `LeadInterruptTool`, `LeadRejectTool`, `.with_replies(...)`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs` (remove tests for deleted tick/control/blocking reply; add non-blocking full-queue delivery test)

**Interfaces:**
- Produces:
  - `pub struct LeadEnvelope { pub project_key: String, pub from_thread_id: String, pub message: String }`
  - `AskLeadTool::new(inbox: LeadInbox, project_key: String, from_thread_id: String)` with JSON schema `{ "message": string }`
  - `ServeLauncher` carrying only `lead_inbox: LeadInbox` and `lead_gate: LeadGate` for lead plumbing
  - Non-blocking `deliver_to_lead`: calls `session.prompt_tx.try_send(prompt)`; on `TrySendError::Full` logs to stderr and returns `Ok(())` without blocking `select!`.

- [ ] **Step 1: Write failing test for non-blocking `deliver_to_lead` when lead prompt queue is full**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`, add a test that fills a warm lead session's `prompt_tx` channel to capacity (8) without draining it, invokes `deliver_to_lead` inside `tokio::time::timeout(Duration::from_millis(200), ...)`, and asserts it returns promptly without timing out.

- [ ] **Step 2: Run test to verify current blocking implementation times out**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib deliver_to_lead_does_not_block_when_queue_is_full`
Expected: FAIL (timeout because `prompt_tx.send().await` blocks).

- [ ] **Step 3: Delete `lead_loop.rs` and `lead_control.rs`, simplify `lead.rs`, `launcher.rs`, `transport/mod.rs`, `assembly.rs`, `replay.rs`, `ws.rs`, `scoped.rs`**

1. Remove `lead_loop.rs` and `lead_control.rs` and their `mod` declarations in `lib.rs`.
2. In `lead.rs`:
   - Remove `LeadReplies`, `ASK_LEAD_TIMEOUT`, `LeadEnvelope.request_id`, `LeadEnvelope.blocking`.
   - Update `AskLeadTool` schema to accept only required `message: string` (non-empty) and description `"向本项目组长发送一条异步汇报或留言，投递后立即返回，不等待回复"`.
3. In `server/driver/launcher.rs`:
   - Remove `apply_lead_control` and the 4 dropped fields from `ServeLauncher`.
   - In `deliver_to_lead` warm path:
     ```rust
     match session.prompt_tx.try_send(TurnPrompt::text(text)) {
         Ok(()) => {}
         Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
             eprintln!(
                 "[app-server] lead prompt queue full for {}; dropping ask_lead message",
                 lead.thread_id
             );
         }
         Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
             eprintln!(
                 "[app-server] lead prompt channel closed for {}",
                 lead.thread_id
             );
         }
     }
     ```
4. In `server/transport/mod.rs`: delete `lead_ticker`, `lead_digest_latch`, `lead_control_rx`, `pending_lead_replies`, and simplify the `lead_rx` arm to call `deliver_to_lead` directly.
5. In `server/tests/lead.rs`: remove obsolete tests for `lead_loop`, `lead_control`, and blocking `ask_lead`; keep and update tests for one-way `ask_lead`, lazy lead creation, tool gating, and the new non-blocking full-queue test.

- [ ] **Step 4: Run `cargo check --all-targets` and lead tests**

Run: `cd yi-agent-rs && cargo check -p yi-agent-app-server --all-targets && cargo test -p yi-agent-app-server --lib lead`
Expected: PASS, zero dead-code warnings.

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add -A yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor(lead): remove background tick, write controls, and blocking replies; make delivery non-blocking"
```

---

### Task 3: Server-Side Unified Lazy Seeding, Sandbox Baseline Fix, and Lead System Prompt

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs` (constant `LEAD_SYSTEM_PROMPT` + `ensure_lead_meta_with_baseline` usage)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs:118-131` (seed lead whenever `!metas.iter().any(is_lead_meta)` and pass default sandbox baseline)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/groups/mod.rs` (`thread/lead` passes default sandbox baseline)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead.rs` (`resolve_lead_target` passes default sandbox baseline)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session_sandbox.rs` (when resuming a `role == "lead"` thread with `saved == None`, adopt configured default baseline instead of `LegacyReadOnlyFallback`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/runtime_binding.rs` (thread-local `SESSION_IS_LEAD` or equivalent scoped helper to append `LEAD_SYSTEM_PROMPT` to `thread_cfg.system_prompt` when `is_lead && lead_gate.is_enabled()`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` & `rpc/thread/lifecycle/resume.rs` (set lead prompt context around `build_agent`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`

**Interfaces:**
- Produces:
  - `pub const LEAD_SYSTEM_PROMPT: &str` in `crate::lead`
  - `pub(crate) fn with_session_is_lead<T>(is_lead: bool, f: impl FnOnce() -> T) -> T` in `server::runtime_binding`
- Consumes: `LeadGate` from Task 1.

- [ ] **Step 1: Write failing tests for the three behaviors**

Add three unit/integration tests in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/lead.rs`:
1. `list_all_seeds_lead_for_non_empty_project_when_flag_on`: create a project dir containing one normal thread (no lead), run `thread/listAll` with `lead_gate = constant(true)`, assert a lead meta is created with `sandbox_baseline.is_some()` and returned in the same response; repeat with `lead_gate = constant(false)` and assert no lead is created.
2. `lead_resume_without_saved_baseline_adopts_default_not_readonly`: create a legacy lead meta with `sandbox_baseline: None` and non-empty history, resolve activation baseline with a `WorkspaceWrite` default, assert resolved baseline is `WorkspaceWrite` (not `ReadOnly`).
3. `lead_session_receives_lead_system_prompt_only_when_enabled`: verify that `with_session_is_lead(true, ...)` appends `LEAD_SYSTEM_PROMPT` when building a lead agent, whereas normal sessions and `is_lead = false` do not contain it.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib "list_all_seeds_lead_for_non_empty_project_when_flag_on|lead_resume_without_saved_baseline_adopts_default_not_readonly|lead_session_receives_lead_system_prompt_only_when_enabled"`
Expected: FAIL.

- [ ] **Step 3: Implement unified lazy seeding, sandbox baseline persistence/fallback, and lead system prompt**

1. In `lead.rs`, define `LEAD_SYSTEM_PROMPT`:
   ```rust
   pub const LEAD_SYSTEM_PROMPT: &str = "\
   你是当前项目的常驻组长（Project Lead）。\n\
   职责：跨本项目的普通会话与看板卡片汇总进展、回答项目全局问题、沉淀长期决策与跨会话约定。\n\
   工具规范：\n\
   - 使用 lead_list_threads 与 lead_read_thread 按需只读查看本项目会话与看板卡片，不要臆测未读内容。\n\
   - 使用 lead_remember 记录不可再生的决策理由与长期约定，使用 lead_recall 按需检索；不要把可从会话现算的瞬时状态写入记忆。\n\
   - 你是只读观察者，不直接修改或打断其它会话；若需要用户介入某个会话，请在回复中明确指出会话标题与建议动作。";
   ```
2. In `list_all.rs`: change `scan_workspace_metas` condition from `seed_lead && metas.is_empty() && !is_driver_worktree(path)` to `seed_lead && !metas.iter().any(crate::lead::is_lead_meta) && !is_driver_worktree(path)`, and pass the server's default `SandboxBaseline` to `ensure_lead_meta_with_baseline`. Do the same in `rpc/thread/groups/mod.rs` (`thread/lead`) and `server/driver/lead.rs` (`resolve_lead_target`).
3. In `session_sandbox.rs`: add a `is_lead: bool` parameter (or dedicated helper `resolve_lead_activation_baseline`) so a legacy lead with `saved == None` adopts `configured_default` instead of `LegacyReadOnlyFallback`.
4. In `server/runtime_binding.rs`: add `SESSION_IS_LEAD` thread-local + `with_session_is_lead` (same pattern as `SESSION_PRESERVE_THINKING`). In `production_factory_with_binding`, if `current_session_is_lead()`, append `crate::lead::LEAD_SYSTEM_PROMPT` to `thread_cfg.system_prompt`. Wrap `build_agent` calls in `start.rs` and `resume.rs` with `with_session_is_lead(is_lead && (lead_gate)(), ...)`.
5. Document in `lead_memory.rs` and `lead_index.rs` module doc comments that these internal state tools are intentionally project-scoped and exempt from conversational read-only sandbox blocks.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lead`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server
git commit -m "feat(lead): unify server lazy seeding, preserve sandbox baseline, and inject lead prompt"
```

---

### Task 4: Extend Lead Read-Only Vision (`lead_index`) to Project Kanban Card Sessions

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs` (pass `Arc<WorkspaceIndex>` to `LeadListThreadsTool` and `LeadReadThreadTool`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` / `launcher.rs` (if `WorkspaceIndex` needs threading into `build_runtime_tooling`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/lead_index.rs` (unit tests)

**Interfaces:**
- Produces:
  - `ThreadSummary` gains `pub is_kanban_card: bool`
  - `list_summaries_with_workspaces(project_root: &Path, workspaces: &WorkspaceIndex, limit: usize) -> io::Result<(Vec<ThreadSummary>, usize)>`
  - `read_tail_with_workspaces(project_root: &Path, workspaces: &WorkspaceIndex, thread_id: &str, limit: usize) -> io::Result<Option<ThreadTail>>`
  - `LeadListThreadsTool::new(project_root: PathBuf, workspaces: Arc<WorkspaceIndex>)`
  - `LeadReadThreadTool::new(project_root: PathBuf, workspaces: Arc<WorkspaceIndex>)`

- [ ] **Step 1: Write failing unit tests for kanban card discovery and cross-project isolation**

Add to `lead_index.rs` `#[cfg(test)] mod tests`:
1. `list_summaries_includes_owned_kanban_cards_and_excludes_foreign_projects`:
   - Create `project_a`, `project_b`, `worktree_a` (with a thread whose `meta.driver_project = Some(project_a)`), and `worktree_b` (with a thread whose `meta.driver_project = Some(project_b)`).
   - Register all 4 dirs in a temp `WorkspaceIndex`.
   - Call `list_summaries_with_workspaces(&project_a, &workspaces, 50)`.
   - Assert returned summaries include `project_a`'s normal thread (`is_kanban_card == false`) and `worktree_a`'s card thread (`is_kanban_card == true`), exclude `project_a`'s own lead, exclude `project_b` and `worktree_b`.
   - Assert `render_summaries` includes `[看板卡]` on the card row and does NOT contain `"后台唤醒推送"`.
2. `read_tail_reads_owned_kanban_card_and_rejects_foreign_card`:
   - Using the same fixture, assert `read_tail_with_workspaces(&project_a, &workspaces, &card_a_id, 20)` returns `Some(tail)` with the card's messages.
   - Assert `read_tail_with_workspaces(&project_a, &workspaces, &card_b_id, 20)` returns `Ok(None)`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lead_index::tests`
Expected: FAIL (`list_summaries_with_workspaces` / `read_tail_with_workspaces` not defined).

- [ ] **Step 3: Implement workspace-backed kanban card discovery in `lead_index.rs` and wire into `assembly.rs`**

1. Add a helper `canonical_or_raw(path: &Path) -> PathBuf` (using `std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())`).
2. In `list_summaries_with_workspaces`:
   - Scan `ThreadStore::new(project_root).list()`, skipping `is_lead_meta(m)` and any meta whose `driver_project` points elsewhere.
   - Iterate `workspaces.list()`: for each existing dir (`dir_path.is_dir()`), skip if `canonical_or_raw(&dir_path) == canonical_root`; otherwise load `ThreadStore::new(&dir_path).list()` (skip on error with stderr log) and collect metas where `m.driver_project.as_deref().map(|p| canonical_or_raw(Path::new(p)) == canonical_root) == Some(true)` with `is_kanban_card = true` and `store_root = dir_path`.
   - Deduplicate by `thread_id`, sort descending by `updated_at`, record `total`, truncate to `limit`, and run `scan_transcript(&entry.store_root, &entry.meta.thread_id, 0)` for each kept entry.
3. In `read_tail_with_workspaces`:
   - First try `scan_transcript(project_root, thread_id, limit)?`.
   - If `None`, scan `workspaces.list()` for an existing dir whose `ThreadStore` has `meta.thread_id == thread_id` and `meta.driver_project` matching `canonical_root`; if found, run `scan_transcript(&dir_path, thread_id, limit)?` and render tail.
4. Update `render_summaries` header to:
   `"本目录（{}）共有 {total} 个会话（含归属本项目的看板卡片；来自磁盘快照，不含实时运行态）：\n"`
   and format card rows with ` [看板卡]` right after `thread_id`.
5. Update `LeadListThreadsTool` and `LeadReadThreadTool` constructors and `server/assembly.rs` to pass `Arc::clone(workspaces)`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib lead_index`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server
git commit -m "feat(lead): extend lead_index read-only vision to project kanban card sessions"
```

---

### Task 5: Desktop Sidebar Per-Project Lead Placement, Cleanup, Remote Slot Flags, and Tool Summary

**Files:**
- Delete: `desktop/src/lib/leadThread.ts`
- Delete: `desktop/src/lib/leadThread.test.ts`
- Modify: `desktop/src/components/ThreadSidebar.tsx` (remove top-level global lead block, `renderLeadRow`, `leadId` sentinel, reveal lead early-return; default `leadAgentEnabled = false`; sort each group's lead to index 0 when `leadAgentEnabled` is true and pass `isLead` to `renderThread`)
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts` (remove `ensureLeadBackfill`, read `flags/list` from active `client` instead of `globalReader` for `leadAgentEnabled`)
- Modify: `desktop/src/App.tsx` (remove `leadEnsured` ref and pass per-slot `leadAgentEnabled`)
- Modify: `desktop/src/components/SettingsFlagsTab.tsx` (show live-effect hint under `lead_agent` row)
- Modify: `desktop/src/lib/toolSummary.ts` (add `ask_lead` summary: `"向组长留言：" + message`)
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/App.test.tsx`
- Modify: `desktop/src/lib/toolSummary.test.ts`

**Interfaces:**
- Consumes: `ThreadSummary.role === "lead"` from `thread/listAll` (now seeded by server in Task 3), `flags/list` per active slot.
- Produces: `ThreadSidebar` renders each project group's lead at row 0 of that group when `leadAgentEnabled === true`, using `renderThread(..., { isLead: true })`.

- [ ] **Step 1: Write failing frontend tests**

1. In `desktop/src/components/ThreadSidebar.test.tsx`:
   - Add test `renders one lead row at top of each project group when leadAgentEnabled is true`: two project groups each containing a `role: "lead"` thread and normal threads; assert each group renders its own lead row first with `data-lead-row`, `LeadAvatar`, and no pin/delete buttons.
   - Add test `does not show empty search message when only a lead matches search`: search for `"组长"`, assert the lead row is visible and `"无匹配会话"` is NOT rendered.
   - Update default-prop test: omitting `leadAgentEnabled` defaults to `false` (lead renders as normal row).
2. In `desktop/src/lib/toolSummary.test.ts`:
   - Add test `summarizes ask_lead message`: `toolCallSummary("ask_lead", { message: "已完成接口重构" })` returns `"向组长留言：已完成接口重构"`.
3. In `desktop/src/hooks/useHandshakeRecovery.test.ts`:
   - Add test verifying `flags/list` for `leadAgentEnabled` queries the active slot's `client` (not hardcoded local `globalReader`) and no `thread/lead` backfill RPC is fired.

- [ ] **Step 2: Run Vitest to verify new tests fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/lib/toolSummary.test.ts src/hooks/useHandshakeRecovery.test.ts`
Expected: FAIL.

- [ ] **Step 3: Implement desktop changes**

1. Delete `desktop/src/lib/leadThread.ts` and `desktop/src/lib/leadThread.test.ts`.
2. In `desktop/src/components/ThreadSidebar.tsx`:
   - Change `leadAgentEnabled = true` default to `leadAgentEnabled = false`.
   - Remove `findLeadThread`, `leadId`, `leadVisible`, `renderLeadRow`, the top-level lead section above Pinned, and the reveal early-return for `leadId`.
   - Inside each group's thread list rendering: when `leadAgentEnabled` is true, identify the earliest-`created_at` thread with `role === "lead"` in that group, hoist it to index 0 of the group's rendered rows, and pass `isLead = true` into `renderThread`.
   - In `renderThread`: when `isLead` is true, add `data-lead-row`, render `<LeadAvatar />` in the leading slot, and omit pin/delete buttons.
3. In `desktop/src/hooks/useHandshakeRecovery.ts` and `desktop/src/App.tsx`:
   - Delete `ensureLeadBackfill` and `leadEnsured`.
   - Read `lead_agent` flag from the active slot `client.request("flags/list", {})` (keep `build/info` on `globalReader` for the local Experimental Settings tab). Fail closed to `false` on error / `-32601`.
4. In `desktop/src/components/SettingsFlagsTab.tsx`:
   - For `row.name === "lead_agent"`, render a subtle hint line:
     `"开启后新会话与列表刷新立即生效；已打开的会话切换一次即可刷新工具集。"`
5. In `desktop/src/lib/toolSummary.ts`:
   - Add branch:
     ```ts
     else if (name === "ask_lead") {
       const msg = pick(input, "message");
       raw = msg === null ? null : `向组长留言：${msg}`;
     }
     ```
6. Update obsolete backfill/global-lead assertions in `App.test.tsx`, `ThreadSidebar.test.tsx`, and `useHandshakeRecovery.test.ts`.

- [ ] **Step 4: Run full desktop test suite and build**

Run: `cd desktop && npm test && npm run build`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add -A desktop
git commit -m "refactor(desktop): place project lead at top of each project group and remove client backfill"
```

---

### Task 6: Project Management Docs Sync & Full CI Verification

**Files:**
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Final code locations from Tasks 1–5.
- Produces: Up-to-date feature status and counts in `docs/project-management/`.

- [ ] **Step 1: Update `docs/project-management/` module docs and index counts**

1. Update Lead Agent entries in `docs/project-management/yi-agent-app-server.md` to reflect:
   - Single-channel non-blocking one-way `ask_lead` (blocking reply, `lead_loop` tick, and `lead_control` write tools removed as intentional reshape per `2026-12-02-lead-agent-reshape-design.md`);
   - Live `LeadGate` closure, unified `listAll` lazy seeding with sandbox baseline, and `LEAD_SYSTEM_PROMPT`;
   - `lead_index` read-only vision extended to project kanban cards via `WorkspaceIndex` + `driver_project`.
2. Update Lead Agent entries in `docs/project-management/desktop.md` to reflect:
   - Per-project group-top lead row via `renderThread(..., { isLead })`;
   - Removal of `ensureLeadBackfill` and `lib/leadThread.ts`;
   - Per-slot `leadAgentEnabled` flag read, Settings hint, and `ask_lead` tool summary.
3. Recompute and update completed/total counts in `docs/project-management/README.md`.

- [ ] **Step 2: Run full verification gates**

Run:
```bash
cd yi-agent-rs && cargo fmt --all -- --check && just ci
cd ../desktop && npm test && npm run build
```
Expected: All 24 `just ci` checks PASS, desktop tests and production build PASS.

- [ ] **Step 3: Commit docs**

```bash
git add docs/project-management
git commit -m "docs: update project management status for lead agent reshape"
```
