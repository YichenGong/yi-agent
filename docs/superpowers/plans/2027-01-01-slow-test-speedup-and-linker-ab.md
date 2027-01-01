# Phase 3: Slow Test Long-Tail Speedup & `rust-lld` Linker A/B Verification Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate ~454s of cumulative test time and compress the full-workspace `just test` critical path (from 35.7s single-test / 29.2s serial group to <10s / ~4.5s) with zero semantic regression, and run an evidence-gated A/B benchmark of `rust-lld` (`-Clinker-features=+lld`) before conditional adoption.

**Architecture:** Refactor slow tests across 7 Rust crates (`yi-agent-relay`, `yi-agent-app-server`, `yi-agent-subagent`, `yi-agent-store`, `yi-agent-tools`, `yi-agent-supervisors`, `yi-agent-runtime`, `yi-agent-kanban-runner` + `yi-agent`) via injectable test-only durations/limits, cached boundary image fixtures, pure POSIX `/bin/sh` manifest fixtures, and hidden millisecond probe/interval test flags. Add an isolated `yi-agent-rs/scripts/bench-linker.sh` benchmark with artifact integrity verification and a strict >=15% adoption gate.

**Tech Stack:** Rust, Cargo nextest, POSIX `/bin/sh`, Bash, Python 3, Just, macOS `codesign`/`dsymutil`/`strip`.

## Global Constraints

- Depends on Phase 2 (`2027-01-01-ci-concurrency-and-worktree-hygiene`) already merged into `main`.
- **Zero semantic regression**: never delete a test, never weaken an assertion, and never alter any production default timeout or limit constant. Every refactored constant must have an explicit unit test asserting its production default value.
- Keep `spawn-supervisor` and `spawn-kanban-liveness` at `max-threads = 1` in `yi-agent-rs/.config/nextest.toml`.
- Enable `rust-lld` on a target triple ONLY if `scripts/bench-linker.sh` proves >= 15% median speedup (<= 3% regression on sibling workload) AND `just ci`, `just msrv-check`, `scripts/check-release-targets.sh`, and platform artifact integrity checks all pass.
- Commit messages follow conventional commits (first line <= 72 chars), no `Co-Authored-By: Claude ...`.

---

### Task 1: Pure In-Memory & IPC Timeout / Limit Injection (`relay`, `app-server`, `subagent`, `store`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-relay/src/lib.rs:33,60-90,193-225,590-621`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs:18,136-142,392-460,754-781,835-859`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs:2968-3018`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs:636-640,720-760`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_lifecycle.rs:1334-1368`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/client.rs:3-33,110-160`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs:4043-4123`

- [ ] **Step 1: Inject `app_send_timeout` in `yi-agent-relay/src/lib.rs`**

1. Add private field `app_send_timeout: Duration` to `Relay`, initialized to `APP_SEND_TIMEOUT` in `Relay::new()`.
2. Add `#[cfg(test)] fn with_app_send_timeout(timeout: Duration) -> Self`.
3. Replace `APP_SEND_TIMEOUT` in `fan_out_to_apps` (L202) with `self.app_send_timeout`.
4. Update `a_slow_app_is_disconnected_after_the_delivery_deadline` to construct `Relay::with_app_send_timeout(Duration::from_millis(50))` and add `assert_eq!(APP_SEND_TIMEOUT, Duration::from_secs(10));`.
5. Verify: `cd yi-agent-rs && just test-crate yi-agent-relay` (confirm target test runs in <0.5s).

- [ ] **Step 2: Inject `ws_send_timeout` and `max_entries` in `yi-agent-app-server`**

1. In `src/broadcast.rs`:
   - Add private field `ws_send_timeout: Duration` to `Broadcaster`, initialized to `WS_SEND_TIMEOUT` in `Broadcaster::new()`.
   - Add `#[cfg(test)] fn with_ws_send_timeout(timeout: Duration) -> Self`.
   - Replace `WS_SEND_TIMEOUT` in `broadcast_await` (L408) and `reply` (L457) with `self.ws_send_timeout`.
   - Update `a_stalled_ws_is_removed_after_fast_clients_receive_the_critical_frame` and `directed_reply_evicts_only_a_stalled_ws` to use `Broadcaster::with_ws_send_timeout(Duration::from_millis(50))` and assert `WS_SEND_TIMEOUT == Duration::from_secs(10)`.
2. In `src/rpc/thread/fs.rs`:
   - Extract `import_external_inner_with_limits(..., max_bytes: u64, max_entries: usize)` and have `import_external_inner` delegate with `(MAX_IMPORT_BYTES, MAX_IMPORT_ENTRIES)`.
   - In `import_external_overwrite_replaces_existing_dir_and_enforces_limits`, keep the sparse-file `MAX_IMPORT_BYTES + 1` check, replace the 10,100-file loop with 3 dirs × 8 files (28 entries) against `import_external_inner_with_limits(..., MAX_IMPORT_BYTES, 20)`, and assert `MAX_IMPORT_ENTRIES == 10_000`.
3. Verify: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(stalled_ws) | test(import_external_overwrite)'` (all 3 tests <0.5s).

- [ ] **Step 3: Inject `peer_start_timeout` in `yi-agent-subagent`**

1. In `src/attach.rs`:
   - Add `#[doc(hidden)] pub fn ensure_owned_runtime_with_peer_timeout(..., peer_start_timeout: Duration)` and have `ensure_owned_runtime_with_binding` delegate with `PEER_START_TIMEOUT`.
   - Add unit test `peer_start_timeout_production_default_is_ten_seconds` asserting `PEER_START_TIMEOUT == Duration::from_secs(10)`.
2. In `tests/attach_lifecycle.rs:1334-1368`:
   - Update `a_peer_that_never_binds_fails_instead_of_retrying_forever` to call `ensure_owned_runtime_with_peer_timeout(..., Duration::from_millis(250))` and assert `waited >= Duration::from_millis(250) && waited < Duration::from_secs(5)`.
3. Verify: `cd yi-agent-rs && just test-crate yi-agent-subagent`.

- [ ] **Step 4: Inject `reply_budget_with` policy in `yi-agent-store`**

1. In `src/ipc/client.rs`:
   - Extract `pub fn reply_budget_with(request: &IpcRequest, default_timeout: Duration, slack: Duration) -> Duration` and `pub fn send_request_with_budget_policy(..., default_timeout: Duration, slack: Duration)`.
   - Have `reply_budget` and `send_request_with_version` delegate with `(CLIENT_REQUEST_TIMEOUT, REPLY_BUDGET_SLACK)`.
2. In `tests/runtime_ipc.rs:4043-4123`:
   - Update `a_wait_longer_than_the_client_deadline_still_completes` to use `default_timeout = Duration::from_millis(200)`, `slack = Duration::from_millis(150)`, `WaitAgent { timeout_ms: Some(2_000) }`, and server delay `Duration::from_millis(450)` (strictly `> 200ms` default deadline).
   - Assert production contract: `reply_budget(&IpcRequest::Ping) == Duration::from_secs(30)` and `reply_budget(&wait_120s) == Duration::from_secs(135)`.
3. Verify: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test runtime_ipc -E 'test(a_wait_longer_than_the_client_deadline)'` (runs in <1s).

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-relay/src/lib.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/broadcast.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs \
        yi-agent-rs/crates/yi-agent-subagent/src/attach.rs \
        yi-agent-rs/crates/yi-agent-subagent/tests/attach_lifecycle.rs \
        yi-agent-rs/crates/yi-agent-store/src/ipc/client.rs \
        yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs
git commit -m "perf(tests): inject short test timeouts and limits in relay/app-server/subagent/store"
```

---

### Task 2: Optimize Image Test Fixtures & Equivalent Boundary Sizes (`yi-agent-tools`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/view_image.rs:190-203,441-705`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/image_downscale.rs:101-135`

- [ ] **Step 1: Optimize `write_noisy_png` and add `OnceLock` fixture caching in `view_image.rs`**

1. Build raw RGB bytes in a contiguous `Vec<u8>` passed to `RgbImage::from_raw(w, h, buf)` instead of `RgbImage::from_fn`.
2. Add `OnceLock<Vec<u8>>` helpers for shared `1024×768` noisy PNG and `128×96` noisy PNG fixtures so tests write pre-encoded bytes directly to their temp paths.
3. Update the 6 heavy tests to equivalent boundary sizes while preserving every assertion:
   - `encode_within_budget_omits_when_unreachable` & `view_image_omits_image_with_note_when_budget_unreachable` (`budget = 1`): `128×96` noisy PNG.
   - `encode_within_budget_shrinks_oversize_photo` & `view_image_label_notes_degradation` (`budget = 256 KiB`): shared `1024×768` noisy PNG.
   - `encode_within_budget_keeps_png_for_screenshots`: `2100×400` solid PNG with black line (still `> HIGH_MAX_DIMENSION = 2048`).
   - `encode_within_budget_jpeg_source_never_becomes_png`: `800×600` noisy JPEG with `budget = 64 KiB`.

- [ ] **Step 2: Optimize `image_downscale.rs` boundary sizes**

Update `downscales_a_large_image_within_the_edge_cap` and `repeated_calls_hit_the_cache` from `3000×3000` / `2000×2000` to `1100×1100` (still `> 1024` edge cap; all assertions unchanged).

- [ ] **Step 3: Verify `view_image` and `image_downscale` tests**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools -E 'test(view_image) | test(image_downscale)'`
Expected: PASS, every individual test <1.5s, total <5s.

- [ ] **Step 4: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/fs/view_image.rs \
        yi-agent-rs/crates/yi-agent-tools/src/image_downscale.rs
git commit -m "perf(tools): cache and right-size image test fixtures to equivalent boundaries"
```

---

### Task 3: Eliminate `python3` Cold-Start Storm in `PluginFixture` & Speed Up `supervise` / `supervisor` Tests

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/refresh/describe/fixture.rs:15-93,205-213`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/supervise.rs:608`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs:859-862`

- [ ] **Step 1: Rewrite `manifest` and `hold` verbs of `PluginFixture` in pure POSIX `/bin/sh`**

In `yi-agent-rs/crates/yi-agent-supervisors/src/refresh/describe/fixture.rs`:
1. Pre-write static fixture payload files in `PluginFixture` setup (`body.txt`, shared 2 MiB `noisy.bin`, 4 KiB `chunk4k.bin`, mode/exit-code metadata).
2. Route `<name>.sh`:
   - `verb="${1:-run}"`
   - When `verb = "hold"`: atomically write `descendant_marker` (`printf '%s' "$$" > "$DM.tmp" && mv "$DM.tmp" "$DM"`), then `while [ -d "$ROOT" ]; do sleep 0.05; done`.
   - When `verb = "manifest"`: atomically write `marker` (`$$`), then handle all modes (`small`, `hang`, `nonzero`, `invalid_utf8`, `noisy`, `continuous`, `eof_live` with `exec 1>&- 2>&-`, `inherited`, `inherited_closed`) in pure POSIX `/bin/sh` without spawning `python3`.
   - Otherwise (`run`): keep `exec python3 "$HELPER" "$CONFIG" "$@"`.

- [ ] **Step 2: Adjust `supervise.rs:608` and `supervisor.rs:861`**

1. In `yi-agent-rs/crates/yi-agent-runtime/src/supervise.rs:608`:
   - Change `describe_timeout` in `a_slow_description_does_not_block_later_supervision` from `Duration::from_secs(30)` to `Duration::from_secs(1)` (keeping the `20s` outer ceiling).
   - Add assertion confirming `PRODUCTION_DESCRIBE_TIMEOUT == Duration::from_secs(15)`.
2. In `yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs:861`:
   - Change the 20-iteration dedup poll sleep in `a_childs_exit_is_recorded_once_not_once_per_tick` from `Duration::from_millis(50)` to `Duration::from_millis(5)` (`restart_backoff_ms` stays `60_000`).

- [ ] **Step 3: Run both crates under full concurrency and stress-verify 0 flakes**

Run: `cd yi-agent-rs && just test-crate yi-agent-supervisors && just test-crate yi-agent-runtime`
Expected: PASS, `a_slow_description_does_not_block_later_supervision` <2s, `yi-agent-supervisors` lib tests <20s total, 0 flakes.

- [ ] **Step 4: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-supervisors/src/refresh/describe/fixture.rs \
        yi-agent-rs/crates/yi-agent-runtime/src/supervise.rs \
        yi-agent-rs/crates/yi-agent-supervisors/tests/supervisor.rs
git commit -m "perf(supervisors): run plugin fixture manifest in pure sh and tighten test timeouts"
```

---

### Task 4: Compress `kanban_daemon_liveness` Serial Critical Path (29.15s -> ~4.5s)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/client.rs:7-34`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs:341-355,540-560`
- Modify: `yi-agent-rs/crates/yi-agent/tests/support/kanban_daemon.rs:95-115`
- Modify: `yi-agent-rs/crates/yi-agent/tests/kanban_daemon_liveness.rs`

- [ ] **Step 1: Add configurable `probe_timeout` to `BoardDaemon` (`client.rs`)**

1. Add `pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);`.
2. Add `probe_timeout: Duration` field to `BoardDaemon`; `BoardDaemon::new(socket)` uses `DEFAULT_PROBE_TIMEOUT`.
3. Add `pub fn with_probe_timeout(socket: PathBuf, probe_timeout: Duration) -> Self`.
4. Use `Deadline::after(self.probe_timeout)` in `probe(&self)`.
5. Add unit test asserting `DEFAULT_PROBE_TIMEOUT == Duration::from_secs(2)`.

- [ ] **Step 2: Add hidden `--interval-ms` and `--probe-timeout-ms` flags to `KanbanVerb::Run` (`cli.rs`)**

1. Add `#[arg(long = "interval-ms", hide = true, conflicts_with = "interval_secs")] interval_ms: Option<u64>` and `#[arg(long = "probe-timeout-ms", hide = true)] probe_timeout_ms: Option<u64>` to `KanbanVerb::Run`.
2. Plumb `probe_timeout: Option<Duration>` into `Args` and construct `BoardDaemon::with_probe_timeout` when present, defaulting to `BoardDaemon::new` (`2s`) when `None`.
3. Verify `--help` output does not expose the hidden flags and `--interval-secs` behavior is unchanged.

- [ ] **Step 3: Update `tests/support/kanban_daemon.rs` and `tests/kanban_daemon_liveness.rs`**

1. Change `ChildGuard::spawn` default flags from `--interval-secs 1` to `--interval-ms 100 --probe-timeout-ms 250`.
2. Keep real process spawning, real Unix socket probing, and `spawn-kanban-liveness` `max-threads = 1` in `nextest.toml`.
3. Verify 3 consecutive runs have 0 flakes and finish in <6s per run:
   ```bash
   cd yi-agent-rs && for i in 1 2 3; do cargo nextest run --all-features -p yi-agent --test kanban_daemon_liveness; done
   ```

- [ ] **Step 4: Commit Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/client.rs \
        yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs \
        yi-agent-rs/crates/yi-agent/tests/support/kanban_daemon.rs \
        yi-agent-rs/crates/yi-agent/tests/kanban_daemon_liveness.rs
git commit -m "perf(kanban): add hidden ms probe/interval test flags to speed up liveness suite"
```

---

### Task 5: `rust-lld` Linker A/B Benchmark Script, Empirical Evaluation & Gated Adoption

**Files:**
- Create: `yi-agent-rs/scripts/bench-linker.sh`
- Create: `yi-agent-rs/scripts/test_bench_linker.sh`
- Modify (ONLY if >=15% gate passes): `yi-agent-rs/.cargo/config.toml` (or CI workflow env)
- Modify: `docs/dev-ops.md` (record benchmark data & linker decision)
- Modify: `docs/project-management/ci-cd.md` & `docs/project-management/README.md`

- [ ] **Step 1: Write `yi-agent-rs/scripts/bench-linker.sh` and `yi-agent-rs/scripts/test_bench_linker.sh`**

Implement `bench-linker.sh` with:
- Flags: `--iterations <N>` (default 3), `--keep-target`, `--dry-run` (for fast self-testing).
- Pre-flight: check `rustc -C help` contains `linker-features` and sysroot contains `rust-lld` (exit 2 with clear diagnostic if unavailable); check target touch file is clean in `git status`.
- Isolated `CARGO_TARGET_DIR="$MANIFEST_DIR/target/bench-linker/{default,lld}"` cleaned up on exit unless `--keep-target`.
- 3 workloads per variant (`default` vs `lld` with `RUSTFLAGS="-Clinker-features=+lld"`):
  1. Incremental debug build (`cargo build -p yi-agent`, 1 warmup + N iterations, median via `python3`).
  2. Incremental test binary link (`cargo test --no-run --lib -p yi-agent-app-server`, 1 warmup + N iterations, median via `python3`).
  3. Release build (`cargo build --release -p yi-agent`) + platform artifact checks:
     - macOS (`Darwin`): `file`, ad-hoc `codesign --force --sign -` + `codesign --verify --strict --verbose=2`, `strip -x`, `dsymutil` + `dsymutil --verify`, `--version`.
     - Linux: `file`, `ldd`, `--version`.
- Markdown summary table and `PASS (>= 15%)` / `FAIL (< 15% or artifact error)` verdict.
- Write `test_bench_linker.sh` verifying argument parsing, `--dry-run` output, missing `rust-lld` exit code 2, and median/speedup math.

- [ ] **Step 2: Run self-test and execute real A/B benchmark on host**

Run:
```bash
chmod +x yi-agent-rs/scripts/bench-linker.sh yi-agent-rs/scripts/test_bench_linker.sh
cd yi-agent-rs && bash scripts/test_bench_linker.sh && bash scripts/bench-linker.sh --iterations 3
```
Record the exact Markdown benchmark output table.

- [ ] **Step 3: Apply the 15% decision gate**

- **If PASS (>= 15% speedup, <= 3% sibling regression, artifact checks green)**:
  - Add `[target.<host-triple>]` with `rustflags = ["-C", "linker-features=+lld"]` to `yi-agent-rs/.cargo/config.toml` (if `x86_64-unknown-linux-gnu` conflicts with `cargo zigbuild`, keep `.cargo/config.toml` free of it and document/wire via Linux CI env instead).
  - Verify `just msrv-check`, `scripts/check-release-targets.sh`, and `just ci` all pass.
- **If FAIL (< 15% speedup or any artifact/MSRV/zigbuild regression)**:
  - Do NOT enable `rust-lld` on this platform; keep `scripts/bench-linker.sh` for opt-in and future toolchain re-evaluation.
- In both outcomes, document the measured numbers and decision rationale in `docs/dev-ops.md`, and sync `docs/project-management/ci-cd.md` and `docs/project-management/README.md`.

- [ ] **Step 4: Commit Task 5**

```bash
git add yi-agent-rs/scripts/bench-linker.sh yi-agent-rs/scripts/test_bench_linker.sh \
        docs/dev-ops.md docs/project-management/ci-cd.md docs/project-management/README.md
# Add yi-agent-rs/.cargo/config.toml if created under the PASS branch
git commit -m "perf(ci): add rust-lld linker A/B benchmark and record platform decision"
```

---

### Task 6: Final Verification & Before/After JUnit Comparison

- [ ] **Step 1: Run full `cargo fmt --all && just ci` and inspect new `junit.xml` Top 20**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
python3 -c '
import xml.etree.ElementTree as ET
tree = ET.parse("target/nextest/ci/junit.xml")
cases = []
for tc in tree.findall(".//testcase"):
    cases.append((float(tc.attrib.get("time", 0)), tc.attrib.get("classname", ""), tc.attrib.get("name", "")))
cases.sort(reverse=True)
print(f"Total tests: {len(cases)}, cumulative time: {sum(c[0] for c in cases):.2f}s")
for i, (t, cls, name) in enumerate(cases[:20], 1):
    print(f"{i:2d}. {t:6.3f}s  {cls}::{name}")
'
```
Expected:
- `just ci` 100% green.
- Single slowest test < 10s (down from 35.71s).
- `kanban_daemon_liveness` serial group total < 6s (down from 29.15s).
- Zero deleted tests (total test count >= baseline 6,568).
