# Guardian-Daemon Bridge 帧同步修复与会话创建解耦 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate permanent frame desynchronization on the guardian-daemon private authority bridge and decouple ordinary conversation creation/resume (`thread/start`, `thread/resume`, `driver_resume`) from managed subagent runtime attachment failures.

**Architecture:** Fix the bridge protocol in two places: (1) make `Renew` strictly request-response on both daemon and guardian while keeping `RevokeOwner`/`Drain` strictly fire-and-forget (daemon never replies), and (2) add nonce-correlated reading (`round_trip_for_nonce`) plus full bridge/authority reset on daemon exit/reattach. On the app-server side, remove the `require_managed` hard gate from `thread/start`, `thread/resume`, and `driver_resume` (preserving only the `!env.is_empty()` cold-assembly guard), and emit `Notification::DelegationStatusUpdated` with `ready: false, code: "unavailable"` whenever `tooling_error` is present so the existing desktop `DelegationWarningNotice` banner informs the user without blocking chat.

**Tech Stack:** Rust workspace (`yi-agent-store`, `yi-agent-supervisors`, `yi-agent-app-server`), `cargo test` / `cargo nextest` / `just ci`, TypeScript desktop client (existing `DelegationWarningNotice` + `threadStore` notification handler).

## Global Constraints

- Worktree only: perform all edits and commits inside `.worktrees/fix-bridge-desync-and-thread-decoupling` (branch `docs/bridge-desync-and-thread-decoupling` or renamed `fix/bridge-desync-and-thread-decoupling`); never edit on `main`.
- Zero wire/schema breaking changes: do not change SQLite schema or `Notification` / `BridgeFrame` wire shapes.
- Do not refactor HMAC or multi-stage handshake in this plan (out of scope per spec).
- Preserve `driver_resume.rs` strict refusal when `!env.is_empty() && activation.tooling_error.is_some()`.
- Run `cargo fmt --all` in `yi-agent-rs/` before every final commit and verify `just ci` passes before merging.
- Update `docs/project-management/subagent-runtime.md` and `docs/project-management/README.md` in the same branch once implementation completes.

---

### Task 1: Make Daemon Bridge Frame Replies Symmetric (`yi-agent-store`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs:263-278`
- Test: `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs` (unit tests at bottom of file)

**Interfaces:**
- Produces:
  - `ForegroundBridge::handle` on `BridgeFrame::Authority(AuthorityMessage::Renew { stamp })`:
    - returns `Some(BridgeFrame::Committed { nonce: stamp.challenge_nonce, root_id: stamp.root_id, binding_epoch: stamp.binding_epoch })` on `Ok(())`
    - returns `Some(BridgeFrame::Denied { nonce: stamp.challenge_nonce, root_id: stamp.root_id, code })` on `Err(error)`
  - `ForegroundBridge::handle` on `AuthorityMessage::RevokeOwner { .. }` and `AuthorityMessage::Drain { .. }`:
    - always returns `None` (logs `tracing::warn!` on `Err(error)`).

- [ ] **Step 1: Write failing unit tests in `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`**

Add two tests in the `#[cfg(test)] mod tests` block of `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`:

```rust
#[test]
fn renew_replies_with_committed_on_success_and_denied_with_nonce_on_failure() {
    let mut bridge = ForegroundBridge::new(
        "scope-a".to_string(),
        "gen-1".to_string(),
        test_secret(),
    );
    let mut repo = test_repository();
    let now = Instant::now();
    let root_id = Uuid::new_v4().to_string();

    // Renewing an uninstalled root must return Denied carrying the stamp's challenge_nonce.
    let bad_stamp = AuthorityStamp {
        scope_key: "scope-a".to_string(),
        generation: "gen-1".to_string(),
        owner: "client-1".to_string(),
        root_id: root_id.clone(),
        binding_epoch: 1,
        authority_seq: 1,
        challenge_nonce: "nonce-renew-fail".to_string(),
        remaining_lease_ms: 5_000,
        authority_scope: RootAuthorityScope::Business,
    };
    let answer = bridge.handle(
        &mut repo,
        BridgeFrame::Authority(AuthorityMessage::Renew { stamp: bad_stamp }),
        now,
    );
    assert!(matches!(
        answer,
        Some(BridgeFrame::Denied { ref nonce, ref root_id, .. })
            if nonce == "nonce-renew-fail" && root_id == &root_id
    ));

    // Install first, then renew after a second prepare: Renew must return Committed with matching nonce.
    let prepare1 = bridge.handle(
        &mut repo,
        BridgeFrame::Prepare {
            nonce: "nonce-install".to_string(),
            root_id: root_id.clone(),
            client_run_id: "client-1".to_string(),
            scope_key: "scope-a".to_string(),
            generation: "gen-1".to_string(),
            requested_seq: 1,
            intent: test_intent(&root_id, "op-1"),
            scope: RootAuthorityScope::Business,
        },
        now,
    );
    let seq1 = match prepare1 {
        Some(BridgeFrame::Challenge { authority_seq, .. }) => authority_seq,
        other => panic!("expected Challenge, got {other:?}"),
    };
    let auth = test_authorization("scope-a", "gen-1", "client-1", &root_id);
    let install_stamp = AuthorityStamp {
        scope_key: "scope-a".to_string(),
        generation: "gen-1".to_string(),
        owner: "client-1".to_string(),
        root_id: root_id.clone(),
        binding_epoch: 1,
        authority_seq: seq1,
        challenge_nonce: "nonce-install".to_string(),
        remaining_lease_ms: 5_000,
        authority_scope: RootAuthorityScope::Business,
    };
    assert!(matches!(
        bridge.handle(
            &mut repo,
            BridgeFrame::Authority(AuthorityMessage::Install {
                stamp: install_stamp,
                authorization: auth,
            }),
            now,
        ),
        Some(BridgeFrame::Committed { ref nonce, binding_epoch: 1, .. }) if nonce == "nonce-install"
    ));

    let prepare2 = bridge.handle(
        &mut repo,
        BridgeFrame::Prepare {
            nonce: "nonce-renew-ok".to_string(),
            root_id: root_id.clone(),
            client_run_id: "client-1".to_string(),
            scope_key: "scope-a".to_string(),
            generation: "gen-1".to_string(),
            requested_seq: seq1,
            intent: test_intent(&root_id, "op-2"),
            scope: RootAuthorityScope::Business,
        },
        now,
    );
    let seq2 = match prepare2 {
        Some(BridgeFrame::Challenge { authority_seq, .. }) => authority_seq,
        other => panic!("expected Challenge, got {other:?}"),
    };
    let ok_stamp = AuthorityStamp {
        scope_key: "scope-a".to_string(),
        generation: "gen-1".to_string(),
        owner: "client-1".to_string(),
        root_id: root_id.clone(),
        binding_epoch: 1,
        authority_seq: seq2,
        challenge_nonce: "nonce-renew-ok".to_string(),
        remaining_lease_ms: 5_000,
        authority_scope: RootAuthorityScope::Business,
    };
    let renew_answer = bridge.handle(
        &mut repo,
        BridgeFrame::Authority(AuthorityMessage::Renew { stamp: ok_stamp }),
        now,
    );
    assert!(matches!(
        renew_answer,
        Some(BridgeFrame::Committed { ref nonce, binding_epoch: 1, .. }) if nonce == "nonce-renew-ok"
    ));
}

#[test]
fn fire_and_forget_revoke_owner_and_drain_never_emit_reply_frames() {
    let mut bridge = ForegroundBridge::new(
        "scope-a".to_string(),
        "gen-1".to_string(),
        test_secret(),
    );
    let mut repo = test_repository();
    let now = Instant::now();

    // Even with a wrong generation (so `authority.apply` returns Err), no reply frame is emitted.
    let revoke_reply = bridge.handle(
        &mut repo,
        BridgeFrame::Authority(AuthorityMessage::RevokeOwner {
            generation: "wrong-gen".to_string(),
            owner: "client-1".to_string(),
            root_id: Uuid::new_v4().to_string(),
            authority_seq: 1,
        }),
        now,
    );
    assert!(revoke_reply.is_none());

    let drain_reply = bridge.handle(
        &mut repo,
        BridgeFrame::Authority(AuthorityMessage::Drain {
            generation: "wrong-gen".to_string(),
            root_id: Uuid::new_v4().to_string(),
            authority_seq: 1,
        }),
        now,
    );
    assert!(drain_reply.is_none());
}
```
*(Adapt helper names like `test_secret`, `test_repository`, `test_intent`, `test_authorization` to the existing helpers in `foreground.rs`'s `mod tests`.)*

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cargo test --manifest-path .worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs/Cargo.toml -p yi-agent-store --lib ipc::foreground::tests`
Expected: FAIL — `Renew` currently returns `None` on success and `Denied { nonce: "" }` on failure; `RevokeOwner`/`Drain` return `Some(Denied)` on error.

- [ ] **Step 3: Update `ForegroundBridge::handle` in `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`**

Split the combined arm at lines 263–278 into two explicit arms:

```rust
            BridgeFrame::Authority(message @ AuthorityMessage::Renew { .. }) => {
                let AuthorityMessage::Renew { stamp } = &message else {
                    unreachable!()
                };
                Some(match self.authority.apply(&message, now) {
                    Ok(()) => {
                        self.pending.remove(&stamp.challenge_nonce);
                        BridgeFrame::Committed {
                            nonce: stamp.challenge_nonce.clone(),
                            root_id: stamp.root_id.clone(),
                            binding_epoch: stamp.binding_epoch,
                        }
                    }
                    Err(error) => BridgeFrame::Denied {
                        nonce: stamp.challenge_nonce.clone(),
                        root_id: stamp.root_id.clone(),
                        code: code_of(&error),
                    },
                })
            }
            BridgeFrame::Authority(message @ AuthorityMessage::RevokeOwner { .. })
            | BridgeFrame::Authority(message @ AuthorityMessage::Drain { .. }) => {
                // One-way notifications: guardian does not read a reply for these frames,
                // so emitting a frame on error would leave an unread frame on the stream
                // and desynchronize the next Prepare/Recovery round-trip.
                if let Err(error) = self.authority.apply(&message, now) {
                    tracing::warn!(
                        root_id = root_of(&message).unwrap_or(""),
                        ?error,
                        "daemon rejected one-way authority notification; suppressing reply frame"
                    );
                }
                None
            }
```

- [ ] **Step 4: Run `yi-agent-store` tests to verify pass (and update any existing test asserting `Renew` returned `None`)**

Run: `cargo test --manifest-path .worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs/Cargo.toml -p yi-agent-store --lib ipc::foreground`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/fix-bridge-desync-and-thread-decoupling add yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs
git -C .worktrees/fix-bridge-desync-and-thread-decoupling commit -m "fix(store): make Renew reply symmetrically and suppress one-way notification replies"
```

---

### Task 2: Add Nonce-Correlated Bridge Round-Trip, Symmetric `Renew` Read, Blocking Send, and Daemon Reset Cleanup (`yi-agent-supervisors`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs:133-138, 338-341, 462-635`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/guardian.rs:2217-2238, 3229-3260`
- Test: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs` (`mod tests`)

**Interfaces:**
- Consumes: Task 1's daemon behavior (`Renew` replies with `Committed`/`Denied` carrying `stamp.challenge_nonce`).
- Produces:
  - `RootAuthorityTable::clear_for_daemon_reset(&mut self)` — clears `granted`, `installed`, and `revoked`.
  - `RootAuthorityTable::clear_installed(&mut self)` — clears `installed` on new bridge attachment.
  - `Guardian::round_trip_for_nonce(&mut self, frame: &BridgeFrame, expected_nonce: &str) -> std::io::Result<Option<BridgeFrame>>` — writes `frame` and reads within `PREPARE_BUDGET`, discarding up to 16 frames whose `response_nonce()` is `Some(got)` with `got != expected_nonce`.
  - `Guardian::exchange` reads reply for both `Install` and `Renew` via `round_trip_for_nonce` and checks `nonce` on `Committed`/`Denied`/`Refused`.
  - `Guardian::send_bridge_frame` sets blocking mode + `PREPARE_BUDGET` write timeout before writing.
  - `Guardian::revoke_ready_if_gone` clears `self.bridge = None` and calls `self.root_authority.clear_for_daemon_reset()`.
  - `Guardian::attach_bridge` calls `self.root_authority.clear_installed()`.

- [ ] **Step 1: Write failing unit tests in `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`**

Add three tests in `mod tests`:
1. `exchange_skips_stale_challenge_frame_from_previous_timed_out_prepare`:
   - Attach a `UnixStream::pair()` bridge to a `Guardian`.
   - On the peer end, immediately write a stale `BridgeFrame::Challenge { nonce: "stale-nonce-1", root_id: "old-root", authority_seq: 1 }`, then in a helper thread read the incoming `Prepare`, reply with matching `Challenge`, read the incoming `Install`, and reply with matching `Committed { nonce, root_id, binding_epoch: 1 }`.
   - Call `guardian.exchange(...)` and assert `Ok(BridgeOutcome::Committed { binding_epoch: 1 })`.
2. `exchange_reads_renew_reply_and_does_not_leave_denied_frame_on_stream`:
   - Mark a root installed, perform a `Renew` where peer replies `Denied { nonce, root_id, code: ForegroundErrorCode::StaleAttempt }`, assert `Ok(BridgeOutcome::Denied { code: ForegroundErrorCode::StaleAttempt })`.
   - Immediately perform a second `exchange` for a new root; assert it succeeds cleanly without reading the prior `Denied`.
3. `attach_bridge_and_daemon_reset_clear_installed_roots`:
   - Call `guardian.roots_mut().mark_installed("root-a")`.
   - Call `guardian.attach_bridge(stream)` → assert `!guardian.roots().is_installed("root-a")`.
   - Populate `granted` + `installed`, call `guardian.roots_mut().clear_for_daemon_reset()` → assert `grant("root-a").is_none()` and `!is_installed("root-a")`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cargo test --manifest-path .worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs/Cargo.toml -p yi-agent-supervisors --lib lifecycle::root_authority::tests`
Expected: FAIL — `exchange` fails with `InvalidData: the daemon answered a prepare with Challenge { nonce: "stale-nonce-1", ... }`, `Renew` ignores `Denied`, and `attach_bridge` does not clear `installed`.

- [ ] **Step 3: Implement the changes in `root_authority.rs` and `guardian.rs`**

1. In `root_authority.rs`:
   - Add `clear_installed(&mut self)` and `clear_for_daemon_reset(&mut self)` on `RootAuthorityTable`.
   - In `Guardian::attach_bridge`, call `self.root_authority.clear_installed();` before `self.bridge = Some(bridge);`.
   - Add helper `fn response_nonce(frame: &BridgeFrame) -> Option<&str>`:
     ```rust
     fn response_nonce(frame: &BridgeFrame) -> Option<&str> {
         match frame {
             BridgeFrame::Challenge { nonce, .. }
             | BridgeFrame::Committed { nonce, .. }
             | BridgeFrame::Denied { nonce, .. }
             | BridgeFrame::Refused { nonce, .. } => Some(nonce.as_str()),
             BridgeFrame::RecoveryAnswer(answer) => Some(answer.nonce.as_str()),
             BridgeFrame::Prepare { .. }
             | BridgeFrame::Authority(_)
             | BridgeFrame::Recovery(_) => None,
         }
     }
     ```
   - Implement `Guardian::round_trip_for_nonce(&mut self, frame: &BridgeFrame, expected_nonce: &str) -> std::io::Result<Option<BridgeFrame>>`:
     ```rust
     const MAX_STALE_FRAMES_SKIPPED: usize = 16;

     pub(crate) fn round_trip_for_nonce(
         &mut self,
         frame: &BridgeFrame,
         expected_nonce: &str,
     ) -> std::io::Result<Option<BridgeFrame>> {
         let Some(stream) = self.bridge.as_mut() else {
             return Ok(None);
         };
         let deadline = std::time::Instant::now() + PREPARE_BUDGET;
         stream.set_nonblocking(false)?;
         stream.set_write_timeout(Some(PREPARE_BUDGET))?;
         if let Err(error) = yi_agent_lifecycle::codec::write_frame(&mut *stream, frame) {
             if is_timeout(&error) {
                 return Ok(None);
             }
             return Err(error);
         }
         let mut skipped = 0usize;
         loop {
             let remaining = deadline.saturating_duration_since(std::time::Instant::now());
             if remaining.is_zero() {
                 return Ok(None);
             }
             stream.set_read_timeout(Some(remaining))?;
             match yi_agent_lifecycle::codec::read_frame(&mut *stream) {
                 Ok(raw) => {
                     let received: BridgeFrame = yi_agent_lifecycle::codec::decode(&raw)?;
                     if let Some(got) = response_nonce(&received)
                         && got != expected_nonce
                     {
                         skipped += 1;
                         tracing::warn!(
                             expected_nonce,
                             got_nonce = got,
                             skipped,
                             "discarded stale bridge reply with mismatched nonce"
                         );
                         if skipped >= MAX_STALE_FRAMES_SKIPPED {
                             return Err(std::io::Error::new(
                                 std::io::ErrorKind::InvalidData,
                                 format!(
                                     "bridge stayed out of sync after skipping {skipped} stale frames"
                                 ),
                             ));
                         }
                         continue;
                     }
                     return Ok(Some(received));
                 }
                 Err(error) if is_timeout(&error) => return Ok(None),
                 Err(error) => return Err(error),
             }
         }
     }
     ```
   - In `Guardian::exchange`:
     - Replace `self.round_trip(&prepare)?` with `self.round_trip_for_nonce(&prepare, &nonce)?`.
     - Remove the `if matches!(message, AuthorityMessage::Renew { .. }) { self.send_bridge_frame(...); return Ok(Committed); }` early return.
     - Send both `Install` and `Renew` via `self.round_trip_for_nonce(&sent, &nonce)?`.
     - Check `told == root_id && answered_nonce == nonce` on `Committed`, and `answered_nonce == nonce` on `Denied` / `Refused`; mark installed on `Committed`.
   - In `Guardian::send_bridge_frame`:
     - Add `stream.set_nonblocking(false)?;` and `stream.set_write_timeout(Some(PREPARE_BUDGET))?;` before `write_frame`.

2. In `guardian.rs`:
   - In `revoke_ready_if_gone` (around line 2234): add `self.bridge = None;` and `self.root_authority.clear_for_daemon_reset();`.
   - In `forward_recovery` (around line 3230): change `guardian.round_trip(&sent)` to `guardian.round_trip_for_nonce(&sent, &nonce)`.

- [ ] **Step 4: Run `yi-agent-supervisors` tests and fix any existing mock tests that did not send a reply to `Renew`**

Run: `cargo test --manifest-path .worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs/Cargo.toml -p yi-agent-supervisors`
Expected: PASS (if any test in `yi-agent-supervisors/tests/foreground_root_lifecycle.rs` or `yi-agent-subagent` mocked a silent `Renew`, update its mock peer to reply with `Committed { nonce, root_id, binding_epoch }`).

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/fix-bridge-desync-and-thread-decoupling add yi-agent-rs/crates/yi-agent-supervisors/
git -C .worktrees/fix-bridge-desync-and-thread-decoupling commit -m "fix(supervisors): correlate bridge replies by nonce, read Renew replies, and reset authority on daemon exit"
```

---

### Task 3: Decouple `thread/start`, `thread/resume`, and `driver_resume` from `require_managed` and Emit Degradation Notice (`yi-agent-app-server`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs:34-165, 370-375`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs:130-198`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs:260-310, 480-505`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs:248-296, 400-445`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs:44-66`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs:315, 710` (if `start_thread_core` return type changes)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs` (and lifecycle/resume tests)

**Interfaces:**
- Produces:
  - `start_thread_core(...) -> anyhow::Result<Option<String>>`: returns `Ok(activation.tooling_error)` instead of bailing on `require_managed`.
  - Helper `pub(crate) async fn notify_delegation_unavailable(hub: &Arc<BroadcastHub>, thread_id: &str, reason: String)` in `server/thread_index.rs` (or `server/delegation.rs`) that emits:
    ```rust
    write_notification(
        hub,
        &Notification::DelegationStatusUpdated {
            thread_id: thread_id.to_string(),
            turn_id: String::new(),
            ready: false,
            failure: Some(crate::protocol::DelegationFailurePayload {
                code: "unavailable".to_string(),
                reason,
            }),
        },
    )
    .await
    ```
  - `rpc/thread/lifecycle/mod.rs` (`thread/start`): after sending `Notification::ThreadStarted`, if `start_thread_core` returned `Ok(Some(reason))`, calls `notify_delegation_unavailable(state.hub, &thread_id, reason).await?`.
  - `rpc/thread/lifecycle/resume.rs` (`thread/resume`): removes `require_managed` refusal; after sending `Notification::ThreadStarted`, if `tooling_error` is `Some(reason)`, calls `notify_delegation_unavailable(state.hub, &thread_id, reason).await?`.
  - `server/driver_resume.rs`: removes `require_managed` refusal; keeps `if !env.is_empty() && let Some(reason) = &activation.tooling_error { return Err(RestoreFailed); }`; if `env.is_empty()` and `tooling_error` is `Some(reason)`, broadcasts `notify_delegation_unavailable` after driver spawn.
  - `Activation::require_managed`: removed since no production caller remains.

- [ ] **Step 1: Write failing tests in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs` (and/or existing managed start/resume tests)**

Locate existing tests referencing `require_managed` or `"managed subagent runtime is not ready"`:
Run: `rg -n "require_managed|managed subagent runtime is not ready" .worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs/crates/yi-agent-app-server`

Update/add tests covering:
1. `thread_start_succeeds_and_emits_delegation_warning_when_managed_attach_fails`:
   - With `managed_authority` present and broker refusing authorization, invoke `thread/start`.
   - Assert RPC returns `Ok` (response has `thread_id`), thread is registered in `threads` and persisted in `thread_store`, `Notification::ThreadStarted` is emitted, followed by `Notification::DelegationStatusUpdated { thread_id, turn_id: "", ready: false, failure: Some(DelegationFailurePayload { code: "unavailable", reason }) }` where `reason` contains the refusal cause.
2. `thread_resume_succeeds_and_emits_delegation_warning_when_managed_attach_fails`:
   - Same scenario on `thread/resume`: RPC returns `Ok`, history replays, and `Notification::DelegationStatusUpdated` with `ready: false, code: "unavailable"` is emitted after `ThreadStarted`.
3. `driver_resume_still_fails_when_extra_env_required_and_attach_fails`:
   - Verify existing `driver_resume` cold-assembly test with non-empty `env` and failed attach still returns `DriverErrorCode::RestoreFailed`.

- [ ] **Step 2: Run the targeted tests to verify they fail**

Run: `cargo test --manifest-path .worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs/Cargo.toml -p yi-agent-app-server --lib thread_start_succeeds_and_emits_delegation_warning_when_managed_attach_fails`
Expected: FAIL with `"managed subagent runtime is not ready"`.

- [ ] **Step 3: Implement the decoupling changes across `yi-agent-app-server`**

1. `server/thread_index.rs`:
   - Remove `Activation::require_managed`.
   - Add `notify_delegation_unavailable(hub, thread_id, reason)`.
2. `server/turn/start.rs`:
   - Change return type of `start_thread_core` from `anyhow::Result<()>` to `anyhow::Result<Option<String>>`.
   - Remove `let require_managed = managed_authority.is_some();` and `let activation = activation.require_managed(require_managed)?;`.
   - Capture `let delegation_error = activation.tooling_error;` and return `Ok(delegation_error)` at the end.
3. `rpc/thread/lifecycle/mod.rs`:
   - Capture `let delegation_error = match start_thread_core(...).await { Ok(err) => err, Err(error) => { ... } };`.
   - After `write_notification(state.hub, &Notification::ThreadStarted { ... }).await?;`, if `let Some(reason) = delegation_error`, call `notify_delegation_unavailable(state.hub, &thread_id, reason).await?;`.
4. `server/driver/launcher.rs`:
   - Ignore or log the `Option<String>` returned by `start_thread_core(...)` (e.g., `let _delegation_error = start_thread_core(...).await?;`, or broadcast warning if `Some`).
5. `rpc/thread/lifecycle/resume.rs`:
   - Remove `let require_managed = managed_authority.is_some();` and the `activation.require_managed(require_managed)` match block.
   - Capture `let delegation_error = activation.tooling_error;`.
   - After `write_notification(state.hub, &Notification::ThreadStarted { ... }).await?;`, if `let Some(reason) = delegation_error`, call `notify_delegation_unavailable(state.hub, &thread_id, reason).await?;`.
6. `server/driver_resume.rs`:
   - Remove `let require_managed = managed_authority.is_some();` and `.require_managed(require_managed)`.
   - Keep the existing `if !env.is_empty() && let Some(reason) = &activation.tooling_error { return Err(...); }` guard untouched.
   - If `env.is_empty()` and `let Some(reason) = activation.tooling_error`, broadcast `notify_delegation_unavailable(self.hub, thread_id, reason).await` (best-effort, log warn on error) after spawning the driver.

- [ ] **Step 4: Run `yi-agent-app-server` tests**

Run: `cargo test --manifest-path .worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs/Cargo.toml -p yi-agent-app-server --lib`
Expected: PASS (update any legacy test that explicitly asserted `thread/start` or `thread/resume` rejected on managed attach failure to assert the new degraded-with-warning contract).

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/fix-bridge-desync-and-thread-decoupling add yi-agent-rs/crates/yi-agent-app-server/
git -C .worktrees/fix-bridge-desync-and-thread-decoupling commit -m "fix(app-server): decouple thread start/resume from managed attach and emit delegation warning"
```

---

### Task 4: Project Docs Update & Full Verification (`just ci`)

**Files:**
- Modify: `docs/project-management/subagent-runtime.md`
- Modify: `docs/project-management/README.md` (if counts changed)

- [ ] **Step 1: Update `docs/project-management/subagent-runtime.md`**

Record the completed bridge desync fix and thread start/resume decoupling with verifiable code locations (`ipc/foreground.rs`, `root_authority.rs`, `guardian.rs`, `turn/start.rs`, `resume.rs`) and test commands. Sync `docs/project-management/README.md` counts if any checkbox count changed.

- [ ] **Step 2: Format and run affected tests + `just ci`**

Run inside `.worktrees/fix-bridge-desync-and-thread-decoupling/yi-agent-rs`:
```bash
cargo fmt --all
just ci
```
Expected: All 23 CI gates pass with 0 warnings and 0 failures.

- [ ] **Step 3: Commit docs & any formatting adjustments**

```bash
git -C .worktrees/fix-bridge-desync-and-thread-decoupling add docs/project-management/
git -C .worktrees/fix-bridge-desync-and-thread-decoupling commit -m "docs: record bridge desync fix and thread decoupling in subagent-runtime"
```

- [ ] **Step 4: Verify clean git status and branch readiness**

Run: `git -C .worktrees/fix-bridge-desync-and-thread-decoupling status --short && git -C .worktrees/fix-bridge-desync-and-thread-decoupling log --oneline -6`
Expected: Clean working tree, conventional commits ready for review/merge back to `main`.
