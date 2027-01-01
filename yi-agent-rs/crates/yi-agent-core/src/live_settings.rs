//! Narrow, runtime-agnostic interface for live settings.
//!
//! The runtime owns file reading, validation, last-known-good retention and the
//! refresh gate. Core only asks for one immutable operation snapshot at a safe
//! point (after the first provider admission of an operation, before the
//! request is constructed). Keep this module free of `yi-agent-runtime` types
//! and of any filesystem access: importing either would invert the layering.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::subagent::task::{ChildWriteMode, SubagentRole};

/// Default subagent wall-clock budget: 45 minutes.
///
/// Mirrors `yi_agent_store::schedule::WatchdogLimits::default().max_wall_time_secs`;
/// core cannot depend on the store crate, so the two literals are pinned by test.
pub const DEFAULT_SUBAGENT_MAX_WALL_TIME_SECS: u64 = 2_700;

/// Default lead time before the hard wall-clock timeout: 5 minutes.
pub const DEFAULT_SUBAGENT_WIND_DOWN_SECS: u64 = 300;

fn default_subagent_max_wall_time_secs() -> u64 {
    DEFAULT_SUBAGENT_MAX_WALL_TIME_SECS
}

fn default_subagent_wind_down_secs() -> u64 {
    DEFAULT_SUBAGENT_WIND_DOWN_SECS
}

/// Hierarchical wall-clock and wind-down budget for subagents.
///
/// Resolution order is `by_role > by_mode > default_max_wall_time_secs`; `0`
/// means "unlimited" for the wall clock and "disabled" for the wind-down
/// notice. A process resolves this policy once and hands it to the runtime, so
/// one attempt's limits are decided at spawn time rather than per tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTimeoutPolicy {
    /// Wall-clock budget when neither the role nor the mode overrides it.
    /// `0` = unlimited (and no wind-down, which needs a finite wall limit).
    #[serde(default = "default_subagent_max_wall_time_secs")]
    pub default_max_wall_time_secs: u64,
    /// Lead time before the hard timeout in which the subagent is told to wrap
    /// up. `0` = disabled.
    #[serde(default = "default_subagent_wind_down_secs")]
    pub wind_down_secs: u64,
    /// Per-`ChildWriteMode` wall-clock budgets.
    #[serde(default)]
    pub by_mode: BTreeMap<ChildWriteMode, u64>,
    /// Per-`SubagentRole` wall-clock budgets; the narrowest override.
    #[serde(default)]
    pub by_role: BTreeMap<SubagentRole, u64>,
}

impl Default for SubagentTimeoutPolicy {
    fn default() -> Self {
        Self {
            default_max_wall_time_secs: DEFAULT_SUBAGENT_MAX_WALL_TIME_SECS,
            wind_down_secs: DEFAULT_SUBAGENT_WIND_DOWN_SECS,
            by_mode: BTreeMap::new(),
            by_role: BTreeMap::new(),
        }
    }
}

impl SubagentTimeoutPolicy {
    /// Resolves `(max_wall_time_secs, wind_down_secs)` for one attempt.
    ///
    /// `None` means "no limit" / "no wind-down". A zero wall budget is
    /// unlimited and therefore carries no wind-down either: there is no hard
    /// timeout to wind down before.
    pub fn resolve(
        &self,
        mode: ChildWriteMode,
        role: Option<SubagentRole>,
    ) -> (Option<u64>, Option<u64>) {
        let max_wall = role
            .and_then(|role| self.by_role.get(&role).copied())
            .or_else(|| self.by_mode.get(&mode).copied())
            .unwrap_or(self.default_max_wall_time_secs);
        if max_wall == 0 {
            return (None, None);
        }
        (
            Some(max_wall),
            (self.wind_down_secs > 0).then_some(self.wind_down_secs),
        )
    }
}

/// One complete, effective settings snapshot for a single semantic operation.
///
/// When a source is attached, every field here is authoritative for the next
/// operation: the runtime already resolved `explicit override > process env >
/// settings > default`, so `None` means "no limit / no user prompt segment",
/// not "keep the static value". Fields that this snapshot does not carry
/// (model, generation params, retry policy) stay on `AgentConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveAgentSnapshot {
    /// Content identity of the settings this snapshot was produced from. Not
    /// orderable; A -> B -> A is legal.
    pub revision: String,
    /// Maximum semantic iterations, `None` = unlimited.
    pub max_turns: Option<u32>,
    /// Token threshold that triggers automatic compaction, `None` = disabled.
    pub compact_threshold: Option<u32>,
    /// Real user input token budget retained by compaction.
    pub compact_user_budget_tokens: usize,
    /// Complete raw tool interaction token budget retained by compaction.
    pub compact_tool_budget_tokens: usize,
    /// Effective system prompt for the next normal THINK request.
    pub system_prompt: Option<String>,
    /// User-configured history image cap; `None` = no user cap (model cap still applies).
    pub max_history_images: Option<u32>,
    /// Effective max longest edge in pixels for vision images (256..=6000, default 2048).
    pub max_image_dimension: u32,
}

/// The compaction-owned subset of a [`LiveAgentSnapshot`].
///
/// A compaction operation is not a normal THINK: it must not render the user
/// prompt, must not inspect the old turn's consumed budget, and must use its own
/// admission lease. Giving it a narrower snapshot makes that structural instead
/// of a convention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveCompactSnapshot {
    /// Content identity of the settings this snapshot was produced from.
    pub revision: String,
    /// Token threshold that triggers automatic compaction, `None` = disabled.
    pub compact_threshold: Option<u32>,
    /// Real user input token budget retained by this compaction.
    pub user_budget_tokens: usize,
    /// Complete raw tool interaction token budget retained by this compaction.
    pub tool_budget_tokens: usize,
}

/// A live settings operation failed in a way the current operation cannot use.
///
/// Only a stable code crosses the boundary: never a prompt, a key or raw
/// settings text. The runtime's health/LKG machinery absorbs file corruption;
/// this error covers "a connected source could not form a snapshot now".
#[derive(Clone, Debug, thiserror::Error)]
#[error("runtime settings refresh failed: {code}")]
pub struct LiveSettingsError {
    pub code: &'static str,
}

impl LiveSettingsError {
    pub fn new(code: &'static str) -> Self {
        Self { code }
    }
}

/// Read-only narrow source consumed at provider operation boundaries.
///
/// Implementations must return an immutable snapshot; they must not expose the
/// provider, the session or the settings file, and they must not rebuild the
/// agent. `snapshot` is expected to be short and non-blocking for long: it is
/// called after admission, before the request is built, never per token.
pub trait AgentSettingsSource: Send + Sync {
    fn snapshot(&self) -> Result<LiveAgentSnapshot, LiveSettingsError>;

    /// The compaction-owned subset of the current snapshot.
    ///
    /// The default derives it from [`Self::snapshot`], so a source that cannot
    /// distinguish the two stays correct. The runtime overrides it when the
    /// compaction prompt segment must be composed differently from the normal
    /// system prompt.
    fn compact_snapshot(&self) -> Result<LiveCompactSnapshot, LiveSettingsError> {
        let value = self.snapshot()?;
        Ok(LiveCompactSnapshot {
            revision: value.revision,
            compact_threshold: value.compact_threshold,
            user_budget_tokens: value.compact_user_budget_tokens,
            tool_budget_tokens: value.compact_tool_budget_tokens,
        })
    }
}

/// Convenience alias used by [`crate::Agent`] bindings.
pub type SharedSettingsSource = Arc<dyn AgentSettingsSource>;

/// The two subagent admission capacities a settings save can change live.
///
/// Both values are effective capacities, already resolved by the runtime; core
/// only compares and applies them. Shrinking never cancels a worker that has
/// already been admitted and never rewrites an already-consumed slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdmissionLimits {
    /// Non-terminal direct children one task may own.
    pub direct_children: u16,
    /// Resident subagents this runtime admits.
    pub resident_subagents: u16,
}

/// Read-only live source for [`AdmissionLimits`], owned by the worker factory.
///
/// `snapshot` is read inside the existing admission critical section, so a save
/// that lands before an actual grant is honoured and one that lands after it is
/// not. `subscribe` is only a wake-up: the revision is monotonic for change
/// detection and is **not** a settings `revision`, so callers must re-read
/// `snapshot` instead of deriving limits from it.
pub trait AdmissionLimitsSource: Send + Sync {
    fn snapshot(&self) -> Result<AdmissionLimits, LiveSettingsError>;
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn policy() -> SubagentTimeoutPolicy {
        SubagentTimeoutPolicy::default()
    }

    #[test]
    fn subagent_timeout_policy_defaults_to_2700_seconds_and_300_wind_down() {
        let default = policy();
        assert_eq!(default.default_max_wall_time_secs, 2_700);
        assert_eq!(default.wind_down_secs, 300);
        assert!(default.by_mode.is_empty());
        assert!(default.by_role.is_empty());
        assert_eq!(
            default.resolve(ChildWriteMode::Coding, None),
            (Some(2_700), Some(300))
        );
        assert_eq!(
            default.resolve(ChildWriteMode::ReadOnly, Some(SubagentRole::Explore)),
            (Some(2_700), Some(300))
        );
    }

    #[test]
    fn subagent_timeout_policy_resolve_prefers_role_over_mode_over_default() {
        let policy = SubagentTimeoutPolicy {
            default_max_wall_time_secs: 1_800,
            wind_down_secs: 120,
            by_mode: BTreeMap::from([(ChildWriteMode::Coding, 5_400)]),
            by_role: BTreeMap::from([(SubagentRole::Coding, 7_200)]),
        };

        assert_eq!(
            policy.resolve(ChildWriteMode::Coding, Some(SubagentRole::Coding)),
            (Some(7_200), Some(120)),
            "a role override beats the mode override"
        );
        assert_eq!(
            policy.resolve(ChildWriteMode::Coding, Some(SubagentRole::Review)),
            (Some(5_400), Some(120)),
            "a mode override beats the default when the role has none"
        );
        assert_eq!(
            policy.resolve(ChildWriteMode::Coding, None),
            (Some(5_400), Some(120))
        );
        assert_eq!(
            policy.resolve(ChildWriteMode::ReadOnly, Some(SubagentRole::Review)),
            (Some(1_800), Some(120)),
            "an unconfigured pair falls back to the default wall budget"
        );
    }

    #[test]
    fn subagent_timeout_policy_zero_wall_time_is_unlimited_and_disables_wind_down() {
        let by_default = SubagentTimeoutPolicy {
            default_max_wall_time_secs: 0,
            ..SubagentTimeoutPolicy::default()
        };
        assert_eq!(
            by_default.resolve(ChildWriteMode::Coding, None),
            (None, None),
            "0 wall time means unlimited and no wind-down without a finite wall limit"
        );

        let by_role = SubagentTimeoutPolicy {
            default_max_wall_time_secs: 2_700,
            by_mode: BTreeMap::from([(ChildWriteMode::Coding, 900)]),
            by_role: BTreeMap::from([(SubagentRole::Coding, 0)]),
            ..SubagentTimeoutPolicy::default()
        };
        assert_eq!(
            by_role.resolve(ChildWriteMode::Coding, Some(SubagentRole::Coding)),
            (None, None),
            "a role's 0 disables the limit even when a mode budget is set"
        );
        assert_eq!(
            by_role.resolve(ChildWriteMode::Coding, Some(SubagentRole::Plan)),
            (Some(900), Some(300))
        );
    }

    #[test]
    fn subagent_timeout_policy_zero_wind_down_disables_the_notice() {
        let policy = SubagentTimeoutPolicy {
            default_max_wall_time_secs: 600,
            wind_down_secs: 0,
            by_mode: BTreeMap::new(),
            by_role: BTreeMap::new(),
        };
        assert_eq!(
            policy.resolve(ChildWriteMode::Coding, None),
            (Some(600), None)
        );
    }

    #[test]
    fn subagent_timeout_policy_deserializes_missing_fields_as_defaults() {
        let empty: SubagentTimeoutPolicy = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, SubagentTimeoutPolicy::default());
        assert_eq!(
            empty.resolve(ChildWriteMode::Coding, None),
            (Some(2_700), Some(300)),
            "an old policy JSON falls back to the built-in 2700/300 defaults"
        );

        let partial: SubagentTimeoutPolicy = serde_json::from_str(
            r#"{"wind_down_secs":60,"by_mode":{"coding":3600},"by_role":{"coding":4500}}"#,
        )
        .unwrap();
        assert_eq!(partial.default_max_wall_time_secs, 2_700);
        assert_eq!(partial.wind_down_secs, 60);
        assert_eq!(
            partial.resolve(ChildWriteMode::Coding, Some(SubagentRole::Coding)),
            (Some(4_500), Some(60))
        );

        let round_trip = serde_json::to_string(&partial).unwrap();
        let restored: SubagentTimeoutPolicy = serde_json::from_str(&round_trip).unwrap();
        assert_eq!(restored, partial);
    }

    #[test]
    fn error_display_carries_only_the_code() {
        let error = LiveSettingsError::new("snapshot_unavailable");
        assert_eq!(
            error.to_string(),
            "runtime settings refresh failed: snapshot_unavailable"
        );
    }

    #[test]
    fn admission_limits_carry_exactly_the_two_capacities() {
        let limits = AdmissionLimits {
            direct_children: 3,
            resident_subagents: 7,
        };
        let copied = limits;
        assert_eq!(copied, limits, "the limits are a plain copyable value");
        assert_eq!(copied.direct_children, 3);
        assert_eq!(copied.resident_subagents, 7);
        assert_ne!(
            limits,
            AdmissionLimits {
                direct_children: 4,
                resident_subagents: 7,
            }
        );
    }

    #[tokio::test]
    async fn admission_limits_source_reports_snapshot_and_wakes_subscribers() {
        struct Limits {
            value: std::sync::Mutex<AdmissionLimits>,
            changed: tokio::sync::watch::Sender<u64>,
        }
        impl AdmissionLimitsSource for Limits {
            fn snapshot(&self) -> Result<AdmissionLimits, LiveSettingsError> {
                Ok(*self.value.lock().unwrap())
            }
            fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
                self.changed.subscribe()
            }
        }

        let (changed, _keepalive) = tokio::sync::watch::channel(0);
        let source = Limits {
            value: std::sync::Mutex::new(AdmissionLimits {
                direct_children: 2,
                resident_subagents: 5,
            }),
            changed,
        };

        assert_eq!(
            source.snapshot().unwrap(),
            AdmissionLimits {
                direct_children: 2,
                resident_subagents: 5,
            }
        );

        let mut receiver = source.subscribe();
        assert_eq!(*receiver.borrow_and_update(), 0);
        *source.value.lock().unwrap() = AdmissionLimits {
            direct_children: 1,
            resident_subagents: 5,
        };
        source.changed.send(1).unwrap();
        receiver.changed().await.unwrap();
        assert_eq!(*receiver.borrow_and_update(), 1);
        assert_eq!(source.snapshot().unwrap().direct_children, 1);
    }
}
