# Health-notification test repair (`runtime_settings`)

Date: 2026-11-19
Branch: `fix/provider-response-retry` (HEAD `753992e3`)
Scope: TEST-ONLY. One file changed:
`yi-agent-rs/crates/yi-agent-app-server/src/server/tests/runtime_settings.rs` (+215 / -29,
sha256 `52daf43c180f05242f38e74ad26b702c8fd4c734501d9ddab9a2584937276656`).
No production change: the diff of `yi-agent-app-server/src/server/transport/notifications.rs`
is empty, as is the diff of `yi-agent-runtime/src/live_settings.rs`.

## Symptom

`a_health_regression_is_broadcast_even_with_no_changed_keys` failed intermittently in full CI at
the empty-key-set assertion: expected `changed_keys: []`, observed `["agent.max_turns"]`.
Base health evidence was 40/40 green, so the failure was never reproduced against pristine `main`
and is not claimed to be a production flake.

## Actual mechanism

Two independent clocks are involved:

1. **Snapshot clock** — the observer publishes settings snapshots; `binding.live.published()` is a
   read-only diagnostic view of the latest one.
2. **Frame clock** — the pump (`server/transport/notifications.rs`) emits `settings/changed` only
   when `differs()` (revision | origin | health) and pushes frames onto the client's queue.

The old test dequeued the *next* frame and only afterwards asked "is the published snapshot
degraded?", looping while it was not. That pairs a frame with a snapshot by arrival order, not by
identity. A content frame still sitting in the queue can therefore be returned while the snapshot
has already moved on to degraded.

Crucially, **revision cannot discriminate**: when the file is corrupted, content rolls back to the
last good value, so the health-only frame carries the *same* revision as the stale content frame.
Only the payload distinguishes them — the health frame has an empty key set, the content frame has
`["agent.max_turns"]`. This equality is now asserted in the test rather than assumed.

## The fix (test-side only)

- Baseline `{"agent": {"max_turns": 4}}` is written **before** the harness is built, so the pump
  adopts it as its own baseline. (Writing the baseline over RPC does not work: this process's
  `commit()` calls `notify()` only, never `notify_external()`, so the pump's baseline never
  advances and no zero-key frame exists at all.)
- A real external edit 4 -> 5 emits a content frame that is **left queued** for the main client.
  A second, non-reliable `hub.register` client is used as a **non-destructive probe** to fence that
  the pump really emitted the frame; reading the probe never consumes the main client's copy and can
  never return `Closed` to kill the pump.
- The file is then corrupted. The test waits for the snapshot to be published as `Degraded`
  **before** touching the queue, which pins the failing interleaving deterministically.
- Frame selection is now by the frame's **own payload** — empty `changed_keys` **and** the recorded
  healthy revision — under **one absolute 4s deadline** shared with the pre-dequeue health wait.
  Two separate 4s budgets would total 8s, long enough for the 10s keepalive tick (which also calls
  `refresh()`) to satisfy the wait, letting a disconnected observer pass. 4s can only be met by the
  1s observe period.
- All strong assertions are retained: empty key set, revision unmoved, published health degraded,
  final retained `agent.max_turns == 5`.

New helpers: `next_notification_where_within` (single deadline + payload predicate),
`wait_for_published_health` (deadline is now a parameter), `probe_settings_changed`.

## Evidence

Commands ran from `yi-agent-rs/` with the absolute helper
`.superpowers/sdd/2026-11-19-provider-response-retry-impl/clean-env.sh` plus
`LC_ALL=C TMPDIR=/tmp NEXTEST_TEST_THREADS=4` and the stable toolchain PATH.

| Run | Command | Result |
|---|---|---|
| Deterministic RED, old selection logic + final fixture | `cargo nextest run --all-features -p yi-agent-app-server -E 'test(a_health_regression_is_broadcast_even_with_no_changed_keys)'` | 5/5 FAIL, exit 100 (`logs/mutation-a-old-selection.log`) — `left: ["agent.max_turns"]`, `right: []` |
| Same, final test file present | same | 5/5 FAIL, exit 100 (`logs/mutation-a-final.log`) |
| Mutation B: production suppresses health-only frames | same | FAIL in bound, exit 100 (`logs/mutation-b-final.log`) — `no matching settings/changed frame within 2.992573917s` |
| Health case repeated | same, 40 iterations | PASS=40 FAIL=0 (`logs/health-case-40x-final.log`) |
| Filtered suite | `-E 'test(runtime_settings)'` | 14/14 passed (`logs/runtime-settings-filter.log`) |
| Crate suite | `-p yi-agent-app-server` | 1655 passed, 7 skipped, exit 0 (`logs/crate-suite-final.log`) |
| Full CI (final authority) | `just ci` | exit 0, `CI passed`, 6592/6592 passed, 41 skipped, bindings 50/50 (`logs/full-ci.log`, `.exit` = `0`) |

Both mutation logs end with `exit=100`; the production file was restored afterwards and its diff is
empty.

## Honest chronology and scope of what is proven

- The **root cause of the original full-CI failure is not proven for the old RPC fixture.** That
  fixture issued `settings/read` (id 40) and could suppress the empty frame entirely, and the base
  build passed health 40/40 — the bad interleaving was never reproduced on unmodified `main`.
- What **is** proven: the final external 4 -> 5 probe demonstrates a stale queued content frame
  that shares its revision with the health frame, and the old selection logic turned red
  deterministically (5/5, exit 100) against that fixture. Together these establish a
  **queue-pairing** defect in the test's frame/snapshot pairing, and that the new payload-selected,
  single-deadline selection is required and sufficient for this fixture.
- Proving the old fixture could suppress the empty frame is a *different* claim and is not made
  here; no production defect is claimed either.

## Log chronology caveat

`logs/runtime-settings-filter.log` (22:36), `logs/crate-suite.log` (22:38) and `logs/just-ci.log`
(22:46) were produced against intermediate versions of the test; `just-ci.log` is green but is not
final authority. `logs/full-ci.log` (22:53, exit 0) is the **final authority** and was run on the
exact product tree that is being committed. `logs/health-case-40x.log` and
`logs/mutation-b-suppress-health-frame.log` are earlier fixtures and are superseded by their
`-final` counterparts.
