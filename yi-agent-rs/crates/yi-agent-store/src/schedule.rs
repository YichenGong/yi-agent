//! Effective runtime and scheduled-session policy values.

use std::fmt;

use chrono::{DateTime, Local, Utc};
use croner::parser::{CronParser, Seconds};
use serde::{Deserialize, Serialize};
use yi_agent_core::live_settings::DEFAULT_SUBAGENT_WIND_DOWN_SECS;
use yi_agent_core::subagent::task::{BudgetKind, TaskState, TimeoutKind};
use yi_agent_core::{ChildWriteMode, SubagentRole, SubagentTimeoutPolicy};

/// A validated user-facing schedule. The expression always uses standard
/// five-field cron; the parser is explicitly configured to reject seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleDefinition {
    pub cron: String,
    pub objective: String,
    pub policy: SchedulePolicy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleDefinitionError {
    EmptyObjective,
    InvalidCron(String),
}

impl fmt::Display for ScheduleDefinitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyObjective => formatter.write_str("schedule objective must not be empty"),
            Self::InvalidCron(reason) => write!(formatter, "invalid five-field cron: {reason}"),
        }
    }
}

impl std::error::Error for ScheduleDefinitionError {}

impl ScheduleDefinition {
    pub fn new(
        cron: impl AsRef<str>,
        objective: impl Into<String>,
    ) -> Result<Self, ScheduleDefinitionError> {
        let cron = cron
            .as_ref()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let objective = objective.into().trim().to_owned();
        if objective.is_empty() {
            return Err(ScheduleDefinitionError::EmptyObjective);
        }
        parse_five_field_cron(&cron)?;
        Ok(Self {
            cron,
            objective,
            policy: SchedulePolicy::default(),
        })
    }

    pub fn next_run_after(
        &self,
        now: DateTime<Local>,
    ) -> Result<DateTime<Local>, ScheduleDefinitionError> {
        parse_five_field_cron(&self.cron)?
            .find_next_occurrence(&now, false)
            .map_err(|error| ScheduleDefinitionError::InvalidCron(error.to_string()))
    }
}

fn parse_five_field_cron(cron: &str) -> Result<croner::Cron, ScheduleDefinitionError> {
    if cron.split_whitespace().count() != 5 {
        return Err(ScheduleDefinitionError::InvalidCron(
            "expected exactly five fields (minute hour day-of-month month day-of-week)".into(),
        ));
    }
    CronParser::builder()
        .seconds(Seconds::Disallowed)
        .build()
        .parse(cron)
        .map_err(|error| ScheduleDefinitionError::InvalidCron(error.to_string()))
}

/// A classified failure reaching the runtime retry boundary. Tool callers must
/// explicitly mark a failure retryable; error text is never used as policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryFailure {
    ProviderNetwork,
    ProviderRateLimited,
    ProviderServer,
    ProviderStream,
    Tool { explicitly_retryable: bool },
    PermissionDenied,
    GitConflict,
    TestFailure,
    AuthorityDenied,
    ScopeAmbiguity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryDecision {
    RetryAfter(std::time::Duration),
    Blocked,
    Failed,
}

/// Returns a deterministic bounded retry decision. `retries_used` counts
/// prior automatic retries, while `jitter_millis` is supplied by the caller's
/// random source so this policy remains testable and restart-safe.
pub fn evaluate_retry(
    failure: RetryFailure,
    retries_used: u16,
    retry_limit: u16,
    jitter_millis: u16,
) -> RetryDecision {
    match failure {
        RetryFailure::PermissionDenied
        | RetryFailure::AuthorityDenied
        | RetryFailure::ScopeAmbiguity => RetryDecision::Blocked,
        RetryFailure::GitConflict | RetryFailure::TestFailure => RetryDecision::Failed,
        RetryFailure::Tool {
            explicitly_retryable: false,
        } => RetryDecision::Failed,
        // A 429 is throttled by the provider's rate window rather than by a transient
        // fault, so it backs off from a 5s base, caps at 60s, and adds at most 1s of
        // jitter on top. Everything else keeps the 1s base / 30s cap formula, whose
        // jitter is clamped into the headroom under the cap.
        RetryFailure::ProviderRateLimited if retries_used < retry_limit => {
            let base_millis = 5_000_u64.saturating_mul(1_u64 << retries_used.min(5));
            let capped_base_millis = base_millis.min(60_000);
            let delay_millis =
                capped_base_millis.saturating_add(u64::from(jitter_millis).min(1_000));
            RetryDecision::RetryAfter(std::time::Duration::from_millis(delay_millis))
        }
        RetryFailure::ProviderNetwork
        | RetryFailure::ProviderServer
        | RetryFailure::ProviderStream
        | RetryFailure::Tool {
            explicitly_retryable: true,
        } if retries_used < retry_limit => {
            let base_millis = 1_000_u64.saturating_mul(1_u64 << retries_used.min(5));
            let capped_base_millis = base_millis.min(30_000);
            let delay_millis = capped_base_millis
                .saturating_add(u64::from(jitter_millis).min(30_000 - capped_base_millis));
            RetryDecision::RetryAfter(std::time::Duration::from_millis(delay_millis))
        }
        _ => RetryDecision::Failed,
    }
}

/// Immutable limits applied by the daemon to one attempt. Optional ceilings
/// remain unbounded until configured by the user or a narrower project policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogLimits {
    pub max_turns: Option<u32>,
    pub max_tokens: Option<u64>,
    pub max_cost_micros: Option<u64>,
    pub max_wall_time_secs: Option<u64>,
    /// How long before `max_wall_time_secs` the attempt is told to wrap up.
    ///
    /// `None`/`Some(0)` disables the notice. Rows persisted before this field
    /// existed have no key and deserialize to `Some(300)`.
    #[serde(default = "default_wind_down_secs")]
    pub wind_down_secs: Option<u64>,
    pub max_idle_time_secs: Option<u64>,
    pub max_resource_wait_secs: Option<u64>,
    pub max_provider_retries: Option<u16>,
    pub max_tool_retries: Option<u16>,
    pub max_rework_cycles: Option<u16>,
}

impl Default for WatchdogLimits {
    fn default() -> Self {
        Self {
            max_turns: Some(5000),
            max_tokens: None,
            max_cost_micros: None,
            max_wall_time_secs: Some(2_700),
            wind_down_secs: default_wind_down_secs(),
            max_idle_time_secs: Some(300),
            max_resource_wait_secs: None,
            max_provider_retries: Some(15),
            max_tool_retries: Some(2),
            max_rework_cycles: Some(2),
        }
    }
}

/// Legacy rows without `wind_down_secs` and freshly built default limits both
/// mean the built-in 300s wind-down lead time.
fn default_wind_down_secs() -> Option<u64> {
    Some(DEFAULT_SUBAGENT_WIND_DOWN_SECS)
}

/// Builds one subagent attempt's watchdog limits from the configured timeout
/// policy: `(mode, role)` decide the wall-clock budget and the wind-down lead,
/// every other limit keeps its built-in default.
pub fn resolve_watchdog_limits(
    policy: &SubagentTimeoutPolicy,
    mode: ChildWriteMode,
    role: Option<SubagentRole>,
) -> WatchdogLimits {
    let (max_wall_time_secs, wind_down_secs) = policy.resolve(mode, role);
    WatchdogLimits {
        max_wall_time_secs,
        wind_down_secs,
        ..WatchdogLimits::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogUsage {
    pub turns: u32,
    pub tokens: u64,
    pub cost_micros: u64,
    pub provider_retries: u16,
    pub tool_retries: u16,
    pub rework_cycles: u16,
    /// 分项：provider 调用的 input tokens 之和。
    ///
    /// `tokens` 仍是 input+output（watchdog 的预算判断依赖它），分项是**额外**记录，
    /// 供会话级展示按项拆开。`serde(default)` 让本次改造前落盘的 `usage_json`
    /// （没有这些键）照样能读，读出来是 0——`usage_json` 是自由格式 JSON 文本列，
    /// 加字段不需要 schema 迁移。
    #[serde(default)]
    pub input_tokens: u64,
    /// 分项：provider 调用的 output tokens 之和。
    #[serde(default)]
    pub output_tokens: u64,
    /// 分项：provider 调用的 cache read tokens 之和。
    ///
    /// 只记 cache read：用户口径明确只关注缓存**读取**量，cache write 不统计。
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// The most recent provider error that caused a retry, as reported by the worker.
    ///
    /// 只在收到带错误摘要的 `ProviderRetry` 时更新；后来的无摘要重试不会把它清掉。
    /// `serde(default)` 让本次改造前落盘的 `usage_json`（没有这个键）照样能读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_provider_error: Option<String>,
    /// When the pre-timeout wind-down notice was recorded for this attempt.
    ///
    /// The notice is one-shot per attempt: the watchdog only evaluates
    /// `evaluate_wind_down` while this is `None`. `serde(default)` keeps
    /// `usage_json` rows written before this field readable (they read `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wind_down_sent_at: Option<DateTime<Utc>>,
}

/// 一次 watchdog 进度上报里携带的 token 分项增量。
///
/// 与 `record_watchdog_progress` 的 `token_delta` 分开：后者维持既有
/// `WatchdogUsage::tokens` 语义（input+output，供预算判断），本类型只负责分项记账。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchdogTokenDelta {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
}

/// Inputs originate in durable attempt facts. In particular,
/// `last_meaningful_at` is never advanced by generated text or repeated stdout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogObservation {
    pub attempt_started_at: DateTime<Utc>,
    pub last_meaningful_at: DateTime<Utc>,
    pub resource_wait_started_at: Option<DateTime<Utc>>,
    pub usage: WatchdogUsage,
    /// The durable task state at the moment of the scan.
    ///
    /// A queued or resource-waiting attempt is not idle and is not "running long":
    /// it is parked waiting for admission, and nothing it could report would move
    /// either clock. Judging it by wall/idle time kills healthy work that never got
    /// a chance to run; its only meaningful bound is `max_resource_wait_secs`.
    pub task_state: TaskState,
}

impl WatchdogObservation {
    /// Whether wall-clock and idle deadlines describe this attempt at all.
    ///
    /// Queue states are exempt: they are waiting for a slot, so time passing is not
    /// evidence of a stuck agent. Usage budgets and the queue deadline remain armed
    /// for them — those measure work already done and time already spent queued.
    fn is_actively_running(&self) -> bool {
        !matches!(
            self.task_state,
            TaskState::Queued | TaskState::WaitingForResource(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchdogOutcome {
    Stalled,
    TimedOut(TimeoutKind),
    BudgetExhausted(BudgetKind),
}

/// Applies deterministic bound precedence. Resource deadlines use the time a
/// request joined the queue; idle time uses only a recorded meaningful event.
pub fn evaluate_watchdog(
    limits: &WatchdogLimits,
    observation: &WatchdogObservation,
    now: DateTime<Utc>,
) -> Option<WatchdogOutcome> {
    let reached = |used: u64, limit: Option<u64>| limit.is_some_and(|limit| used >= limit);
    if reached(
        observation.usage.turns.into(),
        limits.max_turns.map(u64::from),
    ) {
        return Some(WatchdogOutcome::BudgetExhausted(BudgetKind::Turns));
    }
    if reached(observation.usage.tokens, limits.max_tokens) {
        return Some(WatchdogOutcome::BudgetExhausted(BudgetKind::Tokens));
    }
    if reached(observation.usage.cost_micros, limits.max_cost_micros) {
        return Some(WatchdogOutcome::BudgetExhausted(BudgetKind::Cost));
    }
    if reached(
        observation.usage.provider_retries.into(),
        limits.max_provider_retries.map(u64::from),
    ) {
        return Some(WatchdogOutcome::BudgetExhausted(
            BudgetKind::ProviderRetries,
        ));
    }
    if reached(
        observation.usage.tool_retries.into(),
        limits.max_tool_retries.map(u64::from),
    ) {
        return Some(WatchdogOutcome::BudgetExhausted(BudgetKind::ToolRetries));
    }
    if reached(
        observation.usage.rework_cycles.into(),
        limits.max_rework_cycles.map(u64::from),
    ) {
        return Some(WatchdogOutcome::BudgetExhausted(BudgetKind::ReworkCycles));
    }

    let elapsed = |from: DateTime<Utc>| now.signed_duration_since(from).num_seconds().max(0) as u64;
    let running = observation.is_actively_running();
    if running
        && reached(
            elapsed(observation.attempt_started_at),
            limits.max_wall_time_secs,
        )
    {
        return Some(WatchdogOutcome::TimedOut(TimeoutKind::WallClock));
    }
    // The queue deadline is what bounds a wait, so it is *not* gated on `running`:
    // it is the only clock a queued attempt is still measured against.
    if observation
        .resource_wait_started_at
        .is_some_and(|queued_at| reached(elapsed(queued_at), limits.max_resource_wait_secs))
    {
        return Some(WatchdogOutcome::TimedOut(TimeoutKind::Deadline));
    }
    if running
        && reached(
            elapsed(observation.last_meaningful_at),
            limits.max_idle_time_secs,
        )
    {
        return Some(WatchdogOutcome::Stalled);
    }
    None
}

/// Returns `Some(remaining_secs)` when a running attempt has entered its
/// pre-timeout wind-down window and still deserves the notice.
///
/// Only `TaskState::Running` is eligible: a queued or resource-waiting attempt
/// is not burning its wall clock, and the hard deadline owns
/// `elapsed >= max_wall` (the watchdog scan evaluates `evaluate_watchdog`
/// first). `usage.wind_down_sent_at` makes the notice one-shot per attempt,
/// and the lead time is clamped to half of `max_wall` so a short wall budget
/// does not fire the notice at `t = 0`.
pub fn evaluate_wind_down(
    limits: &WatchdogLimits,
    observation: &WatchdogObservation,
    now: DateTime<Utc>,
) -> Option<u64> {
    if observation.task_state != TaskState::Running {
        return None;
    }
    if observation.usage.wind_down_sent_at.is_some() {
        return None;
    }
    let max_wall = limits.max_wall_time_secs.filter(|secs| *secs > 0)?;
    let wind_down = limits.wind_down_secs.filter(|secs| *secs > 0)?;
    let effective_wd = wind_down.min(max_wall / 2);
    let elapsed = now
        .signed_duration_since(observation.attempt_started_at)
        .num_seconds()
        .max(0) as u64;
    let remaining = max_wall.checked_sub(elapsed)?;
    (elapsed < max_wall && remaining <= effective_wd).then_some(remaining)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePolicy {
    /// Conservative default for a *scheduled root* (4). This is NOT the daemon's
    /// resident capacity — that is `YI_AGENT_MAX_RESIDENT_SUBAGENTS`
    /// (`yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT`, default 64) and
    /// it is what actually admits workers. Retained because this struct is
    /// persisted inside `ScheduleDefinition`.
    pub max_resident_subagents: u16,
    pub max_turns: u32,
    pub max_wall_time_secs: u64,
    pub read_only: bool,
    pub allow_coding: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedulePriority {
    Background,
    Normal,
    High,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlapPolicy {
    Skip,
    QueueOne,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissedRunPolicy {
    Skip,
    CatchUpOnce,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulePolicy {
    pub runtime: RuntimePolicy,
    pub priority: SchedulePriority,
    pub overlap_policy: OverlapPolicy,
    pub missed_run_policy: MissedRunPolicy,
}

impl Default for SchedulePolicy {
    fn default() -> Self {
        Self {
            runtime: RuntimePolicy {
                max_resident_subagents: 4,
                max_turns: 5000,
                max_wall_time_secs: 900,
                read_only: true,
                allow_coding: false,
            },
            priority: SchedulePriority::Background,
            overlap_policy: OverlapPolicy::Skip,
            missed_run_policy: MissedRunPolicy::Skip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn limits() -> WatchdogLimits {
        WatchdogLimits {
            max_turns: Some(30),
            max_tokens: None,
            max_cost_micros: None,
            max_wall_time_secs: Some(900),
            wind_down_secs: Some(300),
            max_idle_time_secs: Some(300),
            max_resource_wait_secs: Some(60),
            max_provider_retries: Some(3),
            max_tool_retries: Some(2),
            max_rework_cycles: Some(2),
        }
    }

    fn waiting_for_resource() -> TaskState {
        TaskState::WaitingForResource(yi_agent_core::subagent::task::ResourceWait(
            "resident:global".into(),
        ))
    }

    /// A task that has been alive for a while and has not reported progress for a
    /// while: over both the wall and the idle ceiling.
    fn over_both_clocks(state: TaskState, now: DateTime<Utc>) -> WatchdogObservation {
        WatchdogObservation {
            attempt_started_at: now - Duration::seconds(1_000),
            last_meaningful_at: now - Duration::seconds(400),
            resource_wait_started_at: None,
            usage: WatchdogUsage::default(),
            task_state: state,
        }
    }

    /// The exemption is only meaningful if the same observation kills a running
    /// task: without this, the queued assertions would also pass on thresholds that
    /// were never crossed.
    #[test]
    fn queued_and_resource_waiting_tasks_are_exempt_from_wall_and_idle_clocks() {
        let now = Utc::now();
        let limits = limits();
        assert_eq!(
            evaluate_watchdog(&limits, &over_both_clocks(TaskState::Running, now), now),
            Some(WatchdogOutcome::TimedOut(TimeoutKind::WallClock)),
        );

        for state in [TaskState::Queued, waiting_for_resource()] {
            assert_eq!(
                evaluate_watchdog(&limits, &over_both_clocks(state.clone(), now), now),
                None,
                "{state:?} is waiting for admission, not running: neither the wall \
                 clock nor the idle clock may kill it",
            );
        }
    }

    /// A queued task that idles past the idle ceiling alone is still exempt, so the
    /// exemption cannot be an accident of the wall-clock ordering.
    #[test]
    fn a_queued_task_that_only_exceeds_the_idle_ceiling_is_not_stalled() {
        let now = Utc::now();
        let limits = limits();
        for state in [TaskState::Queued, waiting_for_resource()] {
            let observation = WatchdogObservation {
                attempt_started_at: now - Duration::seconds(10),
                last_meaningful_at: now - Duration::seconds(400),
                resource_wait_started_at: None,
                usage: WatchdogUsage::default(),
                task_state: state.clone(),
            };
            assert_eq!(
                evaluate_watchdog(&limits, &observation, now),
                None,
                "{state:?} must not be reported as Stalled while it waits in the queue",
            );
        }
    }

    /// The queue deadline is the check that is supposed to end a queued task's
    /// wait, so it must stay armed for exactly the states that lost the other clocks.
    #[test]
    fn queued_and_resource_waiting_tasks_still_lose_their_queue_deadline() {
        let now = Utc::now();
        let limits = limits();
        for state in [TaskState::Queued, waiting_for_resource()] {
            let mut observation = over_both_clocks(state.clone(), now);
            observation.resource_wait_started_at = Some(now - Duration::seconds(61));
            assert_eq!(
                evaluate_watchdog(&limits, &observation, now),
                Some(WatchdogOutcome::TimedOut(TimeoutKind::Deadline)),
                "{state:?} must still be bounded by max_resource_wait_secs",
            );

            observation.resource_wait_started_at = Some(now - Duration::seconds(60));
            assert_eq!(
                evaluate_watchdog(&limits, &observation, now),
                Some(WatchdogOutcome::TimedOut(TimeoutKind::Deadline)),
            );

            observation.resource_wait_started_at = Some(now - Duration::seconds(59));
            assert_eq!(
                evaluate_watchdog(&limits, &observation, now),
                None,
                "an in-budget queue wait must not be killed early",
            );
        }
    }

    /// Budget counters measure work the attempt actually did, so they stay armed
    /// regardless of state: a queued task that burned its turn budget is over budget.
    #[test]
    fn queued_tasks_are_still_bounded_by_usage_budgets() {
        let now = Utc::now();
        let limits = limits();
        let mut observation = over_both_clocks(TaskState::Queued, now);
        observation.usage.turns = 30;
        assert_eq!(
            evaluate_watchdog(&limits, &observation, now),
            Some(WatchdogOutcome::BudgetExhausted(BudgetKind::Turns)),
        );
    }

    #[test]
    fn a_running_task_is_stalled_by_idleness_and_killed_by_the_wall_clock() {
        let now = Utc::now();
        let limits = limits();
        let mut observation = over_both_clocks(TaskState::Running, now);
        observation.attempt_started_at = now - Duration::seconds(30);
        assert_eq!(
            evaluate_watchdog(&limits, &observation, now),
            Some(WatchdogOutcome::Stalled),
        );

        observation.last_meaningful_at = now - Duration::seconds(1);
        observation.attempt_started_at = now - Duration::seconds(900);
        assert_eq!(
            evaluate_watchdog(&limits, &observation, now),
            Some(WatchdogOutcome::TimedOut(TimeoutKind::WallClock)),
        );

        observation.attempt_started_at = now - Duration::seconds(899);
        assert_eq!(
            evaluate_watchdog(&limits, &observation, now),
            None,
            "an in-budget running task must survive the scan",
        );
    }

    fn retry_delay_millis(
        failure: RetryFailure,
        retries_used: u16,
        retry_limit: u16,
        jitter_millis: u16,
    ) -> u128 {
        match evaluate_retry(failure, retries_used, retry_limit, jitter_millis) {
            RetryDecision::RetryAfter(delay) => delay.as_millis(),
            other => panic!("expected a retry decision, got {other:?}"),
        }
    }

    /// 429s are throttled by the provider's own rate window, so their backoff starts
    /// at 5s, doubles, caps at 60s, and adds at most 1s of jitter on top.
    #[test]
    fn rate_limited_retries_use_a_five_second_base_sixty_second_cap_and_bounded_jitter() {
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 0, 15, 0),
            5_000
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 1, 15, 0),
            10_000
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 2, 15, 0),
            20_000
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 3, 15, 0),
            40_000
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 4, 15, 0),
            60_000,
            "the 80s base must be capped at 60s"
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 5, 15, 0),
            60_000
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 2, 15, 999),
            20_999,
            "jitter is added on top of the exponential base"
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 4, 15, 1_000),
            61_000
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderRateLimited, 4, 15, u16::MAX),
            61_000,
            "jitter is clamped to 1s, so the delay never exceeds cap + 1s"
        );
        assert_eq!(
            evaluate_retry(RetryFailure::ProviderRateLimited, 15, 15, 0),
            RetryDecision::Failed,
            "an exhausted 429 budget is not retried again"
        );
    }

    /// Non-429 transient failures keep the pre-existing 1s base / 30s cap formula
    /// byte-for-byte: jitter is clamped into the headroom under the cap.
    #[test]
    fn non_rate_limited_transient_failures_keep_their_one_second_base_and_thirty_second_cap() {
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderServer, 0, 15, 137),
            1_137
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderNetwork, 2, 15, 0),
            4_000
        );
        assert_eq!(
            retry_delay_millis(RetryFailure::ProviderStream, 5, 15, 999),
            30_000,
            "the 32s base caps at 30s and the jitter has no headroom left"
        );
    }

    /// 本次改造前落盘的 `usage_json` 没有 `last_provider_error` 这个键：`serde(default)`
    /// 让它照样能读（读到 `None`），未设置时也不回写这个键。
    #[test]
    fn legacy_watchdog_usage_json_without_last_provider_error_reads_as_none() {
        let legacy = r#"{"turns":2,"tokens":300,"cost_micros":5,"provider_retries":1,"tool_retries":0,"rework_cycles":0}"#;
        let usage: WatchdogUsage = serde_json::from_str(legacy).unwrap();
        assert_eq!(usage.provider_retries, 1);
        assert_eq!(usage.last_provider_error, None);
        assert!(
            !serde_json::to_string(&usage)
                .unwrap()
                .contains("last_provider_error"),
            "an unset last_provider_error must not appear in the serialized usage"
        );

        let with_error = WatchdogUsage {
            last_provider_error: Some("429 too many requests".into()),
            ..WatchdogUsage::default()
        };
        let round_tripped: WatchdogUsage =
            serde_json::from_str(&serde_json::to_string(&with_error).unwrap()).unwrap();
        assert_eq!(
            round_tripped.last_provider_error.as_deref(),
            Some("429 too many requests")
        );
    }

    #[test]
    fn watchdog_default_provider_retries_budget_is_fifteen() {
        assert_eq!(WatchdogLimits::default().max_provider_retries, Some(15));
    }

    #[test]
    fn evaluate_watchdog_reports_provider_retries_budget_exhausted_at_the_limit() {
        let now = Utc::now();
        let mut observation = WatchdogObservation {
            attempt_started_at: now,
            last_meaningful_at: now,
            resource_wait_started_at: None,
            usage: WatchdogUsage {
                provider_retries: 2,
                ..WatchdogUsage::default()
            },
            task_state: TaskState::Running,
        };
        let limits = limits();
        assert_eq!(evaluate_watchdog(&limits, &observation, now), None);
        observation.usage.provider_retries = 3;
        assert_eq!(
            evaluate_watchdog(&limits, &observation, now),
            Some(WatchdogOutcome::BudgetExhausted(
                BudgetKind::ProviderRetries
            )),
        );

        // The default limits must reach the same verdict at the raised budget.
        let defaults = WatchdogLimits::default();
        observation.usage.provider_retries = 14;
        assert_eq!(evaluate_watchdog(&defaults, &observation, now), None);
        observation.usage.provider_retries = 15;
        assert_eq!(
            evaluate_watchdog(&defaults, &observation, now),
            Some(WatchdogOutcome::BudgetExhausted(
                BudgetKind::ProviderRetries
            )),
        );
    }

    fn wind_down_limits(
        max_wall_time_secs: Option<u64>,
        wind_down_secs: Option<u64>,
    ) -> WatchdogLimits {
        WatchdogLimits {
            max_wall_time_secs,
            wind_down_secs,
            ..WatchdogLimits::default()
        }
    }

    fn wind_down_observation(
        now: DateTime<Utc>,
        state: TaskState,
        elapsed_secs: i64,
    ) -> WatchdogObservation {
        WatchdogObservation {
            attempt_started_at: now - Duration::seconds(elapsed_secs),
            last_meaningful_at: now,
            resource_wait_started_at: None,
            usage: WatchdogUsage::default(),
            task_state: state,
        }
    }

    #[test]
    fn evaluate_wind_down_never_fires_for_queued_or_resource_waiting_tasks() {
        let now = Utc::now();
        let limits = wind_down_limits(Some(100), Some(20));
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 90),
                now
            ),
            Some(10),
            "precondition: the same elapsed time inside the window fires for a running attempt",
        );
        for state in [TaskState::Queued, waiting_for_resource()] {
            assert_eq!(
                evaluate_wind_down(&limits, &wind_down_observation(now, state.clone(), 90), now),
                None,
                "{state:?} is waiting for admission, not running: it must never wind down",
            );
        }
    }

    #[test]
    fn evaluate_wind_down_waits_until_the_lead_window_opens() {
        let now = Utc::now();
        let limits = wind_down_limits(Some(100), Some(20));
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 79),
                now
            ),
            None,
            "one second before the window opens there is nothing to announce",
        );
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 80),
                now
            ),
            Some(20),
            "the window opens exactly at max_wall - effective_wd",
        );
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 95),
                now
            ),
            Some(5),
        );
    }

    #[test]
    fn evaluate_wind_down_clamps_lead_time_to_half_of_a_short_wall_limit() {
        let now = Utc::now();
        // max_wall = 60, wd = 300 -> effective_wd = min(300, 30) = 30.
        let limits = wind_down_limits(Some(60), Some(300));
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 29),
                now
            ),
            None,
            "a short wall clock must not fire wind-down at t = 0",
        );
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 30),
                now
            ),
            Some(30),
        );
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 59),
                now
            ),
            Some(1),
        );
    }

    #[test]
    fn evaluate_wind_down_never_fires_at_or_past_the_hard_deadline() {
        let now = Utc::now();
        let limits = wind_down_limits(Some(100), Some(20));
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 100),
                now
            ),
            None,
            "the hard timeout owns the deadline; wind-down must not shadow it",
        );
        assert_eq!(
            evaluate_wind_down(
                &limits,
                &wind_down_observation(now, TaskState::Running, 150),
                now
            ),
            None,
        );

        // max_wall = 1 -> max_wall / 2 == 0 -> effective_wd = 0: no window at all.
        let tiny = wind_down_limits(Some(1), Some(10));
        assert_eq!(
            evaluate_wind_down(
                &tiny,
                &wind_down_observation(now, TaskState::Running, 0),
                now
            ),
            None,
            "a 1s wall limit has no room for a lead window",
        );
    }

    #[test]
    fn evaluate_wind_down_is_one_shot_per_attempt() {
        let now = Utc::now();
        let limits = wind_down_limits(Some(100), Some(20));
        let mut observation = wind_down_observation(now, TaskState::Running, 90);
        observation.usage.wind_down_sent_at = Some(now - Duration::seconds(5));
        assert_eq!(
            evaluate_wind_down(&limits, &observation, now),
            None,
            "an attempt that already received its notice must not be told twice",
        );
    }

    #[test]
    fn evaluate_wind_down_requires_a_finite_wall_clock_and_an_enabled_lead_time() {
        let now = Utc::now();
        let observation = wind_down_observation(now, TaskState::Running, 90);
        for (max_wall, wind_down) in [
            (None, Some(20)),
            (Some(0), Some(20)),
            (Some(100), None),
            (Some(100), Some(0)),
        ] {
            assert_eq!(
                evaluate_wind_down(&wind_down_limits(max_wall, wind_down), &observation, now),
                None,
                "max_wall = {max_wall:?}, wind_down = {wind_down:?} leaves no announceable window",
            );
        }
    }

    /// 本次改造前落盘的 `limits_json` 没有 `wind_down_secs` 这个键：`serde(default)`
    /// 让它照样能读，并补上 300 秒的内建收尾提前量。
    #[test]
    fn legacy_watchdog_limits_json_without_wind_down_secs_defaults_to_three_hundred() {
        let legacy = r#"{"max_turns":30,"max_tokens":null,"max_cost_micros":null,"max_wall_time_secs":900,"max_idle_time_secs":300,"max_resource_wait_secs":60,"max_provider_retries":3,"max_tool_retries":2,"max_rework_cycles":2}"#;
        let limits: WatchdogLimits = serde_json::from_str(legacy).unwrap();
        assert_eq!(limits.max_wall_time_secs, Some(900));
        assert_eq!(limits.wind_down_secs, Some(300));

        let disabled: WatchdogLimits = serde_json::from_str(
            r#"{"max_turns":30,"max_tokens":null,"max_cost_micros":null,"max_wall_time_secs":900,"max_idle_time_secs":300,"max_resource_wait_secs":60,"max_provider_retries":3,"max_tool_retries":2,"max_rework_cycles":2,"wind_down_secs":0}"#,
        )
        .unwrap();
        assert_eq!(
            disabled.wind_down_secs,
            Some(0),
            "an explicit 0 must survive as disabled, not fall back to the default",
        );

        let none: WatchdogLimits = serde_json::from_str(
            r#"{"max_turns":30,"max_tokens":null,"max_cost_micros":null,"max_wall_time_secs":900,"max_idle_time_secs":300,"max_resource_wait_secs":60,"max_provider_retries":3,"max_tool_retries":2,"max_rework_cycles":2,"wind_down_secs":null}"#,
        )
        .unwrap();
        assert_eq!(none.wind_down_secs, None);
    }

    /// 本次改造前落盘的 `usage_json` 没有 `wind_down_sent_at` 这个键：
    /// `serde(default)` 让它读成 `None`，未设置时也不回写这个键。
    #[test]
    fn legacy_watchdog_usage_json_without_wind_down_sent_at_reads_as_none() {
        let legacy = r#"{"turns":2,"tokens":300,"cost_micros":5,"provider_retries":1,"tool_retries":0,"rework_cycles":0}"#;
        let usage: WatchdogUsage = serde_json::from_str(legacy).unwrap();
        assert_eq!(usage.wind_down_sent_at, None);
        assert!(
            !serde_json::to_string(&usage)
                .unwrap()
                .contains("wind_down_sent_at"),
            "an unset wind_down_sent_at must not appear in the serialized usage"
        );

        let sent = WatchdogUsage {
            wind_down_sent_at: Some(Utc::now()),
            ..WatchdogUsage::default()
        };
        let round_tripped: WatchdogUsage =
            serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();
        assert_eq!(round_tripped.wind_down_sent_at, sent.wind_down_sent_at);
    }

    #[test]
    fn resolve_watchdog_limits_applies_the_policy_to_mode_and_role() {
        use yi_agent_core::{ChildWriteMode, SubagentRole, SubagentTimeoutPolicy};
        let policy = SubagentTimeoutPolicy {
            default_max_wall_time_secs: 1_000,
            wind_down_secs: 45,
            by_mode: std::collections::BTreeMap::from([(ChildWriteMode::Coding, 600)]),
            by_role: std::collections::BTreeMap::from([(SubagentRole::Explore, 900)]),
        };

        let by_role =
            resolve_watchdog_limits(&policy, ChildWriteMode::Coding, Some(SubagentRole::Explore));
        assert_eq!(by_role.max_wall_time_secs, Some(900));
        assert_eq!(by_role.wind_down_secs, Some(45));

        let by_mode = resolve_watchdog_limits(&policy, ChildWriteMode::Coding, None);
        assert_eq!(by_mode.max_wall_time_secs, Some(600));
        assert_eq!(by_mode.wind_down_secs, Some(45));

        let default = resolve_watchdog_limits(&policy, ChildWriteMode::ReadOnly, None);
        assert_eq!(default.max_wall_time_secs, Some(1_000));
        assert_eq!(default.wind_down_secs, Some(45));
        assert_eq!(
            default.max_idle_time_secs,
            Some(300),
            "limits outside the timeout policy keep the built-in defaults",
        );

        let unlimited = SubagentTimeoutPolicy {
            default_max_wall_time_secs: 0,
            ..SubagentTimeoutPolicy::default()
        };
        let resolved = resolve_watchdog_limits(&unlimited, ChildWriteMode::ReadOnly, None);
        assert_eq!(
            (resolved.max_wall_time_secs, resolved.wind_down_secs),
            (None, None),
            "unlimited wall time disables the wind-down too",
        );
    }
}
