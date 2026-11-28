# Simplify Guardian-Daemon Root Authority Protocol Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the two-phase `Prepare / Challenge / Install / Renew` + tombstone root-authority bridge protocol between guardian and daemon with a single idempotent `Install` (upsert) and direct `RevokeOwner / Drain` removal, eliminating `StaleAttempt` failures on same-client re-authorization.

**Architecture:** The change is scoped strictly to the private guardian<->daemon authority bridge across three workspace crates (`yi-agent-lifecycle`, `yi-agent-store`, `yi-agent-supervisors`) plus bridge mock helpers in `yi-agent-subagent` tests. SQLite schema, `RootAuthorization` wire format, `Recovery` control frames, and desktop/CLI callers remain untouched.

**Tech Stack:** Rust workspace (`yi-agent-rs/`), `cargo nextest`, `just ci`.

## Global Constraints

- All edits happen inside `.worktrees/simplify-root-authority` on branch `refactor/simplify-root-authority` (never modify `main` directly).
- Do NOT change SQLite schema or `foreground_root_state` table columns.
- Do NOT change `RootAuthorization`, `ForegroundFence`, or `BridgeFrame::Recovery` / `RecoveryAnswer`.
- Preserve nonce-matched stale-frame skipping (`round_trip_for_nonce`, max 16 skipped frames), blocking write timeout (`send_bridge_frame`), and one-way fire-and-forget semantics for `RevokeOwner` / `Drain`.
- Before final completion: run `cargo fmt --all`, `just ci`, and update `docs/project-management/subagent-runtime.md` (and `docs/project-management/README.md` if counts change).

---

### Task 1: Simplify Bridge Wire Types in `yi-agent-lifecycle`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/foreground.rs`
- Test: `yi-agent-rs/crates/yi-agent-lifecycle/tests/control_codec.rs`

**Interfaces:**
- Produces:
  - `AuthorityStamp { scope_key, generation, owner, root_id, binding_epoch, nonce, remaining_lease_ms, authority_scope, workspace: std::path::PathBuf }`
  - `AuthorityMessage::{ Install { stamp, authorization }, RevokeOwner { owner, generation }, Drain { generation } }`
  - `BridgeFrame::{ Authority(AuthorityMessage), Committed { nonce, root_id, binding_epoch }, Denied { nonce, root_id, code }, Recovery(Box<BridgeRecovery>), RecoveryAnswer(Box<BridgeRecoveryAnswer>) }`
  - Removes `BridgeFrame::Prepare`, `BridgeFrame::Challenge`, `BridgeFrame::Refused`, `AuthorityMessage::Renew`, `AuthorityRefusal`.

- [ ] **Step 1: Update `AuthorityStamp`, `AuthorityMessage`, and `BridgeFrame` in `yi-agent-lifecycle/src/foreground.rs`**
  - Replace `challenge_nonce` with `nonce`, remove `authority_seq`, add `workspace: std::path::PathBuf` on `AuthorityStamp`.
  - Remove `AuthorityMessage::Renew`, remove `authority_seq` from `RevokeOwner` and `Drain`.
  - Remove `BridgeFrame::Prepare`, `BridgeFrame::Challenge`, `BridgeFrame::Refused`, and `AuthorityRefusal`.
- [ ] **Step 2: Update `yi-agent-lifecycle/tests/control_codec.rs`**
  - Update codec round-trip tests to cover `AuthorityMessage::Install` (with `nonce` and `workspace`), `RevokeOwner`, `Drain`, `BridgeFrame::Committed`, and `BridgeFrame::Denied`.
- [ ] **Step 3: Run `yi-agent-lifecycle` tests**
  - Run: `cd .worktrees/simplify-root-authority/yi-agent-rs && cargo test -p yi-agent-lifecycle --all-features`
  - Expected: PASS.
- [ ] **Step 4: Commit Task 1**
  - `git add yi-agent-rs/crates/yi-agent-lifecycle && git commit -m "refactor(lifecycle): simplify authority bridge wire types"`

---

### Task 2: Simplify Daemon `AuthorityTable`, `ForegroundBridge`, and `RuntimeCoordinator` Helpers in `yi-agent-store`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/authority.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- Test: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Test: `yi-agent-rs/crates/yi-agent-store/tests/managed_attach_authority.rs`

**Interfaces:**
- Consumes: Task 1 wire types (`AuthorityStamp`, `AuthorityMessage`, `BridgeFrame`).
- Produces:
  - `AuthorityTable::apply(&mut self, message: &AuthorityMessage, now: Instant) -> Result<(), ForegroundError>` (idempotent upsert for same owner, `AuthorityDenied` for different live owner, `StaleAttempt` for mismatched generation, `ConfirmationExpired` for `remaining_lease_ms == 0`, direct removal on `RevokeOwner` / `Drain`).
  - `AuthorityTable::installed_identity(&self, root: &str) -> Option<(String, String, u64)>` (returns `(owner, scope_key, binding_epoch)`).
  - `AuthorityTable::workspace_for(&self, root: &str) -> Option<&Path>` (or keep `reservation_workspace_for` name delegating to `authorities` so external call sites stay minimal).
  - `ForegroundBridge::handle(&mut self, frame: BridgeFrame, repository: &mut RuntimeRepository, now: Instant) -> Option<BridgeFrame>` (handles `Install` directly in one step, preserves existing `foreground_root_state` on same-owner re-install, returns `None` for `RevokeOwner` / `Drain`).

- [ ] **Step 1: Simplify `AuthorityTable` in `yi-agent-store/src/ipc/authority.rs`**
  - Remove `Challenge`, `CHALLENGE_TTL`, `Tombstone`, `Reservation`, `challenges`, `tombstones`, `reservations`, `nonce_seq`, `bridge`, and their methods (`bridge_connected`, `bridge`, `issue_challenge`, `consume_challenge`, `record_tombstone`, `tombstone_seq`, `next_authority_seq`, `reserve`, `abandon_reservation`, `reservation_matches`, `reservation_owner`, `abandon_dead_bridge_reservations`).
  - In `InstalledAuthority`, remove `authority_seq`; keep `workspace: Option<PathBuf>` populated from `stamp.workspace` (when non-empty).
  - In `AuthorityTable::apply`:
    - `Install { stamp, authorization }`: check generation (`StaleAttempt`), check stamp/authorization field match (`AuthorityDenied`), check `remaining_lease_ms > 0` (`ConfirmationExpired`), check no live different owner (`AuthorityDenied`), then insert/overwrite `InstalledAuthority` with `expires_at = now + Duration::from_millis(stamp.remaining_lease_ms)`.
    - `RevokeOwner { owner, generation }`: check generation (`StaleDriver`), then `self.authorities.retain(|_, a| a.client_run_id != *owner)`.
    - `Drain { generation }`: check generation (`StaleDriver`), then `self.authorities.clear()`.
  - Rewrite unit tests in `authority.rs` to assert:
    - first install succeeds and authenticates capability;
    - same owner re-install updates capability and refreshes expiry;
    - different live owner is refused with `AuthorityDenied`;
    - expired authority allows a new owner to install;
    - mismatched generation is refused with `StaleAttempt`;
    - `remaining_lease_ms == 0` is refused with `ConfirmationExpired`;
    - `RevokeOwner` and `Drain` immediately clear admission.
- [ ] **Step 2: Simplify `ForegroundBridge` in `yi-agent-store/src/ipc/foreground.rs`**
  - Remove `PendingPrepare`, `pending`, `prepare(...)`, and `Prepare` / `Challenge` / `Renew` / `Refused` match arms.
  - On `AuthorityMessage::Install { stamp, authorization }`:
    - Apply to `self.authority`;
    - If `RecoveryOnly`: verify `repository.persisted_foreground_root(&root)` exists (else `RecoveryAuthorityMissing`);
    - If `Business`: if `repository.task_exists(&root)` and `repository.persisted_foreground_root(&root)` is `None`, write initial `PersistedForegroundRoot` (`Managed`, `binding_epoch`, `driver_epoch: 0`, `owner_client_id: Some(stamp.owner)`, `admission: Closed`); if already persisted, leave existing `driver_epoch` and `admission` intact;
    - Return `Committed { nonce, root_id, binding_epoch }` or `Denied { nonce, root_id, code }`.
  - On `RevokeOwner` / `Drain`: apply and log warn on error, always return `None`.
  - On `bridge_eof`: set `closed = true`, clear `authorities`. On `bridge_reconnected`: set `closed = false`.
  - Rewrite unit tests in `foreground.rs` to cover single-step `Install`, same-owner re-install preserving persisted row, `RecoveryOnly` validation, `RevokeOwner`/`Drain` returning `None`, and closed-bridge `Denied`.
- [ ] **Step 3: Update `runtime.rs` test helpers and integration tests**
  - In `runtime.rs`: update `install_foreground_authority_for_test`, `install_foreground_authority_for_test_with_capability`, `install_recovery_authority_for_test`, and `reserve_foreground_root_for_test` (have `reserve_foreground_root_for_test` issue a single `Install` so `runtime_ipc.rs` and `managed_attach_authority.rs` keep verifying project workspace binding without two-phase prepare).
- [ ] **Step 4: Run `yi-agent-store` tests**
  - Run: `cd .worktrees/simplify-root-authority/yi-agent-rs && cargo test -p yi-agent-store --all-features --lib`
  - Run: `cd .worktrees/simplify-root-authority/yi-agent-rs && cargo test -p yi-agent-store --all-features --test managed_attach_authority --test runtime_ipc --test runtime_coordinator`
  - Expected: PASS.
- [ ] **Step 5: Commit Task 2**
  - `git add yi-agent-rs/crates/yi-agent-store && git commit -m "refactor(store): replace two-phase authority bridge with idempotent install"`

---

### Task 3: Simplify Guardian `RootAuthorityTable`, `exchange`, and Test Fixtures in `yi-agent-supervisors` & `yi-agent-subagent`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/guardian.rs`
- Test: `yi-agent-rs/crates/yi-agent-supervisors/tests/foreground_root_lifecycle.rs`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`

**Interfaces:**
- Consumes: Task 1 wire types.
- Produces:
  - `RootAuthorityTable` holding only `granted: HashMap<String, GrantedRoot>` (same-owner `authorize` preserves `binding_epoch`, different live owner is refused; `revoke_owner` removes entries directly; `clear_for_daemon_reset` clears `granted`).
  - `Guardian::exchange` sending a single `BridgeFrame::Authority(AuthorityMessage::Install { stamp, authorization })` and reading one nonce-matched reply (`Committed` / `Denied` / `TimedOut`).

- [ ] **Step 1: Simplify `RootAuthorityTable` and `Guardian::exchange` in `yi-agent-supervisors/src/lifecycle/root_authority.rs`**
  - Remove `revoked`, `reserved`, `installed`, `ReservedRoot`, `last_authority_seq`, `is_installed`, `mark_installed`, `clear_installed`, `reservation`, `reservation_workspace`, `answer_challenge`, `handle_bridge_frame`, `ChallengeAnswer`, `refusal`, `BridgeOutcome::Refused`.
  - In `RootAuthorityTable::authorize`:
    - If `existing_owner` differs from `client_run_id`, return `Err(...)`.
    - If `self.granted.get(root_id)` exists and belongs to `client_run_id`, keep `binding_epoch = existing.binding_epoch` (do NOT increment); otherwise `binding_epoch = 1`.
  - In `RootAuthorityTable::revoke_owner`: remove all roots for `client_run_id` from `self.granted` and return `Vec<String>` of removed root IDs.
  - In `Guardian::withdraw_root_authority`: send `BridgeFrame::Authority(AuthorityMessage::RevokeOwner { owner, generation })` when `revoked` is non-empty.
  - In `Guardian::attach_bridge`: call `self.root_authority.clear_for_daemon_reset()`.
  - In `Guardian::exchange`: send a single `BridgeFrame::Authority(AuthorityMessage::Install { stamp, authorization })` (with `nonce`, `workspace: intent.workspace.clone()`, `binding_epoch`, `remaining_lease_ms`, `authority_scope: scope`), read via `round_trip_for_nonce(&sent, &nonce)`, match `Committed` / `Denied`.
  - In `response_nonce`: match `Committed`, `Denied`, `RecoveryAnswer` only.
  - Update unit tests in `root_authority.rs` including a regression test asserting that calling `authorize_root` + `exchange` twice for the same client keeps `binding_epoch == 1` and succeeds both times.
- [ ] **Step 2: Update `serve_authorize_root` in `yi-agent-supervisors/src/lifecycle/guardian.rs`**
  - Compute `root_id = derive_root_id(&guardian.scope.key, &intent.thread_key)` directly (no `reservation` lookup).
  - Track whether `root_id` was already granted to this owner before `authorize_root`; on `exchange` failure only call `forget` when it was a brand-new grant so a transient timeout does not wipe an existing live grant.
- [ ] **Step 3: Update mock daemon bridge peers in tests**
  - `yi-agent-supervisors/tests/foreground_root_lifecycle.rs`: remove `Prepare` arm in `answer_as_daemon`, answer `AuthorityMessage::Install` directly with `Committed { nonce: stamp.nonce.clone(), root_id: stamp.root_id.clone(), binding_epoch: stamp.binding_epoch }`.
  - `yi-agent-subagent/src/thread_root.rs`: same simplification in `answer_bridge`.
- [ ] **Step 4: Run `yi-agent-supervisors` and `yi-agent-subagent` tests**
  - Run: `cd .worktrees/simplify-root-authority/yi-agent-rs && cargo test -p yi-agent-supervisors --all-features && cargo test -p yi-agent-subagent --all-features`
  - Expected: PASS.
- [ ] **Step 5: Commit Task 3**
  - `git add yi-agent-rs/crates/yi-agent-supervisors yi-agent-rs/crates/yi-agent-subagent && git commit -m "refactor(supervisors): simplify guardian root authority exchange to single idempotent install"`

---

### Task 4: Verification, Docs Sync, and Full CI Gate

**Files:**
- Modify: `docs/project-management/subagent-runtime.md`

- [ ] **Step 1: Run `cargo fmt --all` and affected tests**
  - Run: `cd .worktrees/simplify-root-authority/yi-agent-rs && cargo fmt --all && just test-crate yi-agent`
- [ ] **Step 2: Run full `just ci` in worktree**
  - Run: `cd .worktrees/simplify-root-authority/yi-agent-rs && just ci`
  - Expected: all 23 gates pass with exit 0.
- [ ] **Step 3: Update `docs/project-management/subagent-runtime.md`**
  - Document the simplified root authority bridge protocol with code locations and verified test evidence.
- [ ] **Step 4: Commit docs and verify clean worktree**
  - `git add docs/project-management/subagent-runtime.md && git commit -m "docs(project-management): record simplified root authority protocol"`
