# Process tools audit and regression evidence (2026-11-16)

## Request and root cause

Reported call: `process_read({cursor: 0, max_bytes: 18000, name: "kanban-agent-probe", process_id: ""})` failed with `provide exactly one of process_id or name`.

`process/tools.rs::selector_from_args` previously counted `Some("")` as a supplied selector. Existing argument-contract tests intentionally rejected empty placeholders. This is a runtime validation bug under the requested tolerant contract, not evidence of a provider schema conversion bug. The tool schema remains an OpenAI-compatible object with `required: []`.

## Implemented and regression-tested

1. Read/kill count only nonblank selectors. Omitted, null, empty, and whitespace-only placeholders do not conflict with the other selector. Both meaningful selectors still fail, even if they refer to the same process. No meaningful selector still fails. Meaningful values are preserved verbatim, including spaces in names. Wrong JSON types still fail deserialization.
2. Start normalizes blank optional names to absent and an empty readiness pattern to absent. Nonempty whitespace readiness patterns remain meaningful substrings; `ready_timeout_sec: 0` remains legal. Required empty commands and invalid `on_exit` policies remain errors.
3. Incremental read computes `data_lost` from the requested cursor, not the already-adjusted window start. Both stdout and stderr trimming are tested. Before the fix, reading retained `cd` after discarding `ab` reported `truncated: false`.
4. Manager rejects `max_bytes: 0` for snapshots and incremental reads, protecting RPC as well as tool entrypoints. Before the fix, snapshot reads returned empty data and incremental reads could return a non-advancing cursor.
5. Process RPC uses typed pagination deserialization. Negative, fractional, or string cursors and invalid byte budgets return `invalid_params` rather than silently switching to snapshots/defaults. Optional null values retain omitted semantics (three successful RPC snapshot cases tested); read/kill reject blank process ids as missing.
6. Readiness deadlines use checked addition. Unrepresentable timeouts are rejected before reserving/spawning a child. Before the fix, `u64::MAX` produced Tokio's `overflow when adding duration to instant` panic.

Red/green commands:

- `cargo test -p yi-agent-tools --lib process::tools::tests::process_selector_argument_contract -- --exact`: failed at exactly-one validation before normalization; passed after.
- `cargo test -p yi-agent-tools --lib process::manager::tests::manager_read_`: new loss and zero-budget tests failed before fixes; passed after.
- `cargo test -p yi-agent-tools --lib process_start_ignores_blank_optional_strings`: failed at empty-name rejection before the fix; passed after.
- `cargo test -p yi-agent-tools --lib process_start_rejects_overflowing_readiness_timeout_before_spawn`: failed on a caught task panic before the fix; passed after; asserts no child was spawned.
- `cargo test -p yi-agent-app-server --all-features --lib process_list_and_read_observe_the_managers_the_factory_handed_over`: negative cursor returned a successful snapshot before the fix; all six malformed pagination cases rejected after.

Latest targeted verification: `cargo test -p yi-agent-tools --lib process::` 43 passed; `cargo test -p yi-agent-tools --test process_selector_request_contract` 1 passed (Anthropic/chat/responses HTTP request boundaries); `cargo test -p yi-agent-app-server --all-features --lib server::tests::process::process_` 6 passed. No live LLM requests were made.

## Full CI and review evidence

`cargo fmt --all`, `git diff --check`, and CI's `clippy --all-targets --all-features -- -D warnings` passed. Independent implementation review and RPC follow-up review found no blocking issues; the requested blank-id and optional-null RPC coverage was added and passed.

- Initial `just ci` (`target/process-fix-ci.log`): 6,519 passed, 1 failed, 41 skipped. Failure: `yi-agent-runtime::side_conversation::resources::tests::side_cleanup_failure_keeps_the_slot_and_a_retry_can_finish_it` observed `slots_in_use == 1` after successful retry rather than 0 (`resources/tests.rs:332`). An isolated rerun passed. This does not prove the full CI passed or establish the failure's cause.
- Second `just ci`, after RPC coverage (`target/process-fix-ci-final.log`): 6,514 passed, 7 failed, 41 skipped, exit 100. Five `frontend_runtime_lease` tests failed waiting for a guardian control socket (`frontend_runtime_lease.rs:218`); the store watchdog test `a_minute_maintenance_tick_terminates_an_over_budget_attempt` failed its active-lease precondition; `managed_channel_authority::a_released_client_cannot_open_a_channel` failed business registration with connection refused. Other worktrees were compiling/testing at the time. Concurrency is suspected, not established; neither their processes nor this patch's assertions were changed.
- Third complete run (`target/process-fix-ci-bounded.log`): `NEXTEST_TEST_THREADS=4 just ci`, with unchanged test scope and no added retries. All 6,521 normal tests passed (41 skipped) in 334.490s; all 50 slow-group tests passed in 0.474s. Formatting, lint, build, bindings, script checks and Rust 1.89 MSRV verification passed. The final dependency audit failed with exit 1, so **the complete CI did not pass**.
- Blocking audit findings: `quinn-proto 0.11.16` has RUSTSEC-2026-0523 and RUSTSEC-2026-0524 (advised >=0.11.19); `quinn-udp 0.5.15` has RUSTSEC-2026-0538 (advised >=0.5.16,<0.6.0 or >=0.6.3). `rustix` and `chacha20` also produced two allowed warnings, not the blocking failures. No ignore entries were added.
- Baseline verification: `main` at `bd42a09c` also failed `just audit` with the same three vulnerabilities (exit 1, `target/process-fix-main-audit.log`). Both trees have identical SHA-256 hashes for `Cargo.lock` (`f7c402205b1b1257887b1777857868756971fdec712a3062204bc9630b855fd0`), `.cargo/audit.toml` (`1325a2c9eccf86d37b53469b15808cc3a20d86189a649330e7180b245d4ab197`) and `scripts/audit-deps.sh` (`041ef2a56a226e6f7246beb9969bee1cc1f2d7f30cf8f4b597b7b879421b49ca`). This patch did not change any dependencies or weaken the audit gate.

At that checkpoint, release was blocked by the baseline dependency audit and the uncommitted branch/worktree was retained. No binaries were replaced or restarted.

### Follow-up: explicit request to merge into main

The user subsequently requested integration into `main` and asked whether the original bug has unit tests. The branch was fast-forwarded to current `main` (`54e5b523`) before restoring its own changes; no Process source/test conflicts occurred. The original selector regression remains in `process/tools.rs::process_selector_argument_contract` and was verified red/green above.

To satisfy the project's green-CI-before-commit requirement rather than bypass it, only existing package versions `quinn-proto` (0.11.16 → 0.11.19) and `quinn-udp` (0.5.15 → 0.5.16) were precisely updated. Cargo also re-resolved some existing platform dependency edges; no new package versions were introduced. Five quinn-proto exemptions covered by 0.11.19 were removed from `.cargo/audit.toml`; no exemptions were added. `just audit` returned 0. The default resolved graph's highest MSRV remains 1.89 (`rusqlite`/`aes`); both updated packages declare 1.85, so the workspace's `rust-version = "1.89"` remains accurate.

Complete pre-merge CI on `54e5b523` (`target/process-fix-premerge-ci.log`) finished with `CI passed`, exit 0: 6,523 normal tests passed (41 skipped) in 225.027s, all 50 slow tests passed, Rust 1.89 MSRV and all other gates passed. `process_selector_argument_contract` explicitly appears as PASS; test-count guard reports 1,652 baseline and 1,653 scheduled app-server tests. **Audit qualification:** the final audit could not update the advisory database after a retry and used the existing 1,509-advisory local cache (`--no-fetch --stale`) under the project's pre-existing fallback policy. It reported only the two allowed rustix/chacha20 warnings. This is not a claim of a successful latest-online-advisory check. Implementation commit `6e54268d` was merged into `main` with `--no-ff` as `5e52fae9`; the two commits have identical file trees (no conflict-resolution changes). Complete post-merge `NEXTEST_TEST_THREADS=4 just ci` on that `main` tree (`yi-agent-rs/target/process-fix-postmerge-ci.log`) also finished with `CI passed`, exit 0: all 6,523 normal tests passed (41 skipped) in 222.815s and all 50 slow tests passed in 0.455s; MSRV and other gates passed. The original selector regression again explicitly appears as PASS. The final audit again used the local advisory cache after online retries failed, reporting only the same two allowed warnings; the qualification above still applies. Historical raw logs are retained in the main checkout's ignored `yi-agent-rs/target/process-fix-evidence/` directory before worktree cleanup. The subsequent verification-record merge is documentation-only and does not change the tested code or build configuration.

## Additional audit findings not fixed in this patch

These are source-level findings, not claimed live reproductions. They require separate deterministic regressions and lifecycle/frontend work; they are tracked in `docs/bug-list.md`.

- **Managed waiter/kill race:** `ProcessManager::spawn_waiter` takes a managed child out of the record across `try_exit().await`; a concurrent kill can observe no child/no local pid, set Killed and return without terminating the guardian-owned group. Consider cloning `ManagedWatcher` under the lock and polling without removing the authoritative child. Also inspect start/kill before reservation completion. Need a guardian response barrier test, not a fabricated local-child fixture.
- **IPC error is not exit proof:** managed `SpawnedChild::try_exit` maps `Err(_)` to `Some(None)`, causing an Exited status although a failed IPC roundtrip does not prove the group exited. Termination similarly ignores guardian termination errors. Need explicit error propagation/status policy and a failing guardian channel regression.
- **Frontend kill rejection:** `ProcessDetail` awaits `onKill` after setting its submitted flag, with no catch; App's callback uses try/finally without catch. A rejected RPC can escape the event handler and leave confirmation disabled. Need a component rejection/retry test and visible error treatment.

Other reviewed boundaries: duplicate names, bounded output buffers, readiness subscription/lag handling, shutdown policies, permission metadata, and provider schema transmission. Unknown-thread process/list returning an empty list and kill on a terminal process being a no-op are intentional, not bugs. `into_managed` rebuilds an empty table; the current bootstrap call is on a fresh manager, so this is an API precondition concern, not a demonstrated current-path failure. No speculative task scheduling/reader-drain observations are claimed fixed.

## Deployment scope

Changes were merged into `main` as `5e52fae9` and passed complete post-merge CI. This patch does not replace binaries or restart the running desktop/daemon. The running session retains its old tool definitions and implementation until a controlled rebuild/deploy/restart.
