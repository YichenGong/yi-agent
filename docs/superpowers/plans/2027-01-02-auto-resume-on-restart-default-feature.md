# Auto-Resume on Restart Default Feature Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Graduate `auto_resume_on_restart` from the dev-only experimental flag registry to a default always-on feature in both `release` and `dev` builds, converging `auto_resume_gate.rs` into `feature_gates.rs`.

**Architecture:** Remove `AUTO_RESUME_ON_RESTART_FLAG` from `yi-agent-flags`'s `REGISTRY` (adding a graduation guard test), delete the standalone `yi-agent-app-server/src/auto_resume_gate.rs` module in favor of `feature_gates::{FeatureGate, always_on, constant, AUTO_RESUME_ON_RESTART_FLAG}`, and switch `server/startup.rs::production_attachments` to `feature_gates::always_on()` while keeping test harnesses isolated via injected `FeatureGate` closures.

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`), `cargo nextest`, `just ci-fast` / `just ci-merge`.

## Global Constraints

- Do NOT add any toggle in Settings (`通用` / `特色功能`) or `preferences.json`.
- Do NOT modify `desktop/` source code (the experimental settings tab is driven dynamically by `flags/list`).
- Do NOT alter other experimental flags (`lead_agent`, `remote_ssh`, `persistent_mode`, `chatgpt_subscription_oauth`) or the `build_kind == "dev"` gate.
- Keep `RuntimeAttachments.auto_resume_gate` as an injectable `FeatureGate` closure so test harnesses default to `false` and defensive tests remain intact.
- Do NOT commit directly on `main`; all commits use conventional commits (first line <= 72 chars, no `Co-Authored-By`).

---

### Task 1: Graduate `auto_resume_on_restart` out of `yi-agent-flags`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs:26-27,54-60,99-171,238-244`

**Interfaces:**
- Consumes: none.
- Produces: `yi_agent_flags::registry::REGISTRY` without `"auto_resume_on_restart"`, and `yi_agent_flags::find("auto_resume_on_restart") == None` guarded by `graduated_flags_are_not_re_registered`.

- [ ] **Step 1: Add `"auto_resume_on_restart"` to `graduated_flags_are_not_re_registered` (TDD red)**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, update `graduated_flags_are_not_re_registered`:

```rust
        let graduated: [(&str, &str); 9] = [
            (
                "auto_resume_on_restart",
                "graduated on 2027-01-02 to a default feature (always on in release and dev)",
            ),
            (
                "collapsible_turn_process",
                "graduated on 2026-12-30 to a default feature (always on in desktop main chat in release and dev)",
            ),
            // ... keep the remaining 7 entries unchanged ...
        ];
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-flags -E 'test(graduated_flags_are_not_re_registered)'
```
Expected: FAIL with ``flag `auto_resume_on_restart` must not be re-registered``.

- [ ] **Step 3: Remove `AUTO_RESUME_ON_RESTART_FLAG` constant, `REGISTRY` entry, metadata expectation, and old positive test**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`:
1. Delete lines 26-27 (`AUTO_RESUME_ON_RESTART_FLAG` constant and its doc comment).
2. Delete lines 54-60 (`FlagDef` for `AUTO_RESUME_ON_RESTART_FLAG` inside `REGISTRY`).
3. Remove `("auto_resume_on_restart", AUTO_RESUME_ON_RESTART_FLAG),` from `expected` in `registered_flags_carry_complete_metadata`.
4. Delete `#[test] fn auto_resume_on_restart_flag_is_registered_and_default_off()`.

- [ ] **Step 4: Run `yi-agent-flags` test suite**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-flags
```
Expected: PASS (all tests in `yi-agent-flags` green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): graduate auto_resume_on_restart from experimental registry"
```

---

### Task 2: Converge `auto_resume_gate.rs` into `feature_gates.rs` and enable `always_on()` in production

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/auto_resume_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs:6-7`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs:1-12,80-105,264-272`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs:78,146-160`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs:361-365`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs:7,23,128`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs:7`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:139,800-801`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs:888,897,924,1326,1368,3126,3571`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs:319,413`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs:109`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs:7723`

**Interfaces:**
- Consumes: `yi_agent_flags::find` (from Task 1, returning `None` for `"auto_resume_on_restart"`).
- Produces: `crate::feature_gates::AUTO_RESUME_ON_RESTART_FLAG`, `RuntimeAttachments.auto_resume_gate: crate::feature_gates::FeatureGate`, and `production_attachments(...).auto_resume_gate` wired to `crate::feature_gates::always_on()`.

- [ ] **Step 1: Delete `auto_resume_gate.rs` and update `lib.rs`**

1. Delete `yi-agent-rs/crates/yi-agent-app-server/src/auto_resume_gate.rs`.
2. In `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`, remove:
```rust
/// 重启自动续跑运行中会话（`auto_resume_on_restart`）的实时开关判定。
pub mod auto_resume_gate;
```

- [ ] **Step 2: Add `AUTO_RESUME_ON_RESTART_FLAG` and graduation guard test in `feature_gates.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`:
1. Update the module doc comment to list `重启自动续跑（[`AUTO_RESUME_ON_RESTART_FLAG`]）` alongside `KANBAN_FLAG`, `SIDE_CONVERSATION_FLAG`, and `SESSION_MESSAGING_FLAG` as graduated default features.
2. Add the historical constant in the `Flag 常量` section:
```rust
/// 重启自动续跑开关的历史键名，仅用于守住它不再回到实验注册表。
pub const AUTO_RESUME_ON_RESTART_FLAG: &str = "auto_resume_on_restart";
```
3. Add the unit test inside `mod tests`:
```rust
    #[test]
    fn auto_resume_on_restart_is_no_longer_an_experimental_flag() {
        assert_eq!(AUTO_RESUME_ON_RESTART_FLAG, "auto_resume_on_restart");
        assert!(
            yi_agent_flags::find(AUTO_RESUME_ON_RESTART_FLAG).is_none(),
            "auto_resume_on_restart graduated to a default feature and must not be in the experimental registry"
        );
    }
```

- [ ] **Step 3: Switch `production_attachments` to `feature_gates::always_on()` and add unit test**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/startup.rs`:
1. Line 78: replace:
```rust
        auto_resume_gate: crate::auto_resume_gate::from_process_environment(),
```
with:
```rust
        auto_resume_gate: crate::feature_gates::always_on(),
```
2. Inside `mod tests`, add:
```rust
    #[test]
    fn production_attachments_enables_auto_resume_by_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let theme = crate::theme_tool::ThemeHandle::new(dir.path().to_path_buf());
        let attachments = production_attachments(theme, None, dir.path().to_path_buf());
        assert!(
            crate::feature_gates::is_enabled(Some(&attachments.auto_resume_gate)),
            "auto_resume_on_restart is a default-on formal feature in production"
        );
    }
```

- [ ] **Step 4: Migrate production types and clean up stale comments**

1. `yi-agent-rs/crates/yi-agent-app-server/src/server.rs:361-365`:
```rust
    /// 重启自动续跑开关（已转正为默认功能）。保留**判定函数**形态而非 `bool`：
    /// 生产构造点统一调 [`crate::feature_gates::always_on`]，测试注入
    /// [`crate::feature_gates::constant`] 或 `Arc<AtomicBool>` 验证关闭态与实时翻转。
    pub(crate) auto_resume_gate: crate::feature_gates::FeatureGate,
```
2. `yi-agent-rs/crates/yi-agent-app-server/src/server/auto_resume.rs`:
   - Line 7: update module doc comment to remove experimental flag wording (note it is a default-on formal feature, gated via `FeatureGate` for test isolation).
   - Line 23: replace `use crate::auto_resume_gate::AutoResumeGate;` with `use crate::feature_gates::FeatureGate;`.
   - Line 128: replace `pub(crate) auto_resume_gate: &'a AutoResumeGate,` with `pub(crate) auto_resume_gate: &'a FeatureGate,`.
3. `yi-agent-rs/crates/yi-agent-app-server/src/active_session_ledger.rs:7`:
   - Replace ``[`crate::auto_resume_gate::AutoResumeGate`]`` with ``[`crate::feature_gates::FeatureGate`]``.
4. `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`:
   - Line 139: update doc comment on `active_ledger` to remove stale claim that writes are gated by `AutoResumeGate` (writes are unconditional; `auto_resume_gate` only controls boot-time resume).
   - Lines 800-801: replace `// 进程意外重启后自动续跑。写盘受 \`auto_resume_gate\` 门控（关闭时 no-op）。` with `// 进程意外重启后自动续跑。写盘无条件落盘，重启续跑默认开启。`.

- [ ] **Step 5: Migrate test references from `auto_resume_gate` to `feature_gates`**

In all five test files, replace `crate::auto_resume_gate::AutoResumeGate` with `crate::feature_gates::FeatureGate` and `crate::auto_resume_gate::constant` with `crate::feature_gates::constant`:
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs` (lines 888, 897, 924, 1326, 1368, 3126, 3571)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/auto_resume.rs` (all `crate::auto_resume_gate::constant` calls)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs` (lines 319, 413)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs` (line 109)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` (line 7723)

- [ ] **Step 6: Verify no stale `auto_resume_gate` module references remain and run tests**

Run (from `yi-agent-rs/`):
```bash
! grep -rn "auto_resume_gate::" crates/
cargo nextest run --all-features -p yi-agent-app-server -E 'test(feature_gates) | test(auto_resume) | test(production_attachments)'
```
Expected: grep exits 0 (no matches), and all matched `yi-agent-app-server` tests PASS.

- [ ] **Step 7: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): enable auto_resume_on_restart by default via feature_gates"
```

---

### Task 3: Sync project management documentation and run final gate

**Files:**
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: completed changes from Task 1 and Task 2.
- Produces: up-to-date project management docs and a green `just ci-fast` run.

- [ ] **Step 1: Update `docs/project-management/yi-agent-flags.md`**

Add a section `## 重启自动续跑转正默认功能（spec 2027-01-02-auto-resume-on-restart-default-feature-design）` (matching the format of `session_messaging` and `collapsible_turn_process`) recording that `auto_resume_on_restart` graduated on 2027-01-02, with verifiable criteria (`cargo nextest run --all-features -p yi-agent-flags` and `graduated_flags_are_not_re_registered`), and mark the earlier `重启自动续跑实验开关` heading as `(历史，2027-01-02 已毕业)`.

- [ ] **Step 2: Update `docs/project-management/yi-agent-app-server.md`**

Add a section recording the 2027-01-02 graduation: `auto_resume_gate.rs` converged into `feature_gates.rs` (`AUTO_RESUME_ON_RESTART_FLAG`), `startup.rs::production_attachments` wired to `feature_gates::always_on()` (`release` and `dev` both enabled by default), with verifiable test criteria.

- [ ] **Step 3: Update `docs/project-management/README.md`**

Recalculate and update the `[x]` item counts for `yi-agent-flags` and `yi-agent-app-server` (and total count if present) so they match the actual checkbox counts in those files.

- [ ] **Step 4: Run formatting and `just ci-fast`**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all
just ci-fast
```
Expected: PASS (fmt, targeted clippy, `test-affected`, `secret-check` all green).

- [ ] **Step 5: Commit docs**

```bash
git add docs/project-management/
git commit -m "docs(progress): record auto_resume_on_restart graduation to default feature"
```
