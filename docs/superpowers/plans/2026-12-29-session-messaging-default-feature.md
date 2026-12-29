# Session Messaging Default Feature Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Graduate `session_messaging` from a dev-only experimental flag to an always-on formal feature in both `dev` and `release` builds, with no settings toggle, following the `side_conversation` graduation paradigm.

**Architecture:** Remove `SESSION_MESSAGING_FLAG` from `yi-agent-flags::registry`, keep a literal historical constant + anti-re-registration test in `yi-agent-app-server/src/feature_gates.rs`, switch `server/startup.rs::production_attachments` from `flag_gate(SESSION_MESSAGING_FLAG)` to `always_on()`, preserve `FeatureGate` injectability for `single_project.rs` and defensive tests, and clean up residual "实验功能" copy, comments, and project-management docs.

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`), TypeScript comment cleanup (`desktop/src/lib/toolSummary.ts`), `cargo nextest`, `just ci`.

## Global Constraints

- Depends on `2026-12-28-batch2-backend-storage-convergence` already merged into `main` (which consolidated `*_gate.rs` into `yi-agent-app-server/src/feature_gates.rs` and production wiring into `server/startup.rs::production_attachments`).
- Do NOT add any toggle in desktop Settings ("特色功能") or `preferences.json`.
- Do NOT modify other experimental flags (`lead_agent`, `remote_ssh`, `persistent_mode`, `collapsible_turn_process`, `auto_resume_on_restart`) or `yi-agent-flags` build-kind hard gating.
- Keep `server/driver/single_project.rs` using `feature_gates::constant(false)` (headless single-project driver has no `peer_rx` consumer).
- Keep lead sessions and kanban worktree sessions excluded from `list_sessions` / `send_to_session` registration and delivery.
- Follow conventional commits without `Co-Authored-By: Claude ...`; run `cargo fmt --all` and `just ci-fast` before task commits, and `just ci` before finishing.

---

## File Structure

- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` — remove `SESSION_MESSAGING_FLAG` and its `REGISTRY` entry; add `"session_messaging"` to `graduated_flags_are_not_re_registered`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs` — switch `SESSION_MESSAGING_FLAG` to a literal historical key, update module docs, remove it from experimental flag test loops, add `session_messaging_is_no_longer_an_experimental_flag`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs` — wire `peer_gate: crate::feature_gates::always_on()` in `production_attachments` and add a unit test verifying `peer_gate` is enabled by default without `flags.json`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs` — update disabled error copy `"会话互聊实验功能未开启。"` -> `"会话互聊功能未开启。"`, update 2 unit test assertions and module doc comment.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs` — update disabled error copy `"会话互聊实验功能未开启。"` -> `"会话互聊功能未开启。"` and comments.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs` — update 2 assertions referencing `"会话互聊实验功能未开启。"` -> `"会话互聊功能未开启。"`.
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs` — update `peer_gate` comments to reflect formal default-on status.
- Modify: `desktop/src/lib/toolSummary.ts` — remove `（session_messaging 实验开关）` from comment above `LIST_SESSIONS`.
- Modify: `docs/project-management/yi-agent-flags.md`, `docs/project-management/yi-agent-app-server.md`, `docs/project-management/README.md` — record graduation and update links/counts.

---

### Task 1: Remove `session_messaging` from `yi-agent-flags` Registry

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Removes: `yi_agent_flags::registry::SESSION_MESSAGING_FLAG` and its `REGISTRY` entry.
- Guarantees: `yi_agent_flags::find("session_messaging").is_none()`.

- [ ] **Step 1: Add `"session_messaging"` to `graduated_flags_are_not_re_registered` first (TDD red)**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, inside `tests::graduated_flags_are_not_re_registered`, expand the `graduated` array from `6` to `7` entries by adding:

```rust
        let graduated: [(&str, &str); 7] = [
            (
                "session_messaging",
                "graduated on 2026-12-29 to a default feature (always on in release and dev)",
            ),
            (
                "live_preview",
                "graduated to preferences.json as live_stage_enabled (settings -> 特色功能)",
            ),
            // ... keep the other 5 existing entries unchanged
        ];
```

- [ ] **Step 2: Run the test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-flags -E 'test(graduated_flags_are_not_re_registered)'
```
Expected: FAIL with `flag 'session_messaging' must not be re-registered`.

- [ ] **Step 3: Remove `SESSION_MESSAGING_FLAG` and its `REGISTRY` entry**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`:
1. Delete:
   ```rust
   /// 普通会话跨项目异步互聊的总开关。dev-only，默认关闭。
   pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";
   ```
2. Delete its `FlagDef` entry from `REGISTRY`:
   ```rust
       FlagDef {
           name: SESSION_MESSAGING_FLAG,
           summary: "会话互聊：允许不同项目的普通会话互相发现并异步发送消息",
           owner: "yichen",
           expires_on: "2027-06-30",
           default: false,
       },
   ```
3. In `tests::registered_flags_carry_complete_metadata`, remove `("session_messaging", SESSION_MESSAGING_FLAG),` from `expected`.

- [ ] **Step 4: Run `yi-agent-flags` tests to verify green**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-flags
```
Expected: All tests in `yi-agent-flags` PASS (including `graduated_flags_are_not_re_registered`, `registered_flags_carry_complete_metadata`, `every_flag_defaults_to_off`, `no_flag_is_past_its_expiry_date`).

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): graduate session_messaging out of experimental registry"
```

---

### Task 2: Graduate `peer_gate` to `always_on()` in `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs`

**Interfaces:**
- Consumes: `yi_agent_flags::find("session_messaging").is_none()` (from Task 1).
- Produces (`crate::feature_gates`):
  - `pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";` (historical literal key, no longer referencing `yi_agent_flags::registry`)
- Produces (`crate::server::startup::production_attachments`):
  - `attachments.peer_gate` initialized via `crate::feature_gates::always_on()`

- [ ] **Step 1: Update `feature_gates.rs` constant, docs, and tests**

In `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`:
1. Update the module doc comment at top so `SESSION_MESSAGING_FLAG` is listed under 「已转正为默认功能的历史开关」 alongside `KANBAN_FLAG` and `SIDE_CONVERSATION_FLAG`, and removed from 「`yi-agent-flags` 实验开关」.
2. Replace:
   ```rust
   /// 会话互聊总开关的名字。与注册表同源。
   pub const SESSION_MESSAGING_FLAG: &str = yi_agent_flags::registry::SESSION_MESSAGING_FLAG;
   ```
   with:
   ```rust
   /// 会话互聊开关的历史键名，仅用于守住它不再回到实验注册表。
   pub const SESSION_MESSAGING_FLAG: &str = "session_messaging";
   ```
3. In `tests::flags_match_the_registry_and_a_stable_build_always_reports_off`:
   - Remove `assert_eq!(SESSION_MESSAGING_FLAG, "session_messaging");`
   - Remove `SESSION_MESSAGING_FLAG` from both `for flag in [LEAD_AGENT_FLAG, PERSISTENT_MODE_FLAG]` loops and from the `flags.json` test string.
4. Add a new regression test right after `side_conversation_is_no_longer_an_experimental_flag`:
   ```rust
   #[test]
   fn session_messaging_is_no_longer_an_experimental_flag() {
       assert_eq!(SESSION_MESSAGING_FLAG, "session_messaging");
       assert!(
           yi_agent_flags::find(SESSION_MESSAGING_FLAG).is_none(),
           "session_messaging graduated to a default feature and must not be in the experimental registry"
       );
   }
   ```

- [ ] **Step 2: Write a failing test in `server/startup.rs` asserting `production_attachments` enables `peer_gate` by default**

At the bottom of `yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs`, add a `#[cfg(test)] mod tests` block (or append to it if present):

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_attachments_enables_peer_messaging_by_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let theme = crate::theme_tool::ThemeHandle::new(dir.path().to_path_buf());
        let attachments = production_attachments(theme, None, dir.path().to_path_buf());
        assert!(
            crate::feature_gates::is_enabled(Some(&attachments.peer_gate)),
            "session messaging is a default-on formal feature in production"
        );
    }
}
```

- [ ] **Step 3: Run the new test to verify it fails before switching `startup.rs`**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(production_attachments_enables_peer_messaging_by_default)'
```
Expected: FAIL because `production_attachments` still wires `flag_gate(SESSION_MESSAGING_FLAG)` which returns `false` when the flag is absent from the registry.

- [ ] **Step 4: Switch `peer_gate` in `server/startup.rs::production_attachments` to `always_on()`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs`, inside `production_attachments`:
Replace:
```rust
        peer_gate: crate::feature_gates::flag_gate(crate::feature_gates::SESSION_MESSAGING_FLAG),
```
with:
```rust
        peer_gate: crate::feature_gates::always_on(),
```

- [ ] **Step 5: Run `feature_gates` and `startup` tests to verify green**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(feature_gates) | test(production_attachments_enables_peer_messaging_by_default)'
```
Expected: PASS.

- [ ] **Step 6: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs
git commit -m "feat(app-server): enable session messaging by default in production"
```

---

### Task 3: Clean Up Residual "实验功能" Error Copy, Comments, and Docs

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `desktop/src/lib/toolSummary.ts`
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Disabled gate error message in `ListSessionsTool`, `SendToSessionTool`, and `PeerActionCtx::handle_peer_message` becomes `"会话互聊功能未开启。"`.

- [ ] **Step 1: Update error copy and comments in `peer_messaging.rs`, `peer_actions.rs`, `assembly.rs`, and `tests/peer_messaging.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs`:
   - Line 1 comment: `//! 普通会话跨项目互聊的信箱、防循环熔断与模型工具。`
   - In `ListSessionsTool::execute` and `SendToSessionTool::execute`: change `"会话互聊实验功能未开启。"` to `"会话互聊功能未开启。"`.
   - In `peer_messaging::tests`: change both `.contains("会话互聊实验功能未开启")` assertions to `.contains("会话互聊功能未开启")`.
2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs`:
   - In `PeerActionCtx::peer_gate` doc comment: update to `/// 互聊开关。生产默认常开（`feature_gates::always_on()`）；保留闭包判定以便无头单项目宿主与防御性测试显式关闭。`
   - In `handle_peer_message`: change `return Err("会话互聊实验功能未开启。".to_string());` to `return Err("会话互聊功能未开启。".to_string());`.
3. In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs`:
   - Change both occurrences of `"会话互聊实验功能未开启。"` to `"会话互聊功能未开启。"`.
4. In `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`:
   - Update comments around `peer_gate` to note that session messaging is a default-on formal feature (`always_on()` in production; injectable `constant(false)` in headless single-project driver and defensive tests).
5. In `desktop/src/lib/toolSummary.ts`:
   - Change line 30 comment from:
     `/** 会话互聊工具（\`session_messaging\` 实验开关）：普通会话之间跨项目发现与异步发消息。 */`
     to:
     `/** 会话互聊工具：普通会话之间跨项目发现与异步发消息。 */`

- [ ] **Step 2: Run Rust and Desktop tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(peer_messaging) | test(feature_gates) | test(production_attachments)'
cd ../desktop && npx vitest run src/lib/toolSummary.test.ts
```
Expected: All tests PASS.

- [ ] **Step 3: Verify no stale `SESSION_MESSAGING_FLAG` references remain in `yi-agent-flags` or `"会话互聊实验功能"` in code**

Run:
```bash
rg "SESSION_MESSAGING_FLAG|会话互聊实验功能" yi-agent-rs/crates/ desktop/src/
```
Expected: Only `yi-agent-app-server/src/feature_gates.rs` contains the historical literal constant `SESSION_MESSAGING_FLAG` and its anti-re-registration test; zero hits for `会话互聊实验功能`.

- [ ] **Step 4: Update project management docs**

1. `docs/project-management/yi-agent-flags.md`:
   - Add a `[x]` entry documenting `session_messaging` graduated on `2026-12-29` (aligned with the `side_conversation` graduation entry), referencing `graduated_flags_are_not_re_registered` and `session_messaging_is_no_longer_an_experimental_flag`.
2. `docs/project-management/yi-agent-app-server.md`:
   - Update the `普通会话跨项目异步互聊` section to note that `session_messaging` graduated on `2026-12-29` to a default-on formal feature (`server/startup.rs::production_attachments` wires `feature_gates::always_on()`), with verifiable commands.
3. `docs/project-management/README.md`:
   - Link `[会话互聊转正默认功能 spec](../superpowers/specs/2026-12-29-session-messaging-default-feature-design.md) · [plan](../superpowers/plans/2026-12-29-session-messaging-default-feature.md)` and update `[x]` counts if any rows changed.

- [ ] **Step 5: Run formatting & CI verification**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Then before finishing the branch, run full local CI:
```bash
just ci
```
Expected: All checks PASS.

- [ ] **Step 6: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/peer_messaging.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/driver/peer_actions.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/peer_messaging.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs \
        desktop/src/lib/toolSummary.ts \
        docs/project-management/yi-agent-flags.md \
        docs/project-management/yi-agent-app-server.md \
        docs/project-management/README.md
git commit -m "chore(app-server): clean up session_messaging experimental wording and update docs"
```
