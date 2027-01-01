# Phase 3: Slow Test Long-Tail Speedup & `rust-lld` Linker A/B Verification Design Spec

**Date:** 2027-01-01
**Status:** Approved for Implementation
**Depends On:** Phase 2 (`2027-01-01-ci-concurrency-and-worktree-hygiene`)
**Scope:** Phase 3 of the 3-phase Kanban CI & Merge Efficiency roadmap (Phase 1 -> Phase 2 -> Phase 3)

---

## 1. Problem Statement & JUnit Evidence

Analysis of the real full-workspace test report `yi-agent-rs/target/nextest/ci/junit.xml` (6,568 tests, 2,095.01s cumulative test CPU time) reveals that wall-clock `just test` latency is dominated by a small set of artificial sleeps, hardcoded production timeouts in tests, `python3` cold-start storms in plugin fixtures, redundant multi-megapixel debug image generation, and a 29.15s serial test group:

| Rank | Baseline | Suite | Test Function | Root Cause |
|---:|---:|---|---|---|
| 1 | 35.713s | `yi-agent-runtime` | `supervise::tests::a_slow_description_does_not_block_later_supervision` | `supervise.rs:608` passes hardcoded `30s` `describe_timeout` (originally padded for concurrent `python3` cold starts) |
| 2 | 31.399s | `yi-agent-store::runtime_ipc` | `a_wait_longer_than_the_client_deadline_still_completes` | `runtime_ipc.rs:4091` sleeps `31_000ms` to cross the 30s `CLIENT_REQUEST_TIMEOUT` |
| 3 | 22.229s | `yi-agent-tools` | `fs::view_image::tests::view_image_omits_image_with_note_when_budget_unreachable` | Debug `opt-level=0` 3000×2000 noisy PNG + `budget=1` exhausting the entire downscale ladder |
| 4 | 20.624s | `yi-agent-supervisors` | `refresh::tests::a_cancelled_batch_keeps_earlier_successes` | `PluginFixture` uses `exec python3` for `manifest`, causing a process storm under concurrency |
| 5 | 19.973s | `yi-agent-supervisors` | `refresh::tests::cancelled_refresh_does_not_start_the_next_plugin` | Same (`fixture.rs:208`) |
| 6 | 18.137s | `yi-agent-supervisors` | `refresh::describe::tests::describe_drains_large_streams_without_a_false_timeout` | Same; spawns 2 `python3` fixtures back-to-back |
| 7 | 17.457s | `yi-agent-tools` | `fs::view_image::tests::encode_within_budget_omits_when_unreachable` | Debug 2000×1500 noisy PNG + `budget=1` |
| 8 | 15.839s | `yi-agent-supervisors::supervisor` | `a_childs_exit_is_recorded_once_not_once_per_tick` | `spawn-supervisor` serial group + 20×50ms sleep polling |
| 9–14, 16 | 14.59–15.05s ×7 | `yi-agent-supervisors` | `refresh::tests::*` & `describe::tests::*` (76 tests = **227.68s**) | `PluginFixture` invokes `python3` even for simple `manifest` responses |
| 15 | 14.799s | `yi-agent-app-server` | `rpc::thread::fs::tests::import_external_overwrite_replaces_existing_dir_and_enforces_limits` | Creates and deletes 10,100 real APFS files (`fs.rs:3001-3007`) to exceed `MAX_IMPORT_ENTRIES` |
| 17 | 11.764s | `yi-agent-tools` | `fs::view_image::tests::view_image_label_notes_degradation` | Repeated debug 3000×2000 noisy PNG generation |
| 18 | 10.840s | `yi-agent-tools` | `fs::view_image::tests::encode_within_budget_shrinks_oversize_photo` | Same |
| 19 | 10.829s | `yi-agent-tools` | `image_downscale::tests::downscales_a_large_image_within_the_edge_cap` | Generates 3000×3000 (9 MP) PNG to test 1024px cap |
| 20 | 10.754s | `yi-agent-relay` | `tests::a_slow_app_is_disconnected_after_the_delivery_deadline` | `src/lib.rs:202` hardcodes `APP_SEND_TIMEOUT = 10s` |
| 21 | 10.505s | `yi-agent-subagent::attach_lifecycle` | `a_peer_that_never_binds_fails_instead_of_retrying_forever` | `src/attach.rs:734` hardcodes `PEER_START_TIMEOUT = 10s` |
| 22 | 10.037s | `yi-agent-app-server` | `broadcast::tests::a_stalled_ws_is_removed_after_fast_clients_receive_the_critical_frame` | `src/broadcast.rs:408` hardcodes `WS_SEND_TIMEOUT = 10s` |
| 23 | 10.036s | `yi-agent-app-server` | `broadcast::tests::directed_reply_evicts_only_a_stalled_ws` | `src/broadcast.rs:457` hardcodes `WS_SEND_TIMEOUT = 10s` |
| Critical path | 29.15s (8 serial) | `yi-agent::kanban_daemon_liveness` | `nextest.toml` `spawn-kanban-liveness` (`max-threads = 1`) | Minimum `--interval-secs 1` (1s granularity) + hardcoded `2s` `BoardDaemon::probe()` timeout |

In addition, incremental link latency on large binaries (`yi-agent`, `yi-agent-app-server` test binaries) has never been benchmarked against `rust-lld` (`-Clinker-features=+lld`, supported natively by `rustc 1.98.1`), leaving potential link-time savings unmeasured.

---

## 2. Non-Negotiable Quality Invariants (Zero Semantic Regression)

1. **Zero test deletion and zero assertion weakening**: Every test listed above must continue to test the exact same failure mode, boundary condition, and invariant.
2. **Production default constants remain unchanged**:
   - `PRODUCTION_DESCRIBE_TIMEOUT = 15s` (`yi-agent-supervisors`)
   - `CLIENT_REQUEST_TIMEOUT = 30s`, `REPLY_BUDGET_SLACK = 15s` (`yi-agent-store`)
   - `MAX_IMPORT_ENTRIES = 10_000`, `MAX_IMPORT_BYTES` (`yi-agent-app-server`)
   - `WS_SEND_TIMEOUT = 10s` (`yi-agent-app-server`)
   - `APP_SEND_TIMEOUT = 10s` (`yi-agent-relay`)
   - `PEER_START_TIMEOUT = 10s` (`yi-agent-subagent`)
   - `DEFAULT_PROBE_TIMEOUT = 2s` and `--interval-secs` CLI behavior (`yi-agent-kanban-runner`)
   - Every refactored constant must have an explicit unit test asserting its production default value.
3. **No new serial-group concurrency hazards**: Keep `spawn-supervisor` and `spawn-kanban-liveness` at `max-threads = 1` in `yi-agent-rs/.config/nextest.toml`.
4. **Evidence-gated linker adoption**: `rust-lld` may only be enabled on a target platform if reproducible A/B benchmarks prove **>= 15%** median link speedup on incremental debug build or test binary link (without >3% regression on the other), AND full `just ci`, `just msrv-check`, `scripts/check-release-targets.sh` (including `cargo zigbuild`), and platform artifact checks (`codesign --verify --strict`, `dsymutil --verify`, `strip`, `--version` on macOS; ELF/`ldd`/`--version` on Linux) all pass cleanly.

---

## 3. Detailed Design

### 3.1 Pure In-Memory & IPC Timeout / Limit Injection

1. **`yi-agent-relay` (`crates/yi-agent-relay/src/lib.rs`)**:
   - Add private field `app_send_timeout: Duration` to `Relay`.
   - `Relay::new()` initializes `app_send_timeout: APP_SEND_TIMEOUT` (10s).
   - Add `#[cfg(test)] fn with_app_send_timeout(timeout: Duration) -> Self`.
   - `fan_out_to_apps` (L202) uses `tokio::time::timeout(self.app_send_timeout, sink.send(frame))`.
   - Update `a_slow_app_is_disconnected_after_the_delivery_deadline` to use `Relay::with_app_send_timeout(Duration::from_millis(50))` and assert `APP_SEND_TIMEOUT == Duration::from_secs(10)`.
   - Expected: **10.75s -> ~0.08s**.

2. **`yi-agent-app-server` (`src/broadcast.rs` & `src/rpc/thread/fs.rs`)**:
   - **`broadcast.rs`**:
     - Add private field `ws_send_timeout: Duration` to `Broadcaster`.
     - `Broadcaster::new()` initializes `ws_send_timeout: WS_SEND_TIMEOUT` (10s).
     - Add `#[cfg(test)] fn with_ws_send_timeout(timeout: Duration) -> Self`.
     - `broadcast_await` (L408) and `reply` (L457) read `self.ws_send_timeout`.
     - Update both `*stalled_ws*` tests to use `Broadcaster::with_ws_send_timeout(Duration::from_millis(50))` and assert `WS_SEND_TIMEOUT == Duration::from_secs(10)`.
     - Expected: **20.07s -> ~0.15s** (2 tests).
   - **`rpc/thread/fs.rs`**:
     - Extract `import_external_inner_with_limits(..., max_bytes: u64, max_entries: usize)`; production `import_external_inner` delegates with `(MAX_IMPORT_BYTES, MAX_IMPORT_ENTRIES)`.
     - In `import_external_overwrite_replaces_existing_dir_and_enforces_limits`, keep the sparse-file byte-limit check (`set_len(MAX_IMPORT_BYTES + 1)`), test entry-limit rejection via `import_external_inner_with_limits(..., MAX_IMPORT_BYTES, 20)` with 3 dirs × 8 files = 28 entries, and assert `MAX_IMPORT_ENTRIES == 10_000`.
     - Expected: **14.80s -> ~0.05s**.

3. **`yi-agent-subagent` (`src/attach.rs` & `tests/attach_lifecycle.rs`)**:
   - Add `#[doc(hidden)] pub fn ensure_owned_runtime_with_peer_timeout(..., peer_start_timeout: Duration)` in `src/attach.rs`; `ensure_owned_runtime_with_binding` delegates with `PEER_START_TIMEOUT` (10s).
   - Update `a_peer_that_never_binds_fails_instead_of_retrying_forever` to call `ensure_owned_runtime_with_peer_timeout(..., Duration::from_millis(250))` and assert `waited >= 250ms && waited < 5s`.
   - Add unit test in `src/attach.rs` asserting `PEER_START_TIMEOUT == Duration::from_secs(10)`.
   - Expected: **10.51s -> ~0.30s**.

4. **`yi-agent-store` (`src/ipc/client.rs` & `tests/runtime_ipc.rs`)**:
   - Extract `pub fn reply_budget_with(request: &IpcRequest, default_timeout: Duration, slack: Duration) -> Duration` and `pub fn send_request_with_budget_policy(..., default_timeout: Duration, slack: Duration)` in `src/ipc/client.rs`.
   - Production `reply_budget` and `send_request_with_version` delegate with `(CLIENT_REQUEST_TIMEOUT, REPLY_BUDGET_SLACK)`.
   - Update `a_wait_longer_than_the_client_deadline_still_completes` to use `default_timeout = 200ms`, `slack = 150ms`, `WaitAgent { timeout_ms: Some(2_000) }`, and a `450ms` server delay (strictly `> 200ms` default deadline, within `2_150ms` extended budget), plus assertions verifying production `reply_budget(&Ping) == 30s` and `reply_budget(&WaitAgent(120s)) == 135s`.
   - Expected: **31.40s -> ~0.55s**.

### 3.2 Image Test Fixture Caching & Equivalent Boundary Sizing (`yi-agent-tools`)

- **`crates/yi-agent-tools/src/fs/view_image.rs`**:
  - Optimize `write_noisy_png` to populate a contiguous `Vec<u8>` buffer via `RgbImage::from_raw` and share encoded fixture bytes via `OnceLock<Vec<u8>>`.
  - Use minimal equivalent boundary dimensions that still trigger the exact same production code paths:
    - `encode_within_budget_omits_when_unreachable` & `view_image_omits_image_with_note_when_budget_unreachable` (`budget = 1`): `128×96` noisy PNG (488x fewer pixels; every valid PNG/JPEG is >100 bytes so it still exhausts the entire ladder and returns `Omitted`).
    - `encode_within_budget_shrinks_oversize_photo` & `view_image_label_notes_degradation` (`budget = 256 KiB`): shared `OnceLock` `1024×768` noisy PNG (~2.3 MiB raw PNG > 256 KiB budget, still forces JPEG degradation).
    - `encode_within_budget_keeps_png_for_screenshots`: `2100×400` solid PNG with black line (still `> HIGH_MAX_DIMENSION = 2048`, 14.3x fewer pixels, preserves `image/png` assertion).
    - `encode_within_budget_jpeg_source_never_becomes_png`: `800×600` noisy JPEG with `budget = 64 KiB` (still triggers JPEG degradation without converting to PNG).
- **`crates/yi-agent-tools/src/image_downscale.rs`**:
  - `downscales_a_large_image_within_the_edge_cap` & `repeated_calls_hit_the_cache`: `1100×1100` (still `> 1024` edge cap, 7.4x / 3.3x fewer pixels).
- Expected: **85.94s -> ~4.5s** across 8 tests.

### 3.3 Process-Based Slow Tests (`yi-agent-supervisors`, `yi-agent-runtime`, `kanban_daemon_liveness`)

1. **Pure POSIX `/bin/sh` `manifest` & `hold` in `PluginFixture` (`crates/yi-agent-supervisors/src/refresh/describe/fixture.rs`)**:
   - All `refresh::tests::*` and `refresh::describe::tests::*` only invoke the `manifest` verb (never `run`, which binds an `AF_UNIX` socket).
   - Route `<name>.sh` so `manifest` and `hold` execute directly in POSIX `/bin/sh` (zero `python3` startup), covering all modes (`small`, `hang`, `nonzero`, `invalid_utf8`, `noisy` using a pre-generated 2 MiB file, `continuous` using a 4 KiB chunk, `eof_live` closing fds `1>&- 2>&-`, `inherited` / `inherited_closed` spawning `sh "$0" hold &`).
   - Keep `exec python3 <helper.py> <config.json> "$@"` exclusively for the `run` verb.
   - Expected: `yi-agent-supervisors` lib 76 tests **227.68s -> ~15s**.

2. **`yi-agent-runtime/src/supervise.rs:608` & `yi-agent-supervisors/tests/supervisor.rs:861`**:
   - In `a_slow_description_does_not_block_later_supervision`, reduce test `describe_timeout` from `30s` to `1s` (now that `manifest` is pure `/bin/sh` taking <15ms), keeping the `20s` outer ceiling for load safety and asserting `PRODUCTION_DESCRIBE_TIMEOUT == 15s`. Expected: **35.71s -> ~1.5s**.
   - In `a_childs_exit_is_recorded_once_not_once_per_tick`, reduce the 20-iteration dedup sleep from `50ms` to `5ms` (`restart_backoff_ms` remains `60_000ms`). Expected: **15.84s -> ~1.5s**.

3. **`yi-agent::kanban_daemon_liveness` (`yi-agent-kanban-runner/src/{client,cli}.rs` & `yi-agent/tests/{support/kanban_daemon,kanban_daemon_liveness}.rs`)**:
   - In `client.rs`: add `pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2)`, store `probe_timeout: Duration` on `BoardDaemon` (`BoardDaemon::new` uses `DEFAULT_PROBE_TIMEOUT`), and add `BoardDaemon::with_probe_timeout(socket, probe_timeout)`.
   - In `cli.rs` (`KanbanVerb::Run`): add hidden internal test flags `#[arg(long = "interval-ms", hide = true, conflicts_with = "interval_secs")]` and `#[arg(long = "probe-timeout-ms", hide = true)]` (invisible in `--help` and unused in production).
   - In `tests/support/kanban_daemon.rs`: spawn the real `yi-agent` binary with `--interval-ms 100 --probe-timeout-ms 250`, preserving real process spawning and real Unix socket probing while compressing the 8-test serial critical path from **29.15s -> ~4.5s**.

### 3.4 `rust-lld` Linker A/B Benchmark & Gated Adoption

1. **Benchmark Script (`yi-agent-rs/scripts/bench-linker.sh` + `scripts/test_bench_linker.sh`)**:
   - Uses isolated `CARGO_TARGET_DIR="$MANIFEST_DIR/target/bench-linker/<variant>"` (auto-cleaned unless `--keep-target`).
   - Compares `default` (empty `RUSTFLAGS`) vs `lld` (`RUSTFLAGS="-Clinker-features=+lld"`).
   - Verifies `rustc -C help` supports `linker-features` and `rust-lld` exists in sysroot (exits 2 cleanly if missing).
   - Runs 1 warmup + N iterations (default 3) taking median wall-clock time across 3 workloads:
     1. Incremental debug build (`cargo build -p yi-agent`, safely toggling a comment line in a verified-clean file restored via `trap EXIT`).
     2. Incremental test binary link (`cargo test --no-run --lib -p yi-agent-app-server`).
     3. Release build (`cargo build --release -p yi-agent`) + platform artifact integrity checks:
        - macOS: `file`, ad-hoc `codesign --force --sign -` + `codesign --verify --strict --verbose=2`, `strip -x`, `dsymutil` + `dsymutil --verify`, `<bin> --version`.
        - Linux: `file`, `ldd`, `<bin> --version`.
   - Emits a Markdown table with `default median`, `lld median`, `speedup (%)`, `artifact check`, and `PASS/FAIL (>= 15% threshold)` verdict.
2. **Adoption Decision Gate**:
   - **Pass**: `>= 15%` median speedup on incremental debug build OR test binary link (with `<= 3%` regression on the other), AND `just ci`, `just msrv-check`, `scripts/check-release-targets.sh` (including `cargo zigbuild --target x86_64-unknown-linux-gnu`), and artifact checks all pass -> enable ONLY for the qualified target triple in `yi-agent-rs/.cargo/config.toml` (or via CI env `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` if `.cargo/config.toml` conflicts with macOS `cargo zigbuild`).
   - **Fail / Below Threshold** (e.g., if Apple `ld-prime` is already within 15% of `ld64.lld` or signing/dSYM/MSRV regresses): keep default linker on that platform, retain `scripts/bench-linker.sh` for future toolchain upgrades, and record exact benchmark numbers and decision rationale in `docs/dev-ops.md`.

---

## 4. Expected Cumulative Impact

| Scope | Before (`junit.xml`) | Expected After | Reduction |
|---|---:|---:|---:|
| Target slow tests + serial critical path | **481.85s** | **~28.13s** | **-453.7s (-94%)** |
| Single slowest test wall-clock | **35.71s** | **<10s** | **>-70%** |
| `spawn-kanban-liveness` serial critical path | **29.15s** | **~4.50s** | **-24.6s (-85%)** |
| Linker (`rust-lld`) | Unmeasured | Gated at >=15% speedup | Evidence-driven |
