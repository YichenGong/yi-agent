# 503 `worker_recovering` Retry 240s Budget Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Increase the default cumulative retry window for `ProviderError::WorkerRecovering` (HTTP 503 `worker_recovering` and matching SSE code) from 110s to 240s, guarded by a hard per-turn cumulative wait cap (`worker_recovering_max_total_wait_secs: 240`).

**Architecture:** All changes live in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`. Add `worker_recovering_max_total_wait_secs` to `AgentConfig` and `RetryPolicy`, update the default retry count and backoff schedule to sum to 240s, introduce a pure `worker_recovering_next_delay` helper that enforces both retry count and cumulative wait budget, and wire cumulative wait tracking into both `think_phase` failure paths (`ConsumeOutcome::Drained` and `ConsumeOutcome::Rejected`).

**Tech Stack:** Rust (`yi-agent-core`, `tokio`, `tracing`), `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- Scope is strictly `ProviderError::WorkerRecovering` (HTTP 503 `worker_recovering` and SSE `code: "worker_recovering"`). Generic HTTP 503 and other 5xx stay on the shared retry budget (`provider_error_retry_limit = 3`, `[2, 4, 8]`s).
- Do not modify `AgentEvent::ProviderRetry`, `RetryCause`, or any RPC / desktop / TUI protocol types.
- Default values on `AgentConfig`:
  - `worker_recovering_retries: 10`
  - `worker_recovering_backoff_secs: vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35]` (nominal sum = 240s)
  - `worker_recovering_max_delay_secs: 60` (unchanged)
  - `worker_recovering_max_total_wait_secs: 240`
- Cumulative wait budget tracks completed backoff sleep duration (`Duration`) per `think_phase`, never crossing turn boundaries and never consuming `stall_retries` on exhaustion.
- Run `cargo fmt --all` and `just ci-fast` in `yi-agent-rs/` before final commit; commit messages use conventional commits (<= 72 chars, no `Co-Authored-By`).

---

### Task 1: Add `worker_recovering_max_total_wait_secs` config, defaults, and `worker_recovering_next_delay` pure helper

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:220-235` (`AgentConfig` fields)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:329-332` (`AgentConfig::default`)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:376-385` (`Debug for AgentConfig`)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:1516-1549` (`worker_recovering_next_delay`)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2111-2129` (`RetryPolicy` and `AgentConfig::retry_policy`)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:9960-9965` (struct literal test)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:12843-12915` (unit tests for delay & defaults)

**Interfaces:**
- Consumes: existing `worker_recovering_delay(attempt: u16, schedule: &[u64], max_delay_secs: u64, retry_after_secs: Option<u64>, jitter_factor: f64) -> std::time::Duration`
- Produces:
  - `AgentConfig::worker_recovering_max_total_wait_secs: u64` (default `240`)
  - `RetryPolicy::worker_recovering_max_total_wait_secs: u64`
  - `fn worker_recovering_next_delay(attempt: u16, max_retries: u16, waited: std::time::Duration, schedule: &[u64], max_delay_secs: u64, max_total_wait_secs: u64, retry_after_secs: Option<u64>, jitter_factor: f64) -> Option<std::time::Duration>`

- [ ] **Step 1: Write failing unit tests for new defaults and `worker_recovering_next_delay`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`, update the default assertions in `worker_recovering_delay_respects_jitter_retry_after_and_60s_cap` (around line 12906) and add a new test `worker_recovering_next_delay_enforces_240s_total_wait_budget` right after it:

```rust
        // The AgentConfig defaults documented by the plan.
        let defaults = AgentConfig::default();
        assert_eq!(defaults.worker_recovering_retries, 10);
        assert_eq!(
            defaults.worker_recovering_backoff_secs,
            vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35]
        );
        assert_eq!(defaults.worker_recovering_max_delay_secs, 60);
        assert_eq!(defaults.worker_recovering_max_total_wait_secs, 240);
        assert!(!defaults.stream_resilience.enabled);
        assert!(defaults.stream_resilience_gate.is_none());
    }

    #[test]
    fn worker_recovering_next_delay_enforces_240s_total_wait_budget() {
        use std::time::Duration;

        let defaults = AgentConfig::default();
        let schedule = &defaults.worker_recovering_backoff_secs;
        let max_retries = defaults.worker_recovering_retries;
        let max_delay = defaults.worker_recovering_max_delay_secs;
        let max_total = defaults.worker_recovering_max_total_wait_secs;

        // 1. Nominal schedule (jitter 1.0, no Retry-After) runs 10 attempts totalling 240s.
        let mut waited = Duration::ZERO;
        for attempt in 1..=max_retries {
            let d = super::worker_recovering_next_delay(
                attempt, max_retries, waited, schedule, max_delay, max_total, None, 1.0,
            )
            .expect("within both count and 240s total budget");
            waited += d;
        }
        assert_eq!(waited, Duration::from_secs(240));
        assert_eq!(
            super::worker_recovering_next_delay(
                max_retries + 1,
                max_retries,
                waited,
                schedule,
                max_delay,
                max_total,
                None,
                1.0,
            ),
            None
        );

        // 2. Positive jitter (1.2) clamps the final wait so cumulative time never exceeds 240s.
        let mut waited = Duration::ZERO;
        let mut attempts = 0u16;
        for attempt in 1..=max_retries {
            if let Some(d) = super::worker_recovering_next_delay(
                attempt, max_retries, waited, schedule, max_delay, max_total, None, 1.2,
            ) {
                waited += d;
                attempts += 1;
            } else {
                break;
            }
        }
        assert_eq!(waited, Duration::from_secs(240));
        assert!(attempts < max_retries, "positive jitter exhausts 240s before 10 attempts");

        // 3. Repeated Retry-After: 60 stops after 4 waits (240s) even though max_retries is 10.
        let mut waited = Duration::ZERO;
        let mut delays = Vec::new();
        for attempt in 1..=max_retries {
            match super::worker_recovering_next_delay(
                attempt,
                max_retries,
                waited,
                schedule,
                max_delay,
                max_total,
                Some(60),
                1.0,
            ) {
                Some(d) => {
                    waited += d;
                    delays.push(d);
                }
                None => break,
            }
        }
        assert_eq!(delays, vec![Duration::from_secs(60); 4]);
        assert_eq!(waited, Duration::from_secs(240));

        // 4. max_total_wait_secs == 0 disables retries immediately.
        assert_eq!(
            super::worker_recovering_next_delay(
                1, max_retries, Duration::ZERO, schedule, max_delay, 0, None, 1.0,
            ),
            None
        );

        // 5. Zero-second test schedule stays bounded by max_retries without tripping total cap.
        for attempt in 1..=3u16 {
            assert_eq!(
                super::worker_recovering_next_delay(
                    attempt, 3, Duration::ZERO, &[0], max_delay, max_total, None, 1.0,
                ),
                Some(Duration::ZERO)
            );
        }
        assert_eq!(
            super::worker_recovering_next_delay(
                4, 3, Duration::ZERO, &[0], max_delay, max_total, None, 1.0,
            ),
            None
        );
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(worker_recovering_)'
```
Expected: FAIL to compile (`worker_recovering_max_total_wait_secs` and `worker_recovering_next_delay` not found).

- [ ] **Step 3: Implement config fields, defaults, `RetryPolicy` plumbing, and `worker_recovering_next_delay`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:

1. Add `worker_recovering_max_total_wait_secs` right after `worker_recovering_max_delay_secs` on `AgentConfig` (around line 233):
```rust
    /// Hard cap (seconds) on cumulative backoff sleep across all
    /// `worker_recovering` retries within a single `think_phase`. `0` disables
    /// `worker_recovering` retries.
    pub worker_recovering_max_total_wait_secs: u64,
```

2. Update `AgentConfig::default()` (around line 329):
```rust
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35],
            worker_recovering_max_delay_secs: 60,
            worker_recovering_max_total_wait_secs: 240,
```

3. Update `Debug for AgentConfig` (around line 384):
```rust
            .field(
                "worker_recovering_max_total_wait_secs",
                &self.worker_recovering_max_total_wait_secs,
            )
```

4. Add `worker_recovering_next_delay` right after `worker_recovering_delay` (around line 1543):
```rust
/// Compute the next `worker_recovering` backoff delay while enforcing both the
/// retry-count ceiling and the per-turn cumulative wait ceiling.
///
/// Returns `None` when either `attempt` exceeds `max_retries` or `waited` has
/// already reached `max_total_wait_secs` (including `max_total_wait_secs == 0`).
/// Otherwise returns the delay clamped to the remaining cumulative budget.
#[allow(clippy::too_many_arguments)]
fn worker_recovering_next_delay(
    attempt: u16,
    max_retries: u16,
    waited: std::time::Duration,
    schedule: &[u64],
    max_delay_secs: u64,
    max_total_wait_secs: u64,
    retry_after_secs: Option<u64>,
    jitter_factor: f64,
) -> Option<std::time::Duration> {
    if attempt == 0 || attempt > max_retries {
        return None;
    }
    let max_total = std::time::Duration::from_secs(max_total_wait_secs);
    let remaining = max_total.checked_sub(waited)?;
    if remaining.is_zero() {
        return None;
    }
    let raw = worker_recovering_delay(
        attempt,
        schedule,
        max_delay_secs,
        retry_after_secs,
        jitter_factor,
    );
    Some(raw.min(remaining))
}
```

5. Add `worker_recovering_max_total_wait_secs: u64` to `RetryPolicy` and `AgentConfig::retry_policy` (around lines 2115 and 2127).

6. Update the explicit `AgentConfig { ... }` literal in unit tests (around line 9961) to include:
```rust
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![5, 10, 15, 20, 30, 30, 30, 30, 35, 35],
            worker_recovering_max_delay_secs: 60,
            worker_recovering_max_total_wait_secs: 240,
```

7. Update the two existing tests that assert the default `ProviderRetry.max` value (lines 12983 and 13044) from `6` to `10`.

- [ ] **Step 4: Run tests to verify Task 1 passes**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(worker_recovering_)'
```
Expected: PASS (all `worker_recovering_*` tests pass).

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): raise worker_recovering default budget to 240s"
```

---

### Task 2: Wire cumulative wait budget enforcement and observability into `think_phase`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:1958-2012` (`wait_for_worker_recovering`)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:2946-2950` (`think_phase` state)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:3023-3044` (`ConsumeOutcome::Drained` branch)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:3135-3155` (`ConsumeOutcome::Rejected` branch)
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:13125+` (async integration tests)

**Interfaces:**
- Consumes: `worker_recovering_next_delay`, `RetryPolicy::worker_recovering_max_total_wait_secs`
- Produces: updated `wait_for_worker_recovering(ctx, turn, attempt, delay, waited, retry_after_secs, policy) -> RetryWait`

- [ ] **Step 1: Write failing async tests for cumulative wait cap exhaustion in `think_phase`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`, right after `worker_recovering_budget_exhaustion_is_terminal_and_does_not_consume_stall_retries` (around line 13130), add two async tests covering both `max_total_wait_secs == 0` (immediate termination on pre-stream rejection and mid-stream error) and exhaustion after cumulative wait reaches `max_total_wait_secs`:

```rust
    /// When `worker_recovering_max_total_wait_secs` is `0`, `think_phase`
    /// terminates immediately without emitting `ProviderRetry` or consuming
    /// the shared `stall_retries` budget.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_recovering_zero_total_wait_budget_terminates_immediately() {
        let worker_error = || ProviderError::WorkerRecovering {
            retry_after_secs: Some(5),
            message: "503: worker_recovering".into(),
        };
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            Err(worker_error()),
            Ok(vec![
                ProviderEvent::TextDelta("should-not-run".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![0],
            worker_recovering_max_total_wait_secs: 0,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(calls.calls(), 1, "no retry when total wait budget is 0s");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ProviderRetry { .. })),
            "must not announce ProviderRetry when total wait budget is 0s: {events:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Error(AgentError::Provider(
                    ProviderError::WorkerRecovering { .. }
                )))
            ),
            "must terminate with the original WorkerRecovering error: {events:?}"
        );
    }

    /// Once cumulative `worker_recovering` sleep reaches
    /// `worker_recovering_max_total_wait_secs`, further `WorkerRecovering`
    /// failures (whether pre-stream or mid-stream) terminate immediately even
    /// when `worker_recovering_retries` still has remaining count.
    #[tokio::test(flavor = "multi_thread")]
    async fn worker_recovering_total_wait_cap_stops_retries_before_count_limit() {
        let worker_error = || ProviderError::WorkerRecovering {
            retry_after_secs: Some(5),
            message: "503: worker_recovering".into(),
        };
        let provider = Arc::new(ScriptedResultProvider::new(vec![
            // Attempt 1: pre-stream 503 — clamped to max_total_wait_secs (1s).
            Err(worker_error()),
            // Attempt 2: mid-stream 503 — cumulative wait is now 1s == cap,
            // so this must terminate immediately.
            Ok(vec![ProviderEvent::StreamError(worker_error())]),
            // Never reached.
            Ok(vec![
                ProviderEvent::TextDelta("should-not-run".into()),
                ProviderEvent::Stop {
                    reason: StopReason::EndTurn,
                },
            ]),
        ]));
        let calls = provider.clone();
        let config = AgentConfig {
            worker_recovering_retries: 10,
            worker_recovering_backoff_secs: vec![5, 10, 15],
            worker_recovering_max_delay_secs: 60,
            worker_recovering_max_total_wait_secs: 1,
            ..fast_stall_config()
        };
        let mut agent = Agent::new(provider, Arc::new(ToolRegistry::new()), config);

        let events = collect_events_async(agent.run("hi".into()).await.unwrap()).await;

        assert_eq!(
            calls.calls(),
            2,
            "1 clamped retry then terminal once total wait budget is exhausted"
        );
        let retries: Vec<(u16, u16)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ProviderRetry { attempt, max, .. } => Some((*attempt, *max)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retries,
            vec![(1, 10)],
            "only one retry before 1s total wait budget runs out: {retries:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AgentEvent::Error(AgentError::Provider(
                    ProviderError::WorkerRecovering { .. }
                )))
            ),
            "must terminate with WorkerRecovering once total wait cap is hit: {events:?}"
        );
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(worker_recovering_zero_total_wait_budget_terminates_immediately) | test(worker_recovering_total_wait_cap_stops_retries_before_count_limit)'
```
Expected: FAIL (currently `think_phase` only checks `worker_recovering_retries < policy.worker_recovering_retries` and ignores `worker_recovering_max_total_wait_secs`).

- [ ] **Step 3: Update `wait_for_worker_recovering` and both `think_phase` branches**

1. Update `wait_for_worker_recovering` (around line 1966) to accept precomputed `delay: std::time::Duration` and `waited: std::time::Duration`, and log `waited_ms` and `max_total_wait_secs`:

```rust
async fn wait_for_worker_recovering(
    ctx: &RunContext<'_>,
    turn: u32,
    attempt: u16,
    delay: std::time::Duration,
    waited: std::time::Duration,
    retry_after_secs: Option<u64>,
    policy: &RetryPolicy,
) -> RetryWait {
    let max = policy.worker_recovering_retries;
    tracing::warn!(
        turn,
        worker_recovering = true,
        attempt,
        max,
        delay_ms = delay.as_millis() as u64,
        delay_secs = delay.as_secs(),
        waited_ms = waited.as_millis() as u64,
        max_total_wait_secs = policy.worker_recovering_max_total_wait_secs,
        retry_after_secs = ?retry_after_secs,
        "provider is recovering a worker; retrying after dedicated backoff"
    );
    if ctx
        .tx
        .send(AgentEvent::ProviderRetry {
            attempt,
            max,
            idle_secs: 0,
            cause: RetryCause::ServerError,
        })
        .await
        .is_err()
    {
        return RetryWait::Stopped;
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => RetryWait::Retry,
        _ = ctx.cancel_token.cancelled() => {
            info!(turn, "agent loop cancelled during worker_recovering backoff");
            abort_run(ctx.tx, ctx.inbox, ctx.session).await;
            RetryWait::Stopped
        }
    }
}
```

2. In `think_phase` (around line 2948), add:
```rust
    let mut worker_recovering_retries: u16 = 0;
    let mut worker_recovering_waited = std::time::Duration::ZERO;
```

3. Update the `ConsumeOutcome::Drained` branch (around line 3025):
```rust
                // 1. `worker_recovering`: dedicated budget (count + cumulative
                //    wait cap), never touches `stall_retries`.
                if let StreamEnd::Failed(ProviderError::WorkerRecovering {
                    retry_after_secs, ..
                }) = &attempt.end
                    && let Some(delay) = worker_recovering_next_delay(
                        worker_recovering_retries.saturating_add(1),
                        policy.worker_recovering_retries,
                        worker_recovering_waited,
                        &policy.worker_recovering_backoff_secs,
                        policy.worker_recovering_max_delay_secs,
                        policy.worker_recovering_max_total_wait_secs,
                        *retry_after_secs,
                        worker_recovering_jitter(),
                    )
                {
                    worker_recovering_retries += 1;
                    match wait_for_worker_recovering(
                        ctx,
                        turn,
                        worker_recovering_retries,
                        delay,
                        worker_recovering_waited,
                        *retry_after_secs,
                        &policy,
                    )
                    .await
                    {
                        RetryWait::Retry => {
                            worker_recovering_waited =
                                worker_recovering_waited.saturating_add(delay);
                            continue;
                        }
                        RetryWait::Stopped => return ThinkOutcome::Stopped,
                    }
                }
```

4. Update the `ConsumeOutcome::Rejected` branch (around line 3135):
```rust
                if let ProviderError::WorkerRecovering {
                    retry_after_secs, ..
                } = &error
                    && let Some(delay) = worker_recovering_next_delay(
                        worker_recovering_retries.saturating_add(1),
                        policy.worker_recovering_retries,
                        worker_recovering_waited,
                        &policy.worker_recovering_backoff_secs,
                        policy.worker_recovering_max_delay_secs,
                        policy.worker_recovering_max_total_wait_secs,
                        *retry_after_secs,
                        worker_recovering_jitter(),
                    )
                {
                    drop(lease);
                    worker_recovering_retries += 1;
                    match wait_for_worker_recovering(
                        ctx,
                        turn,
                        worker_recovering_retries,
                        delay,
                        worker_recovering_waited,
                        *retry_after_secs,
                        &policy,
                    )
                    .await
                    {
                        RetryWait::Retry => {
                            worker_recovering_waited =
                                worker_recovering_waited.saturating_add(delay);
                            continue;
                        }
                        RetryWait::Stopped => return ThinkOutcome::Stopped,
                    }
                }
```

- [ ] **Step 4: Run targeted tests and fast CI gate**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all
cargo nextest run --all-features -p yi-agent-core -E 'test(worker_recovering_)'
just ci-fast
```
Expected: All `worker_recovering_*` tests pass and `just ci-fast` is green.

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): enforce 240s cumulative wait cap for worker_recovering"
```
