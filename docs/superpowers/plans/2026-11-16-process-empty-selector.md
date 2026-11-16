# Process empty selector fix implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox syntax for tracking.

**Goal:** Treat empty optional process selectors as omitted while preserving exactly-one validation for nonempty selectors, and audit adjacent Process paths.

**Architecture:** Normalize only blank selector values at the shared `selector_from_args` boundary. Preserve nonblank values verbatim, the manager's lookup semantics, and OpenAI-compatible object schemas. Confirm additional defects independently before making changes.

**Tech Stack:** Rust, serde_json, Tokio, cargo/nextest, just.

## Global Constraints

- All changes on `fix/process-empty-selector` in `.worktrees/process-empty-selector`.
- No dependency additions or live API calls.
- Run `cargo fmt --all` and `just ci` before commit and after merge.

### Task 1: Selector contract

**Files:** `yi-agent-rs/crates/yi-agent-tools/src/process/tools.rs` (implementation and tests).
**Interface:** `selector_from_args(Option<String>, Option<String>) -> Result<ProcessSelector, String>`.

- [x] Run existing `process::tools::tests::` tests for baseline.
- [x] Extend `process_selector_argument_contract` with both orientations of empty/whitespace placeholders for read and kill. Keep missing/both blank/both nonblank inputs rejected, with status/pid/ready unchanged. Include the reported `{name: "selector-contract", process_id: "", cursor: 0, max_bytes: 18000}` read shape.
- [x] Run `cargo test -p yi-agent-tools --lib process::tools::tests::process_selector_argument_contract -- --exact`; expect exactly-one failure before normalization.
- [x] Before matching, filter both options with `value.trim().is_empty()`; retain original nonblank strings. Update descriptions to state empty/whitespace selectors are treated as omitted.
- [x] Re-run tests above plus `cargo test -p yi-agent-tools --test process_selector_request_contract`.

### Task 2: Adjacent audit and release gates

**Files:** `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs`, `yi-agent-rs/crates/yi-agent-app-server/src/rpc/process.rs`, corresponding tests; `docs/project-management/yi-agent-tools.md`, index and bug list as appropriate.

- [x] Review independent read-only audits of manager lifecycle/output and RPC/frontend arguments.
- [x] For each confirmed additional issue, first write and run a failing regression test, then minimally fix it and re-run the relevant crate tests. Record unrelated speculative findings without claiming them fixed.
- [x] Update module completion criteria and index counts.
- [x] Run `cargo fmt --all`, targeted tests, and independent diff review (including RPC follow-up review; no blocking findings).
- [x] Obtain a passing complete `just ci` run. On latest baseline `54e5b523`, 6,523 normal and 50 slow tests plus all gates passed (exit 0). Final audit used local advisory cache after online retries failed; see audit document for the qualification.
- [x] Commit with `fix: normalize blank process selectors` (`6e54268d`), merge with `git merge --no-ff fix/process-empty-selector` (`5e52fae9`), and re-run complete `just ci` on `main` (exit 0). User explicitly requested the merge. Final worktree/branch cleanup follows the documentation-only verification-record merge; no further code changes or recompilation are needed.

### Task 3: Unblock required integration without bypassing CI

- [x] Preserve own worktree changes and fast-forward the branch to latest `main` (`54e5b523`), then restore changes without conflicts.
- [x] Reproduce baseline audit failure and precisely upgrade existing `quinn-proto` to 0.11.19 and `quinn-udp` to 0.5.16; remove five covered old quinn-proto exemptions and add none.
- [x] Confirm `just audit` returns 0 and default resolved dependency MSRV remains 1.89 (updated packages require 1.85); no `rust-version` bump needed.
- [x] Record the upgrade in the CI module and synchronize index counts.
- [x] Confirm full pre-merge CI and post-merge CI pass before final completion (both exit 0; each includes 6,523 normal and 50 slow tests). Both final audits used the established local advisory-cache fallback after online retries failed; see audit document for the qualification.
